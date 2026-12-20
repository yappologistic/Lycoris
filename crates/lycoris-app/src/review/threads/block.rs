//! [`ReviewThreadBlock`]: one review thread, drawn from its [`ReviewThreads`]: a header with the
//! file and line ("src/fetch.rs lines 38–40"), "Outdated" and "Resolved" marks and the fold
//! chevron; the end of the hunk it was written on; its comments (author, age, the Markdown body,
//! reactions, a more menu); then Reply and Resolve.
//!
//! The block is set into its host (a review card in the timeline, an annotation row in the
//! Files tab) on the sheet's colour, so it reads as inset. Element count is kept low (one
//! wrapper per comment, no spacer elements): a long bot review draws a hundred of these.
//!
//! # Open in editor
//!
//! The header ends in one small icon button that opens the thread's file in the editor, at
//! the thread's line. It acts only when the file on disk is the one under review
//! ([`EditorAccess`]): a listed repository is a clone of the pull request's repository
//! **and** has the pull request's head checked out. Otherwise the button is disabled and its
//! tooltip says which of the two is missing. Whether that holds is read from the
//! repositories' snapshots in memory, never from the disk.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, ElementId, Entity, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::BranchKind;
use lycoris_github::{Actor, ReviewThread, ThreadComment};
use lycoris_state::{RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, Icon, IconButton, IconButtonSize, PopoverAnchor,
    PopoverPlacement, StyledExt as _, syntax_color, syntax_weight,
};

use super::{PullHead, ReviewThreads, SuggestionState};
use crate::clock::Age;
use crate::conversation::{ReactionBar, bot};
use crate::conversation::{SnippetKind, SnippetLine};
use crate::markdown::MarkdownView;
use crate::pull_requests::context::remote_repo;

/// The login shown for a deleted account.
const GHOST: &str = "ghost";

/// The editor button's tooltip on a thread about a line, while it can act.
const OPEN_AT_LINE: &str = "Open in editor at this line";
/// The same on a thread about the whole file.
const OPEN_FILE: &str = "Open in editor";

/// Whether a review thread's file can be opened in the editor, and if not, why.
///
/// The editor shows the file on disk, so the answer is yes only when that file is the one
/// under review: a listed repository is a clone of the pull request's repository (or of the
/// fork its head lives in) and has the pull request's head checked out. "Checked out" means
/// one of:
///
/// - `HEAD` is the head commit the threads were read at (also a detached checkout of a
///   deleted fork's pull request);
/// - the current branch tracks the head branch on a remote that is the head repository
///   (whatever the local branch is called: a checkout may name it `pr-<number>-<branch>`);
/// - the current branch has the head branch's name and tracks nothing.
///
/// Local commits on top of the head do not count against it: that is the work the editor is
/// opened for. A branch of the same name that tracks something else (a fork's `main` under
/// review while the clone is on its own `main`) is not the head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAccess {
    /// The head is checked out: the file to open and, on a thread about a line, the line.
    Ready {
        /// The file in the clone's working folder.
        path: PathBuf,
        /// The thread's line (1-based); `None` on a thread about the whole file.
        line: Option<u32>,
    },
    /// No listed repository is a clone of the pull request's repository.
    NoClone,
    /// A clone is listed but is on something else.
    NotCheckedOut {
        /// The pull request's head branch, once the page has told the threads.
        branch: Option<String>,
    },
}

impl EditorAccess {
    /// Whether the editor button acts.
    pub fn is_ready(&self) -> bool {
        matches!(self, EditorAccess::Ready { .. })
    }

    /// The button's tooltip: what it does, or briefly why it cannot.
    pub fn tooltip(&self) -> SharedString {
        match self {
            EditorAccess::Ready { line: Some(_), .. } => OPEN_AT_LINE.into(),
            EditorAccess::Ready { line: None, .. } => OPEN_FILE.into(),
            EditorAccess::NoClone => "This repository isn't open here".into(),
            EditorAccess::NotCheckedOut {
                branch: Some(branch),
            } => format!("Check out {branch} to open this file").into(),
            EditorAccess::NotCheckedOut { branch: None } => {
                "Check out this pull request to open this file".into()
            }
        }
    }
}

impl ReviewThreads {
    /// Whether thread `id`'s file can be opened in the editor, read from memory
    /// ([`EditorAccess`]); `None` for a thread that is not known.
    pub fn editor_access(&self, id: &str, cx: &App) -> Option<EditorAccess> {
        let thread = self.thread(id)?;
        let head = self.head.as_ref();
        let mut candidates: Vec<Entity<RepositoryModel>> = Vec::new();
        candidates.extend(self.local.clone());
        if cx.has_global::<crate::AppState>() {
            candidates.extend(crate::cli::route::find_local_clone(&self.repo, cx));
            if let Some(head) = head {
                candidates.extend(crate::cli::route::find_local_clone(&head.repo, cx));
            }
        }
        if candidates.is_empty() {
            return Some(EditorAccess::NoClone);
        }
        let on_head = head.and_then(|head| {
            candidates.iter().find(|model| {
                model
                    .read(cx)
                    .snapshot()
                    .is_some_and(|snapshot| head_checked_out(snapshot, head))
            })
        });
        let Some(model) = on_head else {
            return Some(EditorAccess::NotCheckedOut {
                branch: head.map(|head| head.branch.clone()),
            });
        };
        // A path that would leave the repository names no file to open.
        let Some(relative) = crate::goto::url::repository_path(&thread.path) else {
            return Some(EditorAccess::NoClone);
        };
        let line = (!thread.on_file)
            .then(|| {
                thread
                    .shown_line()
                    .and_then(|line| u32::try_from(line).ok())
            })
            .flatten();
        Some(EditorAccess::Ready {
            path: model.read(cx).path().join(relative),
            line,
        })
    }
}

/// Whether `snapshot` has the pull request's `head` checked out ([`EditorAccess`]).
fn head_checked_out(snapshot: &RepoSnapshot, head: &PullHead) -> bool {
    if snapshot.head.oid() == Some(head.oid) {
        return true;
    }
    let Some(current) = snapshot.head.branch_name() else {
        return false;
    };
    let upstream = snapshot
        .branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name == current)
        .and_then(|branch| branch.upstream.as_ref());
    match upstream {
        Some(upstream) => snapshot.remotes.iter().any(|remote| {
            remote_repo(remote).is_some_and(|hosted| {
                hosted.host.eq_ignore_ascii_case(&head.repo.host)
                    && hosted.owner.eq_ignore_ascii_case(&head.repo.owner)
                    && hosted.name.eq_ignore_ascii_case(&head.repo.name)
            }) && upstream
                .name
                .strip_prefix(remote.name.as_slice())
                .and_then(|rest| rest.strip_prefix(b"/"))
                .is_some_and(|branch| branch == head.branch.as_bytes())
        }),
        None => current == head.branch.as_bytes(),
    }
}

/// One review thread. Build it in a render with [`ReviewThreadBlock::new`]; it reads the
/// thread from its [`ReviewThreads`] and sends what the user does there. A thread that is not
/// known (deleted meanwhile) draws nothing.
#[derive(IntoElement)]
pub struct ReviewThreadBlock {
    threads: Entity<ReviewThreads>,
    id: String,
    location: bool,
}

impl std::fmt::Debug for ReviewThreadBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewThreadBlock")
            .field("id", &self.id)
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

impl ReviewThreadBlock {
    /// Thread `id` of `threads`, with its file and line in the header (the timeline's form).
    pub fn new(threads: &Entity<ReviewThreads>, id: impl Into<String>) -> Self {
        Self {
            threads: threads.clone(),
            id: id.into(),
            location: true,
        }
    }

    /// Leaves the file name out of the header and the hunk out of the body: the Files tab
    /// draws the block under the very lines it is about.
    #[must_use]
    pub fn in_diff(mut self) -> Self {
        self.location = false;
        self
    }
}

impl RenderOnce for ReviewThreadBlock {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let threads = self.threads.read(cx);
        let Some(thread) = threads.thread(&self.id) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors;
        let folded = threads.is_folded(&self.id);
        let selector = format!("thread-{}", thread.id);
        let mut block = div()
            .id(ElementId::from(SharedString::from(selector.clone())))
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .rounded(metrics::RADIUS_MD)
            .bg(colors.bg_panel)
            .overflow_hidden()
            .child(self.header(thread, folded, cx));
        if folded {
            return block.into_any_element();
        }
        let threads = self.threads.read(cx);
        if self.location
            && let Some(lines) = threads
                .snippet(&thread.id)
                .filter(|lines| !lines.is_empty())
        {
            block = block.child(snippet(&thread.id, &lines, cx));
        }
        for comment in &thread.comments {
            block = block.child(self.comment(thread, comment, cx));
        }
        let missing = usize::try_from(thread.comment_count)
            .unwrap_or(usize::MAX)
            .saturating_sub(thread.comments.len());
        let typography = cx.theme().typography.clone();
        if missing > 0 {
            let url = thread
                .comments
                .last()
                .map_or_else(String::new, |comment| comment.url.clone());
            block = block.child(
                div()
                    .id("thread-more")
                    .px_2()
                    .pb_2()
                    .type_style(typography.sm())
                    .text_color(colors.accent_text)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
                    .child(format!("{missing} more replies on GitHub")),
            );
        }
        if let Some(error) = threads.error(&thread.id) {
            block = block.child(
                div()
                    .debug_selector(|| "thread-error".into())
                    .px_2()
                    .pb_2()
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error.clone()),
            );
        }
        block.child(self.footer(thread, cx)).into_any_element()
    }
}

impl ReviewThreadBlock {
    /// The header row: fold chevron, location, Outdated and Resolved marks.
    fn header(&self, thread: &ReviewThread, folded: bool, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let location = location(thread, self.location);
        let threads = self.threads.clone();
        let id = thread.id.clone();
        let chevron = if folded {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        div()
            .id("thread-header")
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(metrics::ROW_HEIGHT)
            .bg(colors.bg_inset)
            .cursor_pointer()
            .type_style(typography.code_sm())
            .text_color(colors.text_secondary)
            .on_click(move |_, _, cx| {
                threads.update(cx, |threads, cx| threads.toggle_folded(&id, cx));
            })
            .child(
                Icon::new(chevron)
                    .size(metrics::ICON_XS)
                    .color(colors.icon_default),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(typography.code_family.clone())
                    .child(location),
            )
            .when(thread.outdated, |row| {
                row.child(mark("Outdated", colors.warning, &typography))
            })
            .when(thread.resolved, |row| {
                let words = match &thread.resolved_by {
                    Some(login) if folded => format!("Resolved by {login}"),
                    _ => "Resolved".to_owned(),
                };
                row.child(mark(words, colors.text_tertiary, &typography))
            })
            .child(self.open_in_editor_control(thread, cx))
            .into_any_element()
    }

    /// The editor button at the end of the header (module docs): a small icon button whose
    /// tooltip names what it does, disabled with the reason as its tooltip while the pull
    /// request's head is not checked out in a listed repository.
    fn open_in_editor_control(&self, thread: &ReviewThread, cx: &App) -> AnyElement {
        let access = self
            .threads
            .read(cx)
            .editor_access(&thread.id, cx)
            .unwrap_or(EditorAccess::NoClone);
        let tooltip = access.tooltip();
        let id = SharedString::from(format!("thread-open-editor-{}", thread.id));
        let button = IconButton::new(id, IconName::ExternalLink)
            .size(IconButtonSize::Sm)
            .tooltip(tooltip, None);
        let button = match access {
            EditorAccess::Ready { path, line } => button.on_click(move |_, _, cx| {
                cx.stop_propagation();
                crate::integrations::open_in_editor(&path, line, cx).detach();
            }),
            EditorAccess::NoClone | EditorAccess::NotCheckedOut { .. } => button.disabled(true),
        };
        // A press on the button, enabled or not, is not a press on the header (which folds).
        div()
            .flex_none()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button)
            .into_any_element()
    }

    /// One comment: author line with the more menu, body, reactions; a hidden comment is
    /// one muted line with its reason.
    fn comment(&self, thread: &ReviewThread, comment: &ThreadComment, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let threads = self.threads.read(cx);
        let login = comment
            .author
            .as_ref()
            .map_or(GHOST, |actor| actor.login.as_str())
            .to_owned();
        let selector = format!("thread-comment-{}", comment.id);
        if let Some(reason) = &comment.minimized {
            return div()
                .id(ElementId::from(SharedString::from(selector.clone())))
                .debug_selector(move || selector)
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(metrics::ROW_HEIGHT)
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(hidden_words(&login, reason)),
                )
                .child(self.more_menu(comment))
                .into_any_element();
        }
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(avatar(comment.author.as_ref()))
            .child(
                div()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_primary)
                    .child(login),
            )
            .children(bot::chip("thread-comment", comment.author.as_ref()))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .gap_1()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .whitespace_nowrap()
                    .child(Age::sentence("comment-age", comment.created_at))
                    .when(comment.edited, |line| line.child("· edited")),
            )
            .child(self.more_menu(comment));
        let body = match threads.rendered(&comment.id) {
            Some(rendered) => {
                MarkdownView::new(SharedString::from(format!("md-{}", comment.id)), rendered)
                    .ligatures(ReviewThreads::ligatures(cx))
                    .into_any_element()
            }
            None => div().into_any_element(),
        };
        let confirming = threads.confirming_delete() == Some(comment.id.as_str());
        div()
            .id(ElementId::from(SharedString::from(selector.clone())))
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .child(header)
            .child(body)
            .children(
                threads
                    .suggestion_state(&comment.id)
                    .map(|state| self.apply_button(&comment.id, state)),
            )
            .children(self.reactions(thread, comment, cx))
            .when(confirming, |column| column.child(self.delete_question(cx)))
            .into_any_element()
    }

    /// "Apply suggestion" under a comment with a suggestion that applies; "Applying…" and
    /// "Applied" once pressed.
    fn apply_button(&self, comment: &str, state: SuggestionState) -> AnyElement {
        let threads = self.threads.clone();
        let id = comment.to_owned();
        let label = match state {
            SuggestionState::Ready => "Apply suggestion",
            SuggestionState::Applying => "Applying…",
            SuggestionState::Applied => "Applied",
        };
        div()
            .flex()
            .child(
                Button::new(SharedString::from(format!("thread-apply-{comment}")), label)
                    .size(ButtonSize::Sm)
                    .disabled(state != SuggestionState::Ready)
                    .on_click(move |_, _, cx| {
                        threads.update(cx, |threads, cx| threads.apply_suggestion(&id, cx));
                    }),
            )
            .into_any_element()
    }

    /// "Delete this comment?" with Cancel and Delete, shown once the user picked Delete.
    fn delete_question(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let (cancel, confirm) = (self.threads.clone(), self.threads.clone());
        div()
            .debug_selector(|| "thread-delete-question".into())
            .flex()
            .items_center()
            .gap_2()
            .pt_1()
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .child(div().flex_1().child("Delete this comment?"))
            .child(
                Button::new("thread-delete-cancel", "Cancel")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, |threads, cx| threads.answer_delete(false, cx));
                    }),
            )
            .child(
                Button::new("thread-delete-confirm", "Delete")
                    .danger()
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| {
                        confirm.update(cx, |threads, cx| threads.answer_delete(true, cx));
                    }),
            )
            .into_any_element()
    }

    /// The comment's reactions row, or `None` when it would be empty.
    fn reactions(
        &self,
        thread: &ReviewThread,
        comment: &ThreadComment,
        cx: &App,
    ) -> Option<AnyElement> {
        let threads = self.threads.read(cx);
        let (toggle, picker) = (self.threads.clone(), self.threads.clone());
        let (thread_id, comment_id) = (thread.id.clone(), comment.id.clone());
        let on_toggle = std::rc::Rc::new(move |content, add, _: &mut Window, cx: &mut App| {
            toggle.update(cx, |threads, cx| {
                threads.react(&thread_id, &comment_id, content, add, cx);
            });
        });
        let picker_comment = comment.id.clone();
        let on_picker = std::rc::Rc::new(move |open: bool, _: &mut Window, cx: &mut App| {
            let comment = open.then(|| picker_comment.clone());
            picker.update(cx, |threads, cx| threads.set_reaction_picker(comment, cx));
        });
        let bar = ReactionBar::new(
            SharedString::from(format!("reactions-{}", comment.id)),
            comment.reactions.clone(),
            comment.viewer_can_react,
            on_toggle,
            on_picker,
        )
        .picker_open(threads.reaction_picker.as_deref() == Some(comment.id.as_str()));
        (!bar.is_empty()).then(|| bar.into_any_element())
    }

    /// The comment's more button and, while open, its menu.
    fn more_menu(&self, comment: &ThreadComment) -> AnyElement {
        let threads = self.threads.clone();
        let id = comment.id.clone();
        let trigger = IconButton::new(
            SharedString::from(format!("thread-more-{}", comment.id)),
            IconName::Ellipsis,
        )
        .size(IconButtonSize::Sm)
        .tooltip("More", None)
        .on_click(move |_, window, cx| {
            threads.update(cx, |threads, cx| threads.open_menu(&id, window, cx));
        });
        MenuSlot {
            threads: self.threads.clone(),
            comment: comment.id.clone(),
            trigger: trigger.into_any_element(),
        }
        .into_any_element()
    }

    /// Reply (or the open reply field) and Resolve or Unresolve.
    fn footer(&self, thread: &ReviewThread, cx: &App) -> AnyElement {
        let threads = self.threads.read(cx);
        let reply = threads.reply(&thread.id);
        let can_reply = thread.viewer_can_reply && threads.reply_field.is_some();
        let resolve = if thread.resolved {
            thread.viewer_can_unresolve.then_some((
                "thread-unresolve",
                "Unresolve conversation",
                false,
            ))
        } else {
            thread
                .viewer_can_resolve
                .then_some(("thread-resolve", "Resolve conversation", true))
        };
        if reply.is_none() && !can_reply && resolve.is_none() {
            return div().into_any_element();
        }
        let colors = cx.theme().colors;
        let id = thread.id.clone();
        let opener = self.threads.clone();
        let resolver = self.threads.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_t_1()
            .border_color(colors.border_subtle)
            .children(reply)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(can_reply && threads.reply(&thread.id).is_none(), |row| {
                        let id = id.clone();
                        row.child(
                            Button::new("thread-reply", "Reply")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(move |_, window, cx| {
                                    opener.update(cx, |threads, cx| {
                                        threads.open_reply(&id, window, cx);
                                    });
                                }),
                        )
                    })
                    .when_some(resolve, |row, (element, label, resolve)| {
                        row.child(
                            Button::new(element, label)
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(move |_, _, cx| {
                                    resolver.update(cx, |threads, cx| {
                                        threads.set_resolved(&id, resolve, cx);
                                    });
                                }),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// The one line a hidden comment collapses to: who wrote it and why it was hidden
/// (`reason` as [`ThreadComment::minimized`] keeps it, lower case).
fn hidden_words(login: &str, reason: &str) -> String {
    format!(
        "{login}'s comment was hidden as {}",
        reason.replace(['_', '-'], " ")
    )
}

/// The more button anchored to its open menu, read from the threads when drawn.
#[derive(IntoElement)]
struct MenuSlot {
    threads: Entity<ReviewThreads>,
    comment: String,
    trigger: AnyElement,
}

impl RenderOnce for MenuSlot {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let menu = self.threads.read(cx).menu_of(&self.comment);
        PopoverAnchor::new(self.trigger)
            .placement(PopoverPlacement::BelowEnd)
            .popover(menu)
    }
}

/// The header's location: "path line 12", "path lines 38–40", or the line alone in the diff.
fn location(thread: &ReviewThread, with_path: bool) -> String {
    let lines = match (thread.shown_start_line(), thread.shown_line()) {
        _ if thread.on_file => None,
        (Some(start), Some(end)) if start != end => Some(format!("lines {start}–{end}")),
        (_, Some(line)) => Some(format!("line {line}")),
        (_, None) => None,
    };
    match (with_path, lines) {
        (true, Some(lines)) => format!("{} {lines}", thread.path),
        (true, None) => thread.path.clone(),
        (false, Some(lines)) => capitalised(&lines),
        (false, None) => "File".to_owned(),
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A small coloured word in the header ("Outdated", "Resolved").
fn mark(
    words: impl Into<SharedString>,
    color: gpui::Hsla,
    typography: &lycoris_theme::Typography,
) -> AnyElement {
    div()
        .flex_none()
        .font_family(typography.ui_family.clone())
        .type_style(typography.xs())
        .text_color(color)
        .child(words.into())
        .into_any_element()
}

/// The end of the thread's hunk, coloured as the diff view colours code.
fn snippet(id: &str, lines: &[SnippetLine], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (colors, typography) = (theme.colors, theme.typography.clone());
    div()
        .id(SharedString::from(format!("thread-snippet-{id}")))
        .max_h(metrics::REVIEW_SNIPPET_MAX_HEIGHT)
        .overflow_x_scroll()
        .font_family(typography.code_family.clone())
        .type_style(typography.code_sm())
        .children(lines.iter().map(|line| snippet_line(line, &colors)))
        .into_any_element()
}

/// One line of the hunk: the diff's fill for added, removed and header lines, the file's
/// syntax colours over it.
fn snippet_line(line: &SnippetLine, colors: &Colors) -> AnyElement {
    let (fill, text) = match line.kind {
        SnippetKind::Added => (Some(colors.diff_add_bg), colors.syn_text),
        SnippetKind::Removed => (Some(colors.diff_del_bg), colors.syn_text),
        SnippetKind::Header => (Some(colors.diff_hunk_bg), colors.diff_hunk_text),
        SnippetKind::Context => (None, colors.syn_text),
        SnippetKind::Marker => (None, colors.text_tertiary),
    };
    let highlights = line.syntax.iter().map(|span| {
        let style = HighlightStyle {
            color: Some(syntax_color(span.class, colors)),
            font_weight: Some(syntax_weight(span.class)),
            ..HighlightStyle::default()
        };
        (span.range.clone(), style)
    });
    div()
        .px_2()
        .whitespace_nowrap()
        .text_color(text)
        .when_some(fill, gpui::Styled::bg)
        .child(StyledText::new(line.text.clone()).with_highlights(highlights))
        .into_any_element()
}

fn avatar(actor: Option<&Actor>) -> AnyElement {
    match actor {
        Some(actor) if !actor.avatar_url.is_empty() => Avatar::new(actor.login.clone())
            .image(SharedString::from(actor.avatar_url.clone()))
            .size(AvatarSize::Xs)
            .into_any_element(),
        Some(actor) => Avatar::new(actor.login.clone())
            .size(AvatarSize::Xs)
            .into_any_element(),
        None => Avatar::new(GHOST).size(AvatarSize::Xs).into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(start: Option<u64>, line: Option<u64>, original: Option<u64>) -> ReviewThread {
        ReviewThread {
            id: "T".into(),
            path: "src/fetch.rs".into(),
            line,
            original_line: original,
            start_line: start.filter(|_| line.is_some()),
            original_start_line: start,
            side: lycoris_github::DiffSide::Right,
            start_side: None,
            resolved: false,
            resolved_by: None,
            outdated: line.is_none(),
            on_file: false,
            viewer_can_resolve: true,
            viewer_can_unresolve: false,
            viewer_can_reply: true,
            comments: Vec::new(),
            comment_count: 0,
        }
    }

    #[test]
    fn locations_name_the_line_or_the_range_an_outdated_thread_was_written_on() {
        assert_eq!(
            location(&thread(None, Some(12), Some(10)), true),
            "src/fetch.rs line 12"
        );
        assert_eq!(
            location(&thread(Some(38), None, Some(40)), true),
            "src/fetch.rs lines 38–40",
            "an outdated thread shows its original lines"
        );
        assert_eq!(location(&thread(None, Some(3), None), false), "Line 3");
    }

    #[test]
    fn a_hidden_comment_reads_as_who_wrote_it_and_why_it_was_hidden() {
        assert_eq!(
            hidden_words("spammer", "spam"),
            "spammer's comment was hidden as spam"
        );
        assert_eq!(
            hidden_words("hubot", "off-topic"),
            "hubot's comment was hidden as off topic"
        );
    }
}
