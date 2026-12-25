//! "Split commit…": one commit becomes two.
//!
//! [`open`] reads the commit in the background and says in a sentence why it cannot be split
//! (a merge, merges above it, no changed file); otherwise it opens [`SplitCommitSheet`]: the
//! commit's files with a checkbox each, the selected file's diff with the line selection of
//! Changes, and the two messages. What is checked or picked goes into the *first* commit;
//! the rest is the second one, which starts with the original's message.
//!
//! # Keyboard
//!
//! In the file list ↑ and ↓ show a file, Space puts it in or takes it out, and Enter moves to
//! its diff, where Space, `X` and Enter pick lines and hunks as in Changes; Esc there
//! returns to the files. Tab reaches the messages, Ctrl+Enter splits, Esc closes.
//!
//! # Splitting
//!
//! The split is one undoable job ([`rewrite::split_commit`]). The sheet stays open until it has
//! an answer, so a refusal or a signing failure costs none of the choices; then History
//! shows the second commit. A commit that is already pushed is marked as such while the user
//! chooses, instead of asking in a second dialog that would replace this one.

mod choice;

use std::ops::Range;
use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, Styled as _,
    Subscription, Task, UniformListScrollHandle, Window, actions, div, uniform_list,
};
use lycoris_diff::{FileDiff, LineSelection, PatchMode};
use lycoris_git::{Interrupt, Oid, PlanError, Repository, SplitMessage, SplitRequest};
use lycoris_state::{NewNotice, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, Checkbox, Dialog, DialogWidth, DiffViewEvent, LineSelectionMode, ListRow, PathLabel,
    RowSelection, StatusLetter, StyledExt as _, Surface, TextArea, TextAreaEvent, menu_actions,
};

use self::choice::{EmptyHalf, SplitFile, empty_half, file_counts, parts, split_files};
use super::detail::file_change;
use crate::diff_pane::{DiffFile, DiffPane, DiffPaneEvent, DiffSource};
use crate::operations::rewrite::{
    self, FIRST_HALF_EMPTY, MERGE_NOT_SPLIT, SECOND_HALF_EMPTY, Split,
};
use crate::operations::{PUSHED_HISTORY_WARNING, Refusal};
use crate::shell::{close_dialog, close_if_shown, dialog_handler};
use crate::{Shell, notices};

/// The command's name in the menu and the palette.
pub(crate) const SPLIT_COMMIT: &str = "Split commit…";
/// Refusal: the commit changes nothing.
const NOTHING_TO_SPLIT: &str = "This commit changes no files, so there is nothing to split";
/// Shown while the diff hides whitespace and so cannot make patches.
const WHOLE_FILES_ONLY: &str = "Show whitespace changes in the diff to pick single lines";

/// The file list's key context.
const FILES_CONTEXT: &str = "SplitFiles";
/// The diff's key context.
const DIFF_CONTEXT: &str = "SplitDiff";

actions!(
    split_commit,
    [
        /// Puts the selected file into the first commit, or takes it out.
        ToggleSplitFile,
        /// Moves the keyboard from the file list to the file's diff.
        PreviewSplitFile,
        /// Moves the keyboard from the diff back to the file list.
        BackToFiles,
    ]
);

/// What the sheet needs to know about the commit, read off the UI thread.
struct Opened {
    summary: SharedString,
    message: String,
    files: Vec<SplitFile>,
    pushed: bool,
}

/// Reads `commit`; `Err` is the sentence saying why it cannot be split.
fn read(repository: &Repository, commit: Oid) -> Result<Result<Opened, String>, PlanError> {
    let detail = repository.commit(commit)?;
    if detail.parents.len() > 1 {
        return Ok(Err(MERGE_NOT_SPLIT.to_owned()));
    }
    // The checks of every history edit: on the branch, no merge above.
    if let Err(error) = repository.history_plan(detail.parents.first().copied()) {
        return match Refusal::of(&error) {
            Some(refusal) => Ok(Err(refusal.message())),
            None => Err(error),
        };
    }
    let files = split_files(repository.commit_files(commit, &Interrupt::new())?);
    if files.is_empty() {
        return Ok(Err(NOTHING_TO_SPLIT.to_owned()));
    }
    Ok(Ok(Opened {
        summary: detail.summary.to_str_lossy().into_owned().into(),
        message: detail.message.to_str_lossy().trim().to_owned(),
        files,
        pushed: rewrite::reaches_pushed(repository, commit)?,
    }))
}

/// The split editor (module docs).
pub struct SplitCommitSheet {
    model: Entity<RepositoryModel>,
    commit: Oid,
    summary: SharedString,
    files: Vec<SplitFile>,
    selected: usize,
    /// Whether the split rewrites commits a remote has.
    pushed: bool,
    /// The original message as the second field starts with it: left alone, the second commit
    /// keeps the original's bytes.
    original: String,
    first: Entity<TextArea>,
    second: Entity<TextArea>,
    list_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    pane: Entity<DiffPane>,
    /// Why the last attempt was refused, until something changes.
    refused: Option<SharedString>,
    /// The running split.
    running: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for SplitCommitSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SplitCommitSheet")
            .field("commit", &self.commit)
            .field("files", &self.files.len())
            .field("selected", &self.selected)
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

impl SplitCommitSheet {
    /// Opens the split sheet on `commit` of `model`'s current branch, or posts why it cannot be
    /// split.
    pub fn open(model: &Entity<RepositoryModel>, commit: Oid, window: &mut Window, cx: &mut App) {
        let Some(repository) = model.read(cx).repository().cloned() else {
            return;
        };
        let repo = model.read(cx).id;
        let opened = cx.background_spawn(async move { read(&repository, commit) });
        let (model, window_handle) = (model.clone(), window.window_handle());
        cx.spawn(async move |cx| {
            let opened = opened.await;
            let _ = window_handle.update(cx, |_, window, cx| match opened {
                Ok(Ok(opened)) => {
                    Shell::open_dialog(window, cx, |window, cx| {
                        SplitCommitSheet::new(model, commit, opened, window, cx)
                    });
                }
                Ok(Err(sentence)) => {
                    notices::post(NewNotice::warning(sentence).scope(repo), cx);
                }
                Err(error) => {
                    notices::post(
                        NewNotice::error("Couldn't read the commit to split")
                            .caused_by(&error)
                            .scope(repo),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn new(
        model: Entity<RepositoryModel>,
        commit: Oid,
        opened: Opened,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let pane = cx.new(|cx| DiffPane::new(window, cx));
        let view = pane.read(cx).view().clone();
        let field = |placeholder: &'static str, text: &str, cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextArea::new(cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
                    .with_text(text)
                    .rows(2, 4)
            })
        };
        let first = field("Message of the first commit", "", cx);
        let second = field("Message of the second commit", &opened.message, cx);
        let on_edit = |this: &mut Self, _, event: &TextAreaEvent, cx: &mut Context<'_, Self>| {
            if matches!(event, TextAreaEvent::Changed) {
                this.refused = None;
                cx.notify();
            }
        };
        let subscriptions = vec![
            cx.subscribe(&first, on_edit),
            cx.subscribe(&second, on_edit),
            cx.subscribe(&view, |this, _, event, cx| this.on_diff_event(event, cx)),
            cx.subscribe(&pane, |this, _, event, cx| match event {
                DiffPaneEvent::Loaded => this.show_choice(cx),
                DiffPaneEvent::NextFile => this.move_selection(1, cx),
                DiffPaneEvent::PreviousFile => this.move_selection(-1, cx),
            }),
        ];
        let list_focus = cx.focus_handle().tab_stop(true);
        list_focus.focus(window, cx);
        let mut sheet = SplitCommitSheet {
            model,
            commit,
            summary: opened.summary,
            files: opened.files,
            selected: 0,
            pushed: opened.pushed,
            original: opened.message,
            first,
            second,
            list_focus,
            scroll: UniformListScrollHandle::new(),
            pane,
            refused: None,
            running: None,
            _subscriptions: subscriptions,
        };
        sheet.select(0, cx);
        sheet
    }

    /// The field of the first commit's message.
    pub fn first_message(&self) -> &Entity<TextArea> {
        &self.first
    }

    /// The field of the second commit's message.
    pub fn second_message(&self) -> &Entity<TextArea> {
        &self.second
    }

    /// The pane showing the selected file's diff.
    pub fn pane(&self) -> &Entity<DiffPane> {
        &self.pane
    }

    /// The line beside the buttons: what is missing, why the split was refused, or the
    /// warning about pushed commits.
    pub fn status_text(&self, cx: &App) -> Option<SharedString> {
        self.status(cx).map(|(text, _)| text)
    }

    /// Shows file `index` in the diff.
    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(file) = self.files.get(index) else {
            return;
        };
        self.selected = index;
        let mut shown = DiffFile::new(DiffSource::Commit(self.commit), file.path());
        shown.old_path = file.renamed_from();
        let mode = (!file.whole_only).then(|| LineSelectionMode {
            hunk_action: "Toggle hunk".into(),
            selected_word: "in the first commit".into(),
            patch: PatchMode::Stage,
        });
        let model = self.model.clone();
        self.pane.update(cx, |pane, cx| {
            // Off while the previous file's diff is still drawn.
            pane.set_line_selection(None, cx);
            pane.show(&model, shown, cx);
            pane.set_line_selection(mode, cx);
        });
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<'_, Self>) {
        let last = self.files.len().saturating_sub(1);
        let index = self.selected.saturating_add_signed(by).min(last);
        if index != self.selected {
            self.select(index, cx);
        }
    }

    /// The selected file's diff, when the one in the view is that file's and is complete.
    fn shown_diff(&self, cx: &App) -> Option<Arc<FileDiff>> {
        let file = self.files.get(self.selected)?;
        let diff = self.pane.read(cx).current_diff(cx)?;
        (diff.path() == Some(file.path().as_bstr())).then_some(diff)
    }

    /// Draws the selected file's choice as the diff's picked lines.
    fn show_choice(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(file), Some(diff)) = (self.files.get(self.selected), self.shown_diff(cx)) else {
            return;
        };
        if self.pane.read(cx).line_selection_enabled() {
            let lines = file.lines_in(&diff);
            let view = self.pane.read(cx).view().clone();
            view.update(cx, |view, cx| view.set_selection(&lines, cx));
        }
        cx.notify();
    }

    fn on_diff_event(&mut self, event: &DiffViewEvent, cx: &mut Context<'_, Self>) {
        if self.running.is_some() || !self.pane.read(cx).line_selection_enabled() {
            return;
        }
        let Some(diff) = self.shown_diff(cx) else {
            return;
        };
        let picked = self.pane.read(cx).view().read(cx).selection().clone();
        let lines = match event {
            DiffViewEvent::SelectionChanged => picked,
            DiffViewEvent::HunkAction(hunk) => {
                let whole = LineSelection::hunk(&diff, *hunk);
                let mut lines = picked;
                if whole.iter().all(|id| lines.contains(id)) {
                    for id in whole.iter() {
                        lines.remove(id);
                    }
                } else {
                    lines.extend(whole.iter());
                }
                lines
            }
            DiffViewEvent::FileAction => {
                self.toggle(self.selected, cx);
                return;
            }
            _ => return,
        };
        if let Some(file) = self.files.get_mut(self.selected) {
            file.pick(&diff, &lines);
        }
        self.refused = None;
        self.show_choice(cx);
    }

    /// Puts file `index` into the first commit, or takes it out.
    fn toggle(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.running.is_some() {
            return;
        }
        if let Some(file) = self.files.get_mut(index) {
            file.toggle();
            self.refused = None;
            if index == self.selected {
                self.show_choice(cx);
            }
            cx.notify();
        }
    }

    /// What is missing before the commit can be split, as a sentence.
    fn missing(&self, cx: &App) -> Option<&'static str> {
        match empty_half(&self.files) {
            Some(EmptyHalf::First) => return Some(FIRST_HALF_EMPTY),
            Some(EmptyHalf::Second) => return Some(SECOND_HALF_EMPTY),
            None => {}
        }
        if self.first.read(cx).text().trim().is_empty() {
            Some("Write the first commit's message")
        } else if self.second.read(cx).text().trim().is_empty() {
            Some("Write the second commit's message")
        } else {
            None
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.running.is_some() {
            return;
        }
        if self.missing(cx).is_some() {
            // The status line says what; the first message is what is usually missing.
            if empty_half(&self.files).is_none() && self.first.read(cx).text().trim().is_empty() {
                self.first.focus_handle(cx).focus(window, cx);
            }
            return;
        }
        let second = self.second.read(cx).text().to_owned();
        let request = SplitRequest {
            commit: self.commit,
            first: parts(&self.files),
            first_message: SplitMessage::Text(self.first.read(cx).text().to_owned()),
            second_message: if second == self.original {
                SplitMessage::Original
            } else {
                SplitMessage::Text(second)
            },
        };
        let split = rewrite::split_commit(&self.model, request, self.pushed, cx);
        self.running = Some(cx.spawn_in(window, async move |this, cx| {
            let split = split.await;
            this.update_in(cx, |this, window, cx| {
                this.running = None;
                match split {
                    Split::Done(second) => {
                        close_if_shown(cx.entity_id(), window, cx);
                        // Not in this update: showing the commit goes through the shell.
                        window.defer(cx, move |window, cx| super::show_commit(second, window, cx));
                    }
                    Split::Refused(sentence) => {
                        this.pushed |= sentence == PUSHED_HISTORY_WARNING;
                        this.refused = Some(sentence.into());
                    }
                    // The queue posted why.
                    Split::Failed => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // A split that already runs is not stopped: it still says so when it is done, with Undo.
        if let Some(running) = self.running.take() {
            running.detach();
        }
        close_dialog(window, cx);
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<gpui::AnyElement> {
        let focused = self.list_focus.is_focused(window);
        range
            .filter_map(|index| {
                let file = self.files.get(index)?;
                let path = file.path();
                let path = path.to_str_lossy();
                let (directory, name) = PathLabel::split(&path);
                let selected = self.selected == index;
                let selection = match (selected, focused) {
                    (false, _) => RowSelection::None,
                    (true, true) => RowSelection::Focused,
                    (true, false) => RowSelection::Unfocused,
                };
                let sheet = cx.weak_entity();
                Some(
                    ListRow::new(("split-file", index))
                        .surface(Surface::Raised)
                        .leading(
                            Checkbox::new(("split-check", index), file.check()).on_change(
                                move |_, _, cx| {
                                    sheet.update(cx, |sheet, cx| sheet.toggle(index, cx)).ok();
                                },
                            ),
                        )
                        .label(name.to_owned())
                        .label_middle()
                        .secondary(directory.trim_end_matches('/').to_owned())
                        .secondary_middle()
                        .trailing(StatusLetter::new(file_change(file.status)))
                        .selection(selection)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.list_focus.focus(window, cx);
                            this.select(index, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_files(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "split-files".into())
            .key_context(FILES_CONTEXT)
            .track_focus(&self.list_focus)
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.move_selection(1, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.move_selection(-1, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleSplitFile, _, cx| {
                this.toggle(this.selected, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviewSplitFile, window, cx| {
                this.pane.focus_handle(cx).focus(window, cx);
            }))
            .flex_none()
            .w(metrics::PULL_FILES_TREE_WIDTH)
            .h_full()
            .child(
                uniform_list(
                    "split-file-rows",
                    self.files.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.render_rows(range, window, cx)
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
    }

    /// One of the two messages under its heading.
    fn render_message(
        heading: &'static str,
        files: usize,
        field: &Entity<TextArea>,
        cx: &App,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let count = if files == 1 {
            "1 file".to_owned()
        } else {
            format!("{} files", lycoris_ui::count(files as u64, cx))
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_secondary)
                    .child(heading)
                    .child(div().text_color(theme.colors.text_tertiary).child(count)),
            )
            .child(field.clone())
    }

    /// The line beside the buttons: what is missing, why it was refused, or the warning.
    fn status(&self, cx: &App) -> Option<(SharedString, gpui::Hsla)> {
        let colors = cx.theme().colors;
        if self.running.is_some() {
            return None;
        }
        if let Some(refused) = &self.refused {
            return Some((refused.clone(), colors.danger));
        }
        let selected_whole = self
            .files
            .get(self.selected)
            .is_some_and(|file| file.whole_only);
        if let Some(missing) = self.missing(cx) {
            let hint = empty_half(&self.files) == Some(EmptyHalf::First)
                && !selected_whole
                && !self.pane.read(cx).allows_patches();
            let text = if hint { WHOLE_FILES_ONLY } else { missing };
            return Some((text.into(), colors.text_tertiary));
        }
        self.pushed
            .then(|| (PUSHED_HISTORY_WARNING.into(), colors.warning))
    }
}

impl Focusable for SplitCommitSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for SplitCommitSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let (first_files, second_files) = file_counts(&self.files);
        let status = self.status(cx);
        let ready = self.missing(cx).is_none();
        let panes = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(self.render_files(cx))
            .child(
                div()
                    .debug_selector(|| "split-diff".into())
                    .key_context(DIFF_CONTEXT)
                    .on_action(cx.listener(|this, _: &BackToFiles, window, cx| {
                        this.list_focus.focus(window, cx);
                    }))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .rounded(metrics::RADIUS_MD)
                    .bg(colors.bg_panel)
                    .child(self.pane.clone()),
            );
        let messages = div()
            .debug_selector(|| "split-messages".into())
            .flex()
            .flex_none()
            .gap_3()
            .child(Self::render_message(
                "First commit",
                first_files,
                &self.first,
                cx,
            ))
            .child(Self::render_message(
                "Second commit, the rest",
                second_files,
                &self.second,
                cx,
            ));
        Dialog::new("split-commit", "Split commit")
            .width(DialogWidth::Window)
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .text_color(colors.text_secondary)
                    .child(format!(
                        "{} {}. Check what goes into the first commit.",
                        super::short(self.commit),
                        self.summary
                    )),
            )
            .child(panes)
            .child(messages)
            .footer(
                div()
                    .debug_selector(|| "split-status".into())
                    .flex_1()
                    .min_w_0()
                    .type_style(typography.sm())
                    .children(
                        status.map(|(text, color)| div().truncate().text_color(color).child(text)),
                    ),
            )
            .footer(
                Button::new("split-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new("split-confirm", "Split commit")
                    .primary()
                    .disabled(!ready)
                    .loading(self.running.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            )
    }
}
