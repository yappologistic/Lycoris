//! The conversation of a pull request or an issue: the
//! timeline, the composer, the metadata column and its pickers. Pull request and issue
//! detail screens share these components; each takes plain `lycoris_github` data and
//! reports what the user did as an event. **None of them writes to GitHub**: the screen sends
//! every change through its `ScopeSync` (optimistic, rolled back on failure).
//!
//! | Component | What it is | Takes | Emits |
//! |---|---|---|---|
//! | [`Timeline`] | entity; a virtualized, scrolling list | the description as a `Comment`, the items as shared [`TimelineItems`] | [`TimelineEvent`]: reactions, edits, task toggles, review dismissals |
//! | [`Composer`] | entity; Write / Preview text area | close actions, lock reason, participants | [`ComposerEvent::Submit`] |
//! | [`MetaSidebar`] | entity; the right-hand column | [`Metadata`] | [`MetaSidebarEvent`]: one per edit |
//! | [`MetaSection`] | element; one titled section of the column | a title and content | its pencil's click |
//! | [`PeoplePicker`], [`LabelPicker`], [`MilestonePicker`] | entities; search lists | the current selection | added, removed, chosen, dismissed |
//!
//! A screen typically builds them once, feeds them on every change of its scope:
//!
//! ```text
//! let timeline = cx.new(|cx| Timeline::new(repo.clone(), window, cx));
//! let composer = cx.new(|cx| Composer::new(repo.clone(), window, cx));
//! timeline.update(cx, |timeline, cx| timeline.set_footer(Some(composer.clone().into()), cx));
//! cx.subscribe_in(&composer, window, |screen, _, ComposerEvent::Submit { body, action }, window, cx| …);
//! // When the scope's value changes:
//! let items = TimelineItems::of(value, |value| &value.timeline); // shared, not copied
//! timeline.update(cx, |timeline, cx| timeline.set_content(description, items, cx));
//! ```
//!
//! # Keys
//!
//! Ctrl+Enter is [`Submit`] in the `Composer` key context. While the `@`/`#` completion list
//! is open, ↑/↓ move in it, Enter and Tab accept and Esc closes it (the `Composer &&
//! completing > TextArea` context, which wins over the text area's own bindings).
//!
//! # Untrusted content
//!
//! Bodies are Markdown from anyone who can comment and draw through `MarkdownView` (raw
//! HTML as text, only `http`/`https` links open, images through the app's client). Names,
//! titles and label colours are shown as text and colour dots only.
//!
//! # Threading
//!
//! Markdown is parsed on the background executor (one task per changed body), and so are the
//! syntax colours of review comments' diff snippets ([`snippet_lines`]); the UI thread only
//! lays out rows near the viewport.

pub(crate) mod bot;
pub(crate) mod completion;
mod composer;
mod dismiss;
pub(crate) mod edits;
pub(crate) mod format;
pub(crate) mod lock;
mod pickers;
mod reactions;
pub(crate) mod recent;
mod repo_meta;
pub(crate) mod rows;
pub mod saved_reply_picker;
mod sidebar;
mod snippet;
mod timeline;
mod unsure;
mod writing_aids;

use gpui::{Div, Styled as _, actions, div};
use lycoris_theme::metrics;

pub use composer::{Composer, ComposerAction, ComposerCancelled, ComposerEvent};
pub use dismiss::DismissReviewDialog;
pub use pickers::{
    BasePicker, BasePickerEvent, LabelPicker, LabelPickerEvent, MilestonePicker,
    MilestonePickerEvent, PeoplePicker, PeoplePickerEvent,
};
pub use sidebar::{MetaSection, MetaSidebar, MetaSidebarEvent, Metadata};
pub use snippet::{SnippetKind, SnippetLine, snippet_lines};
pub use timeline::{Timeline, TimelineEvent, TimelineItems};
pub use unsure::COMMENT_MAY_BE_POSTED;
pub(crate) use unsure::{Sent, Unsure, comment_landed, may_have_been_made, reply_landed};
// Find in a conversation.
pub(crate) use reactions::ReactionBar;
pub(crate) use timeline::MetaPlacement;
pub use timeline::{CloseFind, Find, FindNext, FindPrevious};
pub(crate) use timeline::{keep_shaped, note_fonts, note_glyphs};
// Related-issue icons, comment edit history, lock and unlock.
pub(crate) use sidebar::reference_icon;

/// One band of a pull request's or issue's page: as wide as the window up to
/// [`metrics::CONVERSATION_PAGE_MAX_WIDTH`], centred in the sheet beyond that (as on the
/// web), with the page's side padding. The header, the tabs and the body (the timeline with
/// the metadata column [`metrics::CONVERSATION_SIDEBAR_GAP`] beside it) each sit in one, so
/// their edges line up at any window width and the column never drifts away from the
/// timeline on a wide window.
pub(crate) fn page_column() -> Div {
    div()
        .w_full()
        .max_w(metrics::CONVERSATION_PAGE_MAX_WIDTH)
        .mx_auto()
        .px_6()
}

/// The timeline's side of a page body: it takes what the metadata column leaves, but no less
/// than [`metrics::CONVERSATION_TIMELINE_MIN_WIDTH`]; below that the column narrows instead
/// (see [`sidebar_column`]), so a small window keeps a readable timeline.
pub(crate) fn timeline_column() -> Div {
    div()
        .flex_1()
        .min_w(metrics::CONVERSATION_TIMELINE_MIN_WIDTH)
}

/// The metadata column's side of a page body: [`metrics::CONVERSATION_SIDEBAR_WIDTH`] wide,
/// giving up width down to [`metrics::CONVERSATION_SIDEBAR_MIN_WIDTH`] once the timeline
/// beside it is at its narrowest.
pub(crate) fn sidebar_column() -> Div {
    div()
        .flex_shrink(1.)
        .w(metrics::CONVERSATION_SIDEBAR_WIDTH)
        .min_w(metrics::CONVERSATION_SIDEBAR_MIN_WIDTH)
}

actions!(
    conversation,
    [
        /// Posts the composer's comment (Ctrl+Enter in the composer).
        Submit,
        /// Moves down the composer's completion list.
        NextCompletion,
        /// Moves up the composer's completion list.
        PreviousCompletion,
        /// Inserts the highlighted completion.
        AcceptCompletion,
        /// Closes the completion list without inserting anything.
        DismissCompletion,
        /// Makes the composer's selection bold (Ctrl+B), or plain again.
        Bold,
        /// Makes the composer's selection italic (Ctrl+I), or plain again.
        Italic,
        /// Turns the composer's selection into a link (Ctrl+K).
        InsertLink,
        /// Marks the composer's selection as code (Ctrl+E): inline, or a fenced block
        /// across lines.
        Code,
        /// Enter in a list item of the composer: starts the next item, or ends the list.
        ContinueList,
        /// Tab in a list item of the composer: nests it one level deeper.
        IndentListItem,
        /// Shift+Tab in a list item of the composer: brings it one level back.
        OutdentListItem,
        /// Opens the composer's list of saved replies (Ctrl+.); the chosen one is inserted
        /// at the caret.
        InsertSavedReply,
    ]
);
