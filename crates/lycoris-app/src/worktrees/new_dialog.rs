//! "New worktree" (Ctrl+Shift+W): a folder and the branch to check out in it.
//!
//! - **New branch**: a name and a starting point (the current branch when left empty).
//! - **Existing branch**: the local branches, filtered by what is typed. A branch that is
//!   checked out in another worktree is disabled and says `Checked out in <folder>`: git
//!   refuses to check a branch out twice, so the app never asks it to.
//!
//! The folder starts as the default for the branch (`[worktrees] folder`, else
//! `<repository>-worktrees/<branch>` beside the repository) and follows the branch until
//! the user edits it. Everything shown comes from the repository's snapshot and the
//! worktree list in memory; git runs only when "Create" is pressed, as a job.

use std::path::PathBuf;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
};
use lycoris_assets::IconName;
use lycoris_git::{BranchKind, WorktreeBranch};
use lycoris_state::{RepositoryModel, WorktreeLists};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, Dialog, DialogWidth, LazyRow, ListRow, RowSelection, Segmented, StyledExt as _,
    Surface, TextInput, TextInputEvent, menu_actions,
};

use crate::Shell;
use crate::navigation::in_main_window;
use crate::repositories::{close_if_showing, destination_in};
use crate::shell::{close_dialog, dialog_handler};

/// Opens "New worktree" for the active repository; nothing happens without one.
pub(super) fn open(cx: &mut App) {
    let (Some(model), Some(lists)) = (super::active(cx), super::lists(cx)) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            NewWorktreeDialog::new(model, lists, window, cx)
        });
    });
}

/// Which branch the new worktree checks out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchMode {
    /// A branch created for it.
    New,
    /// A local branch that exists.
    Existing,
}

/// What the dialog says before the first commit, when the new branch would start at `HEAD`:
/// git's answer would be "invalid reference: HEAD", about a starting point nobody typed.
const NO_COMMIT_YET: &str = "This repository has no commits yet, so a worktree has nothing to check out. Make the first commit, then add the worktree.";

/// One local branch offered in "Existing branch".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchOption {
    /// The short branch name.
    pub name: SharedString,
    /// The folder of the worktree that has it checked out, as shown; such a branch cannot
    /// be chosen.
    pub checked_out_in: Option<SharedString>,
}

/// The dialog.
pub struct NewWorktreeDialog {
    model: Entity<RepositoryModel>,
    lists: Entity<WorktreeLists>,
    mode: BranchMode,
    /// The new branch's name, or the filter over the existing branches.
    branch: Entity<TextInput>,
    /// Where a new branch starts.
    start: Entity<TextInput>,
    path: Entity<TextInput>,
    /// The user typed in the folder field: it no longer follows the branch.
    path_edited: bool,
    /// The name of the highlighted branch among [`NewWorktreeDialog::options`]; `None` is the
    /// first, and a branch no longer listed is none: the folder still has its name. Not a
    /// position: a branch made in a terminal moves the rows.
    highlighted: Option<SharedString>,
    /// Keeps the highlighted branch in view.
    scroll: ScrollHandle,
    /// What stopped the last attempt, shown above the buttons.
    error: Option<SharedString>,
    /// The running job; the button shows progress while it is set.
    adding: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl std::fmt::Debug for NewWorktreeDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewWorktreeDialog")
            .field("mode", &self.mode)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl NewWorktreeDialog {
    fn new(
        model: Entity<RepositoryModel>,
        lists: Entity<WorktreeLists>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let current = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| snapshot.head.branch_name().map(ToString::to_string))
            .unwrap_or_else(|| "HEAD".to_owned());
        let field = |placeholder: String, window: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
            })
        };
        let branch = field("Branch name".to_owned(), window, cx);
        let start = field(current, window, cx);
        let path = field(String::new(), window, cx);
        let subscriptions = [
            cx.subscribe(&branch, |this, _, event: &TextInputEvent, cx| {
                if *event == TextInputEvent::Changed {
                    this.highlighted = None;
                    this.scroll.scroll_to_item(0);
                    this.branch_changed(cx);
                }
            }),
            cx.subscribe(&path, |this, _, event: &TextInputEvent, cx| {
                if *event == TextInputEvent::Changed {
                    this.path_edited = true;
                    this.error = None;
                    cx.notify();
                }
            }),
        ];
        branch.focus_handle(cx).focus(window, cx);
        let mut dialog = NewWorktreeDialog {
            model,
            lists,
            mode: BranchMode::New,
            branch,
            start,
            path,
            path_edited: false,
            highlighted: None,
            scroll: ScrollHandle::new(),
            error: None,
            adding: None,
            _subscriptions: subscriptions,
        };
        dialog.branch_changed(cx);
        dialog
    }

    /// Which kind of branch is being asked for.
    pub fn mode(&self) -> BranchMode {
        self.mode
    }

    /// Switches between "New branch" and "Existing branch".
    pub fn set_mode(&mut self, mode: BranchMode, cx: &mut Context<'_, Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.highlighted = None;
        let placeholder = match mode {
            BranchMode::New => "Branch name",
            BranchMode::Existing => "Filter branches",
        };
        self.branch
            .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
        self.branch_changed(cx);
    }

    /// The branch field: the new branch's name, or the filter over existing branches.
    pub fn branch_field(&self) -> &Entity<TextInput> {
        &self.branch
    }

    /// The starting-point field of a new branch.
    pub fn start_field(&self) -> &Entity<TextInput> {
        &self.start
    }

    /// The folder field.
    pub fn path_field(&self) -> &Entity<TextInput> {
        &self.path
    }

    /// What stopped the last attempt.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The local branches "Existing branch" offers, by name, less those the filter leaves
    /// out. From the snapshot and the worktree list in memory.
    pub fn options(&self, cx: &App) -> Vec<BranchOption> {
        let model = self.model.read(cx);
        let Some(snapshot) = model.snapshot() else {
            return Vec::new();
        };
        let lists = self.lists.read(cx);
        let needle = self.branch.read(cx).text().trim().to_lowercase();
        snapshot
            .branches
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local)
            .filter(|branch| {
                needle.is_empty() || branch.name.to_str_lossy().to_lowercase().contains(&needle)
            })
            .map(|branch| BranchOption {
                name: branch.name.to_str_lossy().into_owned().into(),
                checked_out_in: lists
                    .checked_out_at(model.id, branch.full_name.as_slice())
                    .map(|path| super::shown_path(path, cx).into()),
            })
            .collect()
    }

    /// The branch the worktree would check out now: the typed name, or the highlighted
    /// existing branch.
    fn chosen_branch(&self, cx: &App) -> Option<BranchOption> {
        match self.mode {
            BranchMode::New => {
                let name = self.branch.read(cx).text().trim().to_owned();
                (!name.is_empty()).then(|| BranchOption {
                    name: name.into(),
                    checked_out_in: None,
                })
            }
            BranchMode::Existing => {
                let options = self.options(cx);
                let index = self.position(&options)?;
                options.into_iter().nth(index)
            }
        }
    }

    /// Where the highlighted branch is among `options`; `None` when it is gone.
    fn position(&self, options: &[BranchOption]) -> Option<usize> {
        match &self.highlighted {
            Some(name) => options.iter().position(|option| option.name == *name),
            None => Some(0),
        }
    }

    /// The branch changed: the folder follows it unless the user edited the folder, and the
    /// last error no longer applies.
    fn branch_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.error = None;
        let chosen = self.chosen_branch(cx).map(|branch| branch.name);
        if !self.path_edited {
            let shown = chosen.as_ref().map_or_else(Default::default, |branch| {
                super::shown_path(&self.default_path(branch, cx), cx)
            });
            self.path.update(cx, |field, cx| field.set_text(&shown, cx));
        }
        if self.mode == BranchMode::Existing {
            self.highlighted = chosen;
        }
        cx.notify();
    }

    /// Where a worktree on `branch` goes by default.
    fn default_path(&self, branch: &str, cx: &App) -> PathBuf {
        super::default_path(self.model.read(cx), branch, cx)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let options = self.options(cx);
        let count = options.len();
        if self.mode != BranchMode::Existing || count == 0 {
            return;
        }
        let current = self.position(&options);
        let next = match current {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        };
        self.highlighted = options.into_iter().nth(next).map(|option| option.name);
        self.scroll.scroll_to_item(next);
        self.branch_changed(cx);
    }

    /// Creates the worktree and switches to it. What is wrong with the form, and what git
    /// refuses, is said in the dialog; a branch checked out elsewhere is refused here,
    /// without asking git.
    pub fn create(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.adding.is_some() {
            return;
        }
        let Some(chosen) = self.chosen_branch(cx) else {
            self.error = Some(match self.mode {
                BranchMode::New => "Name the new branch".into(),
                BranchMode::Existing => "Choose a branch".into(),
            });
            cx.notify();
            return;
        };
        if let Some(folder) = &chosen.checked_out_in {
            self.error = Some(format!("Checked out in {folder}").into());
            cx.notify();
            return;
        }
        let typed = self.path.read(cx).text().trim().to_owned();
        if typed.is_empty() {
            self.error = Some("Choose a folder for the worktree".into());
            cx.notify();
            return;
        }
        let snapshot = self.model.read(cx).snapshot();
        let unborn = snapshot.is_some_and(|snapshot| snapshot.head.oid().is_none());
        if unborn && self.mode == BranchMode::New && self.start.read(cx).text().trim().is_empty() {
            self.error = Some(NO_COMMIT_YET.into());
            cx.notify();
            return;
        }
        let repository = self.model.read(cx).path().to_owned();
        let base = repository.parent().unwrap_or(&repository).to_owned();
        let path = destination_in(&typed, &base, cx);
        let name = BString::from(chosen.name.as_ref());
        let branch = match self.mode {
            BranchMode::Existing => WorktreeBranch::Existing(name),
            BranchMode::New => {
                let start = self.start.read(cx).text().trim();
                WorktreeBranch::New {
                    name,
                    start: BString::from(if start.is_empty() { "HEAD" } else { start }),
                }
            }
        };
        let run = super::add_and_switch(&self.model, path, branch, cx);
        let dialog = cx.entity_id();
        self.adding = Some(cx.spawn(async move |this, cx| {
            let outcome = run.await;
            this.update(cx, |this, cx| {
                this.adding = None;
                let refusal = match &outcome {
                    Some(outcome) => super::ops::add_refusal(outcome, cx),
                    // The job failed and said so in the notice centre.
                    None => Some("Couldn't create the worktree".to_owned()),
                };
                match refusal {
                    Some(refusal) => this.error = Some(refusal.into()),
                    None => close_if_showing(dialog, cx),
                }
                cx.notify();
            })
            .ok();
        }));
        self.error = None;
        cx.notify();
    }
}

/// The row of an existing branch, at `index` in the list. Choosing it asks `dialog`; one checked
/// out elsewhere says where and cannot be chosen.
fn branch_row(
    index: usize,
    option: BranchOption,
    selected: bool,
    dialog: WeakEntity<NewWorktreeDialog>,
) -> ListRow {
    let taken = option.checked_out_in.is_some();
    let name = option.name.clone();
    let row = ListRow::new(("worktree-branch", index))
        .debug_selector(|| format!("worktree-branch-row-{index}"))
        .surface(Surface::Raised)
        .icon(IconName::GitBranch)
        .label(option.name)
        .code_label()
        .selection(if selected {
            RowSelection::Focused
        } else {
            RowSelection::None
        })
        .disabled(taken)
        .on_click(move |_, _, cx| {
            let chosen = dialog.update(cx, |this, cx| {
                this.highlighted = Some(name.clone());
                this.branch_changed(cx);
            });
            // A dialog that is gone has nothing to choose for.
            chosen.ok();
        });
    match option.checked_out_in {
        Some(folder) => row
            .secondary(format!("Checked out in {folder}"))
            .secondary_middle(),
        None => row,
    }
}

impl Focusable for NewWorktreeDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.branch.focus_handle(cx)
    }
}

impl Render for NewWorktreeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let label = |text: &'static str| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(text)
        };
        let this = cx.entity().downgrade();
        let mode = Segmented::new("worktree-branch-mode")
            .surface(Surface::Raised)
            .segment("New branch")
            .segment("Existing branch")
            .selected(match self.mode {
                BranchMode::New => 0,
                BranchMode::Existing => 1,
            })
            .on_select(move |index, _, cx| {
                let mode = if index == 0 {
                    BranchMode::New
                } else {
                    BranchMode::Existing
                };
                // A dialog that is gone has no mode to change.
                let _ = this.update(cx, |this, cx| this.set_mode(mode, cx));
            });
        let branch = div()
            .key_context("Menu")
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.step(true, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step(false, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &menu_actions::Confirm, window, cx| {
                this.create(window, cx);
            }))
            .on_action(|_: &menu_actions::Cancel, window, cx| close_dialog(window, cx))
            .child(self.branch.clone());
        let details = match self.mode {
            BranchMode::New => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label("Starting point"))
                .child(self.start.clone())
                .into_any_element(),
            BranchMode::Existing => {
                let row_height = theme.list_row_height();
                let options = self.options(cx);
                let highlighted = self.position(&options);
                let empty = options.is_empty().then(|| {
                    div()
                        .p_2()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child("No branch matches")
                });
                div()
                    .id("worktree-branches")
                    .debug_selector(|| "worktree-branches".into())
                    .max_h(metrics::TEMPLATE_LIST_HEIGHT)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(options.into_iter().enumerate().map(|(index, option)| {
                        let selected = Some(index) == highlighted;
                        let dialog = cx.weak_entity();
                        div()
                            .debug_selector(move || format!("worktree-branch-{index}"))
                            .flex_none()
                            .child(LazyRow::new(row_height, move |_, _| {
                                Some(branch_row(index, option, selected, dialog))
                            }))
                    }))
                    .children(empty)
                    .into_any_element()
            }
        };
        let error = self.error.clone().map(|error| {
            div()
                .debug_selector(|| "worktree-new-error".into())
                .type_style(typography.sm())
                .text_color(colors.danger)
                .child(error)
        });
        Dialog::new("worktree-new-dialog", "New worktree")
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::create))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(mode)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Branch"))
                            .child(branch),
                    )
                    .child(details)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Folder"))
                            .child(self.path.clone()),
                    )
                    .children(error),
            )
            .footer(
                Button::new("worktree-new-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("worktree-new-create", "Create worktree")
                    .primary()
                    .loading(self.adding.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
    }
}
