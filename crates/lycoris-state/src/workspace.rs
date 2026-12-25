//! `Workspace`: the repositories in the app's list, the active one, and the warm-repository
//! budget.
//!
//! The list lives in the app database; the workspace mirrors it as one
//! [`RepositoryModel`] entity per repository, created idle. The active repository and the two
//! used before it are warm (opened, watched, kept fresh); the others are parked with their last
//! snapshot and no watcher, and refresh when they become active again.
//!
//! The switcher's "Recent" group comes from [`Workspace::recent_repositories`]: the
//! repositories by when they were last opened, kept in the app database
//! (`repositories.last_opened_at`), so the order survives restarts.
//!
//! The user's arrangement is kept here in memory, so lists draw it in
//! the frame of the change, and saved in the background: pinned repositories first, then the
//! manual order ([`Workspace::move_repository`]), each repository's alias, its branch order
//! ([`BranchSort`]) and its pinned branches ([`BranchPins`]). These changes notify observers
//! but emit no [`WorkspaceEvent`]: nothing is added or removed.
//!
//! A linked worktree is a repository entry like any other. Which listed repository
//! it belongs to is worked out from its files when the list loads and when one is added
//! ([`lycoris_git::main_worktree_of`]; nothing about it is stored), and
//! [`Workspace::main_worktree`] answers from memory, so the switcher groups worktrees under
//! their repository while it draws.
//!
//! # Threading
//!
//! A GPUI entity. Discovery and database writes run on the background executor; the list in
//! memory changes on the UI thread, at once for removals. What the database holds for a removed
//! repository goes once its removal can no longer be undone ([`Workspace::put_aside`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task};
use lycoris_git::{OpenError, Repository};
use lycoris_store::{
    AccountKey, BranchPin, BranchSort, DataDb, RepoEntry, RepoId, StoreError, clean_alias,
};

use crate::branch_pins::BranchPins;
use crate::{NewNotice, RefreshScope, RepositoryModel, Services};

/// How many repositories stay warm: the active one and the two used before it.
pub const WARM_REPOSITORIES: usize = 3;

/// What changed in the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceEvent {
    /// A repository was added, removed or relocated, or the list finished loading.
    RepositoriesChanged,
    /// Another repository became active (or none is).
    ActiveChanged,
    /// The window gained focus and the warm repositories are refreshing; the sync service
    /// schedules its focus fetch from this.
    Focused,
}

/// A repository added to the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Added {
    /// Its id.
    pub id: RepoId,
    /// The folder given was inside the repository, so its top level was added instead (the UI
    /// says so).
    pub from_subfolder: bool,
    /// It was in the list already; it is now active.
    pub already_listed: bool,
}

/// Why a folder could not be added or located.
#[derive(Debug, thiserror::Error)]
pub enum AddError {
    /// The folder is not inside a git repository; the UI offers to create one there.
    #[error("{} is not a git repository", path.display())]
    NotARepository {
        /// The folder.
        path: PathBuf,
    },
    /// The repository is bare; Lycoris needs a working directory.
    #[error("{} is a bare repository", path.display())]
    Bare {
        /// The repository.
        path: PathBuf,
    },
    /// Opening failed for another reason.
    #[error(transparent)]
    Open(OpenError),
    /// The app database refused the change.
    #[error("couldn't save the repository list")]
    Store(#[source] StoreError),
}

/// The repositories of the app and the active one.
pub struct Workspace {
    services: Services,
    repositories: Vec<Entity<RepositoryModel>>,
    active: Option<RepoId>,
    /// Activated repositories, most recent first: the first [`WARM_REPOSITORIES`] are warm.
    recent: Vec<RepoId>,
    /// When each repository was last opened (activated), from the app database and this
    /// session; repositories never opened are absent.
    last_opened: HashMap<RepoId, DateTime<Utc>>,
    /// The GitHub account each bound repository uses, from the app database.
    accounts: HashMap<RepoId, AccountKey>,
    /// Pinned repositories; `repositories` keeps them first.
    pinned: HashSet<RepoId>,
    /// The names the user gave repositories.
    aliases: HashMap<RepoId, SharedString>,
    /// Branch order per repository; absent means [`BranchSort::Name`].
    branch_sorts: HashMap<RepoId, BranchSort>,
    /// Pinned branches per repository.
    branch_pins: BranchPins,
    /// For each listed linked worktree, the folder of its repository's main worktree.
    worktree_mains: HashMap<RepoId, PathBuf>,
    /// Repositories taken off the list whose removal can still be undone
    /// ([`Workspace::put_aside`]).
    aside: HashMap<RepoId, Aside>,
    /// The number of the last removal ([`Removal`]).
    last_removal: u64,
    /// Signals when the last arrangement save finished: saves run one after another, in the
    /// order the user made the changes.
    last_arrangement_save: Option<oneshot::Receiver<()>>,
    load: Option<Task<()>>,
    _quit: Subscription,
}

/// One removal of a repository ([`Workspace::put_aside`]). The same repository can be removed,
/// added and removed again while the first removal could still be undone; each one ends or
/// undoes only itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removal {
    id: RepoId,
    number: u64,
}

/// A repository taken off the list whose removal can still be undone.
struct Aside {
    model: Entity<RepositoryModel>,
    /// Where it was in the list.
    at: usize,
    /// The removal it is aside for ([`Removal`]).
    number: u64,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace")
            .field("repositories", &self.repositories.len())
            .field("active", &self.active)
            .field("recent", &self.recent)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    /// A workspace over the app database's repository list, which loads in the background;
    /// the most recently opened repository becomes active.
    pub fn new(services: Services, cx: &mut Context<'_, Self>) -> Workspace {
        let db = services.db.clone();
        let load = cx.spawn(async move |this, cx| {
            let (entries, pins, mains) = cx
                .background_spawn(async move {
                    let entries = db.repos();
                    let mains = worktree_mains(entries.as_deref().unwrap_or_default());
                    (entries, db.branch_pins(), mains)
                })
                .await;
            this.update(cx, |workspace, cx| {
                workspace.worktree_mains = mains;
                workspace.load_branch_pins(pins, cx);
                workspace.loaded(entries, cx);
            })
            .ok();
        });
        // A removal nobody undid holds after a restart.
        let quit = cx.on_app_quit(|this, cx| {
            let db = this.services.db.clone();
            let gone: Vec<RepoId> = this.aside.drain().map(|(id, _)| id).collect();
            cx.background_spawn(async move {
                for id in gone {
                    if let Err(error) = db.remove_repo(id) {
                        tracing::warn!(%error, "couldn't save the repository list at quit");
                    }
                }
            })
        });
        Workspace {
            services,
            repositories: Vec::new(),
            active: None,
            recent: Vec::new(),
            last_opened: HashMap::new(),
            accounts: HashMap::new(),
            pinned: HashSet::new(),
            aliases: HashMap::new(),
            branch_sorts: HashMap::new(),
            branch_pins: BranchPins::default(),
            worktree_mains: HashMap::new(),
            aside: HashMap::new(),
            last_removal: 0,
            last_arrangement_save: None,
            load: Some(load),
            _quit: quit,
        }
    }

    /// What the repository models share.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// Every listed repository, in the user's order: pinned first, then the manual order, then
    /// most recently opened (the database's order at load).
    pub fn repositories(&self) -> &[Entity<RepositoryModel>] {
        &self.repositories
    }

    /// The repository with this id.
    pub fn repository(&self, id: RepoId, cx: &gpui::App) -> Option<&Entity<RepositoryModel>> {
        self.repositories
            .iter()
            .find(|model| model.read(cx).id == id)
    }

    /// The listed repository whose working directory is `path` (as git names it: the
    /// canonical top level).
    pub fn repository_at(&self, path: &Path, cx: &gpui::App) -> Option<&Entity<RepositoryModel>> {
        self.repositories
            .iter()
            .find(|model| model.read(cx).path() == path)
    }

    /// The listed repository that `id` is a linked worktree of: the entry of its main
    /// worktree. `None` for a main worktree, and for a linked one whose repository is not in
    /// the list. Answers from memory.
    pub fn main_worktree(&self, id: RepoId, cx: &gpui::App) -> Option<RepoId> {
        let main = self.worktree_mains.get(&id)?;
        self.repository_at(main, cx).map(|model| model.read(cx).id)
    }

    /// Whether `id` is a linked worktree (of a listed repository or not).
    pub fn is_linked_worktree(&self, id: RepoId) -> bool {
        self.worktree_mains.contains_key(&id)
    }

    /// Whether the repository list is still loading from the database (the active
    /// repository is not known yet).
    pub fn is_loading(&self) -> bool {
        self.load.is_some()
    }

    /// The active repository.
    pub fn active(&self, cx: &gpui::App) -> Option<&Entity<RepositoryModel>> {
        self.active.and_then(|id| self.repository(id, cx))
    }

    /// The repositories opened before, most recently opened first (the active one included,
    /// first once it has been opened), at most `limit`: the switcher's "Recent" group.
    /// Repositories never opened are left out; ties keep the list's order.
    pub fn recent_repositories(
        &self,
        limit: usize,
        cx: &gpui::App,
    ) -> Vec<Entity<RepositoryModel>> {
        let mut opened: Vec<(DateTime<Utc>, &Entity<RepositoryModel>)> = self
            .repositories
            .iter()
            .filter_map(|model| {
                let at = self.last_opened.get(&model.read(cx).id)?;
                Some((*at, model))
            })
            .collect();
        // Stable: equal times keep the list's order.
        opened.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        opened
            .into_iter()
            .take(limit)
            .map(|(_, model)| model.clone())
            .collect()
    }

    /// When a repository was last opened in the app, if ever.
    pub fn last_opened(&self, id: RepoId) -> Option<DateTime<Utc>> {
        self.last_opened.get(&id).copied()
    }

    /// The GitHub account a repository is bound to, if any; unbound repositories
    /// use their host's default account.
    pub fn account_binding(&self, id: RepoId) -> Option<&AccountKey> {
        self.accounts.get(&id)
    }

    /// Every bound repository with its account.
    pub fn account_bindings(&self) -> impl Iterator<Item = (RepoId, &AccountKey)> {
        self.accounts.iter().map(|(id, account)| (*id, account))
    }

    /// Binds a repository to a GitHub account, or unbinds it with `None`. The binding
    /// changes in memory at once (observers are notified) and is saved in the background, so
    /// it survives a restart.
    pub fn bind_account(
        &mut self,
        id: RepoId,
        account: Option<AccountKey>,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        let changed = match &account {
            Some(account) => self.accounts.insert(id, account.clone()).as_ref() != Some(account),
            None => self.accounts.remove(&id).is_some(),
        };
        if changed {
            cx.notify();
        }
        let db = self.services.db.clone();
        cx.background_spawn(async move { db.bind_account(id, account.as_ref()).map(drop) })
    }

    /// Makes a repository active: it becomes warm and refreshes, its last-opened time is saved,
    /// and the repository that falls out of the warm budget is parked.
    pub fn activate(&mut self, id: RepoId, cx: &mut Context<'_, Self>) {
        if self.repository(id, cx).is_none() {
            return;
        }
        self.recent.retain(|recent| *recent != id);
        self.recent.insert(0, id);
        let changed = self.active != Some(id);
        self.active = Some(id);
        self.apply_warm_budget(cx);
        let now = Utc::now();
        self.last_opened.insert(id, now);
        let db = self.services.db.clone();
        cx.background_spawn(async move {
            if let Err(error) = db.mark_opened(id, now) {
                tracing::warn!(%error, "couldn't save when the repository was opened");
            }
        })
        .detach();
        if changed {
            cx.emit(WorkspaceEvent::ActiveChanged);
            cx.notify();
        }
    }

    /// Adds the repository containing `path` and makes it active (also after a
    /// repository was created). A folder inside a repository adds its top level; a repository
    /// already listed is just activated. A repository owned by another user is added and shows
    /// its "Trust this folder" state.
    pub fn add(
        &mut self,
        path: PathBuf,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Added, AddError>> {
        self.add_as(path, true, cx)
    }

    /// [`Workspace::add`] for work that ends behind the user's back (a clone in the
    /// background): the active repository, if there is one, stays active.
    pub fn add_behind(
        &mut self,
        path: PathBuf,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Added, AddError>> {
        self.add_as(path, false, cx)
    }

    fn add_as(
        &mut self,
        path: PathBuf,
        activate: bool,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<Added, AddError>> {
        let options = self.services.options.clone();
        let db = self.services.db.clone();
        cx.spawn(async move |this, cx| {
            let (work_dir, id, from_subfolder, main) = cx
                .background_spawn(async move {
                    let work_dir = discover(&path, options)?;
                    let from_subfolder =
                        std::fs::canonicalize(&path).is_ok_and(|given| given != work_dir);
                    let id = db
                        .add_repo(&work_dir, Utc::now())
                        .map_err(AddError::Store)?;
                    let main = lycoris_git::main_worktree_of(&work_dir);
                    Ok::<_, AddError>((work_dir, id, from_subfolder, main))
                })
                .await?;
            let already_listed = this
                .update(cx, |workspace, cx| {
                    let listed = workspace.repository(id, cx).is_some();
                    // Removed a moment ago: it comes back as it was.
                    if !listed && !workspace.restore(id, cx) {
                        if let Some(main) = main {
                            workspace.worktree_mains.insert(id, main);
                        }
                        workspace.insert_model(id, work_dir, cx);
                        cx.emit(WorkspaceEvent::RepositoriesChanged);
                    }
                    if activate || workspace.active(cx).is_none() {
                        workspace.activate(id, cx);
                    }
                    listed
                })
                .unwrap_or(false);
            Ok(Added {
                id,
                from_subfolder,
                already_listed,
            })
        })
    }

    /// Removes a repository from the list. Its files are never touched. The list
    /// changes at once; the database follows in the background, with everything it holds for
    /// the repository (undo history, name, account, drafts).
    pub fn remove(
        &mut self,
        id: RepoId,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        match self.put_aside(id, cx) {
            Some(removal) => self.forget(removal, cx),
            None => Task::ready(Ok(())),
        }
    }

    /// Takes a repository off the list but keeps everything known about it, for as long as the
    /// removal can be undone: [`Workspace::bring_back`] undoes it, [`Workspace::forget`] ends
    /// that. Quitting ends it too. `None` for a repository that is not in the list.
    pub fn put_aside(&mut self, id: RepoId, cx: &mut Context<'_, Self>) -> Option<Removal> {
        let at = self.position(id, cx)?;
        let model = self.repositories.remove(at);
        // A view may still hold the model for a moment; parked, it watches nothing.
        model.update(cx, |model, cx| model.set_warm(false, cx));
        self.last_removal += 1;
        let number = self.last_removal;
        self.aside.insert(id, Aside { model, at, number });
        self.recent.retain(|recent| *recent != id);
        if self.active == Some(id) {
            self.active = None;
            if let Some(next) = self.recent.first().copied() {
                self.activate(next, cx);
            } else {
                cx.emit(WorkspaceEvent::ActiveChanged);
            }
        }
        cx.emit(WorkspaceEvent::RepositoriesChanged);
        cx.notify();
        Some(Removal { id, number })
    }

    /// Undoes `removal`: puts the repository back where it was in the list and makes it active.
    /// `false` when that removal is over: forgotten, or undone already.
    pub fn bring_back(&mut self, removal: Removal, cx: &mut Context<'_, Self>) -> bool {
        let back = self.is_aside(removal) && self.restore(removal.id, cx);
        if back {
            self.activate(removal.id, cx);
        }
        back
    }

    /// Whether the repository of `removal` is still aside for that removal, not for a later one.
    fn is_aside(&self, removal: Removal) -> bool {
        self.aside
            .get(&removal.id)
            .is_some_and(|aside| aside.number == removal.number)
    }

    fn restore(&mut self, id: RepoId, cx: &mut Context<'_, Self>) -> bool {
        let Some(Aside { model, at, .. }) = self.aside.remove(&id) else {
            return false;
        };
        // The list may have changed since: pinned ones stay first.
        let pinned = self.pinned_count(cx);
        let at = if self.pinned.contains(&id) {
            at.min(pinned)
        } else {
            at.clamp(pinned, self.repositories.len())
        };
        self.repositories.insert(at, model);
        cx.emit(WorkspaceEvent::RepositoriesChanged);
        cx.notify();
        true
    }

    /// Ends the time in which `removal` could be undone: what is known about the repository
    /// goes. Does nothing when it was undone, even when the repository was removed again since:
    /// that removal has a time of its own.
    pub fn forget(
        &mut self,
        removal: Removal,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        if !self.is_aside(removal) {
            return Task::ready(Ok(()));
        }
        let id = removal.id;
        self.aside.remove(&id);
        self.last_opened.remove(&id);
        self.accounts.remove(&id);
        self.pinned.remove(&id);
        self.aliases.remove(&id);
        self.branch_sorts.remove(&id);
        self.branch_pins.remove_repository(id);
        self.worktree_mains.remove(&id);
        let db = self.services.db.clone();
        cx.background_spawn(async move { db.remove_repo(id).map(drop) })
    }

    /// Ends the removal of the repository at `work_dir`, if one can still be undone.
    fn forget_at(
        &mut self,
        work_dir: &Path,
        cx: &mut Context<'_, Self>,
    ) -> Vec<Task<Result<(), StoreError>>> {
        let taken: Vec<Removal> = self
            .aside
            .iter()
            .filter(|(_, aside)| aside.model.read(cx).path() == work_dir)
            .map(|(id, aside)| Removal {
                id: *id,
                number: aside.number,
            })
            .collect();
        taken
            .into_iter()
            .map(|removal| self.forget(removal, cx))
            .collect()
    }

    /// Points a missing repository at the folder it moved to ("Locate…").
    pub fn locate(
        &mut self,
        id: RepoId,
        path: PathBuf,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), AddError>> {
        let options = self.services.options.clone();
        let db = self.services.db.clone();
        cx.spawn(async move |this, cx| {
            let work_dir = cx
                .background_spawn(async move { discover(&path, options) })
                .await?;
            // A removed entry of that folder makes room for this one.
            let forgotten = this.update(cx, |workspace, cx| workspace.forget_at(&work_dir, cx));
            for removal in forgotten.unwrap_or_default() {
                removal.await.map_err(AddError::Store)?;
            }
            let work_dir = cx
                .background_spawn(async move {
                    db.set_repo_path(id, &work_dir).map_err(AddError::Store)?;
                    Ok::<_, AddError>(work_dir)
                })
                .await?;
            this.update(cx, |workspace, cx| {
                if let Some(model) = workspace.repository(id, cx).cloned() {
                    model.update(cx, |model, cx| model.relocate(work_dir, cx));
                }
                cx.emit(WorkspaceEvent::RepositoriesChanged);
            })
            .ok();
            Ok(())
        })
    }

    /// Hides `hidden_refs` in every repository, open or opened later (`[git]
    /// hidden_refs` in the settings). Open repositories read their refs again; the same list
    /// as before does nothing.
    pub fn set_hidden_refs(
        &mut self,
        hidden_refs: lycoris_git::HiddenRefs,
        cx: &mut Context<'_, Self>,
    ) {
        if self.services.options.hidden_refs == hidden_refs {
            return;
        }
        self.services.options.hidden_refs = hidden_refs;
        // One that is off the list for now can come back.
        let aside = self.aside.values().map(|aside| &aside.model);
        for model in self.repositories.iter().chain(aside) {
            let hidden_refs = self.services.options.hidden_refs.clone();
            model.update(cx, |model, cx| model.set_hidden_refs(hidden_refs, cx));
        }
    }

    /// The window gained focus: warm repositories refresh (a missing one probes whether its
    /// folder came back).
    pub fn window_activated(&mut self, cx: &mut Context<'_, Self>) {
        for id in self.recent.iter().take(WARM_REPOSITORIES).copied() {
            if let Some(model) = self.repository(id, cx).cloned() {
                model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
            }
        }
        cx.emit(WorkspaceEvent::Focused);
    }

    fn loaded(&mut self, entries: Result<Vec<RepoEntry>, StoreError>, cx: &mut Context<'_, Self>) {
        self.load = None;
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                self.services.notices.update(cx, |notices, cx| {
                    notices.post(
                        NewNotice::error("Couldn't read the repository list").caused_by(&error),
                        cx,
                    );
                });
                return;
            }
        };
        let last_opened = entries
            .iter()
            .filter_map(|entry| entry.last_opened_at.map(|at| (at, entry.id)))
            .max()
            .map(|(_, id)| id);
        for entry in entries {
            if let Some(at) = entry.last_opened_at {
                self.last_opened.entry(entry.id).or_insert(at);
            }
            if let Some(account) = entry.account.clone() {
                self.accounts.entry(entry.id).or_insert(account);
            }
            self.load_arrangement(&entry);
            if self.repository(entry.id, cx).is_none() {
                self.insert_model(entry.id, entry.path, cx);
            }
        }
        cx.emit(WorkspaceEvent::RepositoriesChanged);
        if let Some(id) = last_opened {
            self.activate(id, cx);
        }
        cx.notify();
    }

    fn insert_model(&mut self, id: RepoId, path: PathBuf, cx: &mut Context<'_, Self>) {
        let services = self.services.clone();
        let model = cx.new(|_| RepositoryModel::new(id, path, services));
        // A pinned repository (only at load) joins the pinned group; others go last.
        let at = if self.pinned.contains(&id) {
            self.pinned_count(cx)
        } else {
            self.repositories.len()
        };
        self.repositories.insert(at, model);
    }

    /// Warms the most recently activated repositories and parks the rest.
    fn apply_warm_budget(&mut self, cx: &mut Context<'_, Self>) {
        let warm: Vec<RepoId> = self
            .recent
            .iter()
            .take(WARM_REPOSITORIES)
            .copied()
            .collect();
        for model in &self.repositories {
            let is_warm = warm.contains(&model.read(cx).id);
            model.update(cx, |model, cx| model.set_warm(is_warm, cx));
        }
    }
}

/// The user's arrangement: pins, manual order, aliases, branch order and branch pins.
impl Workspace {
    /// Whether a repository is pinned to the top of the lists.
    pub fn is_pinned(&self, id: RepoId) -> bool {
        self.pinned.contains(&id)
    }

    /// Pins or unpins a repository. A pinned repository moves to the end of the pinned
    /// group; an unpinned one to the start of the others. The list changes at once and the
    /// pin and the new order are saved in the background.
    pub fn set_pinned(
        &mut self,
        id: RepoId,
        pinned: bool,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        let Some(at) = self.position(id, cx) else {
            return Task::ready(Ok(()));
        };
        if self.pinned.contains(&id) == pinned {
            return Task::ready(Ok(()));
        }
        let model = self.repositories.remove(at);
        if pinned {
            let end = self.pinned_count(cx);
            self.repositories.insert(end, model);
            self.pinned.insert(id);
        } else {
            self.pinned.remove(&id);
            let start = self.pinned_count(cx);
            self.repositories.insert(start, model);
        }
        cx.notify();
        let order = self.order(cx);
        self.save_arrangement(cx, move |db| {
            db.set_pinned(id, pinned)?;
            db.set_repo_order(&order)
        })
    }

    /// Moves a repository to `index` in [`Workspace::repositories`] (the manual
    /// order), clamped to its own group: a pinned repository stays among the pinned ones,
    /// another among the others. The new order shows at once and is saved in the background.
    /// Returns `None` when nothing moved.
    pub fn move_repository(
        &mut self,
        id: RepoId,
        index: usize,
        cx: &mut Context<'_, Self>,
    ) -> Option<Task<Result<(), StoreError>>> {
        let from = self.position(id, cx)?;
        let pinned = self.pinned_count(cx);
        let group = if self.pinned.contains(&id) {
            0..pinned
        } else {
            pinned..self.repositories.len()
        };
        let to = index.clamp(group.start, group.end.saturating_sub(1).max(group.start));
        if to == from {
            return None;
        }
        let model = self.repositories.remove(from);
        self.repositories.insert(to, model);
        cx.notify();
        let order = self.order(cx);
        Some(self.save_arrangement(cx, move |db| db.set_repo_order(&order)))
    }

    /// The name the user gave a repository, if any.
    pub fn alias(&self, id: RepoId) -> Option<&SharedString> {
        self.aliases.get(&id)
    }

    /// The name lists and the title bar show for a repository: its alias, else its folder
    /// name.
    pub fn display_name(&self, model: &RepositoryModel) -> SharedString {
        self.aliases
            .get(&model.id)
            .cloned()
            .unwrap_or_else(|| model.name().clone())
    }

    /// Sets a repository's alias from what the user typed (trimmed and cut, see
    /// `lycoris_store::clean_alias`); empty text clears it. Shown at once, saved in the
    /// background.
    pub fn set_alias(
        &mut self,
        id: RepoId,
        text: &str,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        let alias = clean_alias(text);
        let changed = match &alias {
            Some(alias) => {
                self.aliases.insert(id, alias.clone().into()).as_deref() != Some(alias.as_str())
            }
            None => self.aliases.remove(&id).is_some(),
        };
        if !changed {
            return Task::ready(Ok(()));
        }
        cx.notify();
        self.save_arrangement(cx, move |db| db.set_alias(id, alias.as_deref()).map(drop))
    }

    /// How a repository's branches are sorted.
    pub fn branch_sort(&self, id: RepoId) -> BranchSort {
        self.branch_sorts.get(&id).copied().unwrap_or_default()
    }

    /// Sets how a repository's branches are sorted; applied at once, saved in the background.
    pub fn set_branch_sort(
        &mut self,
        id: RepoId,
        sort: BranchSort,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        if self.branch_sort(id) == sort {
            return Task::ready(Ok(()));
        }
        match sort {
            BranchSort::Name => self.branch_sorts.remove(&id),
            BranchSort::Date => self.branch_sorts.insert(id, sort),
        };
        cx.notify();
        self.save_arrangement(cx, move |db| db.set_branch_sort(id, sort).map(drop))
    }

    /// The pinned branches of a repository by full ref name, oldest pin first.
    pub fn branch_pins(&self, id: RepoId) -> &[String] {
        self.branch_pins.of(id)
    }

    /// Whether a branch (full ref name) of a repository is pinned.
    pub fn is_branch_pinned(&self, id: RepoId, name: &str) -> bool {
        self.branch_pins.contains(id, name)
    }

    /// Pins or unpins a branch (full ref name); shown at once, saved in the background.
    pub fn set_branch_pinned(
        &mut self,
        id: RepoId,
        name: &str,
        pinned: bool,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        if !self.branch_pins.set(id, name, pinned) {
            return Task::ready(Ok(()));
        }
        cx.notify();
        let at = pinned.then(|| self.branch_pins.next_pin_time(Utc::now()));
        let name = name.to_owned();
        self.save_arrangement(cx, move |db| db.set_branch_pinned(id, &name, at))
    }

    /// Keeps a branch's pin after the app renamed it (full ref names).
    pub fn branch_renamed(
        &mut self,
        id: RepoId,
        from: &str,
        to: &str,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), StoreError>> {
        if !self.branch_pins.rename(id, from, to) {
            return Task::ready(Ok(()));
        }
        cx.notify();
        let (from, to) = (from.to_owned(), to.to_owned());
        self.save_arrangement(cx, move |db| db.rename_branch_pin(id, &from, &to).map(drop))
    }

    /// Runs `save` on the background executor after every earlier arrangement save, so the
    /// database ends in the order of the user's changes. Dropping the returned task cancels
    /// this save only; later ones still run.
    fn save_arrangement(
        &mut self,
        cx: &mut Context<'_, Self>,
        save: impl FnOnce(&DataDb) -> Result<(), StoreError> + Send + 'static,
    ) -> Task<Result<(), StoreError>> {
        let previous = self.last_arrangement_save.take();
        let (done, finished) = oneshot::channel();
        self.last_arrangement_save = Some(finished);
        let db = self.services.db.clone();
        cx.background_spawn(async move {
            if let Some(previous) = previous {
                // A cancelled earlier save drops its sender; carry on either way.
                previous.await.ok();
            }
            let result = save(&db);
            done.send(()).ok();
            result
        })
    }

    fn load_arrangement(&mut self, entry: &RepoEntry) {
        if entry.pinned {
            self.pinned.insert(entry.id);
        }
        if let Some(alias) = &entry.alias {
            self.aliases
                .entry(entry.id)
                .or_insert_with(|| alias.clone().into());
        }
        if entry.branch_sort != BranchSort::Name {
            self.branch_sorts
                .entry(entry.id)
                .or_insert(entry.branch_sort);
        }
    }

    fn load_branch_pins(
        &mut self,
        pins: Result<HashMap<RepoId, Vec<BranchPin>>, StoreError>,
        cx: &mut Context<'_, Self>,
    ) {
        match pins {
            Ok(pins) => self.branch_pins = BranchPins::from_loaded(pins),
            Err(error) => tracing::warn!(%error, "couldn't read the pinned branches"),
        }
        cx.notify();
    }

    fn position(&self, id: RepoId, cx: &gpui::App) -> Option<usize> {
        self.repositories
            .iter()
            .position(|model| model.read(cx).id == id)
    }

    fn pinned_count(&self, cx: &gpui::App) -> usize {
        self.repositories
            .iter()
            .take_while(|model| self.pinned.contains(&model.read(cx).id))
            .count()
    }

    fn order(&self, cx: &gpui::App) -> Vec<RepoId> {
        self.repositories
            .iter()
            .map(|model| model.read(cx).id)
            .collect()
    }
}

/// The main worktree's folder for every entry that is a linked worktree. Reads two small
/// files per entry; blocks.
fn worktree_mains(entries: &[RepoEntry]) -> HashMap<RepoId, PathBuf> {
    entries
        .iter()
        .filter_map(|entry| Some((entry.id, lycoris_git::main_worktree_of(&entry.path)?)))
        .collect()
}

/// The top level of the repository containing `path`. A repository owned by another user is
/// still added, at the folder git names, so it can be trusted from its own state. Blocks.
fn discover(path: &Path, options: lycoris_git::RepositoryOptions) -> Result<PathBuf, AddError> {
    match Repository::discover_with(path, options) {
        Ok(repository) => Ok(repository.work_dir().to_owned()),
        Err(OpenError::DubiousOwnership { path }) => Ok(path),
        Err(OpenError::NotARepository { path }) => Err(AddError::NotARepository { path }),
        Err(OpenError::Bare { path }) => Err(AddError::Bare { path }),
        Err(error) => Err(AddError::Open(error)),
    }
}
