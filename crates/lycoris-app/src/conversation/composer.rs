//! [`Composer`]: the comment box at the end of a conversation. Write and Preview
//! tabs, `@` and `#` completion from cached data, "Comment" (Ctrl+Enter) and the screen's
//! close actions ("Close pull request", which becomes "Close with comment" once there is
//! text).
//!
//! The composer never writes: [`ComposerEvent::Submit`] hands the body to the screen, which
//! sends it optimistically. The composer clears itself on submit; the screen calls
//! [`Composer::restore`] when the write fails, so nothing typed is lost.
//!
//! Drafts: once the screen names the item ([`Composer::keep_drafts`]), unsent text is
//! kept in the app's [`DraftStore`](lycoris_state::DraftStore) under (account, repository,
//! item, box): shown in the first frame when the composer opens again, after an item switch or
//! a restart, saved after typing stops and when the box loses focus, and cleared when the
//! comment is sent.
//!
//! Writing aids: Ctrl+B, Ctrl+I, Ctrl+K and Ctrl+E mark the selection up, Enter
//! continues a list and Tab nests a list item; each is one undo step. The rules are in
//! [`writing_aids`](super::writing_aids), the key handlers in `composer/aids.rs`.
//!
//! Saved replies: Ctrl+. opens the account's list over the text; the chosen reply goes in
//! at the caret as one undo step (`composer/replies.rs`).
//!
//! Attachments: a pasted image or dropped files are uploaded when `[uploads]
//! enabled` is on, with a placeholder in the text until GitHub answers
//! (`composer/attachments.rs`).
//!
//! Comments on diff lines reuse the composer with a few options: another label for
//! the primary button ([`Composer::set_primary_label`]), secondary actions that need text
//! ([`Composer::set_actions_need_text`]), Cancel and Esc ([`Composer::set_cancellable`],
//! [`ComposerCancelled`]; the draft stays), and "Suggest change" ([`Composer::set_suggestion`]),
//! which inserts a ```` ```suggestion ```` block holding the commented lines.
//!
//! Completion candidates: people are the repository's collaborators (the app's collaborator
//! cache) and the conversation's participants ([`Composer::set_participants`]); issues and
//! pull requests are the repository's cached lists (`CacheDb`, read off the UI thread). The
//! collaborators are asked of GitHub only when the box first takes focus, as the commit box
//! waits until it is used: a page that shows a comment box nobody writes in asks nothing for
//! it.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyContext, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, RepoRef};
use lycoris_state::{Draft, DraftItem, DraftKey, DraftSlot, DraftStoreEvent, GitHubDraftKey};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, Button, Icon, PopoverAnchor, PopoverPadding, PopoverSurface, Segmented,
    StyledExt as _, TextArea, TextAreaEvent,
};

use super::completion::{
    self, Candidate, PersonCandidate, Query, ReferenceCandidate, Trigger, query_at, replacement,
    utf16_range,
};
use super::{AcceptCompletion, DismissCompletion, NextCompletion, PreviousCompletion, Submit};

mod aids;
mod attachments;
mod replies;
use crate::AppState;
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};
use crate::pull_requests::collaborators;

/// A secondary button of the composer, such as closing the pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerAction {
    /// Its label while the text is empty ("Close pull request").
    pub label: SharedString,
    /// Its label once there is text ("Close with comment").
    pub with_comment: SharedString,
}

/// What the composer asks the screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerEvent {
    /// Post `body` (empty when only an action was chosen) and run action `action` (an index
    /// into [`Composer::set_actions`]) after it; `None` is the plain "Comment".
    Submit {
        /// The comment, trimmed of trailing whitespace.
        body: String,
        /// The chosen action.
        action: Option<usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Write,
    Preview,
}

/// The comment box. See the module docs.
pub struct Composer {
    repo: RemoteRepo,
    editor: Entity<TextArea>,
    mode: Mode,
    preview: Rendered,
    preview_task: Option<Task<()>>,
    actions: Vec<ComposerAction>,
    /// The primary button's label: "Comment" unless the page says otherwise.
    primary: SharedString,
    /// The secondary actions need text too (a comment on lines, never a bare action).
    actions_need_text: bool,
    /// Cancel and Esc close the composer ([`ComposerCancelled`]).
    cancellable: bool,
    /// The commented lines' text, offered as a suggested change.
    suggestion: Option<String>,
    locked: Option<SharedString>,
    participants: Vec<PersonCandidate>,
    references: Vec<ReferenceCandidate>,
    query: Option<Query>,
    candidates: Vec<Candidate>,
    highlighted: usize,
    /// Where unsent text is kept, once the screen named the item.
    draft: Option<DraftKey>,
    /// Saved replies: the idle read and the open picker.
    replies: replies::Replies,
    /// Pasted and dropped files on their way to GitHub.
    attachments: attachments::Attachments,
    /// Whether the collaborators were asked for (on the first focus).
    collaborators_asked: bool,
    _load: Task<()>,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

/// The composer was cancelled (Cancel, or Esc in the text) while it offers that
/// ([`Composer::set_cancellable`]). What was typed stays as the draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComposerCancelled;

impl EventEmitter<ComposerCancelled> for Composer {}

/// The composer asks the page holding it to scroll it into view: the saved-reply picker
/// (Ctrl+.) opened while the composer was scrolled away would otherwise be drawn clamped to
/// the window's top. A [`Timeline`](super::Timeline) whose footer (or quote reply target)
/// this composer is answers with [`Timeline::reveal_composer`](super::Timeline::reveal_composer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevealComposer;

impl EventEmitter<RevealComposer> for Composer {}

impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("repo", &self.repo)
            .field("locked", &self.locked)
            .finish_non_exhaustive()
    }
}

impl Composer {
    /// An empty composer for a conversation in `repo`, loading the completion candidates.
    pub fn new(repo: RemoteRepo, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let editor = cx.new(|cx| {
            TextArea::new(cx)
                .placeholder("Leave a comment. Markdown, @ to mention, # to reference.")
                .rows(4, 16)
        });
        let mut subscriptions = vec![cx.subscribe_in(&editor, window, Self::on_editor)];
        let focus = editor.focus_handle(cx);
        subscriptions.push(cx.on_focus(&focus, window, |this, _, cx| {
            this.read_replies_when_idle(cx);
            this.load_collaborators(cx);
        }));
        if let Some(cache) = collaborators::cache(cx) {
            subscriptions.push(cx.observe(&cache, |_, _, cx| cx.notify()));
        }
        let load = Self::load_references(&repo, cx);
        Self {
            repo,
            editor,
            mode: Mode::Write,
            preview: Rendered::default(),
            preview_task: None,
            actions: Vec::new(),
            primary: SharedString::new_static("Comment"),
            actions_need_text: false,
            cancellable: false,
            suggestion: None,
            locked: None,
            participants: Vec::new(),
            references: Vec::new(),
            query: None,
            candidates: Vec::new(),
            highlighted: 0,
            draft: None,
            collaborators_asked: false,
            replies: replies::Replies::default(),
            attachments: attachments::Attachments::default(),
            _load: load,
            subscriptions,
        }
    }

    /// Keeps this composer's unsent text as the draft of `slot` in `item` (module docs), and
    /// shows the draft kept from before at once when the box is empty. Without an account for
    /// the repository's host nothing is kept (the composer is locked then).
    pub fn keep_drafts(
        &mut self,
        item: DraftItem,
        slot: DraftSlot,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(state) = cx.try_global::<AppState>() else {
            return;
        };
        let store = state.drafts.clone();
        let Some(account) = state
            .session
            .read(cx)
            // The repository's bound account, as its requests and uploads use.
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            return;
        };
        let key = DraftKey::GitHub(GitHubDraftKey {
            account,
            repo: self.repo.clone(),
            item,
            slot,
        });
        self.draft = Some(key);
        self.fill_from_draft(cx);
        let focus = self.editor.focus_handle(cx);
        self.subscriptions
            .push(cx.on_blur(&focus, window, |this, _, cx| {
                if this.draft.is_some()
                    && let Some(state) = cx.try_global::<AppState>()
                {
                    state
                        .drafts
                        .clone()
                        .update(cx, lycoris_state::DraftStore::save_now);
                }
            }));
        // A composer that opened before the stored drafts were read looks again once they are.
        self.subscriptions.push(
            cx.subscribe(&store, |this, _, event: &DraftStoreEvent, cx| {
                let DraftStoreEvent::Loaded = event;
                this.fill_from_draft(cx);
            }),
        );
    }

    /// Shows the kept draft when the box is empty.
    fn fill_from_draft(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(key), Some(state)) = (&self.draft, cx.try_global::<AppState>()) else {
            return;
        };
        if !self.editor.read(cx).text().is_empty() {
            return;
        }
        let Some(body) = state
            .drafts
            .read(cx)
            .get(key)
            .and_then(Draft::body)
            .map(str::to_owned)
        else {
            return;
        };
        self.editor
            .update(cx, |editor, cx| editor.set_text(&body, cx));
        cx.notify();
    }

    /// Keeps the text as typed now (in memory; the store writes it later).
    fn keep_text(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(key), Some(state)) = (self.draft.clone(), cx.try_global::<AppState>()) else {
            return;
        };
        let text = self.editor.read(cx).text().to_owned();
        state
            .drafts
            .clone()
            .update(cx, |drafts, cx| drafts.set(key, Draft::text(text), cx));
    }

    /// Forgets the draft: its text was sent.
    fn clear_draft(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(key), Some(state)) = (self.draft.clone(), cx.try_global::<AppState>()) else {
            return;
        };
        state
            .drafts
            .clone()
            .update(cx, |drafts, cx| drafts.clear(&key, cx));
    }

    /// Sets the secondary buttons, after "Comment".
    pub fn set_actions(&mut self, actions: Vec<ComposerAction>, cx: &mut Context<'_, Self>) {
        self.actions = actions;
        cx.notify();
    }

    /// Names the primary button (Ctrl+Enter) `label` instead of "Comment".
    pub fn set_primary_label(
        &mut self,
        label: impl Into<SharedString>,
        cx: &mut Context<'_, Self>,
    ) {
        self.primary = label.into();
        cx.notify();
    }

    /// Makes the secondary actions need text, like the primary button ("Add single comment").
    pub fn set_actions_need_text(&mut self, need: bool, cx: &mut Context<'_, Self>) {
        self.actions_need_text = need;
        cx.notify();
    }

    /// Offers Cancel, and Esc in the text, which send [`ComposerCancelled`]; the text stays as
    /// the draft.
    pub fn set_cancellable(&mut self, cancellable: bool, cx: &mut Context<'_, Self>) {
        self.cancellable = cancellable;
        cx.notify();
    }

    /// Offers "Suggest change" with `lines` (the commented lines' current text, joined by
    /// newlines), or nothing with `None`.
    pub fn set_suggestion(&mut self, lines: Option<String>, cx: &mut Context<'_, Self>) {
        self.suggestion = lines;
        cx.notify();
    }

    /// Inserts the suggestion block at the caret (replacing a selection) on a line of its
    /// own, as one undo step, with the caret at the end of the suggested lines.
    fn insert_suggestion(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(lines) = self.suggestion.clone() else {
            return;
        };
        let editor = self.editor.read(cx);
        let selection = editor.selection();
        let before = editor.text().get(..selection.start).unwrap_or_default();
        let lead = if before.is_empty() || before.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let block = crate::review::suggestions::suggestion_text(&[lines.as_str()]);
        let text = format!("{lead}{block}");
        // The caret goes after the suggested lines, before the closing fence.
        let caret = selection.start + text.len() - "\n```".len();
        self.editor.update(cx, |editor, cx| {
            editor.replace_range(selection, &text, caret..caret, window, cx);
        });
        self.editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Whether the composer is disabled (a locked conversation, signed out).
    pub fn is_locked(&self) -> bool {
        self.locked.is_some()
    }

    /// Disables the composer and shows `reason` instead (a locked conversation, offline),
    /// or enables it with `None`. What was typed stays.
    pub fn set_locked(
        &mut self,
        reason: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let locked = reason.is_some();
        self.locked = reason;
        self.editor
            .update(cx, |editor, cx| editor.set_disabled(locked, window, cx));
        if locked {
            self.close_completion(cx);
        }
        cx.notify();
    }

    /// The people in the conversation, offered first for `@` completion.
    pub fn set_participants(&mut self, people: Vec<Actor>, cx: &mut Context<'_, Self>) {
        self.participants = people
            .into_iter()
            .map(|actor| PersonCandidate {
                login: actor.login,
                name: None,
                avatar_url: actor.avatar_url,
            })
            .collect();
        cx.notify();
    }

    /// Takes the text out, leaving the composer empty.
    pub fn take_text(&mut self, cx: &mut Context<'_, Self>) -> String {
        let text = self.editor.read(cx).text().to_owned();
        self.editor.update(cx, |editor, cx| editor.set_text("", cx));
        self.mode = Mode::Write;
        self.close_completion(cx);
        cx.notify();
        text
    }

    /// Puts `text` back (after a failed write) and keeps it as the draft again. Nothing is
    /// dropped: text typed meanwhile, or handed back before, stays first, with `text` after a
    /// blank line; text the box already holds is not added twice.
    pub fn restore(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let current = self.editor.read(cx).text();
        if current.contains(text.trim()) {
            return;
        }
        let restored = if current.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{}\n\n{text}", current.trim_end())
        };
        self.editor
            .update(cx, |editor, cx| editor.set_text(&restored, cx));
        self.keep_text(cx);
        cx.notify();
    }

    /// The text being written.
    pub fn text<'a>(&self, cx: &'a App) -> &'a str {
        self.editor.read(cx).text()
    }

    /// Why the last paste or drop of a file did nothing ("Turn on uploads in Settings →
    /// Accounts"), until the next edit.
    pub fn attachment_hint(&self) -> Option<SharedString> {
        self.attachments.hint()
    }

    /// Whether a pasted or dropped file is still on its way; "Comment" waits for it.
    pub fn is_attaching(&self) -> bool {
        self.attachments.busy()
    }

    /// The selected byte range of [`Self::text`]; empty at the caret.
    pub fn selection(&self, cx: &App) -> std::ops::Range<usize> {
        self.editor.read(cx).selection()
    }

    /// Reads the repository's cached issues and pull requests for `#` completion, most
    /// recently updated first.
    fn load_references(repo: &RemoteRepo, cx: &mut Context<'_, Self>) -> Task<()> {
        let Some(cache) = cx.try_global::<AppState>().map(|state| state.cache.clone()) else {
            return Task::ready(());
        };
        let repo = repo.clone();
        let read = cx.background_spawn(async move {
            let Ok(Some(id)) = cache.repo_id(&repo.host, &repo.owner, &repo.name) else {
                return Vec::new();
            };
            let mut found: Vec<(chrono::DateTime<chrono::Utc>, ReferenceCandidate)> = Vec::new();
            for pull in cache.pulls(id, None).unwrap_or_default() {
                found.push((
                    pull.updated_at,
                    ReferenceCandidate {
                        number: u64::from(pull.number),
                        title: pull.title,
                        is_pull: true,
                    },
                ));
            }
            for issue in cache.issues(id, None).unwrap_or_default() {
                found.push((
                    issue.updated_at,
                    ReferenceCandidate {
                        number: u64::from(issue.number),
                        title: issue.title,
                        is_pull: false,
                    },
                ));
            }
            found.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
            found.into_iter().map(|(_, reference)| reference).collect()
        });
        cx.spawn(async move |this, cx| {
            let references = read.await;
            this.update(cx, |this, cx| {
                this.references = references;
                cx.notify();
            })
            .ok();
        })
    }

    /// Loads the repository's collaborators into the app's cache, once, when the box is
    /// first focused (module docs). The cache asks GitHub once per repository and run.
    fn load_collaborators(&mut self, cx: &mut Context<'_, Self>) {
        if std::mem::replace(&mut self.collaborators_asked, true) {
            return;
        }
        if let Some(cache) = collaborators::cache(cx) {
            let repo_ref = RepoRef::new(&self.repo.owner, &self.repo.name);
            cache
                .update(cx, |cache, cx| cache.load(&self.repo.host, &repo_ref, cx))
                .detach();
        }
    }

    /// Everyone `@` can complete: participants first, then collaborators.
    fn people(&self, cx: &App) -> Vec<PersonCandidate> {
        let mut people = self.participants.clone();
        if let Some(cache) = collaborators::cache(cx) {
            let repo_ref = RepoRef::new(&self.repo.owner, &self.repo.name);
            for user in cache.read(cx).users(&self.repo.host, &repo_ref, cx) {
                if !people.iter().any(|person| person.login == user.login) {
                    people.push(PersonCandidate {
                        login: user.login.clone(),
                        name: user.name.clone(),
                        avatar_url: user.avatar_url.clone(),
                    });
                }
            }
        }
        people
    }

    fn on_editor(
        &mut self,
        _: &Entity<TextArea>,
        event: &TextAreaEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextAreaEvent::Changed => {
                self.attachments.clear_hint();
                self.keep_text(cx);
                self.update_completion(cx);
            }
            // Ctrl+Enter reaches `Submit` through the `Composer` key context; Esc is
            // `DismissCompletion` while the list is open, else `on_cancel` where offered.
            TextAreaEvent::Confirmed | TextAreaEvent::Cancelled => {}
        }
    }

    /// Recomputes the completion list for the word at the caret.
    fn update_completion(&mut self, cx: &mut Context<'_, Self>) {
        let editor = self.editor.read(cx);
        let caret = editor.selection().end;
        let query = query_at(editor.text(), caret);
        self.candidates = match &query {
            Some(query) if query.trigger == Trigger::Person => {
                completion::people(&query.typed, &self.people(cx))
            }
            Some(query) => completion::references(&query.typed, &self.references),
            None => Vec::new(),
        };
        self.query = query;
        self.highlighted = 0;
        cx.notify();
    }

    fn close_completion(&mut self, cx: &mut Context<'_, Self>) {
        self.query = None;
        self.candidates.clear();
        cx.notify();
    }

    fn completing(&self) -> bool {
        self.query.is_some() && !self.candidates.is_empty()
    }

    fn next_completion(&mut self, _: &NextCompletion, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.candidates.is_empty() {
            self.highlighted = (self.highlighted + 1) % self.candidates.len();
            cx.notify();
        }
    }

    fn previous_completion(
        &mut self,
        _: &PreviousCompletion,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.candidates.is_empty() {
            let count = self.candidates.len();
            self.highlighted = (self.highlighted + count - 1) % count;
            cx.notify();
        }
    }

    fn accept_completion(
        &mut self,
        _: &AcceptCompletion,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.accept(self.highlighted, window, cx);
    }

    fn dismiss_completion(
        &mut self,
        _: &DismissCompletion,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.close_completion(cx);
    }

    /// Replaces the word at the caret with candidate `index` (undoable, like typing).
    fn accept(&mut self, index: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(query), Some(candidate)) = (self.query.clone(), self.candidates.get(index))
        else {
            return;
        };
        let text = self.editor.read(cx).text().to_owned();
        let (range, insertion) = replacement(&text, &query, candidate);
        let range = utf16_range(&text, &range);
        self.editor.update(cx, |editor, cx| {
            gpui::EntityInputHandler::replace_text_in_range(
                editor,
                Some(range),
                &insertion,
                window,
                cx,
            );
        });
        self.close_completion(cx);
    }

    /// Esc in the text of a cancellable composer: closes it, and goes no further (the page
    /// around it must not take Esc as "back" too). While completing it is the list's.
    fn on_cancel(
        &mut self,
        _: &lycoris_ui::text_actions::Cancel,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.completing() {
            cx.propagate();
        } else {
            cx.emit(ComposerCancelled);
        }
    }

    fn on_submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.submit(None, cx);
    }

    /// Hands the body and `action` to the screen and clears the box. A plain comment needs
    /// text; an action does not.
    fn submit(&mut self, action: Option<usize>, cx: &mut Context<'_, Self>) {
        // A file still uploading has its placeholder in the text; that is never posted.
        if self.locked.is_some() || self.attachments.busy() {
            return;
        }
        let body = self.editor.read(cx).text().trim_end().to_owned();
        if body.trim().is_empty() && (action.is_none() || self.actions_need_text) {
            return;
        }
        self.take_text(cx);
        if !body.trim().is_empty() {
            self.clear_draft(cx);
        }
        cx.emit(ComposerEvent::Submit { body, action });
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.mode = mode;
        match mode {
            Mode::Preview => {
                self.close_completion(cx);
                let text = self.editor.read(cx).text().to_owned();
                let task = markdown::render(text, LinkContext::from(&self.repo), cx);
                self.preview_task = Some(cx.spawn(async move |this, cx| {
                    let rendered = task.await;
                    this.update(cx, |this, cx| {
                        this.preview = rendered;
                        cx.notify();
                    })
                    .ok();
                }));
            }
            Mode::Write => self.editor.focus_handle(cx).focus(window, cx),
        }
        cx.notify();
    }

    fn render_completion(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        PopoverSurface::new().padding(PopoverPadding::List).child(
            div()
                .id("completion-list")
                .w(metrics::COMPLETION_LIST_WIDTH)
                .flex()
                .flex_col()
                .children(
                    self.candidates
                        .iter()
                        .enumerate()
                        .map(|(index, candidate)| {
                            let (leading, label, secondary) = match candidate {
                                Candidate::Person(person) => {
                                    let avatar =
                                        Avatar::new(person.login.clone()).size(AvatarSize::Xs);
                                    let avatar = if person.avatar_url.is_empty() {
                                        avatar
                                    } else {
                                        avatar.image(SharedString::from(person.avatar_url.clone()))
                                    };
                                    (
                                        avatar.into_any_element(),
                                        person.login.clone(),
                                        person.name.clone().unwrap_or_default(),
                                    )
                                }
                                Candidate::Reference(reference) => (
                                    Icon::new(if reference.is_pull {
                                        IconName::GitPullRequest
                                    } else {
                                        IconName::CircleDot
                                    })
                                    .size(metrics::ICON_SM)
                                    .color(colors.icon_default)
                                    .into_any_element(),
                                    format!("#{}", reference.number),
                                    reference.title.clone(),
                                ),
                            };
                            div()
                                .id(("completion", index))
                                .flex()
                                .items_center()
                                .gap_2()
                                .h(cx.theme().list_row_height())
                                .px_2()
                                .rounded(metrics::RADIUS_SM)
                                .cursor_pointer()
                                .when(index == self.highlighted, |row| row.bg(colors.hover_raised))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.accept(index, window, cx);
                                }))
                                .child(leading)
                                .child(
                                    div()
                                        .type_style(typography.md())
                                        .text_color(colors.text_primary)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .type_style(typography.sm())
                                        .text_color(colors.text_tertiary)
                                        .child(secondary),
                                )
                        }),
                ),
        )
    }
}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for Composer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let mut context = KeyContext::default();
        context.add("Composer");
        if self.completing() {
            context.add("completing");
        }
        let empty = self.editor.read(cx).text().trim().is_empty();
        let locked = self.locked.clone();
        let uploading = self.attachments.busy();
        let upload_hint = self.attachments.hint();
        let mode = self.mode;
        let this = cx.weak_entity();
        let tabs = Segmented::new("composer-mode")
            .segment("Write")
            .segment("Preview")
            .selected(usize::from(mode == Mode::Preview))
            .on_select(move |index, window, cx| {
                let mode = if index == 1 {
                    Mode::Preview
                } else {
                    Mode::Write
                };
                this.update(cx, |this, cx| this.set_mode(mode, window, cx))
                    .ok();
            });
        let body = match mode {
            Mode::Write => {
                let editor = div().child(self.editor.clone());
                // The saved replies picker takes the completion list's place while open.
                let popover = match self.replies.picker() {
                    Some(picker) => Some(
                        PopoverSurface::new()
                            .child(picker.clone())
                            .into_any_element(),
                    ),
                    None => self
                        .completing()
                        .then(|| self.render_completion(cx).into_any_element()),
                };
                PopoverAnchor::new(editor)
                    .popover(popover)
                    .into_any_element()
            }
            Mode::Preview if empty => div()
                .min_h(metrics::ROW_HEIGHT * 3.)
                .type_style(typography.md())
                .text_color(colors.text_tertiary)
                .child("Nothing to preview.")
                .into_any_element(),
            Mode::Preview => div()
                .id("composer-preview")
                .min_h(metrics::ROW_HEIGHT * 3.)
                .child(
                    MarkdownView::new("composer-preview-body", self.preview.clone())
                        .ligatures(ligatures(cx)),
                )
                .into_any_element(),
        };
        let mut buttons = div().flex().items_center().justify_end().gap_2();
        if self.suggestion.is_some() {
            buttons = buttons
                .child(
                    Button::new("composer-suggest", "Suggest change")
                        .ghost()
                        .icon(IconName::FileDiff)
                        .disabled(locked.is_some() || mode == Mode::Preview)
                        .tooltip("Suggest a change to these lines", None)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.insert_suggestion(window, cx);
                        })),
                )
                .child(div().flex_1());
        }
        if self.cancellable {
            buttons = buttons.child(
                Button::new("composer-cancel", "Cancel")
                    .ghost()
                    .tooltip("Cancel", Some("Esc".into()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerCancelled))),
            );
        }
        for (index, action) in self.actions.iter().enumerate() {
            let label = if empty {
                action.label.clone()
            } else {
                action.with_comment.clone()
            };
            buttons = buttons.child(
                Button::new(("composer-action", index), label)
                    .ghost()
                    .disabled(locked.is_some() || uploading || (self.actions_need_text && empty))
                    .on_click(cx.listener(move |this, _, _, cx| this.submit(Some(index), cx))),
            );
        }
        buttons = buttons.child(
            Button::new("composer-comment", self.primary.clone())
                .primary()
                .disabled(empty || locked.is_some() || uploading)
                .tooltip(self.primary.clone(), Some("Ctrl+Enter".into()))
                .on_click(cx.listener(|this, _, _, cx| this.submit(None, cx))),
        );
        let drop_target = self.drop_target(cx);
        div()
            .id("composer")
            .debug_selector(|| "composer".into())
            .key_context(context)
            .on_action(cx.listener(Self::on_submit))
            .when(self.cancellable, |composer| {
                composer.on_action(cx.listener(Self::on_cancel))
            })
            .on_action(cx.listener(Self::next_completion))
            .on_action(cx.listener(Self::previous_completion))
            .on_action(cx.listener(Self::accept_completion))
            .on_action(cx.listener(Self::dismiss_completion))
            .on_action(cx.listener(Self::on_bold))
            .on_action(cx.listener(Self::on_italic))
            .on_action(cx.listener(Self::on_link))
            .on_action(cx.listener(Self::on_code))
            .on_action(cx.listener(Self::on_continue_list))
            .on_action(cx.listener(Self::on_indent))
            .on_action(cx.listener(Self::on_outdent))
            .on_action(cx.listener(Self::on_insert_saved_reply))
            // Before the text area sees Ctrl+V: a pasted image is attached, text is its own.
            .capture_action(cx.listener(Self::on_paste))
            // Dropped files: taken by `drop_target`, the last child (see `attachments`).
            .can_drop(self.attachments.remember_drag())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(colors.hover_raised))
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(metrics::RADIUS_LG)
            // A card like the comments above it: filled, no outline.
            .bg(colors.bg_card)
            .child(tabs)
            .when_some(locked, |composer, reason| {
                composer.child(
                    div()
                        .debug_selector(|| "composer-locked".into())
                        .flex()
                        .items_center()
                        .gap_2()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(
                            Icon::new(IconName::Lock)
                                .size(metrics::ICON_SM)
                                .color(colors.icon_default),
                        )
                        .child(reason),
                )
            })
            .child(body)
            .when_some(upload_hint, |composer, hint| {
                composer.child(
                    div()
                        .debug_selector(|| "composer-upload-hint".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(hint),
                )
            })
            .child(buttons)
            .child(drop_target)
    }
}

/// Whether code draws ligatures (the appearance setting).
fn ligatures(cx: &App) -> bool {
    cx.try_global::<AppState>()
        .is_some_and(|state| state.settings.read(cx).settings().appearance.ligatures)
}
