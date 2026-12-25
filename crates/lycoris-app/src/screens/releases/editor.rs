//! [`ReleaseEditor`]: the dialog that creates a release or edits one, and
//! `confirm_delete`, which deletes one after asking.
//!
//! - **Tag**: typed, or chosen from the clone's tags. A tag the clone has is sent with its
//!   commit as the target, so GitHub makes it at that commit if it was never pushed (and
//!   refuses if the commit was not pushed either). A tag the clone lacks shows **Target**: the
//!   branch or full commit id GitHub makes it on once the release is published (empty: the
//!   default branch); a branch of the GitHub remote can be chosen beside it. An edit that keeps
//!   the release's tag sends no target at all, so saving the notes never moves where a draft's
//!   tag will be made.
//! - **Title** and **notes** (Markdown, Write and Preview tabs, as in the pull request
//!   dialog). **Generate notes** asks GitHub to list the merged pull requests since the
//!   previous release; the answer fills an empty title and is added after any notes typed.
//! - **Save as draft** and **Pre-release** toggles. The primary button says what happens:
//!   "Publish release", "Save draft" or "Update release" (`Ctrl+Enter`, or Enter outside the
//!   notes); Esc closes. What was typed is kept in the [`DraftStore`](lycoris_state::DraftStore)
//!   until it is saved or discarded, so the form opens again as it was left. For an existing
//!   release only the fields changed come back, and a line says when the release got another
//!   text there meanwhile ([`ReleaseDraft::brought_up_to`]).
//! - The write goes through [`GitHubWrites`](lycoris_state::GitHubWrites) and refreshes the
//!   Releases scope. GitHub's refusals stay in the dialog in words ("This tag already has a
//!   release."); success closes it and posts a notice with Open.
//! - Editing adds **Delete release**, which closes the editor and asks first
//!   (`confirm_delete`): the release and its assets go, the tag stays.
//!
//! - **Files** can be added, removed and replaced (`files`). A release with files to upload
//!   is saved as a draft first and published last, so it is never public without them.

mod files;

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{Oid, RemoteRepo};
use lycoris_github::{
    NotesRequest, Release, ReleaseForm, ReleaseId, RepoRef, SavedRelease, WriteRequest,
};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, NewNotice, NewWrite, NoticeAction,
    ReleaseDraft, WriteError,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, Dialog, DialogWidth, Placeholder, Select, StyledExt as _, Surface, Tabs, TextArea,
    TextAreaEvent, TextInput, TextInputEvent, Toggle,
};

use self::files::Files;
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};
use crate::operations::dialog::ConfirmDialog;
use crate::shell::{close_dialog, close_if_shown, dialog_handler};
use crate::{AppState, notices};

/// The notes' tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotesTab {
    /// The Markdown being typed.
    #[default]
    Write,
    /// The notes rendered as GitHub shows them.
    Preview,
}

/// The release being edited, as it was when the dialog opened.
#[derive(Clone, Debug)]
struct Editing {
    id: ReleaseId,
    tag: String,
    was_draft: bool,
    /// The release as the form showed it when the edit began: saving sends only what differs
    /// from it ([`ReleaseForm::update`]).
    read: ReleaseForm,
}

/// What saving does, which the primary button names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    /// A new release, or a draft, goes public.
    Publish,
    /// A new or existing release is kept as a draft.
    SaveDraft,
    /// A published release changes.
    Update,
}

impl SaveKind {
    fn label(self) -> &'static str {
        match self {
            SaveKind::Publish => "Publish release",
            SaveKind::SaveDraft => "Save draft",
            SaveKind::Update => "Update release",
        }
    }

    /// The notice after GitHub accepted it: "Published v1.2".
    pub(super) fn done(self, tag: &str) -> String {
        match self {
            SaveKind::Publish => format!("Published {tag}"),
            SaveKind::SaveDraft => format!("Saved the draft of {tag}"),
            SaveKind::Update => format!("Updated {tag}"),
        }
    }
}

/// The create-or-edit release dialog (module docs).
#[expect(
    clippy::struct_excessive_bools,
    reason = "two switches of the form and three facts about it; none excludes another"
)]
pub struct ReleaseEditor {
    repo: RemoteRepo,
    editing: Option<Editing>,
    /// The scope of the Releases screen, refreshed once a write is confirmed.
    sync_key: Option<String>,
    tag: Entity<TextInput>,
    target: Entity<TextInput>,
    title: Entity<TextInput>,
    notes: Entity<TextArea>,
    /// The clone's tags, with the commits they name.
    tags: Vec<(String, Oid)>,
    /// The GitHub remote's branches, by name on the remote.
    branches: Vec<String>,
    draft: bool,
    prerelease: bool,
    tab: NotesTab,
    preview: Rendered,
    preview_task: Option<Task<()>>,
    generating: Option<Task<()>>,
    saving: Option<Task<()>>,
    error: Option<SharedString>,
    files: Files,
    /// The job with its files is done: the dialog closes when it is next drawn.
    finished: bool,
    /// What the form showed when it opened, before a kept draft filled it.
    opened: ReleaseDraft,
    /// Where what is typed is kept; `None` while signed out of the host.
    kept: Option<DraftKey>,
    /// The form was filled from a kept draft, which "Discard" throws away.
    restored: bool,
    /// What the fields restored for an existing release count as changed from; `None` when
    /// nothing was restored.
    restored_from: Option<Box<ReleaseDraft>>,
    /// The release got another text since in a field the kept draft changes.
    conflict: bool,
    subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ReleaseEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseEditor")
            .field("repo", &self.repo)
            .field("editing", &self.editing)
            .finish_non_exhaustive()
    }
}

/// The clone's tags and the branches of its remote for `repo`, from the active repository's
/// snapshot (memory only).
fn local_refs(repo: &RemoteRepo, cx: &App) -> (Vec<(String, Oid)>, Vec<String>) {
    let state = AppState::global(cx);
    let Some(snapshot) = state
        .workspace
        .read(cx)
        .active(cx)
        .and_then(|model| model.read(cx).snapshot().cloned())
    else {
        return (Vec::new(), Vec::new());
    };
    let mut tags: Vec<(String, Oid)> = snapshot
        .tags
        .iter()
        .map(|tag| (tag.name.to_str_lossy().into_owned(), tag.target))
        .collect();
    // Newest names first, as people look for the last version.
    tags.reverse();
    let remote = snapshot.remotes.iter().find_map(|remote| {
        let hosted = crate::pull_requests::context::remote_repo(remote)?;
        (hosted == *repo).then(|| remote.name.to_str_lossy().into_owned())
    });
    let branches = remote.map_or_else(Vec::new, |remote| {
        crate::pull_requests::remote_branches(&snapshot, &remote)
    });
    (tags, branches)
}

/// Where the form of release `id` of `repo` (a new one without an id) is kept; `None` while
/// signed out of the host.
fn draft_key(repo: &RemoteRepo, id: Option<ReleaseId>, cx: &App) -> Option<DraftKey> {
    let session = AppState::global(cx).session.read(cx);
    Some(DraftKey::GitHub(GitHubDraftKey {
        account: session.account_for_repo(repo)?.key.clone(),
        repo: repo.clone(),
        item: id.map_or(DraftItem::NewRelease, |id| DraftItem::Release(id.0)),
        slot: DraftSlot::Comment,
    }))
}

impl ReleaseEditor {
    /// A dialog creating a release in `repo` (`release: None`) or editing `release`;
    /// `sync_key` is the Releases scope to refresh after saving.
    pub(crate) fn new(
        repo: RemoteRepo,
        release: Option<&Release>,
        sync_key: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = |placeholder: &'static str, text: &str, window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
                    .with_text(text)
            })
        };
        let tag = field(
            "Tag, such as v1.0.0",
            release.map_or("", |release| release.tag.as_str()),
            window,
            cx,
        );
        let target = field(
            "Target: a branch or commit (empty: the default branch)",
            "",
            window,
            cx,
        );
        let title = field(
            "Title",
            release
                .and_then(|release| release.name.as_deref())
                .unwrap_or(""),
            window,
            cx,
        );
        let notes_text = release
            .and_then(|release| release.notes.clone())
            .unwrap_or_default();
        let notes = cx.new(|cx| {
            let mut area = TextArea::new(cx)
                .surface(Surface::Raised)
                .placeholder("Describe this release (Markdown)")
                .rows(17, 17);
            area.set_text(&notes_text, cx);
            area
        });
        let opened = ReleaseDraft {
            tag: release.map_or_else(String::new, |release| release.tag.clone()),
            target: String::new(),
            title: title.read(cx).text().to_owned(),
            notes: notes_text.clone(),
            draft: release.is_some_and(|release| release.is_draft),
            prerelease: release.is_some_and(|release| release.is_prerelease),
            opened: None,
        };
        let kept = draft_key(&repo, release.and_then(|release| release.id), cx);
        let (tags, branches) = local_refs(&repo, cx);
        let mut subscriptions: Vec<Subscription> = [&tag, &target, &title]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &TextInputEvent, cx| {
                    if matches!(event, TextInputEvent::Changed) {
                        this.edited(cx);
                    }
                })
            })
            .collect();
        // Ctrl+Enter and Esc in the notes reach the `Dialog`, which saves or closes.
        subscriptions.push(cx.subscribe(&notes, |this, _, event: &TextAreaEvent, cx| {
            if matches!(event, TextAreaEvent::Changed) {
                this.edited(cx);
            }
        }));
        let first = if release.is_some() { &title } else { &tag };
        first.focus_handle(cx).focus(window, cx);
        let on_release = release.map_or_else(Vec::new, |release| {
            let assets = release.assets.iter();
            assets
                .map(|asset| (asset.name.clone(), asset.size))
                .collect()
        });
        let mut editor = ReleaseEditor {
            repo,
            editing: release.and_then(|release| {
                Some(Editing {
                    id: release.id?,
                    tag: release.tag.clone(),
                    was_draft: release.is_draft,
                    // As `form` reads the fields filled from it.
                    read: ReleaseForm {
                        tag_name: release.tag.clone(),
                        target_commitish: None,
                        name: release.name.as_deref().unwrap_or("").trim().to_owned(),
                        body: notes_text.clone(),
                        draft: release.is_draft,
                        prerelease: release.is_prerelease,
                    },
                })
            }),
            sync_key,
            tag,
            target,
            title,
            notes,
            tags,
            branches,
            draft: release.is_some_and(|release| release.is_draft),
            prerelease: release.is_some_and(|release| release.is_prerelease),
            tab: NotesTab::Write,
            preview: Rendered::default(),
            preview_task: None,
            generating: None,
            saving: None,
            error: None,
            files: Files::of(on_release),
            finished: false,
            opened,
            kept,
            restored: false,
            restored_from: None,
            conflict: false,
            subscriptions,
        };
        editor.restore_draft(cx);
        editor.follow_uploads(cx);
        editor
    }

    /// A field changed: the last refusal no longer applies, and what is typed is kept.
    fn edited(&mut self, cx: &mut Context<'_, Self>) {
        self.error = None;
        self.keep_draft(cx);
        cx.notify();
    }

    /// Fills the form from the draft an earlier editor of this release left, from memory (the
    /// first frame shows it).
    fn restore_draft(&mut self, cx: &mut Context<'_, Self>) {
        let drafts = AppState::global(cx).drafts.read(cx);
        let draft = self.kept.as_ref().and_then(|key| drafts.get(key));
        let Some(Draft::Release(mut draft)) = draft.cloned() else {
            return;
        };
        if self.editing.is_some() {
            (draft, self.conflict) = draft.brought_up_to(&self.opened);
            self.restored_from = draft.opened.take();
        }
        if draft == self.opened {
            // The release has all of it by now.
            self.restored_from = None;
            self.forget_draft(cx);
        } else {
            self.fill(&draft, cx);
            self.restored = true;
        }
    }

    fn fill(&mut self, form: &ReleaseDraft, cx: &mut Context<'_, Self>) {
        for (field, text) in [
            (&self.tag, &form.tag),
            (&self.target, &form.target),
            (&self.title, &form.title),
        ] {
            field.update(cx, |field, cx| field.set_text(text, cx));
        }
        self.notes
            .update(cx, |area, cx| area.set_text(&form.notes, cx));
        self.draft = form.draft;
        self.prerelease = form.prerelease;
    }

    /// The form as it is now, to keep; `None` when it is as it opened.
    fn to_keep(&self, cx: &App) -> Option<ReleaseDraft> {
        let form = ReleaseDraft {
            tag: self.tag.read(cx).text().to_owned(),
            target: self.target.read(cx).text().to_owned(),
            title: self.title.read(cx).text().to_owned(),
            notes: self.notes.read(cx).text().to_owned(),
            draft: self.draft,
            prerelease: self.prerelease,
            opened: None,
        };
        if form == self.opened {
            return None;
        }
        let opened = self.editing.is_some().then(|| {
            let restored = self.restored_from.clone();
            restored.unwrap_or_else(|| Box::new(self.opened.clone()))
        });
        Some(ReleaseDraft { opened, ..form })
    }

    /// Keeps the form as it is now (in memory now, on disk once typing stops); a form as it
    /// opened is nothing to keep.
    fn keep_draft(&self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.kept.clone() else {
            return;
        };
        let form = self.to_keep(cx);
        let store = AppState::global(cx).drafts.clone();
        store.update(cx, |store, cx| match form {
            Some(form) => store.set(key, Draft::Release(form), cx),
            None => store.clear(&key, cx),
        });
    }

    /// GitHub has the form: there is no draft of it any more.
    fn forget_draft(&self, cx: &mut Context<'_, Self>) {
        if let Some(key) = &self.kept {
            let store = AppState::global(cx).drafts.clone();
            store.update(cx, |store, cx| store.clear(key, cx));
        }
    }

    /// "Discard": the form as it was before anything was typed.
    fn discard_draft(&mut self, cx: &mut Context<'_, Self>) {
        self.forget_draft(cx);
        let opened = self.opened.clone();
        self.fill(&opened, cx);
        self.restored = false;
        self.restored_from = None;
        self.conflict = false;
        self.error = None;
        cx.notify();
    }

    /// The tag field.
    pub fn tag_field(&self) -> &Entity<TextInput> {
        &self.tag
    }

    /// The target field (shown only for a tag the clone lacks).
    pub fn target_field(&self) -> &Entity<TextInput> {
        &self.target
    }

    /// The title field.
    pub fn title_field(&self) -> &Entity<TextInput> {
        &self.title
    }

    /// The notes field.
    pub fn notes_field(&self) -> &Entity<TextArea> {
        &self.notes
    }

    /// The refusal or problem shown under the form, if any.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Whether it edits an existing release.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The tab the notes show.
    pub fn tab(&self) -> NotesTab {
        self.tab
    }

    /// What the primary button does now.
    pub fn save_kind(&self) -> SaveKind {
        match (&self.editing, self.draft) {
            (_, true) => SaveKind::SaveDraft,
            (Some(editing), false) if !editing.was_draft => SaveKind::Update,
            _ => SaveKind::Publish,
        }
    }

    /// The tag typed, trimmed.
    fn tag_name(&self, cx: &App) -> String {
        self.tag.read(cx).text().trim().to_owned()
    }

    /// The commit of the clone's tag named `tag`.
    fn local_tag(&self, tag: &str) -> Option<Oid> {
        self.tags
            .iter()
            .find(|(name, _)| name == tag)
            .map(|(_, oid)| *oid)
    }

    /// Whether the tag typed is new: neither the clone's nor the edited release's own.
    pub fn tag_is_new(&self, cx: &App) -> bool {
        let tag = self.tag_name(cx);
        !tag.is_empty()
            && self.local_tag(&tag).is_none()
            && self
                .editing
                .as_ref()
                .is_none_or(|editing| editing.tag != tag)
    }

    /// Where GitHub makes the tag if it lacks it: nothing for the edited release's own tag
    /// (an edit that keeps the tag leaves the release's target as it is, whether or not the
    /// clone has a tag of that name), the clone's tag's commit, the target typed for a new
    /// tag, or nothing (the default branch).
    fn target_commitish(&self, cx: &App) -> Option<String> {
        let tag = self.tag_name(cx);
        if self
            .editing
            .as_ref()
            .is_some_and(|editing| editing.tag == tag)
        {
            return None;
        }
        if let Some(oid) = self.local_tag(&tag) {
            return Some(oid.to_string());
        }
        if !self.tag_is_new(cx) {
            return None;
        }
        let target = self.target.read(cx).text().trim();
        (!target.is_empty()).then(|| target.to_owned())
    }

    /// The form as it would be sent, or why it cannot be.
    pub fn form(&self, cx: &App) -> Result<ReleaseForm, SharedString> {
        let tag_name = self.tag_name(cx);
        if tag_name.is_empty() {
            return Err("Name the tag this release is for.".into());
        }
        if tag_name.contains(char::is_whitespace) {
            return Err("A tag name cannot contain spaces.".into());
        }
        Ok(ReleaseForm {
            target_commitish: self.target_commitish(cx),
            tag_name,
            name: self.title.read(cx).text().trim().to_owned(),
            body: self.notes.read(cx).text().to_owned(),
            draft: self.draft,
            prerelease: self.prerelease,
        })
    }

    /// Sets "Save as draft".
    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<'_, Self>) {
        self.draft = draft;
        self.keep_draft(cx);
        cx.notify();
    }

    /// Sets "Pre-release".
    pub fn set_prerelease(&mut self, prerelease: bool, cx: &mut Context<'_, Self>) {
        self.prerelease = prerelease;
        self.keep_draft(cx);
        cx.notify();
    }

    /// Shows the notes' Write or Preview tab; Preview renders them in the background.
    pub fn show_tab(&mut self, tab: NotesTab, cx: &mut Context<'_, Self>) {
        self.tab = tab;
        if tab == NotesTab::Preview {
            let task = markdown::render(
                self.notes.read(cx).text().to_owned(),
                LinkContext::from(&self.repo),
                cx,
            );
            self.preview_task = Some(cx.spawn(async move |this, cx| {
                let rendered = task.await;
                this.update(cx, |this, cx| {
                    this.preview = rendered;
                    cx.notify();
                })
                .ok();
            }));
        }
        cx.notify();
    }

    fn choose_tag(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if let Some((name, _)) = self.tags.get(index) {
            let name = name.clone();
            self.tag.update(cx, |field, cx| field.set_text(&name, cx));
            self.keep_draft(cx);
        }
    }

    fn choose_branch(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if let Some(name) = self.branches.get(index) {
            let name = name.clone();
            self.target
                .update(cx, |field, cx| field.set_text(&name, cx));
            self.keep_draft(cx);
        }
    }

    /// "Generate notes": asks GitHub for notes since the previous release; they fill an empty
    /// title and go after the notes typed.
    pub fn generate_notes(&mut self, cx: &mut Context<'_, Self>) {
        if self.generating.is_some() {
            return;
        }
        let tag_name = self.tag_name(cx);
        if tag_name.is_empty() {
            self.error = Some("Name the tag first: the notes list what changed up to it.".into());
            cx.notify();
            return;
        }
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            self.error = Some(format!("Sign in to {} to generate notes.", self.repo.host).into());
            cx.notify();
            return;
        };
        let request = NotesRequest {
            target_commitish: self.target_commitish(cx),
            tag_name,
            previous_tag_name: None,
        };
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let asking = cx
            .background_spawn(async move { client.generate_release_notes(&repo, &request).await });
        self.error = None;
        self.generating = Some(cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, cx| {
                this.generating = None;
                match answer {
                    Ok(notes) => {
                        if this.title.read(cx).text().trim().is_empty() {
                            this.title
                                .update(cx, |field, cx| field.set_text(&notes.name, cx));
                        }
                        let typed = this.notes.read(cx).text().trim_end().to_owned();
                        let text = if typed.is_empty() {
                            notes.body
                        } else {
                            format!("{typed}\n\n{}", notes.body)
                        };
                        this.notes.update(cx, |area, cx| area.set_text(&text, cx));
                        this.keep_draft(cx);
                        if this.tab == NotesTab::Preview {
                            this.show_tab(NotesTab::Preview, cx);
                        }
                    }
                    Err(error) => {
                        this.error =
                            Some(refusal(&WriteError::from_api(&error), "generating notes"));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Saves the release; closes on success, keeps GitHub's refusal in the dialog otherwise.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.saving.is_some() {
            return;
        }
        if self.is_looking() {
            self.error = Some("Still reading the files added. Try again in a moment.".into());
            cx.notify();
            return;
        }
        let form = match self.form(cx) {
            Ok(form) => form,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let state = AppState::global(cx);
        let Some(account) = state
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.error = Some(format!("Sign in to {} to save releases.", self.repo.host).into());
            cx.notify();
            return;
        };
        if self.saves_with_files() {
            self.save_with_files(form, account, cx);
            return;
        }
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let kind = self.save_kind();
        let (label, request) = match &self.editing {
            Some(editing) => (
                format!("Edit release {}", editing.tag),
                form.update(&editing.read, &repo, editing.id),
            ),
            None => (
                format!("Create release {}", form.tag_name),
                form.create(&repo),
            ),
        };
        let tag = form.tag_name;
        let submitted = submit(account, label, request, self.sync_key.clone(), cx);
        let window_handle = window.window_handle();
        let editor = cx.entity_id();
        self.error = None;
        // GitHub's answer counts even when the dialog closes first: it is said, and what was
        // typed stays kept only when nothing was saved.
        let this = cx.entity();
        self.saving = Some(cx.spawn(async move |_, cx| {
            let result = submitted.await;
            this.update(cx, |this, cx| {
                this.saving = None;
                if result.is_ok() {
                    this.forget_draft(cx);
                }
                cx.notify();
            });
            let saved = match result.map(|body| SavedRelease::from_response(&body)) {
                Ok(Ok(saved)) => saved,
                Ok(Err(error)) => {
                    // GitHub saved it, but its answer could not be read: say so and close.
                    let note = error.to_string();
                    cx.update_window(window_handle, |_, window, cx| {
                        close_if_shown(editor, window, cx);
                        notices::post(NewNotice::warning(kind.done(&tag)).detail(note), cx);
                    })
                    .ok();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| {
                        let error = refusal(&error, "saving the release");
                        if !crate::repositories::is_showing(cx.entity_id(), cx) {
                            notices::post(
                                NewNotice::error(format!("{tag} was not saved"))
                                    .detail(error.clone()),
                                cx,
                            );
                        }
                        this.error = Some(error);
                        cx.notify();
                    });
                    return;
                }
            };
            cx.update_window(window_handle, |_, window, cx| {
                close_if_shown(editor, window, cx);
                notices::post(
                    NewNotice::success(kind.done(&saved.tag_name))
                        .action(NoticeAction::Open(saved.html_url.into())),
                    cx,
                );
            })
            .ok();
        }));
        cx.notify();
    }

    /// "Delete release": closes the editor and asks first.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(editing) = self.editing.clone() else {
            return;
        };
        let (repo, sync_key) = (self.repo.clone(), self.sync_key.clone());
        close_dialog(window, cx);
        confirm_delete(repo, editing.id, editing.tag, sync_key, window, cx);
    }
}

/// Queues `request` for `account` and waits for GitHub's answer: the body, or the inline
/// error.
fn submit(
    account: lycoris_store::AccountKey,
    label: String,
    request: WriteRequest,
    sync_key: Option<String>,
    cx: &mut App,
) -> impl Future<Output = Result<bytes::Bytes, WriteError>> + use<> {
    let mut write = NewWrite::new(account, label, request);
    if let Some(key) = sync_key {
        write = write.refreshes(key);
    }
    let writes = AppState::global(cx).github.writes.clone();
    let submitted = writes.update(cx, |writes, cx| writes.submit(write, cx));
    submitted.result
}

/// The words for a failed release write or notes request, `doing` naming it for the
/// generic case.
pub(crate) fn refusal(error: &WriteError, doing: &str) -> SharedString {
    match error {
        WriteError::Refused(text) if text.contains("tag_name already_exists") => {
            "This tag already has a release. Edit that release, or choose another tag.".into()
        }
        WriteError::Refused(text) if text.contains("target_commitish invalid") => {
            "GitHub has no branch or commit by that name. Push it first, or choose another target."
                .into()
        }
        WriteError::NoAccess => {
            format!("You don't have permission to do this on GitHub ({doing} needs write access).")
                .into()
        }
        other => other.to_string().into(),
    }
}

/// Asks before deleting release `id` (tagged `tag`) of `repo`; agreeing queues the delete
/// and reports the outcome as a notice. The tag stays.
pub(crate) fn confirm_delete(
    repo: RemoteRepo,
    id: ReleaseId,
    tag: String,
    sync_key: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let body =
        format!("The release and its uploaded files are deleted on GitHub. The tag {tag} stays.");
    ConfirmDialog::open(
        format!("Delete release {tag}?"),
        body,
        "Delete release",
        move |_, cx| {
            let Some(account) = AppState::global(cx)
                .session
                .read(cx)
                .account_for_repo(&repo)
                .map(|account| account.key.clone())
            else {
                return;
            };
            let request = id.delete(&RepoRef::new(repo.owner.clone(), repo.name.clone()));
            let result = submit(
                account,
                format!("Delete release {tag}"),
                request,
                sync_key.clone(),
                cx,
            );
            let (repo, tag) = (repo.clone(), tag.clone());
            cx.spawn(async move |cx| {
                let outcome = result.await;
                cx.update(|cx| {
                    let notice = match outcome {
                        Ok(_) => {
                            super::uploads(cx).update(cx, |uploads, _| uploads.forget(&repo, id));
                            NewNotice::success(format!("Deleted release {tag}"))
                        }
                        Err(error) => NewNotice::error(format!("Couldn't delete release {tag}"))
                            .detail(refusal(&error, "deleting a release").to_string()),
                    };
                    notices::post(notice, cx);
                });
            })
            .detach();
        },
        window,
        cx,
    );
}

impl Focusable for ReleaseEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.editing.is_some() {
            self.title.focus_handle(cx)
        } else {
            self.tag.focus_handle(cx)
        }
    }
}

impl ReleaseEditor {
    /// A field's label above it.
    fn labelled(label: &'static str, field: impl IntoElement, cx: &App) -> AnyElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .type_style(theme.typography.sm_medium())
                    .text_color(theme.colors.text_secondary)
                    .child(label),
            )
            .child(field)
            .into_any_element()
    }

    /// The tag field with the clone's tags beside it, and the target row for a new tag.
    fn render_tag(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let tags = (!self.tags.is_empty()).then(|| {
            let selected = self
                .tags
                .iter()
                .position(|(name, _)| *name == self.tag_name(cx));
            self.tags
                .iter()
                .fold(
                    Select::new("release-tag-pick")
                        .surface(Surface::Raised)
                        .placeholder("Existing tags")
                        .width(metrics::MENU_MIN_WIDTH),
                    |select, (name, _)| select.option(name.clone()),
                )
                .selected(selected)
                .on_select(move |index, _, cx| {
                    view.update(cx, |this, cx| this.choose_tag(index, cx)).ok();
                })
        });
        let tag_row = div()
            .flex()
            .gap_2()
            .child(div().flex_1().min_w_0().child(self.tag.clone()))
            .children(tags);
        let target = self.tag_is_new(cx).then(|| {
            let view = cx.entity().downgrade();
            let branches = (!self.branches.is_empty()).then(|| {
                self.branches
                    .iter()
                    .fold(
                        Select::new("release-target-pick")
                            .surface(Surface::Raised)
                            .placeholder("Branches")
                            .width(metrics::MENU_MIN_WIDTH),
                        |select, name| select.option(name.clone()),
                    )
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| this.choose_branch(index, cx))
                            .ok();
                    })
            });
            Self::labelled(
                "New tag, made on publish at",
                div()
                    .debug_selector(|| "release-target".into())
                    .flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.target.clone()))
                    .children(branches),
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::labelled("Tag", tag_row, cx))
            .children(target)
            .into_any_element()
    }

    fn render_notes(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let view = cx.entity().downgrade();
        let tabs = Tabs::new("release-notes-tabs")
            .tab("Write", None)
            .tab("Preview", None)
            .selected(usize::from(self.tab == NotesTab::Preview))
            .on_select(move |index, _, cx| {
                let tab = if index == 0 {
                    NotesTab::Write
                } else {
                    NotesTab::Preview
                };
                view.update(cx, |this, cx| this.show_tab(tab, cx)).ok();
            });
        let generate = Button::new("release-generate-notes", "Generate notes")
            .ghost()
            .loading(self.generating.is_some())
            .tooltip(
                "List the merged pull requests since the previous release",
                None,
            )
            .on_click(cx.listener(|this, _, _, cx| this.generate_notes(cx)));
        let body = match self.tab {
            NotesTab::Write => self.notes.clone().into_any_element(),
            NotesTab::Preview if self.notes.read(cx).text().trim().is_empty() => Placeholder::new(
                "release-notes-empty",
                div()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child("Nothing to preview"),
            )
            .into_any_element(),
            NotesTab::Preview => div()
                .id("release-notes-preview")
                .size_full()
                .overflow_y_scroll()
                .child(MarkdownView::new(
                    "release-notes-preview-body",
                    self.preview.clone(),
                ))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(tabs)
                    .child(generate),
            )
            // The pull request composer's height, so the two forms read alike.
            .child(div().h(metrics::CREATE_PULL_BODY_HEIGHT).child(body))
            .into_any_element()
    }
}

impl Render for ReleaseEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.close_when_finished(window, cx);
        let uploading = self.is_uploading(cx);
        let saving = self.saving.is_some() || uploading;
        let files = self.render_files(cx);
        let theme = cx.theme();
        let (danger, typography) = (theme.colors.danger, theme.typography.clone());
        let kind = self.save_kind();
        let can_save = !self.tag_name(cx).is_empty();
        let heading = if self.editing.is_some() {
            "Edit release"
        } else {
            "New release"
        };
        let view = cx.entity().downgrade();
        let toggles = div()
            .flex()
            .gap_4()
            .child(
                div().debug_selector(|| "release-draft".into()).child(
                    Toggle::new("release-draft", self.draft)
                        .label("Save as draft")
                        .on_change({
                            let view = view.clone();
                            move |on, _, cx| {
                                view.update(cx, |this, cx| this.set_draft(on, cx)).ok();
                            }
                        }),
                ),
            )
            .child(
                div().debug_selector(|| "release-prerelease".into()).child(
                    Toggle::new("release-prerelease", self.prerelease)
                        .label("Pre-release")
                        .on_change(move |on, _, cx| {
                            view.update(cx, |this, cx| this.set_prerelease(on, cx)).ok();
                        }),
                ),
            );
        let conflict = self.conflict.then(|| {
            div()
                .debug_selector(|| "release-conflict".into())
                .type_style(typography.sm())
                .text_color(danger)
                .child(
                    "This release was changed on GitHub since you typed this. Saving replaces \
                     that text with yours.",
                )
        });
        let error = self.error.clone().map(|error| {
            div()
                .debug_selector(|| "release-error".into())
                .type_style(typography.sm())
                .text_color(danger)
                .child(error)
        });
        let delete = self.editing.is_some().then(|| {
            div().mr_auto().child(
                Button::new("release-delete", "Delete release")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
        });
        let discard = self.restored.then(|| {
            let label = if self.editing.is_some() {
                "Discard changes"
            } else {
                "Discard draft"
            };
            let first = delete.is_none();
            div().when(first, gpui::Styled::mr_auto).child(
                Button::new("release-discard", label)
                    .ghost()
                    .disabled(saving)
                    .tooltip("Clears what you typed before and did not save", None)
                    .on_click(cx.listener(|this, _, _, cx| this.discard_draft(cx))),
            )
        });
        let dialog = Dialog::new("release-editor", heading)
            .width(DialogWidth::Lg)
            .on_confirm(dialog_handler(cx, Self::save))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.render_tag(cx))
                    .child(Self::labelled("Title", self.title.clone(), cx))
                    .child(self.render_notes(cx))
                    .child(files)
                    .child(toggles)
                    .children(conflict)
                    .children(error),
            )
            .when_some(delete, Dialog::footer)
            .when_some(discard, Dialog::footer)
            .footer(
                // Closing does not stop the uploads, so it is not called cancelling then.
                Button::new("release-cancel", if uploading { "Close" } else { "Cancel" })
                    .ghost()
                    .when(uploading, |button| {
                        button.tooltip("The upload goes on in the background", None)
                    })
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("release-save", kind.label())
                    .primary()
                    .disabled(!can_save && !saving)
                    .loading(saving)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            );
        div()
            .size_full()
            // GPUI asks `can_drop` only of an element that styles a drag over it.
            .can_drop(self.remember_drag())
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| style)
            .relative()
            .child(dialog)
            .child(self.drop_target(cx))
    }
}
