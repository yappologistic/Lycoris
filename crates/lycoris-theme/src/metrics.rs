//! Spacing, radii and fixed sizes at the default density.
//!
//! These sizes move with the user's density ([`ROW_HEIGHT`], [`HISTORY_ROW_HEIGHT`],
//! [`ROW_HEIGHT_TWO_LINE`], [`PANEL_HEADER_HEIGHT`], [`ROW_TEXT_INSET`] with [`ROW_PADDING`]): their constants
//! here are the values at `Density::Default`, and views read the size in force from the
//! theme (`cx.theme().list_row_height()` and the other `Theme` accessors).
//!
//! Use only these values for layout. The spacing scale is 2, 4, 6, 8, 10, 12, 16, 20, 24, 32,
//! 40, 48 and 72; GPUI's numbered helpers (`p_2` = 8 px) match it where they exist.

use gpui::{Pixels, Size, px};

/// Size of the main window when it first opens.
pub const WINDOW_DEFAULT_SIZE: Size<Pixels> = Size {
    width: px(1280.),
    height: px(800.),
};
/// The smallest size the main window can be resized to.
pub const WINDOW_MIN_SIZE: Size<Pixels> = Size {
    width: px(800.),
    height: px(500.),
};
/// Transparent band around a client-decorated window: room for the shadow and the resize
/// handles.
pub const WINDOW_SHADOW_BAND: Pixels = px(10.);

/// Below this window height a pull request's or issue's header is compact: the back button
/// beside the title, and the title on one line, so the conversation keeps room for the merge
/// box and the composer at the smallest window.
pub const COMPACT_HEADER_BELOW: Pixels = px(640.);

/// Title bar height.
pub const TITLEBAR_HEIGHT: Pixels = px(40.);
/// Space between the last window control and the window's right edge.
pub const TITLEBAR_TRAILING_PADDING: Pixels = px(6.);
/// Status bar height.
pub const STATUS_BAR_HEIGHT: Pixels = px(28.);
/// Sidebar width (min 200, max 320).
pub const SIDEBAR_WIDTH: Pixels = px(224.);
/// The sheet's gap to the window's right edge.
pub const SHEET_MARGIN: Pixels = px(8.);
/// List rows: files, nav, branches, menus. The value at the default density; views read
/// `Theme::list_row_height`.
pub const ROW_HEIGHT: Pixels = px(28.);
/// Buttons, fields, icon buttons in the title bar and headers.
pub const CONTROL_HEIGHT: Pixels = px(28.);
/// Keycap height and minimum width.
pub const KEYCAP_SIZE: Pixels = px(18.);
/// Width of the command palette trigger in the title bar.
pub const PALETTE_TRIGGER_WIDTH: Pixels = px(340.);

/// Panels, diff lines, dividers.
pub const RADIUS_NONE: Pixels = px(0.);
/// Word highlights.
pub const RADIUS_XS: Pixels = px(2.);
/// Checkbox, keycap, ref chip, label, menu item fill.
pub const RADIUS_SM: Pixels = px(4.);
/// Buttons, fields, rows, segments, chips, icon buttons.
pub const RADIUS_MD: Pixels = px(6.);
/// Segmented track, menus and popovers, tooltips, comment threads.
pub const RADIUS_LG: Pixels = px(8.);
/// The sheet, and the window corners when client-decorated.
pub const RADIUS_SHEET: Pixels = px(10.);
/// Dialogs and the palette.
pub const RADIUS_DIALOG: Pixels = px(14.);

/// Icon sizes: 12 (inline metadata), 14 (inside 24 px controls, next to 12 px text), 16.
pub const ICON_XS: Pixels = px(12.);
/// See [`ICON_XS`].
pub const ICON_SM: Pixels = px(14.);
/// See [`ICON_XS`].
pub const ICON_MD: Pixels = px(16.);

/// Sidebar width in rail mode (icons only).
pub const SIDEBAR_RAIL_WIDTH: Pixels = px(48.);
/// Window width below which the sidebar collapses to the rail by itself.
pub const SIDEBAR_RAIL_BREAKPOINT: Pixels = px(1100.);

/// Command palette width.
pub const PALETTE_WIDTH: Pixels = px(640.);
/// Distance from the window's top edge to the command palette.
pub const PALETTE_TOP: Pixels = px(88.);
/// Height of the command palette's input row.
pub const PALETTE_INPUT_HEIGHT: Pixels = px(48.);
/// Height of a command palette result row.
pub const PALETTE_ROW_HEIGHT: Pixels = px(36.);
/// Height of a command palette group header.
pub const PALETTE_GROUP_HEIGHT: Pixels = px(24.);
/// Height of the palette's result list: ten rows at most, then it scrolls.
pub const PALETTE_MAX_LIST_HEIGHT: Pixels = px(360.);

/// Small buttons and dense icon buttons (headers, gutters).
pub const CONTROL_HEIGHT_SM: Pixels = px(24.);
/// Large buttons.
pub const CONTROL_HEIGHT_LG: Pixels = px(32.);
/// Panel header height at the default density; views read `Theme::panel_header_height`.
pub const PANEL_HEADER_HEIGHT: Pixels = px(44.);
/// Inset around an empty or error state that fills a whole sheet or pane (no stashes, a
/// missing repository). Empty states inside a list column keep the 16 px row text inset.
pub const EMPTY_STATE_INSET: Pixels = px(24.);
/// Line width of borders, dividers and splitters.
pub const HAIRLINE: Pixels = px(1.);

/// Width of the text caret.
pub const CARET_WIDTH: Pixels = px(1.5);
/// Width of the keyboard focus ring drawn outside a control.
pub const FOCUS_RING_WIDTH: Pixels = px(2.);
/// Distance from a control's edge to the outer edge of its focus ring: a 1 px gap plus the
/// ring. The ring's outer radius is the control's radius plus this.
pub const FOCUS_RING_OFFSET: Pixels = px(3.);

/// Checkbox and radio size.
pub const CHECKBOX_SIZE: Pixels = px(14.);
/// The check glyph inside a checked checkbox.
pub const CHECK_GLYPH_SIZE: Pixels = px(10.);
/// Width of the bar inside a mixed checkbox.
pub const MIXED_BAR_WIDTH: Pixels = px(8.);
/// Height of the bar inside a mixed checkbox.
pub const MIXED_BAR_HEIGHT: Pixels = px(1.5);
/// Border width of a selected radio, which leaves a white centre.
pub const RADIO_ON_BORDER: Pixels = px(4.);
/// Toggle track width.
pub const TOGGLE_WIDTH: Pixels = px(28.);
/// Toggle track height.
pub const TOGGLE_HEIGHT: Pixels = px(16.);
/// Toggle knob diameter (2 px inset inside the track).
pub const TOGGLE_KNOB: Pixels = px(12.);
/// Inset of the toggle knob from the track's edge.
pub const TOGGLE_KNOB_INSET: Pixels = px(2.);
/// Segment height inside a 28 px segmented track.
pub const SEGMENT_HEIGHT: Pixels = px(22.);
/// Underline tab height.
pub const TAB_HEIGHT: Pixels = px(40.);
/// Thickness of the selected tab's underline.
pub const TAB_UNDERLINE: Pixels = px(2.);

/// Narrowest menu.
pub const MENU_MIN_WIDTH: Pixels = px(220.);
/// Widest menu.
pub const MENU_MAX_WIDTH: Pixels = px(320.);
/// Gap between a trigger and the popover it opens.
pub const POPOVER_OFFSET: Pixels = px(4.);
/// Margin popovers keep from the window edges when they flip or shift to fit.
pub const POPOVER_WINDOW_MARGIN: Pixels = px(8.);
/// Widest tooltip; longer text wraps.
pub const TOOLTIP_MAX_WIDTH: Pixels = px(280.);
/// Gap between a control and its tooltip.
pub const TOOLTIP_OFFSET: Pixels = px(6.);
/// Simple dialog width.
pub const DIALOG_WIDTH_SM: Pixels = px(480.);
/// Clone and create dialog width.
pub const DIALOG_WIDTH_MD: Pixels = px(560.);
/// Large form dialog width.
pub const DIALOG_WIDTH_LG: Pixels = px(720.);
/// Height of a toast whose message fits on one line.
pub const TOAST_HEIGHT: Pixels = px(40.);
/// Widest toast.
pub const TOAST_MAX_WIDTH: Pixels = px(420.);
/// Distance a toast rises while it enters.
pub const TOAST_ENTER_OFFSET: Pixels = px(8.);
/// Banner height.
pub const BANNER_HEIGHT: Pixels = px(40.);

/// State chip height (one per detail header).
pub const CHIP_HEIGHT: Pixels = px(24.);
/// GitHub label height.
pub const LABEL_HEIGHT: Pixels = px(20.);
/// Ref chip height (branches and tags in History).
pub const REF_CHIP_HEIGHT: Pixels = px(18.);
/// Status dot diameter.
pub const STATUS_DOT: Pixels = px(6.);
/// Colour dot inside a GitHub label.
pub const LABEL_DOT: Pixels = px(8.);
/// Width of the file status letter column.
pub const STATUS_LETTER_WIDTH: Pixels = px(12.);
/// Inline avatar.
pub const AVATAR_XS: Pixels = px(16.);
/// Avatar in list rows.
pub const AVATAR_SM: Pixels = px(20.);
/// Avatar in threads.
pub const AVATAR_MD: Pixels = px(24.);
/// Avatar in the profile popover.
pub const AVATAR_LG: Pixels = px(32.);
/// How far each avatar of an avatar stack overlaps the one before it.
pub const AVATAR_STACK_OVERLAP: Pixels = px(4.);
/// The right column of a pull request row: reviewers over `head → base`.
pub const PULL_ROW_SIDE_WIDTH: Pixels = px(220.);
/// The height of a loading skeleton's bars.
pub const SKELETON_BAR_HEIGHT: Pixels = px(10.);
/// The width of the completion menu under a list's filter field.
pub const COMPLETION_MENU_WIDTH: Pixels = px(320.);
/// The pull request dashboard's sections column (quick filters).
pub const DASHBOARD_SECTIONS_WIDTH: Pixels = px(200.);
/// The Inbox's filter column: views, reasons and repositories (quick filters).
pub const INBOX_FILTERS_WIDTH: Pixels = px(200.);

/// Hit area of a splitter; the visible line is one hairline.
pub const SPLITTER_HIT_AREA: Pixels = px(6.);
/// How far one Ctrl+9 / Ctrl+8 press grows or shrinks the focused pane (`Splitter::nudge`).
pub const PANE_RESIZE_STEP: Pixels = px(16.);
/// How far right of a row's left edge a context menu opened from the keyboard (Shift+F10,
/// Menu) appears, below the row (`row_menu_anchor`).
pub const KEYBOARD_MENU_INSET: Pixels = px(24.);
/// Overlay scrollbar thumb width at rest.
pub const SCROLLBAR_THUMB: Pixels = px(6.);
/// Overlay scrollbar thumb width while hovered or dragged.
pub const SCROLLBAR_THUMB_HOVER: Pixels = px(8.);
/// Shortest scrollbar thumb.
pub const SCROLLBAR_MIN_THUMB: Pixels = px(24.);
/// Gap between the scrollbar thumb and the scroll area's edge.
pub const SCROLLBAR_INSET: Pixels = px(2.);
/// Progress bar height.
pub const PROGRESS_HEIGHT: Pixels = px(4.);
/// Hunk header rows in the diff viewer. Diff and code lines are `Typography::code_md`'s line
/// height (20 at the default code size).
pub const DIFF_HUNK_HEIGHT: Pixels = px(32.);
/// The line-selection checkbox column at the left of a diff (and of the new side in split
/// view).
pub const DIFF_SELECT_GUTTER: Pixels = px(28.);
/// Narrowest line-number column; a file with longer numbers widens it to fit its widest
/// number, so numbers never shift while scrolling.
pub const DIFF_LINE_NUMBER_MIN_WIDTH: Pixels = px(44.);
/// Space between a line number and the right edge of its column.
pub const DIFF_LINE_NUMBER_PADDING: Pixels = px(10.);
/// The `+`/`−` marker column.
pub const DIFF_MARKER_WIDTH: Pixels = px(20.);
/// Space after the end of the code, and the gap kept at the right edge when scrolled.
pub const DIFF_CODE_PADDING: Pixels = px(16.);
/// Left inset of a hunk header's text in a read-only diff.
pub const DIFF_HUNK_INSET: Pixels = px(16.);
/// Left inset of a hunk header's text past the selection gutter, when the diff has one
/// (the gutter plus this is 100, where the design places it).
pub const DIFF_HUNK_INSET_SELECTABLE: Pixels = px(72.);
/// Gap between the left edge of a hunk header's line-number area and its expand-context
/// button.
pub const DIFF_EXPAND_INSET: Pixels = px(4.);
/// Width of the accent bar at the left edge of the keyboard cursor's line.
pub const DIFF_CURSOR_BAR: Pixels = px(2.);
/// Gap between a word highlight and the top and bottom of its line.
pub const DIFF_WORD_INSET: Pixels = px(2.);

/// Width of the text column in empty states and other help text (64 characters at
/// `type.md`).
pub const HELP_TEXT_WIDTH: Pixels = px(440.);

// History.
/// Width of the commit list on the left of History.
pub const HISTORY_LIST_WIDTH: Pixels = px(432.);
/// Narrowest the History commit list can be dragged or resized to.
pub const HISTORY_LIST_MIN_WIDTH: Pixels = px(320.);
/// Widest the History commit list can be dragged or resized to.
pub const HISTORY_LIST_MAX_WIDTH: Pixels = px(720.);
/// Height of a commit row at the default density; views read `Theme::commit_row_height`.
pub const HISTORY_ROW_HEIGHT: Pixels = px(32.);
/// Distance between graph lanes; the graph gutter is this times the lanes it shows.
pub const GRAPH_LANE_PITCH: Pixels = px(14.);
/// Space between the graph gutter and the row's text, so no graph glyph touches it.
pub const GRAPH_TEXT_GAP: Pixels = px(8.);
/// Diameter of a commit dot in the graph.
pub const GRAPH_DOT: Pixels = px(8.);
/// Width of graph lines and of a commit dot's outline.
pub const GRAPH_LINE_WIDTH: Pixels = px(1.5);
/// Width of the lines of `HEAD`'s lane, which the graph emphasises.
pub const GRAPH_HEAD_LINE_WIDTH: Pixels = px(2.);
/// Width of the label column in the commit detail's metadata grid.
pub const DETAIL_LABEL_WIDTH: Pixels = px(72.);
/// Height of a row in the commit detail's metadata grid.
pub const DETAIL_META_ROW_HEIGHT: Pixels = px(22.);
/// Widest the commit message runs in the commit detail.
pub const DETAIL_TEXT_MAX_WIDTH: Pixels = px(620.);
/// Height of the sub-header above a commit's files ("5 files +62 −31", Unified/Split).
pub const DETAIL_SUBHEADER_HEIGHT: Pixels = px(40.);
/// Shortest the commit detail's files and diff get, however long the message above them
/// is: the sub-header and about ten diff lines.
pub const DETAIL_FILES_MIN_HEIGHT: Pixels = px(240.);
/// Width of the file list beside a commit's diff.
pub const HISTORY_FILE_LIST_WIDTH: Pixels = px(200.);
/// Height of the floating action bar over a multi-selection.
pub const ACTION_BAR_HEIGHT: Pixels = px(40.);

/// Two-line list rows: stashes, pull requests, issues, notifications (title 13/18, meta 12/16).
/// The value at the default density; views read `Theme::two_line_row_height`.
pub const ROW_HEIGHT_TWO_LINE: Pixels = px(56.);
/// The settings page list on the left of Settings.
pub const SETTINGS_NAV_WIDTH: Pixels = px(208.);
/// Widest content column of a Settings page, anchored left.
pub const SETTINGS_CONTENT_MAX_WIDTH: Pixels = px(680.);
/// Shortest settings row: label and hint on the left, the control on the right.
pub const SETTINGS_ROW_MIN_HEIGHT: Pixels = px(52.);
/// Width of a select-shaped control in a settings row (font pickers, choices).
pub const SETTINGS_CONTROL_WIDTH: Pixels = px(220.);
/// Width of the font picker popover (search field, desktop and bundled rows, installed
/// families).
pub const FONT_PICKER_WIDTH: Pixels = px(258.);
/// Tallest the font picker's family list grows before it scrolls.
pub const FONT_PICKER_LIST_HEIGHT: Pixels = px(224.);
/// Width of a theme preview thumbnail in Settings → Appearance.
pub const THEME_THUMBNAIL_WIDTH: Pixels = px(112.);
/// Height of a theme preview thumbnail.
pub const THEME_THUMBNAIL_HEIGHT: Pixels = px(72.);
/// Width of the miniature sidebar inside a theme thumbnail.
pub const THEME_THUMBNAIL_SIDEBAR: Pixels = px(24.);
/// Width of the value box between a stepper's − and + buttons.
pub const STEPPER_VALUE_WIDTH: Pixels = px(40.);
/// Width of the stash list beside the stash diff.
pub const STASH_LIST_WIDTH: Pixels = px(360.);
/// Narrowest the stash list can be dragged or resized to.
pub const STASH_LIST_MIN_WIDTH: Pixels = px(280.);
/// Widest the stash list can be dragged or resized to.
pub const STASH_LIST_MAX_WIDTH: Pixels = px(560.);
/// Tallest the selected stash's file list grows above its diff before it scrolls (six rows).
pub const STASH_FILES_MAX_HEIGHT: Pixels = px(184.);

// Changes.
/// Width of the file list and commit composer column on the left of Changes.
pub const CHANGES_LIST_WIDTH: Pixels = px(328.);
/// Narrowest and widest the Changes file column can be dragged.
pub const CHANGES_LIST_MIN_WIDTH: Pixels = px(240.);
/// See [`CHANGES_LIST_MIN_WIDTH`].
pub const CHANGES_LIST_MAX_WIDTH: Pixels = px(560.);
/// Indent per folder level in the Changes tree, where the indent guides sit.
pub const TREE_INDENT: Pixels = px(12.);
/// Width of the co-author popover above the commit composer.
pub const CO_AUTHOR_POPOVER_WIDTH: Pixels = px(296.);
/// Tallest a failed commit's output grows under the composer before it scrolls.
pub const COMMIT_OUTPUT_MAX_HEIGHT: Pixels = px(160.);
/// Width of the last-commit card in the empty Changes screen.
pub const CHANGES_EMPTY_CARD_WIDTH: Pixels = px(440.);

// Repositories and first run.
/// Width of the title-bar repository switcher, aligned with the sidebar column.
pub const REPO_SWITCHER_WIDTH: Pixels = px(208.);
/// Width of the repository switcher's popover.
pub const REPO_SWITCHER_POPOVER_WIDTH: Pixels = px(360.);
/// Tallest the repository switcher's list grows before it scrolls.
pub const REPO_SWITCHER_LIST_HEIGHT: Pixels = px(360.);
/// Distance of the first-run setup column from the sheet's top and left edges.
pub const FIRST_RUN_INSET: Pixels = px(72.);
/// Width of the first-run setup column.
pub const FIRST_RUN_COLUMN_WIDTH: Pixels = px(648.);
/// Width of the step-number column in front of each first-run step.
pub const FIRST_RUN_STEP_GUTTER: Pixels = px(32.);
/// Width of the labels in front of the first-run identity fields.
pub const FIRST_RUN_LABEL_WIDTH: Pixels = px(68.);
/// Width of the first-run identity fields.
pub const FIRST_RUN_FIELD_WIDTH: Pixels = px(280.);
/// Tallest a list of GitHub repositories in the clone dialog grows before it scrolls.
pub const CLONE_LIST_HEIGHT: Pixels = px(280.);

// Branches, tags and sync.
/// Widest the title bar's branch button grows: a longer branch name ends in an ellipsis
/// (the branch switcher lists it whole), so the palette trigger and the window
/// controls keep their place.
pub const BRANCH_BUTTON_MAX_WIDTH: Pixels = px(240.);
/// Width of the branch switcher's popover.
pub const BRANCH_SWITCHER_WIDTH: Pixels = px(400.);
/// Tallest the branch switcher's list grows before it scrolls.
pub const BRANCH_SWITCHER_LIST_HEIGHT: Pixels = px(392.);
/// Width of the branch list on the left of the Branches screen.
pub const BRANCH_LIST_WIDTH: Pixels = px(360.);
/// Width of the question a diverged pull asks below the sync button.
pub const SYNC_QUESTION_WIDTH: Pixels = px(320.);
/// Widest the sync button's "Push to origin/main" label grows before it truncates (fits a
/// remote and a branch name of about 20 characters at the small window).
pub const SYNC_DESTINATION_MAX_WIDTH: Pixels = px(160.);
/// Width of the label column in the Branches detail pane (fits "Last commit").
pub const BRANCH_DETAIL_LABEL_WIDTH: Pixels = px(96.);

// Pull requests and checks.
/// Height of the create-pull-request dialog's tab body (Write, Preview, Changes), so switching
/// tabs keeps the dialog still.
pub const CREATE_PULL_BODY_HEIGHT: Pixels = px(360.);
/// Width of the commit and file list beside the diff on the create dialog's Changes tab.
pub const CREATE_PULL_LIST_WIDTH: Pixels = px(220.);
/// Width of the checks popover under the title-bar pull request indicator.
pub const CHECKS_POPOVER_WIDTH: Pixels = px(360.);
/// Tallest the checks popover's list grows before it scrolls.
pub const CHECKS_LIST_HEIGHT: Pixels = px(320.);
/// Width of the base repository and branch selects on the create pull request dialog.
pub const CREATE_PULL_SELECT_WIDTH: Pixels = px(200.);

// Navigation, commands and the task centre.
/// Width of the task centre's popover above the status bar.
pub const TASK_POPOVER_WIDTH: Pixels = px(400.);
/// Tallest the task centre's list grows before it scrolls.
pub const TASK_LIST_HEIGHT: Pixels = px(420.);
/// Tallest a finished task's output grows before it scrolls.
pub const TASK_OUTPUT_HEIGHT: Pixels = px(160.);
/// Tallest the shortcut sheet's table grows before it scrolls.
pub const SHORTCUT_LIST_HEIGHT: Pixels = px(440.);
/// Width of the shortcut sheet's keys column.
pub const SHORTCUT_KEYS_WIDTH: Pixels = px(160.);
/// Diameter of an accent colour swatch in Settings → Appearance.
pub const ACCENT_SWATCH_SIZE: Pixels = px(16.);
/// Tallest the create dialog's `.gitignore` and license lists grow before they scroll.
pub const TEMPLATE_LIST_HEIGHT: Pixels = px(224.);

// Actions, checks and logs.
/// Width of the runs list on the Actions screen.
pub const RUN_LIST_WIDTH: Pixels = px(420.);
/// Width of a run's jobs column beside its steps and log.
pub const RUN_JOBS_WIDTH: Pixels = px(240.);
/// Height of a step's header row in the log viewer.
pub const LOG_STEP_ROW_HEIGHT: Pixels = px(32.);
/// Width of the log viewer's fold column, where a group's chevron sits.
pub const LOG_FOLD_COLUMN: Pixels = px(16.);

// Pull request and issue conversations.
/// Reading width of text written beside a conversation: a commit's message on the Commits
/// tab and the new-issue form's body.
pub const CONVERSATION_WIDTH: Pixels = px(760.);
/// Widest a pull request's or issue's page grows: its header, tabs, and the timeline with
/// the metadata column beside it share this column, left-aligned, so the column sits right
/// next to the timeline on a wide window (GitHub's 1280 px container).
pub const CONVERSATION_PAGE_MAX_WIDTH: Pixels = px(1280.);
/// Width of the metadata column beside the conversation timeline.
pub const CONVERSATION_SIDEBAR_WIDTH: Pixels = px(280.);
/// Gap between the conversation timeline and the metadata column. The timeline takes the
/// rest of the page column, so it is what narrows when the window does.
pub const CONVERSATION_SIDEBAR_GAP: Pixels = px(32.);
/// Height of a reaction pill under a comment.
pub const REACTION_PILL_HEIGHT: Pixels = px(22.);
/// Width of the reviewer, assignee, label and milestone pickers.
pub const CONVERSATION_PICKER_WIDTH: Pixels = px(296.);
/// Tallest a conversation picker's list grows before it scrolls.
pub const CONVERSATION_PICKER_LIST_HEIGHT: Pixels = px(280.);
/// Width of the composer's `@` and `#` completion list.
pub const COMPLETION_LIST_WIDTH: Pixels = px(320.);
/// Width of the timeline's axis column, where an event's icon sits.
pub const TIMELINE_AXIS_WIDTH: Pixels = px(32.);
/// Tallest a review comment's diff snippet grows (six lines of context and the line).
pub const REVIEW_SNIPPET_MAX_HEIGHT: Pixels = px(160.);
/// Tallest an image in a comment draws; wider images scale down to the column.
pub const MARKDOWN_IMAGE_MAX_HEIGHT: Pixels = px(480.);
/// Side of one square of a diffstat bar ("+46 −15" followed by five squares).
pub const DIFFSTAT_SQUARE: Pixels = px(8.);
/// Narrowest the conversation timeline gets before the metadata column beside it starts to
/// give up width on a small window. With [`CONVERSATION_SIDEBAR_GAP`] and
/// [`CONVERSATION_SIDEBAR_MIN_WIDTH`] it fits the 696 px page a minimum-size window leaves
/// (the sheet beside the collapsed sidebar, less the page padding), so nothing overflows.
pub const CONVERSATION_TIMELINE_MIN_WIDTH: Pixels = px(440.);
/// Narrowest the metadata column beside the conversation gets on a small window.
pub const CONVERSATION_SIDEBAR_MIN_WIDTH: Pixels = px(224.);
/// Width of the people slot at the right end of a pull request, issue or notification row:
/// three overlapping 16 px avatars and "+N", so every row's other columns keep one right
/// edge whether or not it has people.
pub const ITEM_ROW_PEOPLE_WIDTH: Pixels = px(64.);
/// Gap between an icon and its label, and between the columns of a list row.
pub const ROW_ICON_GAP: Pixels = px(8.);
/// Below this width a diff pane's header gives up its Unified/Split control, which moves
/// into the pane's more menu, so the path, counts and menu still fit (the History detail in
/// the smallest window).
pub const DIFF_TOOLBAR_COMPACT_WIDTH: Pixels = px(360.);
/// Below this width a diff pane's header shows the file name alone, without its directory
/// and the `+N −N` counts, so the name keeps its room (the History detail in the smallest
/// window leaves the pane about 160 px, where the counts squeezed `backoff.rs` to `ba…s`).
pub const DIFF_HEADER_NARROW_WIDTH: Pixels = px(240.);
/// Width of a filter menu button's popover (its text field and choices), and the widest the
/// button itself grows before its value ends in an ellipsis.
pub const FILTER_MENU_WIDTH: Pixels = px(280.);
/// Tallest a filter menu's list of choices grows before it scrolls.
pub const FILTER_MENU_LIST_HEIGHT: Pixels = px(280.);
/// Below this page width (the conversation page's column, less its side padding) the
/// metadata column moves under the timeline, inside its scroll, instead of narrowing beside
/// it: the timeline's narrowest, the gap, and the column's full width (440 + 32 + 280).
pub const CONVERSATION_STACK_WIDTH: Pixels = px(752.);
/// Width of the file tree beside the diff in a pull request's Files tab: a filter field and
/// file names with their viewed checkbox, counts and status letter.
pub const PULL_FILES_TREE_WIDTH: Pixels = px(280.);
/// Narrowest that tree gets ([`PULL_FILES_TREE_WIDTH`] otherwise) when the diff beside it
/// needs the room: file names end in an ellipsis, the checkbox and counts stay.
pub const PULL_FILES_TREE_MIN_WIDTH: Pixels = px(160.);
/// The room the Files tab's diff keeps beside the tree, which narrows first: on the smallest
/// window the diff has about two thirds of the tab.
pub const PULL_FILES_DIFF_MIN_WIDTH: Pixels = px(400.);
/// Gap between the conflict editor's sheet and the window's edges: the editor covers the
/// window like a dialog (the scrim shows around it) while giving its three panes and the
/// result nearly the whole window.
pub const CONFLICT_EDITOR_INSET: Pixels = px(24.);
/// Width of a colour theme card in Settings → Appearance (Dark theme, Light theme): seven
/// fit in one line of the content column with a 12 px gap (7 × 86 + 6 × 12 = 674 ≤ 680, and
/// eight would not), so the twenty-one themes of an appearance fill three lines.
pub const THEME_CARD_WIDTH: Pixels = px(86.);
/// Height of a colour theme card's miniature (desk, sheet and three syntax-coloured lines),
/// in the proportions of a window.
pub const THEME_CARD_HEIGHT: Pixels = px(60.);
/// Height of the band at the top and bottom edge of a list where a drag scrolls the list
/// (`drag`): deeper into the band scrolls faster.
pub const DRAG_EDGE_BAND: Pixels = px(40.);
/// The most a dragging list scrolls in one autoscroll tick (about a frame), at the very edge.
pub const DRAG_AUTOSCROLL_STEP: Pixels = px(18.);
/// Thickness of the drop line drawn between rows while a row is dragged.
pub const DRAG_DROP_LINE: Pixels = px(2.);
/// Widest a drag ghost (the label that follows the pointer) grows before its text ends in an
/// ellipsis.
pub const DRAG_GHOST_MAX_WIDTH: Pixels = px(320.);
/// Horizontal padding inside a 24 px button.
pub const BUTTON_PADDING_SM: Pixels = px(8.);
/// Horizontal padding inside a 28 px button.
pub const BUTTON_PADDING_MD: Pixels = px(10.);
/// Horizontal padding inside a 32 px button.
pub const BUTTON_PADDING_LG: Pixels = px(14.);
/// How far left of its 14 px box a leading left chevron's ink starts: Lucide draws the
/// chevron in the middle of its 24-unit grid (the stroke's left end at 8.25 units, 4.8 px at
/// 14 px), so a flush back link ("‹ Pull requests") pulls its icon this much further left for
/// the visible chevron to line up with the title under it.
pub const CHEVRON_INK_INSET: Pixels = px(5.);
/// The room a stash's title keeps beside the detail header's actions (Create branch…, Drop,
/// Pop, Apply stash) before the actions wrap onto a second line under it: on a small window
/// the actions no longer squeeze the title to nothing.
pub const STASH_TITLE_MIN_WIDTH: Pixels = px(160.);
/// Narrowest a run's jobs column gets ([`RUN_JOBS_WIDTH`] otherwise) when the log beside it
/// needs the room: the runs list keeps its width for its one row of filters, so on the
/// smallest window the run's detail has about 320 px for both.
pub const RUN_JOBS_MIN_WIDTH: Pixels = px(140.);
/// The room a job's steps and log keep beside the jobs column, which narrows first: what the
/// log's buttons (Re-run job, copy, save) need to stand whole.
pub const RUN_LOG_MIN_WIDTH: Pixels = px(184.);
/// The room a run's title keeps beside the detail header's buttons (Re-run, Cancel run, copy
/// link, open on GitHub) before the buttons wrap onto a second line under it.
pub const RUN_TITLE_MIN_WIDTH: Pixels = px(160.);
/// Distance from a list's edge to its rows' text at the default density; views
/// read `Theme::row_text_inset`, which tightens it to 12 when compact.
pub const ROW_TEXT_INSET: Pixels = px(16.);
/// Side of one square of the checkerboard drawn behind a transparent image (the image diff's
/// stage).
pub const IMAGE_CHECKER_SQUARE: Pixels = px(8.);
/// Horizontal padding inside a list row's fill at the default density; views read
/// `Theme::row_padding`. With the 8 px a list keeps around its rows it makes
/// [`ROW_TEXT_INSET`].
pub const ROW_PADDING: Pixels = px(8.);
/// Width of the blame sheet's gutter: a short commit id, the author's name and the
/// change's age, left of the file's line numbers.
pub const BLAME_GUTTER_WIDTH: Pixels = px(248.);
/// Width of the bar at the gutter's left edge whose strength shows a line's age.
pub const BLAME_AGE_BAR_WIDTH: Pixels = px(3.);
/// Width of the commit list in the file history sheet; the commit's diff of the file
/// takes the rest.
pub const FILE_HISTORY_LIST_WIDTH: Pixels = px(380.);
/// Height of the unfolded checks of a commit in History's commit page.
pub const DETAIL_CHECKS_HEIGHT: Pixels = px(240.);
/// Width of the Code screen's file tree; the splitter resizes it between
/// [`CODE_TREE_MIN_WIDTH`] and [`CODE_TREE_MAX_WIDTH`].
pub const CODE_TREE_WIDTH: Pixels = px(280.);
/// Narrowest the Code screen's file tree gets.
pub const CODE_TREE_MIN_WIDTH: Pixels = px(180.);
/// Widest the Code screen's file tree gets.
pub const CODE_TREE_MAX_WIDTH: Pixels = px(520.);
/// Width of the About column beside the README on the Code screen (description, topics,
/// counts, contributors).
pub const CODE_ABOUT_WIDTH: Pixels = px(280.);
/// The width of the Code screen's content pane (the window less the sidebar and the file
/// tree) from which About stands beside the README; under it About follows the README in
/// the same column. It is the room the README needs to keep
/// [`CONVERSATION_TIMELINE_MIN_WIDTH`] beside the column: 16 + 440 + 24 + 280 + 16.
pub const CODE_ABOUT_BESIDE_FROM: Pixels = px(776.);
/// Width of the line-number column in the Code screen's search results: five digits of
/// the code font, right-aligned.
pub const CODE_SEARCH_LINE_WIDTH: Pixels = px(44.);
