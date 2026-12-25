//! The create-pull-request dialog: the base, a title and a body (Write and a
//! rendered Preview), the commits and diff the pull request would contain (Changes),
//! reviewers, and draft.
//!
//! - **Base**: the hosted repository's default branch, as GitHub reports it (guessed from the
//!   remote-tracking branches until it answers). A fork also offers its parent, and selects
//!   it, as GitHub does. The head is `owner:branch` when it lives in another repository.
//! - **Title and body** are filled in from the commits and templates (see [`prefill`]) until
//!   the user types in them. A branch made with "Create branch for this issue" adds
//!   `Closes #n` to the body.
//! - **Push**: an unpublished branch, or one with commits not pushed yet, is pushed first;
//!   the button says so ("Push and create pull request").
//! - **Assignees and labels** are picked like in the detail's metadata column
//!   ([`metadata`]); GitHub's create endpoint takes neither, so they are added right after
//!   the pull request exists, like the reviewers.
//! - **Errors** stay in the dialog: a pull request that already exists links to it, and
//!   GitHub's validation messages are shown as it words them.
//! - **Success** closes the dialog, shows the pull request in the title bar at once and posts
//!   "Created #N" with Open.
//! - **Closing the dialog** before GitHub is asked for the pull request cancels it; a branch
//!   being pushed is still pushed, which a notice says. Once GitHub is asked, closing stops
//!   nothing: the pull request still gets its reviewers, labels and assignees, and a notice
//!   says how it ended.
//! - **Draft**: what the user typed in the title and body is kept per branch in the
//!   [`DraftStore`](lycoris_state::DraftStore) and comes back when the dialog reopens for that
//!   branch, also after a restart, in its first frame; prefilled text is not kept. Creating
//!   the pull request clears it.
//! - **Stacking** ([`stacking`]): on the branch of another open pull request, the new one goes
//!   on top of it in a stack unless the user turns that off.
//! - **Allow edits from maintainers** (on by default, as on GitHub) shows only for a head in
//!   another repository than the base (a fork's branch): the base's maintainers may push to
//!   it.

mod changes;
mod load;
mod metadata;
pub(crate) mod prefill;
mod reviewers;
mod stacking;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::RemoteRepo;
use lycoris_git::{Interrupt, Oid, PushOutcome, PushRequest};
use lycoris_github::{
    ApiError, Fetched, NewPull, PullSummary, PullTemplate, RepoRef, WriteRequest,
};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, NewNotice, NoticeAction, RepositoryModel,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    BranchName, Button, Dialog, DialogWidth, Placeholder, Select, StyledExt as _, Surface, Tabs,
    TextArea, TextAreaEvent, TextInput, TextInputEvent, Toggle,
};

pub(crate) use changes::ChangesView;
pub(crate) use load::{BaseRepo, Comparison, likely_default, remote_branches};
pub(crate) use reviewers::ReviewerPicker;

use metadata::CreateMetadata;

use super::context::{GitHubRepo, HeadBranch, remote_repo};
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};
use crate::screens::branches::ops;
use crate::shell::{close_dialog, close_if_shown, dialog_handler, is_open};
use crate::sync::SyncController;
use crate::{AppState, notices};

/// The dialog's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// Title, template and body.
    #[default]
    Write,
    /// The body rendered as GitHub shows it.
    Preview,
    /// The commits and the diff.
    Changes,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Write, Tab::Preview, Tab::Changes];

    fn index(self) -> usize {
        Tab::ALL.iter().position(|tab| *tab == self).unwrap_or(0)
    }
}

/// What the Changes tab can show.
#[derive(Debug)]
pub(crate) enum ChangesState {
    /// Reading the history and the diff.
    Loading,
    /// The base branch was never fetched; `remote` can fetch it.
    NoBase {
        /// The remote to fetch, when the base repository has one.
        remote: Option<String>,
    },
    /// Reading failed, with git's words.
    Failed(SharedString),
    /// The comparison.
    Loaded(Entity<ChangesView>),
}

/// What [`FormError::AlreadyExists`] says.
const ALREADY_EXISTS: &str = "This branch already has an open pull request.";

/// Why the last attempt did not create the pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormError {
    /// The branch has an open pull request already.
    AlreadyExists {
        /// Its page.
        url: Option<String>,
    },
    /// GitHub refused the request, in its words.
    Refused(Vec<String>),
    /// Anything else (offline, signed out, a failed push).
    Other(String),
}

/// Which repository a pull request goes into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseChoice {
    /// The repository the dialog was opened for.
    Origin,
    /// That repository's parent (it is a fork).
    Parent,
}

/// Which fields the user typed in, so prefilling leaves them alone.
#[derive(Clone, Copy, Debug, Default)]
struct Edited {
    title: bool,
    body: bool,
}

/// The create-pull-request dialog for the current branch.
pub struct CreatePullRequestDialog {
    model: Entity<RepositoryModel>,
    github: GitHubRepo,
    head: HeadBranch,
    /// The remote the head is (or will be) pushed to.
    head_remote: Option<String>,
    /// The owner of the repository the head lives in.
    head_owner: String,
    /// The repository the dialog was opened for.
    origin: BaseRepo,
    /// Its parent, when it is a fork.
    parent: Option<BaseRepo>,
    /// Which of the two the pull request goes into.
    into: BaseChoice,
    base_branch: Option<String>,
    /// The user picked the base branch; GitHub's default no longer replaces it.
    base_chosen: bool,
    title: Entity<TextInput>,
    body: Entity<TextArea>,
    edited: Edited,
    local_template: Option<String>,
    /// The issue the branch was created for ("Create branch for this issue"), which the body
    /// closes.
    closes: Option<u64>,
    templates: Vec<PullTemplate>,
    template: Option<usize>,
    changes: ChangesState,
    tab: Tab,
    preview: Rendered,
    preview_task: Option<Task<()>>,
    reviewers: Entity<ReviewerPicker>,
    metadata: Entity<CreateMetadata>,
    draft: bool,
    /// "Allow edits from maintainers", sent for a head in another repository.
    maintainer_edits: bool,
    /// Whether it goes on top of the pull request its base belongs to.
    stacking: stacking::Stacking,
    error: Option<FormError>,
    submitting: Option<Task<()>>,
    compare_task: Option<Task<()>>,
    /// The base tip the comparison was read for.
    compared: Option<(Oid, Oid)>,
    tasks: Vec<Task<()>>,
    /// Where the typed title and body are kept; `None` while signed out of the host.
    kept: Option<DraftKey>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for CreatePullRequestDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatePullRequestDialog")
            .field("head", &self.head.local)
            .field("base_branch", &self.base_branch)
            .field("tab", &self.tab)
            .finish_non_exhaustive()
    }
}

impl CreatePullRequestDialog {
    /// The repository the pull request goes into.
    fn target_repo(&self) -> &BaseRepo {
        match (&self.parent, self.into) {
            (Some(parent), BaseChoice::Parent) => parent,
            _ => &self.origin,
        }
    }

    /// A dialog creating a pull request for `head` in `github`'s repository, open on `tab`.
    pub(crate) fn new(
        model: Entity<RepositoryModel>,
        github: GitHubRepo,
        head: HeadBranch,
        tab: Tab,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot().cloned();
        let head_remote = snapshot
            .as_ref()
            .and_then(|snapshot| head.push_remote(snapshot));
        let head_owner = head
            .pushed
            .as_ref()
            .and_then(|pushed| pushed.repo.as_ref())
            .map(|repo| repo.owner.clone())
            .or_else(|| {
                let snapshot = snapshot.as_ref()?;
                let name = head_remote.as_deref()?;
                let remote = snapshot.remotes.iter().find(|remote| remote.name == name)?;
                remote_repo(remote).map(|repo| repo.owner)
            })
            .unwrap_or_else(|| github.repo.owner.clone());
        let branches = snapshot.as_ref().map_or_else(Vec::new, |snapshot| {
            remote_branches(snapshot, &github.remote)
        });
        let origin = BaseRepo {
            repo: github.repo.clone(),
            remote: Some(github.remote.clone()),
            default_branch: likely_default(&branches),
        };
        let base_branch = origin.default_branch.clone();

        let title = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Title")
        });
        let body = cx.new(|cx| {
            TextArea::new(cx)
                .surface(Surface::Raised)
                .placeholder("Describe the change (Markdown)")
                .rows(17, 17)
        });
        let reviewers = cx.new(|cx| ReviewerPicker::new(github.clone(), window, cx));
        let metadata = cx.new(|_| CreateMetadata::new(remote_of(&github.host, &github.repo)));
        title.focus_handle(cx).focus(window, cx);
        let subscriptions = vec![
            cx.subscribe(&title, |this, _, event, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    this.edited.title = true;
                    this.error = None;
                    this.keep_draft(cx);
                    cx.notify();
                }
            }),
            // Ctrl+Enter and Esc in the body reach the `Dialog`, which submits or closes.
            cx.subscribe(&body, |this, _, event, cx| {
                if let TextAreaEvent::Changed = event {
                    this.edited.body = true;
                    this.error = None;
                    this.keep_draft(cx);
                    cx.notify();
                }
            }),
            cx.observe_in(&model, window, |this, _, window, cx| {
                this.compare(window, cx);
            }),
        ];

        let mut dialog = CreatePullRequestDialog {
            model,
            github,
            head,
            head_remote,
            head_owner,
            origin,
            parent: None,
            into: BaseChoice::Origin,
            base_branch,
            base_chosen: false,
            title,
            body,
            edited: Edited::default(),
            local_template: None,
            closes: None,
            templates: Vec::new(),
            template: None,
            changes: ChangesState::Loading,
            tab,
            preview: Rendered::default(),
            preview_task: None,
            reviewers,
            metadata,
            draft: false,
            maintainer_edits: true,
            stacking: stacking::Stacking::default(),
            error: None,
            submitting: None,
            compare_task: None,
            compared: None,
            tasks: Vec::new(),
            kept: None,
            _subscriptions: subscriptions,
        };
        dialog.restore_draft(cx);
        dialog.load_repository(window, cx);
        dialog.load_templates(cx);
        dialog.compare(window, cx);
        dialog
    }

    /// The title field.
    pub fn title_field(&self) -> &Entity<TextInput> {
        &self.title
    }

    /// Fills the title and body from the branch's kept draft, from memory (the first frame
    /// shows it); a kept field counts as typed, so prefilling leaves it alone.
    fn restore_draft(&mut self, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx);
        let Some(account) = state
            .session
            .read(cx)
            .account_for_hosted(&self.github.host, &self.github.repo)
            .map(|account| account.key.clone())
        else {
            return;
        };
        let key = DraftKey::GitHub(GitHubDraftKey {
            account,
            repo: remote_of(&self.github.host, &self.github.repo),
            item: DraftItem::NewPull {
                head: self.head.local.clone(),
            },
            slot: DraftSlot::Comment,
        });
        if let Some(Draft::Titled { title, body }) = state.drafts.read(cx).get(&key).cloned() {
            if !title.is_empty() {
                self.title
                    .update(cx, |input, cx| input.set_text(&title, cx));
                self.edited.title = true;
            }
            if !body.is_empty() {
                self.body.update(cx, |area, cx| area.set_text(&body, cx));
                self.edited.body = true;
            }
        }
        self.kept = Some(key);
    }

    /// Keeps the fields the user typed in (in memory now, on disk once typing stops).
    fn keep_draft(&self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.kept.clone() else {
            return;
        };
        let typed = |edited: bool, text: &str| {
            if edited {
                text.to_owned()
            } else {
                String::new()
            }
        };
        let draft = Draft::Titled {
            title: typed(self.edited.title, self.title.read(cx).text()),
            body: typed(self.edited.body, self.body.read(cx).text()),
        };
        let store = AppState::global(cx).drafts.clone();
        store.update(cx, |store, cx| store.set(key, draft, cx));
    }

    /// The body field.
    pub fn body_field(&self) -> &Entity<TextArea> {
        &self.body
    }

    /// The reviewer picker's filter field.
    pub fn reviewer_field(&self, cx: &App) -> Entity<TextInput> {
        self.reviewers.read(cx).input().clone()
    }

    /// The tab shown.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The base: `owner/name` and branch.
    pub fn base(&self) -> (RepoRef, Option<String>) {
        (self.target_repo().repo.clone(), self.base_branch.clone())
    }

    /// The `head` field sent to GitHub: the branch, or `owner:branch` from another
    /// repository.
    pub fn head_ref(&self) -> String {
        qualified_head(
            &self.head_owner,
            &self.target_repo().repo.owner,
            self.head.remote_name(),
        )
    }

    /// The comparison, once read.
    pub(crate) fn comparison<'a>(&self, cx: &'a App) -> Option<&'a Comparison> {
        match &self.changes {
            ChangesState::Loaded(view) => Some(view.read(cx).comparison()),
            _ => None,
        }
    }

    /// The commits the Changes tab lists, newest first, once read.
    pub fn listed_commits(&self, cx: &App) -> Option<Vec<Oid>> {
        self.comparison(cx)
            .map(|comparison| comparison.commits.iter().map(|commit| commit.oid).collect())
    }

    /// Whether the Changes tab asks to fetch the base branch first.
    pub fn needs_fetch(&self) -> bool {
        matches!(self.changes, ChangesState::NoBase { .. })
    }

    /// The error under the form.
    pub fn error(&self) -> Option<&FormError> {
        self.error.as_ref()
    }

    /// Whether the pull request will be a draft.
    pub fn is_draft(&self) -> bool {
        self.draft
    }

    /// Makes the pull request a draft, or not.
    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<'_, Self>) {
        self.draft = draft;
        cx.notify();
    }

    /// Whether the head is in another repository than the base (a fork's branch), so the
    /// dialog asks whether the base's maintainers may push to it.
    pub fn head_is_elsewhere(&self) -> bool {
        self.head_owner != self.target_repo().repo.owner
    }

    /// Whether the base's maintainers may push to the head branch.
    pub fn allows_maintainer_edits(&self) -> bool {
        self.maintainer_edits
    }

    /// Lets the base's maintainers push to the head branch, or not.
    pub fn set_maintainer_edits(&mut self, allowed: bool, cx: &mut Context<'_, Self>) {
        self.maintainer_edits = allowed;
        cx.notify();
    }

    /// Shows `tab`, rendering the body when it is the Preview.
    pub fn show_tab(&mut self, tab: Tab, cx: &mut Context<'_, Self>) {
        self.tab = tab;
        if tab == Tab::Preview {
            self.render_preview(cx);
        }
        cx.notify();
    }

    /// Picks base repository `index` (a fork's parent, or the fork) and its default branch.
    pub(crate) fn select_base_repo(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.into = match (index, &self.parent) {
            (0, _) => BaseChoice::Origin,
            (1, Some(_)) => BaseChoice::Parent,
            _ => return,
        };
        self.base_branch = self.target_repo().default_branch.clone();
        self.base_chosen = false;
        self.error = None;
        self.compare(window, cx);
        cx.notify();
    }

    /// Picks `branch` of the base repository.
    pub fn select_base_branch(
        &mut self,
        branch: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.base_branch = Some(branch);
        self.base_chosen = true;
        self.error = None;
        self.look_below(cx);
        self.compare(window, cx);
        cx.notify();
    }

    /// Fills the body from GitHub template `index`, unless the user has typed in it.
    pub(crate) fn select_template(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.template = Some(index);
        self.edited.body = false;
        self.prefill(cx);
    }

    /// The branches offered as the base: the base remote's remote-tracking branches.
    fn branch_options(&self, cx: &App) -> Vec<String> {
        let Some(remote) = &self.target_repo().remote else {
            return self.base_branch.iter().cloned().collect();
        };
        let mut branches = self
            .model
            .read(cx)
            .snapshot()
            .map_or_else(Vec::new, |snapshot| remote_branches(snapshot, remote));
        if let Some(base) = &self.base_branch
            && !branches.contains(base)
        {
            branches.insert(0, base.clone());
        }
        branches
    }

    /// Asks GitHub for the repository's default branch and, for a fork, its parent.
    fn load_repository(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(client) = client(&self.github, cx) else {
            return;
        };
        let repo = self.github.repo.clone();
        let host = self.github.host.clone();
        let window_handle = window.window_handle();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let fetched = client.repo(&repo.owner, &repo.name, None).await;
            let repo_info = match fetched {
                Ok(Fetched::Fresh { value, .. }) => value,
                Ok(Fetched::NotModified) => return,
                Err(error) => {
                    tracing::debug!(%error, "reading the repository failed");
                    return;
                }
            };
            let parent_default = match &repo_info.parent {
                Some(parent) => match client.repo(&parent.owner, &parent.name, None).await {
                    Ok(Fetched::Fresh { value, .. }) => Some(value.default_branch),
                    _ => None,
                },
                None => None,
            };
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.origin.default_branch = Some(repo_info.default_branch.clone());
                    let snapshot = this.model.read(cx).snapshot().cloned();
                    if let Some(parent) = repo_info.parent {
                        let remote = snapshot
                            .as_ref()
                            .and_then(|snapshot| load::remote_for(snapshot, &host, &parent));
                        this.parent = Some(BaseRepo {
                            repo: parent,
                            remote,
                            default_branch: parent_default,
                        });
                        if !this.base_chosen {
                            this.into = BaseChoice::Parent;
                        }
                    }
                    if !this.base_chosen {
                        this.base_branch = this.target_repo().default_branch.clone();
                    }
                    this.compared = None;
                    this.compare(window, cx);
                })
                .ok();
            })
            .ok();
        }));
    }

    /// Reads the local template at the head and, without one, GitHub's templates.
    fn load_templates(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            return;
        };
        let head = self.head.oid;
        let branch = self.head.local.clone();
        let client = client(&self.github, cx);
        let repo = self.github.repo.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let (local, closes) = cx
                .background_spawn(async move {
                    let closes = lycoris_state::issue_for_branch(&repository, &branch)
                        .ok()
                        .flatten();
                    (load::local_template(&repository, head), closes)
                })
                .await;
            let templates = match (&local, client) {
                (None, Some(client)) => {
                    client.pull_templates(&repo).await.unwrap_or_else(|error| {
                        tracing::debug!(%error, "listing pull request templates failed");
                        Vec::new()
                    })
                }
                _ => Vec::new(),
            };
            this.update(cx, |this, cx| {
                this.local_template = local;
                this.closes = closes;
                this.template = (!templates.is_empty()).then_some(0);
                this.templates = templates;
                this.prefill(cx);
            })
            .ok();
        }));
    }

    /// Reads the comparison of the base branch and the head, when the base tip moved.
    fn compare(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let remote = self.target_repo().remote.clone();
        let snapshot = self.model.read(cx).snapshot().cloned();
        let tip = match (&snapshot, &remote, &self.base_branch) {
            (Some(snapshot), Some(remote), Some(branch)) => {
                load::tracking_tip(snapshot, remote, branch)
            }
            _ => None,
        };
        let Some(tip) = tip else {
            self.compared = None;
            self.compare_task = None;
            self.changes = if self.base_branch.is_none() {
                ChangesState::Loading
            } else {
                ChangesState::NoBase { remote }
            };
            cx.notify();
            return;
        };
        let head = self.head.oid;
        if self.compared == Some((tip, head)) {
            return;
        }
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            return;
        };
        self.compared = Some((tip, head));
        self.changes = ChangesState::Loading;
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        let window_handle = window.window_handle();
        self.compare_task = Some(cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let result = cx
                .background_spawn(async move { load::compare(&repository, tip, head, &interrupt) })
                .await;
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.changes = match result {
                        Ok(comparison) => {
                            let model = this.model.clone();
                            ChangesState::Loaded(
                                cx.new(|cx| ChangesView::new(model, head, comparison, window, cx)),
                            )
                        }
                        Err(error) => ChangesState::Failed(error.to_string().into()),
                    };
                    this.prefill(cx);
                })
                .ok();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Fills the title and body the user has not typed in.
    fn prefill(&mut self, cx: &mut Context<'_, Self>) {
        let (commits, only_body) = match self.comparison(cx) {
            Some(comparison) => (comparison.commits.clone(), comparison.only_body.clone()),
            None => (Vec::new(), None),
        };
        if !self.edited.title && !commits.is_empty() {
            let title = prefill::title(&commits, &self.head.local);
            self.title
                .update(cx, |input, cx| input.set_text(&title, cx));
        }
        if !self.edited.body {
            let body = self
                .local_template
                .clone()
                .or_else(|| {
                    self.template
                        .and_then(|index| self.templates.get(index))
                        .map(|template| template.body.clone())
                })
                .unwrap_or_else(|| prefill::commit_list_body(&commits, only_body.as_deref()));
            let body = match self.closes {
                Some(number) if body.trim().is_empty() => lycoris_state::closing_reference(number),
                Some(number) => format!(
                    "{}\n\n{}",
                    body.trim_end(),
                    lycoris_state::closing_reference(number)
                ),
                None => body,
            };
            self.body.update(cx, |area, cx| area.set_text(&body, cx));
        }
        if self.tab == Tab::Preview {
            self.render_preview(cx);
        }
        cx.notify();
    }

    fn render_preview(&mut self, cx: &mut Context<'_, Self>) {
        let base = self.target_repo().repo.clone();
        let context = LinkContext::new(&self.github.host, &base.owner, &base.name);
        let task = markdown::render(self.body.read(cx).text().to_owned(), context, cx);
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            let rendered = task.await;
            this.update(cx, |this, cx| {
                this.preview = rendered;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether the form can be sent: a title, a base, not sending already, and commits (when
    /// known).
    fn can_submit(&self, cx: &App) -> bool {
        let no_commits = self
            .comparison(cx)
            .is_some_and(|comparison| comparison.commits.is_empty());
        self.submitting.is_none()
            && self.base_branch.is_some()
            && !self.title.read(cx).text().trim().is_empty()
            && !no_commits
    }

    /// Pushes when needed, creates the pull request and asks the reviewers; closes on
    /// success.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let Some(client) = client(&self.github, cx) else {
            self.error = Some(FormError::Other(format!(
                "Sign in to {} to create pull requests.",
                self.github.host
            )));
            cx.notify();
            return;
        };
        let Some(base) = self.base_branch.clone() else {
            return;
        };
        let new = NewPull {
            title: self.title.read(cx).text().trim().to_owned(),
            head: self.head_ref(),
            base,
            body: self.body.read(cx).text().to_owned(),
            draft: self.draft,
            maintainer_can_modify: self.maintainer_edits,
        };
        let base_repo = self.target_repo().repo.clone();
        let reviewers = self.reviewers.read(cx).logins();
        let labels = self.metadata.read(cx).labels();
        let assignees = self.metadata.read(cx).assignees();
        let below = self.settle_below(cx);
        let push = self.push_task(cx);
        if self.head.needs_push() && push.is_none() {
            self.error = Some(FormError::Other(
                "This repository has no remote to push the branch to.".to_owned(),
            ));
            cx.notify();
            return;
        }
        self.error = None;
        let window_handle = window.window_handle();
        // Held until the work ends: once GitHub is asked, closing the dialog stops none of it
        // (module docs).
        let dialog = cx.entity();
        self.submitting = Some(cx.spawn(async move |_, cx| {
            let pushes = push.is_some();
            if let Some(push) = push {
                match push.await {
                    Some(PushOutcome::Pushed { .. }) => {}
                    // A rejection was reported where pushes report it; a failed job by the
                    // task list.
                    Some(PushOutcome::Rejected { .. }) | None => {
                        let error = FormError::Other(
                            "The branch was not pushed, so no pull request was created.".to_owned(),
                        );
                        if cx.update(|cx| is_open(dialog.entity_id(), cx)) {
                            dialog.update(cx, |this, cx| this.failed(error, cx));
                        }
                        return;
                    }
                }
            }
            let below = below.await;
            // The last moment to cancel: a pull request is public, and tells its reviewers.
            if !cx.update(|cx| is_open(dialog.entity_id(), cx)) {
                if pushes {
                    dialog.update(cx, |this, cx| this.pushed_only(cx));
                }
                return;
            }
            let created = client.create_pull(&base_repo, &new).await;
            let pull = match created {
                Ok(pull) => {
                    dialog.update(cx, |this, cx| {
                        if let Some(key) = &this.kept {
                            let store = AppState::global(cx).drafts.clone();
                            store.update(cx, |store, cx| store.clear(key, cx));
                        }
                    });
                    pull
                }
                Err(error) => {
                    dialog.update(cx, |this, cx| this.failed(form_error(error), cx));
                    return;
                }
            };
            let mut refused = Vec::new();
            if let Err(error) = client
                .request_reviewers(&base_repo, pull.number, &reviewers)
                .await
            {
                refused.push(("reviewers", error));
            }
            if !labels.is_empty()
                && let Err(error) = client
                    .write(&WriteRequest::add_labels(&base_repo, pull.number, &labels))
                    .await
            {
                refused.push(("labels", error));
            }
            if !assignees.is_empty()
                && let Err(error) = client
                    .write(&WriteRequest::add_assignees(
                        &base_repo,
                        pull.number,
                        &assignees,
                    ))
                    .await
            {
                refused.push(("assignees", error));
            }
            if let Some(below) = below
                && let Err(error) = stacking::link(&client, &base_repo, below, pull.number).await
            {
                refused.push(("its stack", error));
            }
            cx.update_window(window_handle, |_, window, cx| {
                close_if_shown(dialog.entity_id(), window, cx);
            })
            .ok();
            cx.update(|cx| {
                let model = dialog.read(cx).model.clone();
                finish(pull, &refused, &model, cx);
            });
        }));
        cx.notify();
    }

    /// The dialog was closed while the branch was pushed: says what was done and what was not.
    fn pushed_only(&self, cx: &mut App) {
        let title = format!(
            "{} was pushed; no pull request was created",
            self.head.local
        );
        notices::post(NewNotice::info(title).scope(self.model.read(cx).id), cx);
    }

    /// No pull request was created: the dialog says why, or a notice when it was closed
    /// meanwhile.
    fn failed(&mut self, error: FormError, cx: &mut Context<'_, Self>) {
        self.submitting = None;
        if !is_open(cx.entity_id(), cx) {
            let title = format!("Couldn't create the pull request from {}", self.head.local);
            let notice = NewNotice::error(title).scope(self.model.read(cx).id);
            let notice = match &error {
                FormError::AlreadyExists { url } => {
                    let notice = notice.detail(ALREADY_EXISTS);
                    match url {
                        Some(url) => notice.action(NoticeAction::Open(url.clone().into())),
                        None => notice,
                    }
                }
                FormError::Refused(messages) => notice.detail(messages.join("\n")),
                FormError::Other(message) => notice.detail(message.clone()),
            };
            notices::post(notice, cx);
        }
        self.error = Some(error);
        cx.notify();
    }

    /// The push the pull request needs first, when its branch is unpublished or ahead.
    fn push_task(&self, cx: &mut App) -> Option<Task<Option<PushOutcome>>> {
        if !self.head.needs_push() {
            return None;
        }
        let remote = self.head_remote.clone()?;
        let request = PushRequest {
            remote: remote.clone(),
            branch: Some(self.head.local.clone()),
            set_upstream: self.head.pushed.is_none(),
            ..PushRequest::default()
        };
        let label = format!("Pushing {} to {remote}", self.head.local);
        Some(ops::run_push(&self.model, label, request, cx))
    }

    fn primary_label(&self) -> &'static str {
        match (self.head.needs_push(), self.draft) {
            (true, false) => "Push and create pull request",
            (true, true) => "Push and create draft",
            (false, false) => "Create pull request",
            (false, true) => "Create draft pull request",
        }
    }
}

/// The client that writes to `github`: its bound account's, else the host's
/// default.
fn client(github: &GitHubRepo, cx: &App) -> Option<lycoris_github::Client> {
    AppState::global(cx)
        .session
        .read(cx)
        .client_for_hosted(&github.host, &github.repo)
}

/// A failed create request as the form shows it.
fn form_error(error: ApiError) -> FormError {
    match error {
        ApiError::AlreadyExists { url } => FormError::AlreadyExists { url },
        ApiError::Validation { messages } if !messages.is_empty() => FormError::Refused(messages),
        other => FormError::Other(other.to_string()),
    }
}

/// `repo` on `host` as the conversation components name repositories.
fn remote_of(host: &str, repo: &RepoRef) -> RemoteRepo {
    RemoteRepo {
        host: host.to_owned(),
        owner: repo.owner.clone(),
        name: repo.name.clone(),
    }
}

/// "Created #12 without reviewers and labels", naming what GitHub refused after creating.
pub(crate) fn created_text(number: u64, refused: &[&str]) -> String {
    match refused {
        [] => format!("Created #{number}"),
        [only] => format!("Created #{number} without {only}"),
        [rest @ .., last] => format!("Created #{number} without {} and {last}", rest.join(", ")),
    }
}

/// Shows the new pull request in the title bar, when its repository is still the one there,
/// and says it was created.
fn finish(
    pull: PullSummary,
    refused: &[(&'static str, ApiError)],
    model: &Entity<RepositoryModel>,
    cx: &mut App,
) {
    let (number, url) = (pull.number, pull.url.clone());
    let state = AppState::global(cx);
    if state.workspace.read(cx).active(cx) == Some(model) {
        let sync = state.sync.clone();
        sync.update(cx, |sync, cx| sync.pull_created(pull, cx));
    }
    let repo_id = model.read(cx).id;
    let what: Vec<&str> = refused.iter().map(|(what, _)| *what).collect();
    let notice = match refused.first() {
        None => NewNotice::success(created_text(number, &what)),
        Some((first, error)) => {
            let what_failed = match *first {
                "reviewers" => "the review request".to_owned(),
                "its stack" => "the stack".to_owned(),
                other => format!("the {other}"),
            };
            NewNotice::warning(created_text(number, &what))
                .detail(crate::github_status::failure_note(&what_failed, error))
        }
    };
    notices::post(
        notice.action(NoticeAction::Open(url.into())).scope(repo_id),
        cx,
    );
}

impl Focusable for CreatePullRequestDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl CreatePullRequestDialog {
    /// "Into [repo] [branch] from head · 3 commits".
    fn render_bases(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let label = |text: &'static str| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(text)
        };
        let branches = self.branch_options(cx);
        let selected = self
            .base_branch
            .as_ref()
            .and_then(|base| branches.iter().position(|branch| branch == base));
        let branch_select = branches
            .iter()
            .fold(
                Select::new("pr-base-branch").surface(Surface::Raised),
                |select, branch| select.option(branch.clone()),
            )
            .selected(selected)
            .placeholder("Base branch")
            .width(metrics::CREATE_PULL_SELECT_WIDTH)
            .on_select({
                let view = cx.entity().downgrade();
                let branches = branches.clone();
                move |index, window, cx| {
                    if let Some(branch) = branches.get(index).cloned() {
                        view.update(cx, |this, cx| this.select_base_branch(branch, window, cx))
                            .ok();
                    }
                }
            });
        let commits = self
            .comparison(cx)
            .map(|comparison| commit_count(comparison.commits.len()));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(label("Into"))
            .when_some(self.parent.as_ref(), |row, parent| {
                let view = cx.entity().downgrade();
                row.child(
                    Select::new("pr-base-repo")
                        .surface(Surface::Raised)
                        .option(self.origin.repo.to_string())
                        .option(parent.repo.to_string())
                        .selected(Some(match self.into {
                            BaseChoice::Origin => 0,
                            BaseChoice::Parent => 1,
                        }))
                        .width(metrics::CREATE_PULL_SELECT_WIDTH)
                        .on_select(move |index, window, cx| {
                            view.update(cx, |this, cx| this.select_base_repo(index, window, cx))
                                .ok();
                        }),
                )
            })
            .child(branch_select)
            .child(label("from"))
            .child(BranchName::new(self.head_ref()))
            .when_some(commits, |row, commits| {
                row.child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(commits),
                )
            })
            .into_any_element()
    }

    fn render_write(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let show_templates = self.local_template.is_none() && self.templates.len() > 1;
        let view = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.title.clone())
            .when(show_templates, |column| {
                column.child(
                    self.templates
                        .iter()
                        .fold(
                            Select::new("pr-template").surface(Surface::Raised),
                            |select, template| select.option(template.filename.clone()),
                        )
                        .selected(self.template)
                        .on_select(move |index, _, cx| {
                            view.update(cx, |this, cx| this.select_template(index, cx))
                                .ok();
                        }),
                )
            })
            .child(self.body.clone())
            .into_any_element()
    }

    fn render_preview_tab(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let empty = self.body.read(cx).text().trim().is_empty();
        let ligatures = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .appearance
            .ligatures;
        div()
            .id("pr-preview")
            .size_full()
            .overflow_y_scroll()
            .map(|column| {
                if empty {
                    column.child(
                        div()
                            .type_style(theme.typography.sm())
                            .text_color(theme.colors.text_tertiary)
                            .child("Nothing to preview"),
                    )
                } else {
                    column.child(
                        MarkdownView::new("pr-preview-body", self.preview.clone())
                            .ligatures(ligatures),
                    )
                }
            })
            .into_any_element()
    }

    fn render_changes(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let message = |text: String| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(text)
        };
        let base = self.base_branch.clone().unwrap_or_default();
        // Every state but the diff is a message centred where the diff will be.
        let element = match &self.changes {
            ChangesState::Loaded(view) => {
                return div().size_full().child(view.clone()).into_any_element();
            }
            ChangesState::Loading => {
                return Placeholder::spinner("pr-changes-loading", "pr-changes-loading")
                    .into_any_element();
            }
            ChangesState::NoBase { remote: Some(_) } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(message(format!("Fetch to compare with {base}.")))
                .child(Button::new("pr-fetch-base", "Fetch").on_click(|_, _, cx| fetch_base(cx))),
            ChangesState::NoBase { remote: None } => div().child(message(format!(
                "Add a remote for {} to compare with {base}.",
                self.target_repo().repo
            ))),
            ChangesState::Failed(error) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(message("The changes could not be read.".to_owned()))
                .child(
                    div()
                        .type_style(typography.code_sm())
                        .text_color(colors.text_tertiary)
                        .child(error.clone()),
                ),
        };
        Placeholder::new("pr-changes-message", element.text_center()).into_any_element()
    }

    fn render_error(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let error = self.error.clone()?;
        let theme = cx.theme();
        let text = |text: String| {
            div()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.danger)
                .child(text)
        };
        Some(
            match error {
                FormError::AlreadyExists { url } => div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(text(ALREADY_EXISTS.to_owned()))
                    .when_some(url, |row, url| {
                        row.child(
                            Button::new("pr-open-existing", "Open pull request")
                                .ghost()
                                .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx)),
                        )
                    }),
                FormError::Refused(messages) => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(messages.into_iter().map(text)),
                FormError::Other(message) => div().child(text(message)),
            }
            .into_any_element(),
        )
    }
}

impl Render for CreatePullRequestDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Labels and people belong to the repository the pull request goes into.
        let target = remote_of(&self.github.host, &self.target_repo().repo);
        self.metadata
            .update(cx, |metadata, cx| metadata.set_repo(target, cx));
        let file_count = self.comparison(cx).map(|comparison| comparison.files.len());
        let tabs = Tabs::new("pr-tabs")
            .tab("Write", None)
            .tab("Preview", None)
            .tab("Changes", file_count)
            .selected(self.tab.index())
            .on_select({
                let view = cx.entity().downgrade();
                move |index, _, cx| {
                    if let Some(tab) = Tab::ALL.get(index) {
                        view.update(cx, |this, cx| this.show_tab(*tab, cx)).ok();
                    }
                }
            });
        let body = match self.tab {
            Tab::Write => self.render_write(cx),
            Tab::Preview => self.render_preview_tab(cx),
            Tab::Changes => self.render_changes(cx),
        };
        let bases = self.render_bases(cx);
        let stacking = self.render_stacking(cx);
        let error = self.render_error(cx);
        let can_submit = self.can_submit(cx);
        let draft = self.draft;
        let maintainer_edits = self.head_is_elsewhere().then_some(self.maintainer_edits);
        Dialog::new("create-pull-request", "Create pull request")
            .width(DialogWidth::Lg)
            .on_confirm(dialog_handler(cx, Self::submit))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(bases)
                    .children(stacking)
                    .child(tabs)
                    .child(div().h(metrics::CREATE_PULL_BODY_HEIGHT).child(body))
                    .child(self.reviewers.clone())
                    .child(self.metadata.clone())
                    .child(
                        Toggle::new("pr-draft", draft)
                            .label("Create as draft")
                            .on_change({
                                let view = cx.entity().downgrade();
                                move |on, _, cx| {
                                    view.update(cx, |this, cx| this.set_draft(on, cx)).ok();
                                }
                            }),
                    )
                    .when_some(maintainer_edits, |form, allowed| {
                        form.child(
                            div().debug_selector(|| "pr-maintainer-edits".into()).child(
                                Toggle::new("pr-maintainer-edits", allowed)
                                    .label("Allow edits from maintainers")
                                    .on_change({
                                        let view = cx.entity().downgrade();
                                        move |on, _, cx| {
                                            view.update(cx, |this, cx| {
                                                this.set_maintainer_edits(on, cx);
                                            })
                                            .ok();
                                        }
                                    }),
                            ),
                        )
                    })
                    .children(error),
            )
            .footer(
                Button::new("pr-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("pr-create", self.primary_label())
                    .primary()
                    .disabled(!can_submit && self.submitting.is_none())
                    .loading(self.submitting.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }
}

/// "1 commit", "3 commits".
fn commit_count(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

/// The `head` GitHub expects: the branch alone in the base's own repository, `owner:branch`
/// from a fork.
fn qualified_head(head_owner: &str, base_owner: &str, branch: &str) -> String {
    if head_owner == base_owner {
        branch.to_owned()
    } else {
        format!("{head_owner}:{branch}")
    }
}

/// Fetches so the base branch can be compared.
fn fetch_base(cx: &mut App) {
    if let Some(controller) = SyncController::global(cx) {
        controller.update(cx, |controller, cx| controller.fetch(false, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_names_what_github_refused_after_creating() {
        assert_eq!(created_text(12, &[]), "Created #12");
        assert_eq!(created_text(12, &["labels"]), "Created #12 without labels");
        assert_eq!(
            created_text(12, &["reviewers", "labels", "assignees"]),
            "Created #12 without reviewers, labels and assignees"
        );
    }

    #[test]
    fn github_errors_become_form_errors() {
        let url = Some("https://github.com/ada/widgets/pull/7".to_owned());
        assert_eq!(
            form_error(ApiError::AlreadyExists { url: url.clone() }),
            FormError::AlreadyExists { url }
        );
        assert_eq!(
            form_error(ApiError::Validation {
                messages: vec!["No commits between main and topic".to_owned()]
            }),
            FormError::Refused(vec!["No commits between main and topic".to_owned()])
        );
        assert!(matches!(
            form_error(ApiError::Validation { messages: vec![] }),
            FormError::Other(_)
        ));
    }

    #[test]
    fn a_head_from_a_fork_is_qualified_by_its_owner() {
        assert_eq!(qualified_head("ada", "ada", "feature"), "feature");
        assert_eq!(qualified_head("mkovac", "ada", "feature"), "mkovac:feature");
    }
}
