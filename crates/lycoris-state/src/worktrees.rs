//! `WorktreeLists`: each open repository's worktrees, kept in memory so the worktree switcher
//! draws them in the frame it opens.
//!
//! # When a list is read
//!
//! - When a repository opens (its first snapshot).
//! - Whenever a refresh replaced `HEAD` or the branches: a worktree was added, removed or
//!   pruned (the watcher reports `<common dir>/worktrees/` as a ref change), a branch was
//!   switched here, or the window gained focus.
//! - After a worktree job of the app ([`WorktreeLists::refresh`]).
//!
//! Never when the switcher opens: it reads [`WorktreeLists::worktrees`]. A repository
//! without linked worktrees answers from its own `HEAD` and starts no process
//! ([`lycoris_git::Repository::worktrees`]).
//!
//! # Uncommitted changes
//!
//! Whether each worktree has uncommitted changes is not part of git's list and costs a
//! status per worktree, so it is read only when asked ([`WorktreeLists::refresh_dirty`], the
//! switcher after its first frame), one worktree after another, and each answer is published
//! as it arrives.
//!
//! # Threading
//!
//! A GPUI entity. Every read runs on the background executor; the latest read of a
//! repository replaces the one before it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Subscription, Task};
use lycoris_git::{Interrupt, Repository, Worktree};
use lycoris_store::RepoId;

use crate::{RefreshScope, RepositoryEvent, RepositoryModel, Workspace, WorkspaceEvent};

/// The worktrees of every open repository in the list.
pub struct WorktreeLists {
    workspace: Entity<Workspace>,
    lists: HashMap<RepoId, Arc<[Worktree]>>,
    /// Whether a worktree (by folder) has uncommitted changes, where that was read.
    dirty: HashMap<PathBuf, bool>,
    /// The running list read per repository; a newer one replaces it.
    reads: HashMap<RepoId, Task<()>>,
    /// The running read of uncommitted changes and what stops its status reads.
    dirty_read: Option<(Interrupt, Task<()>)>,
    tracked: HashMap<RepoId, Subscription>,
    _workspace: Subscription,
}

impl std::fmt::Debug for WorktreeLists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorktreeLists")
            .field("lists", &self.lists.len())
            .finish_non_exhaustive()
    }
}

impl WorktreeLists {
    /// The lists of `workspace`'s repositories; each is read when its repository opens.
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<'_, Self>) -> WorktreeLists {
        let subscription = cx.subscribe(&workspace, |this, _, event, cx| {
            if *event == WorkspaceEvent::RepositoriesChanged {
                this.track(cx);
            }
        });
        let mut lists = WorktreeLists {
            workspace,
            lists: HashMap::new(),
            dirty: HashMap::new(),
            reads: HashMap::new(),
            dirty_read: None,
            tracked: HashMap::new(),
            _workspace: subscription,
        };
        lists.track(cx);
        lists
    }

    /// The worktrees of repository `id`, the main one first; `None` until its first read
    /// ends. The same list whichever of the repository's worktrees `id` is.
    pub fn worktrees(&self, id: RepoId) -> Option<&Arc<[Worktree]>> {
        self.lists.get(&id)
    }

    /// Whether the worktree at `path` has uncommitted changes; `None` while that is not
    /// known ([`WorktreeLists::refresh_dirty`] reads it).
    pub fn is_dirty(&self, path: &Path) -> Option<bool> {
        self.dirty.get(path).copied()
    }

    /// Where the branch `full_ref` (`refs/heads/topic`) is checked out among the worktrees
    /// of repository `id`, if anywhere. git refuses to check a branch out twice, so the
    /// worktree dialogs disable such a branch and say where it is.
    pub fn checked_out_at(&self, id: RepoId, full_ref: &[u8]) -> Option<&Path> {
        self.lists
            .get(&id)?
            .iter()
            .find(|worktree| {
                worktree
                    .branch
                    .as_ref()
                    .is_some_and(|branch| branch.as_slice() == full_ref)
            })
            .map(|worktree| worktree.path.as_path())
    }

    /// Reads the worktree list of repository `id` again (after a worktree job). Nothing
    /// happens while the repository is not open.
    pub fn refresh(&mut self, id: RepoId, cx: &mut Context<'_, Self>) {
        let repository = self
            .workspace
            .read(cx)
            .repository(id, cx)
            .and_then(|model| model.read(cx).repository().cloned());
        if let Some(repository) = repository {
            self.read(id, repository, cx);
        }
    }

    /// Reads whether each worktree of repository `id` has uncommitted changes, one after
    /// another in the background; observers are notified after each. A worktree that is in
    /// the repository list and kept fresh (warm) answers from its snapshot. A parked one's
    /// is as old as its last use, and one whose status was not read yet says nothing: both
    /// are read in the background like the rest. A newer call replaces a running one.
    pub fn refresh_dirty(&mut self, id: RepoId, cx: &mut Context<'_, Self>) {
        let Some(list) = self.lists.get(&id).cloned() else {
            return;
        };
        let workspace = self.workspace.read(cx);
        let options = workspace.services().options.clone();
        let mut unread = Vec::new();
        for worktree in list.iter().filter(|worktree| worktree.prunable.is_none()) {
            let snapshot = workspace
                .repository_at(&worktree.path, cx)
                .map(|model| model.read(cx))
                .filter(|model| model.is_warm())
                .and_then(RepositoryModel::snapshot)
                .filter(|snapshot| !snapshot.status_pending);
            match snapshot {
                Some(snapshot) => {
                    let dirty = !snapshot.status.entries.is_empty();
                    self.dirty.insert(worktree.path.clone(), dirty);
                }
                None => unread.push(worktree.path.clone()),
            }
        }
        cx.notify();
        let interrupt = Interrupt::new();
        let stop = interrupt.clone();
        let task = cx.spawn(async move |this, cx| {
            for path in unread {
                let (options, interrupt, folder) =
                    (options.clone(), interrupt.clone(), path.clone());
                let dirty = cx
                    .background_spawn(async move {
                        let repository = Repository::discover_with(&folder, options).ok()?;
                        let status = repository.status(&interrupt).ok()?;
                        Some(!status.entries.is_empty())
                    })
                    .await;
                let published = this.update(cx, |this, cx| {
                    // A worktree removed while it was read gets no mark back.
                    if let Some(dirty) = dirty.filter(|_| this.is_listed(&path)) {
                        this.dirty.insert(path, dirty);
                        cx.notify();
                    }
                });
                if published.is_err() {
                    return;
                }
            }
        });
        if let Some((previous, _)) = self.dirty_read.replace((stop, task)) {
            previous.interrupt();
        }
    }

    /// Follows every listed repository's events, reads the list of those already open, and
    /// forgets repositories that left the list.
    fn track(&mut self, cx: &mut Context<'_, Self>) {
        let models: Vec<Entity<RepositoryModel>> = self.workspace.read(cx).repositories().to_vec();
        let mut listed = Vec::with_capacity(models.len());
        for model in models {
            let id = model.read(cx).id;
            listed.push(id);
            if self.tracked.contains_key(&id) {
                continue;
            }
            let subscription = cx.subscribe(&model, |this, model, event, cx| {
                let RepositoryEvent::SnapshotChanged(scope) = event else {
                    return;
                };
                if !scope.intersects(RefreshScope::HEAD | RefreshScope::BRANCHES) {
                    return;
                }
                let (id, repository) = {
                    let model = model.read(cx);
                    (model.id, model.repository().cloned())
                };
                if let Some(repository) = repository {
                    this.read(id, repository, cx);
                }
            });
            self.tracked.insert(id, subscription);
            if let Some(repository) = model.read(cx).repository().cloned() {
                self.read(id, repository, cx);
            }
        }
        self.tracked.retain(|id, _| listed.contains(id));
        self.lists.retain(|id, _| listed.contains(id));
        self.reads.retain(|id, _| listed.contains(id));
        self.forget_removed();
    }

    /// Whether a list holds a worktree in the folder `path`.
    fn is_listed(&self, path: &Path) -> bool {
        let mut worktrees = self.lists.values().flat_map(|list| list.iter());
        worktrees.any(|worktree| worktree.path == path)
    }

    /// Forgets what was read about worktrees that are in no list any more, so that one made
    /// again in the same folder does not start with the answer for the removed one.
    fn forget_removed(&mut self) {
        let listed: HashSet<&Path> = self
            .lists
            .values()
            .flat_map(|list| list.iter().map(|worktree| worktree.path.as_path()))
            .collect();
        self.dirty.retain(|path, _| listed.contains(path.as_path()));
    }

    /// Reads repository `id`'s list in the background; observers are notified when it
    /// differs from the one held.
    fn read(&mut self, id: RepoId, repository: Arc<Repository>, cx: &mut Context<'_, Self>) {
        let task = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { repository.worktrees() })
                .await;
            this.update(cx, |this, cx| match read {
                Ok(worktrees) => {
                    let worktrees: Arc<[Worktree]> = worktrees.into();
                    if this.lists.get(&id) != Some(&worktrees) {
                        this.lists.insert(id, worktrees);
                        this.forget_removed();
                        cx.notify();
                    }
                }
                Err(error) => tracing::debug!(%error, "couldn't read the worktree list"),
            })
            .ok();
        });
        self.reads.insert(id, task);
    }
}
