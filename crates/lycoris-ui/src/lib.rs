//! The component library: building blocks styled only with theme tokens.
//!
//! Most components are stateless `RenderOnce` values built with a fluent API
//! (`Button::new("commit", "Commit").primary().on_click(...)`); they take plain data and
//! callbacks. A few are stateful entities because they own focus, text or a highlighted item:
//! [`TextInput`], [`TextArea`], [`Menu`], [`DiffView`], [`CodeView`]. A component that would
//! need a repository, a pull request or any other domain type belongs in `lycoris-app`
//! instead.
//!
//! Call [`init`] once at startup: it registers the components' key bindings
//! ([`bind_keys`]). An application that reloads its keymap with `clear_key_bindings` calls
//! [`bind_keys`] again before loading the user's bindings, so user overrides still win.
//!
//! - Text: [`TextInput`] (single line) and [`TextArea`] (wrapping, multi-line), with actions
//!   in [`text_actions`].
//! - Buttons: [`Button`], [`IconButton`], [`ToolbarButton`].
//! - Loading: [`Spinner`], and [`LoadingGate`] for the show-late, stay-long timing rule.
//! - Motion: [`HoverFill`] for the fill under the pointer, [`ease_to`] and [`Eased`] for values
//!   that move to a new target.
//! - Placeholders: [`Placeholder`], the one way a region shows a spinner, an empty state or a
//!   problem in place of its content (filled and centred).
//! - Choices: [`Checkbox`], [`Radio`], [`Toggle`], [`Segmented`], [`Select`].
//! - Chips and indicators: [`StateChip`], [`LabelChip`], [`RefChip`], [`BranchName`],
//!   [`Counter`], [`StatusDot`], [`StatusLetter`], [`Avatar`], [`ProgressBar`],
//!   [`EmptyState`].
//! - GitHub chips in [`github`]: state pill and icon, labels, avatar stack, CI dot, review
//!   decision (plain data; the app maps its models to them).
//! - Lists: [`ListRow`], [`ListHeader`], with keyboard actions in [`menu_actions`].
//! - Navigation: [`NavRow`], [`NavLabel`], [`Tabs`].
//! - Overlays: [`PopoverSurface`], [`PopoverAnchor`] and [`popover_at`] to place it,
//!   [`Menu`] with [`MenuEntry`], [`Dialog`], [`Tooltip`].
//! - Feedback: [`Toast`], [`Banner`], both coloured by a [`Tone`].
//! - Panes: [`Splitter`] between resizable panes, [`ScrollbarOverlay`] over scrolling ones.
//! - Code: [`DiffView`] (virtualized diff with line selection, find and context expansion;
//!   actions in [`diff_actions`]), [`CodeView`] (read-only file), [`DiffHeader`],
//!   [`PathLabel`] (directory middle-truncated before the file name), and
//!   [`syntax_color`] / [`syntax_weight`] for the `syn.*` tokens.
//! - Logs: [`LogView`] (virtualized CI job log with step sections, group folds, SGR colours,
//!   find and error jumps; parsing in [`log_view`]).
//! - Remote pictures: [`BoundedImageCache`] keeps decoded images within a byte budget and
//!   retries failed loads; the one shared with [`Avatar`]s bounds every avatar drawn.
//! - Shared states: [`Surface`], [`Interaction`].
//! - [`Icon`], [`Keycaps`], [`KeyHint`], and [`StyledExt`] for the type scale.
//!
//! # Boundary
//!
//! No repositories, no GitHub, no app state. Besides GPUI, `lycoris-theme` and
//! `lycoris-assets`, it may use only the pure data types of `lycoris-diff` and
//! `lycoris-syntax` (for the diff and code views). Never uses a literal colour or size that
//! is not a design token (`cargo xtask tidy` checks).
//!
//! # Threading
//!
//! Everything here runs on the UI thread and does no I/O; components render the data they
//! are given.

mod avatar_url;
mod button;
mod chips;
mod choice;
mod code_text;
mod code_view;
pub mod dialog;
pub mod diff_actions;
mod diff_stat;
mod diff_view;
mod edit_buffer;
mod editing;
mod feedback;
mod filter_menu;
pub mod github;
mod icon;
mod image_cache;
mod interaction;
mod keycaps;
mod lazy_row;
mod list;
mod loading;
pub mod log_view;
mod menu;
pub mod menu_actions;
mod motion;
mod nav;
pub mod numbers;
mod path_label;
mod placeholder;
mod popover;
mod row_list;
mod scrollbar;
mod select;
mod splitter;
mod styled_ext;
mod syntax_color;
mod tabs;
pub mod text_actions;
mod text_area;
mod text_input;
mod text_selection;
mod tooltip;

use gpui::App;

pub use button::{Button, ButtonSize, ButtonVariant, IconButton, IconButtonSize, ToolbarButton};
pub use chips::{
    Avatar, AvatarSize, BranchName, Counter, EmptyState, FileChange, LabelChip, ProgressBar,
    RefChip, RefKind, StateChip, StateTone, StatusDot, StatusLetter,
};
pub use choice::{CheckState, Checkbox, Radio, Segmented, Toggle};
pub use code_view::{CodeGutter, CodeView, CodeViewEvent};
pub use dialog::{Dialog, DialogWidth};
pub use diff_stat::{
    DIFFSTAT_SQUARES, DiffSquare, DiffStat, DiffStatSize, diffstat_squares, files_text,
};
pub use diff_view::{Annotation, AnnotationId, DiffSide, LineRef, MarkerTone};
pub use diff_view::{ContextRequest, DiffLayout, DiffView, DiffViewEvent, LineSelectionMode};
pub use feedback::{Banner, Toast, Tone};
pub use filter_menu::{FilterMenuButton, FilterMenuEvent, FilterValue};
pub use icon::Icon;
pub use image_cache::BoundedImageCache;
pub use interaction::{Interaction, Surface};
pub use keycaps::{KeyHint, Keycaps};
pub use lazy_row::LazyRow;
pub use list::{ListHeader, ListRow, RowHeight, RowSelection, row_menu_anchor};
pub use loading::{LoadingGate, Spinner, loading_shows};
pub use log_view::{LogBody, LogContent, LogSection, LogView};
pub use menu::{Menu, MenuEntry};
pub use motion::{Eased, HoverFill, HoverFilled, ease_to};
pub use nav::{NavLabel, NavRow};
pub use numbers::{DigitGrouping, count, grouped};
pub use path_label::{DiffHeader, PathLabel, added_text, removed_text};
pub use placeholder::{Placeholder, placeholder_content_selector};
pub use popover::{PopoverAnchor, PopoverPadding, PopoverPlacement, PopoverSurface, popover_at};
pub use scrollbar::ScrollbarOverlay;
pub use select::Select;
pub use splitter::Splitter;
pub use styled_ext::StyledExt;
pub use syntax_color::{syntax_color, syntax_weight};
pub use tabs::Tabs;
pub use text_area::{TextArea, TextAreaEvent};
pub use text_input::{FieldStyle, TextInput, TextInputEvent};
pub use text_selection::{TextPoint, TextSelection, TextSide};
pub use tooltip::{Tooltip, TooltipExt};

/// One-time setup of the component library: registers its key bindings.
pub fn init(cx: &mut App) {
    bind_keys(cx);
}

/// Registers the components' default key bindings: text editing in the `TextInput` and
/// `TextArea` contexts, list navigation in the `Menu` context, Enter and Esc in the
/// `Dialog` context, cursor, selection and find keys in the `Diff` context, line cursor and
/// find keys in the `CodeView` context, and find and copy keys in the `LogView` context. Call it again after
/// `cx.clear_key_bindings()`, before loading user bindings.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(text_actions::bindings());
    cx.bind_keys(menu_actions::bindings());
    cx.bind_keys(dialog::bindings());
    cx.bind_keys(diff_actions::bindings());
    cx.bind_keys(log_view::bindings());
    // The code view's line cursor (arrows, Page Up/Down, Home, End, Shift+Up/Down).
    cx.bind_keys(code_view::bindings());
}
