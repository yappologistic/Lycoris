//! Drawing the timeline's rows: every row has the timeline axis on the left (an
//! avatar for cards, a 16 px icon for event lines, on a hairline running through the
//! conversation) and its content on the right. Rows fill the timeline's width; the screen
//! bounds it (`metrics::CONVERSATION_PAGE_MAX_WIDTH`, less the metadata column) and gives
//! the side padding, so rows line up with the screen's header.
//!
//! - Cards (the description, comments, reviews) are bubbles with radius 8: author, time,
//!   "edited", a more menu; the Markdown body; the reactions row.
//! - Event lines are 28 px, `type.sm` in `text.tertiary` with names in `text.primary`.
//! - Pushed commits are a line and one compact row per commit with its checks dot.
//! - A review's inline comments draw as their review threads once those are ready
//!   ([`ReviewThreadBlock`], each thread once per card), else as plain comments.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Div, ElementId, Entity, Font, HighlightStyle,
    Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled, StyledText, Window, canvas, div, font,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{
    Actor, Comment, Event, HideReason, PushedCommit, Review, ReviewComment, ReviewState,
    RollupState, TimelineItem,
};
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};
use lycoris_ui::github::{CiDot, CiState, LabelChip};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, HoverFill as _, Icon, IconButton, IconButtonSize, Menu,
    MenuEntry, PopoverAnchor, PopoverPlacement, StyledExt as _, Tooltip, syntax_color,
    syntax_weight,
};

use super::{EditTarget, Timeline, TimelineEvent};
use crate::clock::Age;
use crate::conversation::reactions::ReactionBar;
use crate::conversation::rows::{self, Part, Phrase, Row, condensed, phrase, short_oid};
use crate::conversation::snippet::{SnippetKind, SnippetLine};
use crate::conversation::{bot, edits};
use crate::markdown::MarkdownView;
use crate::review::ReviewThreadBlock;

/// The most lines of a review comment's diff hunk shown above it (GitHub shows the commented
/// line and up to three before it; the design asks for six lines of context).
pub(super) const SNIPPET_LINES: usize = 7;

/// One line of a review comment's diff snippet: the diff's fill for added, removed and
/// header lines, the file's syntax colours over it (as the diff view draws code). Its shaped
/// line is kept across frames under `key` ([`super::shaped`]).
fn snippet_line(
    key: (&str, usize),
    line: &SnippetLine,
    (code, size): (&Font, Pixels),
    colors: &Colors,
) -> AnyElement {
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
    let weights = line
        .syntax
        .iter()
        .map(|span| (span.range.clone(), syntax_weight(span.class)));
    let runs = super::glyphs::weighted_runs(line.text.len(), code, weights);
    super::glyphs::note_glyphs(&line.text, size, &runs);
    let text_element = StyledText::new(line.text.clone()).with_highlights(highlights);
    super::keep_shaped(key, text_element.layout(), line.text.len());
    div()
        .px_2()
        .whitespace_nowrap()
        .text_color(text)
        .when_some(fill, Styled::bg)
        .child(text_element)
        .into_any_element()
}

/// `text` as a text element in the inherited style whose shaped line is kept across frames
/// under `key` ([`super::shaped`]): the words of a card's header, which are not Markdown.
fn kept_text(key: impl std::hash::Hash, text: impl Into<SharedString>) -> StyledText {
    let text = text.into();
    let element = StyledText::new(text.clone());
    super::keep_shaped(key, element.layout(), text.len());
    element
}

/// How one review comment draws in its review's card.
enum ThreadSlot {
    /// As this thread.
    Block(String),
    /// Not at all: the threads' filter hides its thread.
    Filtered,
    /// As a plain comment (no threads, or its thread is not ready yet).
    Plain,
}

/// The login shown for a deleted account.
const GHOST: &str = "ghost";

impl Timeline {
    /// Row `index` of the list, drawn by the list: a timeline row, or the footer after the
    /// last one.
    pub(super) fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        if index < self.shown_rows.len() {
            self.rows_drawn += 1;
            self.lookahead.note_drawn(index);
        }
        self.row_element(index, window, cx)
    }

    /// The element of row `index`: a timeline row, or the footer after the last one.
    pub(super) fn row_element(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(row) = self.shown_rows.get(index).cloned() else {
            return match &self.footer {
                Some(footer) => div()
                    .id("timeline-footer")
                    .debug_selector(|| "timeline-footer".into())
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .pt_4()
                    .pb_6()
                    .relative()
                    // Measured for `reveal_composer` (`reveal`): the row's top, then the
                    // footer's bottom (the composer's).
                    .child(self.footer_extent.row_watcher())
                    .child(
                        div()
                            .relative()
                            .child(footer.clone())
                            .child(self.footer_extent.footer_watcher(cx.entity_id())),
                    )
                    .children(self.footer_below.clone())
                    .into_any_element(),
                None => div().into_any_element(),
            };
        };
        // A shared handle, so the cards borrow their item while drawing (no copy per frame).
        let items = self.items.clone();
        let content = match row {
            Row::Description => self.description_card(window, cx),
            Row::Comment(item) => match items.get(item) {
                Some(TimelineItem::Comment(comment)) => self.comment_card(comment, window, cx),
                _ => div(),
            },
            Row::Review(item) => match items.get(item) {
                Some(TimelineItem::Review(review)) => self.review_card(review, cx),
                _ => div(),
            },
            Row::Commits(items) => self.commits_row(&items, cx),
            Row::Event(item) => self.event_row(item, cx),
            Row::Condensed(items) => self.condensed_row(&items, cx),
            Row::Collapsed { run, hidden } => Self::collapsed_row(run, hidden, cx),
        };
        // The row's id scopes its children's ids (every row has an "event-age"); the content
        // is the row's only child, with no wrapper of its own.
        div()
            .id(("timeline-row", index))
            .debug_selector(move || format!("timeline-row-{index}"))
            .w_full()
            .child(content.debug_selector(move || format!("timeline-content-{index}")))
            .into_any_element()
    }

    fn description_card(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        match self.description.clone() {
            Some(description) => self.card(&description, EditTarget::Description, true, window, cx),
            None => div(),
        }
    }

    fn comment_card(
        &mut self,
        comment: &Comment,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let target = comment.database_id.map(EditTarget::Comment);
        match target {
            Some(target) => self.card(comment, target, false, window, cx),
            // Only a pending comment has no REST id; it cannot be edited yet.
            None => self.card(comment, EditTarget::Description, false, window, cx),
        }
    }

    /// A comment or the description as a card. `opening` marks the description ("opened
    /// this").
    fn card(
        &mut self,
        comment: &Comment,
        target: EditTarget,
        opening: bool,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let pending = is_pending_comment(comment);
        let editable =
            comment.viewer_can_update && !pending && (opening || comment.database_id.is_some());
        let editing = self
            .editing
            .as_ref()
            .filter(|editing| editable && editing.target == target)
            .map(|editing| editing.editor.clone());
        let author = comment.author.clone();
        let login = author
            .as_ref()
            .map_or(GHOST, |actor| actor.login.as_str())
            .to_owned();

        if let Some(reason) = &comment.minimized {
            return axis(
                avatar(author.as_ref(), cx),
                div()
                    .h(cx.theme().list_row_height())
                    .flex()
                    .items_center()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(format!(
                        "{login}'s comment was hidden as {}",
                        reason.to_lowercase()
                    )),
                &colors,
            );
        }

        let mut header = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(kept_text(("login", &comment.id), login)),
            )
            .children(bot::chip("comment", author.as_ref()))
            .child(
                div()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .whitespace_nowrap()
                    .flex()
                    .gap_1()
                    // The last text of the line takes the rest of it, pushing the more menu
                    // to the end (no spacer element).
                    .when(!comment.edited, Styled::flex_1)
                    .map(|line| {
                        let at = Age::sentence("comment-age", comment.created_at);
                        if opening {
                            line.child(kept_text(("opened", &comment.id), "opened this")).child(at)
                        } else if pending {
                            line.child("Sending…")
                        } else {
                            line.child(at)
                        }
                    }),
            )
            .when(comment.edited, |header| {
                header.child(
                    div()
                        .flex_1()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(self.edited_marker(comment, cx)),
                )
            });
        if !pending {
            header = header.child(self.more_menu(comment, target, editable, cx));
        }

        let body: AnyElement = match editing {
            Some(editor) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(editor)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-edit", "Cancel")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_editing(cx))),
                        )
                        .child(
                            Button::new("save-edit", "Save")
                                .primary()
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _, _, cx| this.save_editing(cx))),
                        ),
                )
                .into_any_element(),
            None => self.markdown_body(&comment.id, &comment.body, editable.then_some(target), cx),
        };

        let subject = comment.id.clone();
        let reactions = self.reaction_bar(
            &subject,
            comment.reactions.clone(),
            comment.viewer_can_react && !pending,
            cx,
        );
        let card = div()
            .id(ElementId::from(SharedString::from(format!(
                "card-{}",
                comment.id
            ))))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .my_2()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .when(pending, |card| card.opacity(0.6))
            .child(header)
            .child(body)
            .when_some(reactions, gpui::ParentElement::child)
            .when(
                self.confirming_delete
                    .as_ref()
                    .is_some_and(|(node, _)| *node == comment.id),
                |card| card.child(Self::delete_question(cx)),
            );
        axis(avatar(author.as_ref(), cx), card, &colors)
    }

    /// "Delete this comment?" with Cancel and Delete, under the card once Delete was picked.
    fn delete_question(cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        div()
            .debug_selector(|| "comment-delete-question".into())
            .flex()
            .items_center()
            .gap_2()
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .child(div().flex_1().child("Delete this comment?"))
            .child(
                Button::new("comment-delete-cancel", "Cancel")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.answer_delete(false, cx))),
            )
            .child(
                Button::new("comment-delete-confirm", "Delete")
                    .danger()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.answer_delete(true, cx))),
            )
            .into_any_element()
    }

    /// The comment more menu that is open, if any (tests drive it from the keyboard).
    pub fn open_menu_view(&self) -> Option<&Entity<Menu>> {
        self.menu.as_ref().map(|(_, menu, _)| menu)
    }

    /// Asks "Delete this comment?" in comment `node`'s card (REST id `id`).
    fn ask_delete(&mut self, node: String, id: u64, cx: &mut Context<'_, Self>) {
        self.confirming_delete = Some((node, id));
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    /// Answers the delete question: `confirm` asks the screen to delete the comment (it
    /// leaves at once and comes back if GitHub refuses); Cancel only closes the question.
    pub(crate) fn answer_delete(&mut self, confirm: bool, cx: &mut Context<'_, Self>) {
        let Some((_, id)) = self.confirming_delete.take() else {
            return;
        };
        if confirm {
            cx.emit(TimelineEvent::DeleteComment { id });
        }
        self.lookahead.forget();
        self.list.remeasure();
        cx.notify();
    }

    /// Opens the reasons to hide comment `node` with, where its more menu was.
    fn open_hide_menu(&mut self, node: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let this = cx.weak_entity();
        let menu = Menu::build(window, cx, |menu| {
            HideReason::ALL.into_iter().fold(menu, |menu, reason| {
                let (this, node) = (this.clone(), node.clone());
                menu.entry(MenuEntry::new(reason.label(), move |_, cx| {
                    this.update(cx, |_, cx| {
                        cx.emit(TimelineEvent::HideComment {
                            node: node.clone(),
                            reason,
                        });
                    })
                    .ok();
                }))
            })
        });
        let subscription = cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((node, menu, subscription));
        cx.notify();
    }

    /// A body's Markdown, or nothing while it is parsed (it lands within milliseconds).
    fn markdown_body(
        &self,
        id: &str,
        body: &str,
        toggles: Option<EditTarget>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        if body.trim().is_empty() {
            return div()
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_tertiary)
                .child("No description provided.")
                .into_any_element();
        }
        let Some(rendered) = self.rendered(id) else {
            return div().into_any_element();
        };
        let view = MarkdownView::new(SharedString::from(format!("md-{id}")), rendered)
            .marks(self.find_marks())
            .ligatures(Self::ligatures(cx));
        match toggles {
            Some(target) => {
                let this = cx.weak_entity();
                view.on_toggle_task(move |offset, _, cx| {
                    this.update(cx, |this, cx| this.toggle_task(target, offset, cx))
                        .ok();
                })
                .into_any_element()
            }
            None => view.into_any_element(),
        }
    }

    /// The reactions row of `subject`, or `None` when it would be empty.
    fn reaction_bar(
        &self,
        subject: &str,
        reactions: Vec<lycoris_github::Reaction>,
        can_react: bool,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let this = cx.weak_entity();
        let toggle_subject = subject.to_owned();
        let on_toggle = std::rc::Rc::new(move |content, add, _: &mut Window, cx: &mut App| {
            let subject = toggle_subject.clone();
            this.update(cx, |_, cx| {
                cx.emit(TimelineEvent::React {
                    subject,
                    content,
                    add,
                });
            })
            .ok();
        });
        let this = cx.weak_entity();
        let picker_subject = subject.to_owned();
        let on_picker = std::rc::Rc::new(move |open: bool, _: &mut Window, cx: &mut App| {
            let subject = open.then(|| picker_subject.clone());
            this.update(cx, |this, cx| this.set_reaction_picker(subject, cx))
                .ok();
        });
        let bar = ReactionBar::new(
            SharedString::from(format!("reactions-{subject}")),
            reactions,
            can_react,
            on_toggle,
            on_picker,
        )
        .picker_open(self.reaction_picker.as_deref() == Some(subject));
        (!bar.is_empty()).then(|| bar.into_any_element())
    }

    /// The card's more button and its menu: Edit, Quote reply, Copy link, Open on GitHub,
    /// then Hide (for someone who may edit others' comments, so a maintainer) and Delete
    /// (the viewer's own comment).
    /// "edited", a button opening the comment's edit history (`conversation::edits`).
    fn edited_marker(&self, comment: &Comment, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let id = comment.id.clone();
        let body = comment.body.clone();
        let open = self.edit_history.as_deref() == Some(id.as_str());
        let popover = open.then(|| {
            let history = edits::history(&self.repo, &id, &body, cx);
            div()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.edit_history = None;
                    cx.notify();
                }))
                .child(edits::popover(&id, &history, cx))
        });
        let trigger = div()
            .id(SharedString::from(format!("edited-{id}")))
            .debug_selector({
                let id = id.clone();
                move || format!("edited-{id}")
            })
            .cursor_pointer()
            .rounded(metrics::RADIUS_SM)
            .hover(|marker| marker.text_color(colors.text_secondary))
            .when(open, |marker| marker.text_color(colors.text_secondary))
            .tooltip(Tooltip::builder("Show edit history", None))
            .child(kept_text(("edited", &comment.id), "edited"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_edit_history(&id, cx);
            }));
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowStart)
            .popover(popover)
            .into_any_element()
    }

    fn more_menu(
        &self,
        comment: &Comment,
        target: EditTarget,
        editable: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let id = comment.id.clone();
        let url = comment.url.clone();
        let body = comment.body.clone();
        let can_quote = self.quote_target().is_some();
        let can_hide =
            comment.minimized.is_none() && comment.viewer_can_update && !comment.viewer_did_author;
        let deletable = match target {
            EditTarget::Comment(rest_id) if comment.viewer_did_author => Some(rest_id),
            EditTarget::Comment(_) | EditTarget::Description => None,
        };
        let open_menu = self
            .menu
            .as_ref()
            .filter(|(subject, _, _)| *subject == id)
            .map(|(_, menu, _)| menu.clone());
        let trigger = IconButton::new(SharedString::from(format!("more-{id}")), IconName::Ellipsis)
            .size(IconButtonSize::Sm)
            .tooltip("More", None)
            .on_click(cx.listener(move |this, _, window, cx| {
                let edit_entity = cx.weak_entity();
                let quote_entity = cx.weak_entity();
                let hide_entity = cx.weak_entity();
                let delete_entity = cx.weak_entity();
                let (hide_id, delete_id) = (id.clone(), id.clone());
                let body = body.clone();
                let link = url.clone();
                let open = url.clone();
                let menu = Menu::build(window, cx, |menu| {
                    let menu = if editable {
                        menu.entry(MenuEntry::new("Edit", move |window, cx| {
                            edit_entity
                                .update(cx, |this, cx| this.start_editing(target, window, cx))
                                .ok();
                        }))
                    } else {
                        menu
                    };
                    let menu = if can_quote {
                        menu.entry(MenuEntry::new("Quote reply", move |window, cx| {
                            quote_entity
                                .update(cx, |this, cx| this.quote_reply(&body, window, cx))
                                .ok();
                        }))
                    } else {
                        menu
                    };
                    let menu = menu
                        .entry(
                            MenuEntry::new("Copy link", move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                            })
                            .disabled(url.is_empty()),
                        )
                        .entry(
                            MenuEntry::new("Open on GitHub", move |_, cx| {
                                crate::github_status::open_web(&open, cx);
                            })
                            .disabled(url.is_empty()),
                        );
                    let menu = if can_hide {
                        menu.entry(MenuEntry::new("Hide…", move |window, cx| {
                            let node = hide_id.clone();
                            hide_entity
                                .update(cx, |this, cx| this.open_hide_menu(node, window, cx))
                                .ok();
                        }))
                    } else {
                        menu
                    };
                    match deletable {
                        Some(rest_id) => menu.separator().entry(
                            MenuEntry::new("Delete", move |_, cx| {
                                let node = delete_id.clone();
                                delete_entity
                                    .update(cx, |this, cx| this.ask_delete(node, rest_id, cx))
                                    .ok();
                            })
                            .destructive(),
                        ),
                        None => menu,
                    }
                });
                let subscription = cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
                    this.menu = None;
                    cx.notify();
                });
                this.menu = Some((id.clone(), menu, subscription));
                cx.notify();
            }));
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowEnd)
            .popover(open_menu)
            .into_any_element()
    }

    fn review_card(&mut self, review: &Review, cx: &mut Context<'_, Self>) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let mut card = div()
            .id(ElementId::from(SharedString::from(format!(
                "card-{}",
                review.id
            ))))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .my_2()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .child(self.review_header(review, cx));
        if !review.body.trim().is_empty() {
            card = card.child(self.markdown_body(&review.id, &review.body, None, cx));
        }
        let mut drawn_threads = HashSet::new();
        for comment in &review.comments {
            match self.thread_slot(&comment.id, cx) {
                // A thread draws once per card, at its first comment in the review.
                ThreadSlot::Block(thread) if !drawn_threads.insert(thread.clone()) => {}
                ThreadSlot::Block(thread) => card = card.child(self.thread_block(thread)),
                ThreadSlot::Filtered => {}
                ThreadSlot::Plain => card = card.child(self.review_comment(comment, cx)),
            }
        }
        let hidden = usize::try_from(review.comment_count)
            .unwrap_or(usize::MAX)
            .saturating_sub(review.comments.len());
        // The engine pages every inline comment in; there are fewer than the count only when
        // GitHub could not list them all, and then the rest are one click away on its page.
        if hidden > 0 {
            let url = review.url.clone();
            let selector = format!("review-more-{}", review.id);
            card = card.child(
                div()
                    .id(ElementId::from(SharedString::from(selector.clone())))
                    .debug_selector(move || selector)
                    .type_style(typography.sm())
                    .text_color(colors.accent_text)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
                    .child(format!("{hidden} more on GitHub")),
            );
        }
        if let Some(reactions) = self.reaction_bar(&review.id, review.reactions.clone(), true, cx) {
            card = card.child(reactions);
        }
        axis(avatar(review.author.as_ref(), cx), card, &colors)
    }

    /// A review's header line: its state icon, the reviewer, what they did and when; for a
    /// viewer who may dismiss it (an approval or a change request, with write access), a
    /// more menu at the end.
    fn review_header(&self, review: &Review, cx: &mut Context<'_, Self>) -> Div {
        let line = Self::review_line(review, cx);
        let dismissable = self.dismissals == super::Dismissals::Offered
            && matches!(
                review.state,
                ReviewState::Approved | ReviewState::ChangesRequested
            );
        if !dismissable {
            return line;
        }
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(line.flex_1().min_w_0())
            .child(self.review_menu(review, cx))
    }

    /// The review's more button and its menu: Dismiss review…, Copy link, Open on GitHub.
    fn review_menu(&self, review: &Review, cx: &mut Context<'_, Self>) -> AnyElement {
        let id = review.id.clone();
        let url = review.url.clone();
        let state = review.state;
        let login = review
            .author
            .as_ref()
            .map_or(GHOST, |actor| actor.login.as_str())
            .to_owned();
        let open_menu = self
            .menu
            .as_ref()
            .filter(|(subject, _, _)| *subject == id)
            .map(|(_, menu, _)| menu.clone());
        let trigger = IconButton::new(SharedString::from(format!("more-{id}")), IconName::Ellipsis)
            .size(IconButtonSize::Sm)
            .tooltip("More", None)
            .on_click(cx.listener(move |this, _, window, cx| {
                let timeline = cx.weak_entity();
                let (review, login) = (id.clone(), login.clone());
                let (link, open) = (url.clone(), url.clone());
                let menu = Menu::build(window, cx, |menu| {
                    menu.entry(MenuEntry::new("Dismiss review…", move |window, cx| {
                        crate::conversation::dismiss::open(
                            timeline.clone(),
                            review.clone(),
                            login.clone(),
                            state,
                            window,
                            cx,
                        );
                    }))
                    .separator()
                    .entry(
                        MenuEntry::new("Copy link", move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                        })
                        .disabled(url.is_empty()),
                    )
                    .entry(
                        MenuEntry::new("Open on GitHub", move |_, cx| {
                            crate::github_status::open_web(&open, cx);
                        })
                        .disabled(url.is_empty()),
                    )
                });
                let subscription = cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
                    this.menu = None;
                    cx.notify();
                });
                this.menu = Some((id.clone(), menu, subscription));
                cx.notify();
            }));
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowEnd)
            .popover(open_menu)
            .into_any_element()
    }

    /// The header's text: the state icon, the reviewer, what they did and when.
    fn review_line(review: &Review, cx: &App) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let (icon, words) = rows::review_state(review.state);
        let tone = review_color(review.state, &colors);
        let login = review
            .author
            .as_ref()
            .map_or(GHOST, |actor| actor.login.as_str())
            .to_owned();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .child(Icon::new(icon).size(metrics::ICON_MD).color(tone))
            .child(
                div()
                    .text_color(colors.text_primary)
                    .type_style(typography.sm_medium())
                    .child(kept_text(("login", &review.id), login)),
            )
            .children(bot::chip("review", review.author.as_ref()))
            .child(kept_text(("state", &review.id), words))
            .child(
                div()
                    .text_color(colors.text_tertiary)
                    .child(Age::sentence("review-age", review.at)),
            )
    }

    /// Piece `part` of row `index` for laying out ahead (`lookahead`), or `None` past its
    /// last piece. A review comes in pieces, one per frame at most: its header, its body,
    /// then each inline comment (a bot review can hold a hundred, too much for one frame);
    /// any other row is one piece, the whole row. A piece drawing nothing is an empty
    /// element (a filtered thread, a thread already drawn at an earlier comment).
    pub(super) fn row_part(
        &mut self,
        index: usize,
        part: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let items = self.items.clone();
        let review = match self.shown_rows.get(index)?.clone() {
            Row::Review(item) => match items.get(item) {
                Some(TimelineItem::Review(review)) => review,
                _ => return (part == 0).then(|| div().into_any_element()),
            },
            _ => return (part == 0).then(|| self.row_element(index, window, cx)),
        };
        let element = match part {
            0 => self.review_header(review, cx).into_any_element(),
            1 if review.body.trim().is_empty() => div().into_any_element(),
            1 => self.markdown_body(&review.id, &review.body, None, cx),
            _ => {
                let at = part - 2;
                let comment = review.comments.get(at)?;
                match self.thread_slot(&comment.id, cx) {
                    ThreadSlot::Block(thread) => {
                        let drawn_before = review.comments.iter().take(at).any(|earlier| {
                            matches!(
                                self.thread_slot(&earlier.id, cx),
                                ThreadSlot::Block(other) if other == thread
                            )
                        });
                        if drawn_before {
                            div().into_any_element()
                        } else {
                            self.thread_block(thread)
                        }
                    }
                    ThreadSlot::Filtered => div().into_any_element(),
                    ThreadSlot::Plain => self.review_comment(comment, cx),
                }
            }
        };
        Some(element)
    }

    /// How review comment `comment` draws: as its thread when the threads are loaded and the
    /// thread is ready, not at all when the threads' filter hides its thread, else as a plain
    /// comment.
    fn thread_slot(&self, comment: &str, cx: &App) -> ThreadSlot {
        let (Some(threads), Some(thread)) = (self.threads.as_ref(), self.thread_of.get(comment))
        else {
            return ThreadSlot::Plain;
        };
        let threads = threads.read(cx);
        if !threads.shows(thread) {
            ThreadSlot::Filtered
        } else if threads.is_ready(thread) {
            ThreadSlot::Block(thread.clone())
        } else {
            ThreadSlot::Plain
        }
    }

    /// Thread `id` as a block, recording where it is drawn for `N` and `Shift+N`.
    fn thread_block(&self, id: String) -> AnyElement {
        let Some(threads) = self.threads.clone() else {
            return div().into_any_element();
        };
        let bounds = self.thread_bounds.clone();
        let key = id.clone();
        div()
            .relative()
            .child(ReviewThreadBlock::new(&threads, id))
            .child(
                canvas(
                    move |area: Bounds<Pixels>, _, _| {
                        bounds.borrow_mut().insert(key, area);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    /// One inline comment of a review: the file and line, the end of its diff hunk, and the
    /// comment.
    fn review_comment(&self, comment: &ReviewComment, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let line = comment.line.or(comment.original_line);
        let location = match line {
            Some(line) => format!("{} line {line}", comment.path),
            None => comment.path.clone(),
        };
        // Highlighted off the UI thread before the row shows (the timeline's module docs).
        let snippet = self.snippet(&comment.id).unwrap_or_default();
        let (code, code_size) = (
            font(typography.code_family.clone()),
            typography.code_sm().size,
        );
        let login = comment
            .author
            .as_ref()
            .map_or(GHOST, |actor| actor.login.as_str())
            .to_owned();
        let selector = format!("review-comment-{}", comment.id);
        div()
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .rounded(metrics::RADIUS_MD)
            // The sheet's colour inside the card: a thread reads as set into the review.
            .bg(colors.bg_panel)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(cx.theme().list_row_height())
                    .bg(colors.bg_inset)
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .text_color(colors.text_secondary)
                    .child(div().flex_1().min_w_0().truncate().child(kept_text(("location", &comment.id), location)))
                    .when(comment.outdated, |row| {
                        row.child(
                            div()
                                .font_family(typography.ui_family.clone())
                                .type_style(typography.xs())
                                .text_color(colors.warning)
                                .child("Outdated"),
                        )
                    }),
            )
            .when(!snippet.is_empty(), |block| {
                block.child(
                    div()
                        .id(SharedString::from(format!("snippet-{}", comment.id)))
                        .max_h(metrics::REVIEW_SNIPPET_MAX_HEIGHT)
                        .overflow_x_scroll()
                        .font_family(typography.code_family.clone())
                        .type_style(typography.code_sm())
                        .children(snippet.iter().enumerate().map(|(index, line)| {
                            snippet_line((&comment.id, index), line, (&code, code_size), &colors)
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(avatar_sized(comment.author.as_ref(), AvatarSize::Xs))
                            .child(
                                div()
                                    .type_style(typography.sm_medium())
                                    .text_color(colors.text_primary)
                                    .child(kept_text(("login", &comment.id), login)),
                            )
                            .children(bot::chip("review-comment", comment.author.as_ref()))
                            .child(
                                div()
                                    .type_style(typography.sm())
                                    .text_color(colors.text_tertiary)
                                    .child(Age::sentence("comment-age", comment.created_at)),
                            ),
                    )
                    .child(self.markdown_body(&comment.id, &comment.body, None, cx)),
            )
            .into_any_element()
    }

    fn commits_row(&self, items: &[usize], cx: &mut Context<'_, Self>) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let commits: Vec<&PushedCommit> = items
            .iter()
            .filter_map(|&index| match self.items.get(index) {
                Some(TimelineItem::Commit(commit)) => Some(commit),
                _ => None,
            })
            .collect();
        let Some(first) = commits.first() else {
            return div();
        };
        let author = commit_author(first);
        let same_author = commits.iter().all(|commit| commit_author(commit) == author);
        let count = commits.len();
        let noun = if count == 1 { "commit" } else { "commits" };
        let mut parts = Vec::new();
        if same_author {
            parts.push(Part::Strong(author));
            parts.push(Part::Text(format!("added {count} {noun}")));
        } else {
            parts.push(Part::Text(format!("{count} {noun} added")));
        }
        let line = line_content(
            &Phrase {
                icon: IconName::GitCommit,
                parts,
            },
            None,
            Some(first.committed_at),
            &colors,
            &typography,
        );
        let repo = self.repo.clone();
        let list = div()
            .flex()
            .flex_col()
            .pb_1()
            .children(commits.iter().map(|commit| {
                let url = format!(
                    "https://{}/{}/{}/commit/{}",
                    repo.host, repo.owner, repo.name, commit.oid
                );
                div()
                    .id(SharedString::from(format!("commit-{}", commit.oid)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(cx.theme().list_row_height())
                    .px_1()
                    .rounded(metrics::RADIUS_SM)
                    .cursor_pointer()
                    .hover_fill(colors.hover_app)
                    .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
                    .child(avatar_sized(commit.author.as_ref(), AvatarSize::Xs))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.sm())
                            .text_color(colors.text_primary)
                            .child(commit.headline.clone()),
                    )
                    .when_some(commit.checks, |row, checks| {
                        row.child(CiDot::new(ci_state(checks)))
                    })
                    .child(
                        div()
                            .font_family(typography.code_family.clone())
                            .type_style(typography.code_sm())
                            .text_color(colors.text_tertiary)
                            .child(short_oid(&commit.oid)),
                    )
            }));
        axis(
            axis_icon(IconName::GitCommit, &colors),
            div().flex().flex_col().child(line).child(list),
            &colors,
        )
    }

    fn event_row(&self, item: usize, cx: &mut Context<'_, Self>) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (phrase, actor, at) = match self.items.get(item) {
            Some(TimelineItem::Event(event)) => (
                phrase(
                    event,
                    &self.repo,
                    self.description.as_ref().map(|card| card.url.as_str()),
                ),
                event.actor.clone(),
                event.at,
            ),
            Some(TimelineItem::Review(review)) => (
                rows::review_phrase(review),
                review.author.clone(),
                review.at,
            ),
            _ => return div(),
        };
        let icon = phrase.icon;
        axis(
            axis_icon(icon, &colors),
            line_content(
                &phrase,
                Some(actor_name(actor.as_ref())),
                Some(at),
                &colors,
                &typography,
            ),
            &colors,
        )
    }

    fn condensed_row(&self, items: &[usize], cx: &mut Context<'_, Self>) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let events: Vec<Event> = items
            .iter()
            .filter_map(|&index| match self.items.get(index) {
                Some(TimelineItem::Event(event)) => Some(event.clone()),
                _ => None,
            })
            .collect();
        let Some(last) = events.last() else {
            return div();
        };
        let phrase = condensed(&events);
        let actor = events.first().and_then(|event| event.actor.clone());
        axis(
            axis_icon(phrase.icon, &colors),
            line_content(
                &phrase,
                Some(actor_name(actor.as_ref())),
                Some(last.at),
                &colors,
                &typography,
            ),
            &colors,
        )
    }

    fn collapsed_row(run: usize, hidden: usize, cx: &mut Context<'_, Self>) -> Div {
        let theme = cx.theme();
        let colors = theme.colors;
        let label = if hidden == 1 {
            "1 more event".to_owned()
        } else {
            format!("{hidden} more events")
        };
        axis(
            axis_icon(IconName::Ellipsis, &colors),
            div()
                .h(cx.theme().list_row_height())
                .flex()
                .items_center()
                .child(
                    Button::new(("expand-events", run), label)
                        .ghost()
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(move |this, _, _, cx| this.expand(run, cx))),
                ),
            &colors,
        )
    }
}

/// Whether `comment` is still being posted.
fn is_pending_comment(comment: &Comment) -> bool {
    lycoris_state::is_pending_comment(comment)
}

/// A row: the axis column with `leading` on the hairline, and `content` beside it. Three
/// elements around the row's own: the column, its hairline and the content itself taking the
/// rest of the width (no wrappers; every element of a row is laid out when it first shows).
fn axis(leading: impl IntoElement, content: impl IntoElement + Styled, colors: &Colors) -> Div {
    div()
        .flex()
        .w_full()
        .child(
            div()
                .relative()
                .flex_none()
                .flex()
                .justify_center()
                .w(metrics::TIMELINE_AXIS_WIDTH)
                .pt_2()
                // Absolute, so out of the column's flow; drawn first, so under `leading`.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(metrics::TIMELINE_AXIS_WIDTH / 2.)
                        .w(metrics::HAIRLINE)
                        .bg(colors.border_subtle),
                )
                .child(leading),
        )
        .child(content.flex_1().min_w_0())
}

/// An event's icon on the axis, on the app background so the hairline passes behind it.
fn axis_icon(icon: IconName, colors: &Colors) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(metrics::ICON_MD)
        .bg(colors.bg_app)
        .child(
            Icon::new(icon)
                .size(metrics::ICON_MD)
                .color(colors.text_tertiary),
        )
        .into_any_element()
}

fn avatar(actor: Option<&Actor>, _cx: &Context<'_, Timeline>) -> AnyElement {
    avatar_sized(actor, AvatarSize::Md)
}

fn avatar_sized(actor: Option<&Actor>, size: AvatarSize) -> AnyElement {
    match actor {
        Some(actor) if !actor.avatar_url.is_empty() => Avatar::new(actor.login.clone())
            .image(SharedString::from(actor.avatar_url.clone()))
            .size(size)
            .into_any_element(),
        Some(actor) => Avatar::new(actor.login.clone())
            .size(size)
            .into_any_element(),
        None => Avatar::new(GHOST).size(size).into_any_element(),
    }
}

fn actor_name(actor: Option<&Actor>) -> String {
    actor.map_or_else(|| GHOST.to_owned(), |actor| actor.login.clone())
}

fn commit_author(commit: &PushedCommit) -> String {
    commit
        .author
        .as_ref()
        .map(|actor| actor.login.clone())
        .or_else(|| commit.author_name.clone())
        .unwrap_or_else(|| GHOST.to_owned())
}

/// An event line: the actor, the phrase's words, chips and links, and the age.
fn line_content(
    phrase: &Phrase,
    actor: Option<String>,
    at: Option<chrono::DateTime<chrono::Utc>>,
    colors: &Colors,
    typography: &Typography,
) -> Div {
    let mut parts: Vec<AnyElement> = Vec::new();
    if let Some(actor) = actor {
        parts.push(strong(actor, colors).into_any_element());
    }
    for (index, part) in phrase.parts.iter().enumerate() {
        let element = match part {
            Part::Text(text) => div().child(text.clone()).into_any_element(),
            Part::Strong(text) => strong(text.clone(), colors).into_any_element(),
            Part::Label(label) => {
                LabelChip::new(label.name.clone(), &label.color).into_any_element()
            }
            Part::Code(code) => div()
                .font_family(typography.code_family.clone())
                .type_style(typography.code_sm())
                .text_color(colors.text_secondary)
                .child(code.clone())
                .into_any_element(),
            Part::Link { text, url } => {
                let url = url.clone();
                let tooltip = url.clone();
                div()
                    .id(("event-link", index))
                    .text_color(colors.accent_text)
                    .cursor_pointer()
                    .tooltip(Tooltip::builder(tooltip, None))
                    .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
                    .child(text.clone())
                    .into_any_element()
            }
        };
        parts.push(element);
    }
    if let Some(at) = at {
        parts.push(Age::sentence("event-age", at).into_any_element());
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_1()
        .min_h(metrics::ROW_HEIGHT)
        .type_style(typography.sm())
        .text_color(colors.text_tertiary)
        .children(parts)
}

fn strong(text: String, colors: &Colors) -> impl IntoElement {
    div().text_color(colors.text_primary).child(text)
}

fn review_color(state: ReviewState, colors: &Colors) -> Hsla {
    match state {
        ReviewState::Approved => colors.success,
        ReviewState::ChangesRequested => colors.danger,
        _ => colors.text_tertiary,
    }
}

fn ci_state(state: RollupState) -> CiState {
    match state {
        RollupState::Success => CiState::Passing,
        RollupState::Failure => CiState::Failing,
        RollupState::Pending => CiState::Pending,
    }
}
