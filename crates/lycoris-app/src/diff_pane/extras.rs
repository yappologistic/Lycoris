//! The diff menu's entries that take the shown file somewhere else:
//!
//! - **Copy selection as patch**: the selected changed lines as a patch that applies
//!   to the diff's old side, built by lycoris-diff's line-selection patch (the same one
//!   staging uses), so it passes `git apply --check` there.
//! - **Copy path**, **Copy relative path**: the shown file's path, whatever the diff is of
//!   (a commit, a stash, a comparison, local changes). The absolute one is offered while
//!   the repository has a working tree; neither reads the disk.
//! - **Restore file from this commit**: for a commit's file, writes the file as
//!   that commit has it to the index and the working tree through
//!   [`crate::patches::restore_file`] (one undoable Job).
//! - **Open in diff tool**: `git difftool` with the `[integrations] diff_tool`
//!   setting, run as a Job; while no tool is set the entry opens that setting instead.
//! - **Copy link to this line**: the same GitHub blob URL "Open on GitHub at this
//!   line" opens, with the full commit SHA, to the clipboard.

use bstr::ByteSlice as _;
use gpui::{App, ClipboardItem, Context, WeakEntity};
use lycoris_diff::{Content, FileStatus, PatchMode, selection_patch};
use lycoris_git::{DiffToolOutcome, Oid};
use lycoris_state::{Job, NewNotice};
use lycoris_ui::{Menu, MenuEntry};

use super::{DiffPane, DiffSource};
use crate::screens::settings::{Page, SettingsScreen};
use crate::{AppState, Screen, notices};

/// The label of the diff tool entry while no tool is set.
pub(crate) const CHOOSE_DIFF_TOOL: &str = "Choose a diff tool…";

/// Every file menu's name for copying the file's absolute path.
pub(crate) const COPY_PATH: &str = "Copy path";
/// Every file menu's name for copying the file's path inside the repository.
pub(crate) const COPY_RELATIVE_PATH: &str = "Copy relative path";

/// What the extra entries may do for the shown file, read when the menu opens.
pub(super) struct Extras {
    pane: WeakEntity<DiffPane>,
    /// Some changed lines are selected in a text diff.
    selection: bool,
    /// The file has a version at a commit to restore.
    restore: bool,
    /// The shown file's path in the working tree; `None` without one (a bare repository).
    absolute: Option<String>,
    /// The shown file's path inside the repository; `None` while no file is shown.
    relative: Option<String>,
    /// `Some` when a diff tool can open this diff: the configured tool, empty when unset.
    diff_tool: Option<String>,
}

impl Extras {
    /// Appends "Copy selection as patch" and the two path entries (beside "Copy patch")
    /// and, for a commit's file, "Restore file from this commit" as a group of its own.
    pub(super) fn add_to(&self, menu: Menu) -> Menu {
        let copy = {
            let pane = self.pane.clone();
            MenuEntry::new("Copy selection as patch", move |_, cx| {
                pane.update(cx, DiffPane::copy_selection_patch).ok();
            })
            .disabled(!self.selection)
        };
        let mut menu = menu.entry(copy);
        for (label, text) in [
            (COPY_PATH, self.absolute.clone()),
            (COPY_RELATIVE_PATH, self.relative.clone()),
        ] {
            if let Some(text) = text {
                menu = menu.entry(MenuEntry::new(label, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }));
            }
        }
        if !self.restore {
            return menu;
        }
        let pane = self.pane.clone();
        menu.separator().entry(MenuEntry::new(
            crate::patches::RESTORE_SHOWN_FILE,
            move |_, cx| {
                pane.update(cx, DiffPane::restore_version).ok();
            },
        ))
    }

    /// "Open in diff tool", or the entry that opens its setting while no tool is set;
    /// `None` when a diff tool cannot open this diff. It joins the menu's open entries.
    pub(super) fn diff_tool_entry(&self) -> Option<MenuEntry> {
        let tool = self.diff_tool.as_ref()?;
        if tool.is_empty() {
            return Some(MenuEntry::new(CHOOSE_DIFF_TOOL, |_, cx| {
                open_diff_tool_setting(cx);
            }));
        }
        let pane = self.pane.clone();
        Some(MenuEntry::new("Open in diff tool", move |_, cx| {
            pane.update(cx, DiffPane::open_in_diff_tool).ok();
        }))
    }
}

/// "Copy link to this line" for the file's GitHub page `url`.
pub(super) fn copy_link_entry(url: String) -> MenuEntry {
    MenuEntry::new("Copy link to this line", move |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
    })
}

/// The commit whose version of the file "Restore file from this commit" writes back: a commit's
/// file or a range's new side. `None` for local and stash diffs.
fn restorable_commit(source: &DiffSource) -> Option<Oid> {
    match source {
        DiffSource::Commit(oid) | DiffSource::Range { to: oid, .. } => Some(*oid),
        DiffSource::Unstaged
        | DiffSource::Staged
        | DiffSource::Untracked(_)
        | DiffSource::Conflict(_)
        | DiffSource::Stash(_)
        | DiffSource::StashUntracked(_) => None,
    }
}

/// Whether a diff tool can open the diff: there are two sides to compare.
fn has_two_sides(source: &DiffSource) -> bool {
    !matches!(source, DiffSource::Untracked(_) | DiffSource::Conflict(_))
}

/// The configured diff tool, empty when none.
fn diff_tool(cx: &App) -> String {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .integrations
        .diff_tool
        .trim()
        .to_owned()
}

/// Shows Settings at the Git page, where the "Diff tool" row is.
pub(crate) fn open_diff_tool_setting(cx: &mut App) {
    crate::navigation::in_main_window(cx, |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let screen = shell.update(cx, |shell, cx| {
            shell.navigate(Screen::Settings, window, cx);
            shell.screen_view(Screen::Settings)
        });
        if let Some(screen) = screen.and_then(|view| view.downcast::<SettingsScreen>().ok()) {
            screen.update(cx, |screen, cx| screen.show_page(Page::Git, window, cx));
        }
    });
}

impl DiffPane {
    /// What the menu's extra entries may do for the shown file.
    pub(super) fn extras(&self, cx: &mut Context<'_, Self>) -> Extras {
        let view = self.view.read(cx);
        let shown = view.file();
        let selection = shown.is_some_and(|file| matches!(file.content, Content::Text(_)))
            && !view.selection().is_empty();
        let source = self.file.as_ref().map(|file| &file.source);
        let relative = self
            .file
            .as_ref()
            .map(|file| file.path.to_str_lossy().into_owned());
        let work_dir = self
            .model
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|model| model.read(cx).repository().map(|r| r.work_dir().to_owned()));
        let absolute = work_dir
            .zip(relative.as_ref())
            .map(|(dir, relative)| dir.join(relative).to_string_lossy().into_owned());
        Extras {
            pane: cx.weak_entity(),
            selection,
            restore: self.can_restore_version(cx),
            absolute,
            relative,
            diff_tool: source
                .filter(|source| has_two_sides(source))
                .map(|_| diff_tool(cx)),
        }
    }

    /// Whether "Restore file from this commit" applies: a commit's file that the commit does not
    /// delete.
    pub fn can_restore_version(&self, cx: &App) -> bool {
        let deleted = self
            .view
            .read(cx)
            .file()
            .is_some_and(|file| file.status == FileStatus::Deleted);
        !deleted
            && self
                .file
                .as_ref()
                .and_then(|file| restorable_commit(&file.source))
                .is_some()
    }

    /// Copies the selected changed lines as a patch against the diff's old side.
    pub fn copy_selection_patch(&mut self, cx: &mut Context<'_, Self>) {
        let view = self.view.read(cx);
        let Some(file) = view.file() else {
            return;
        };
        if view.selection().is_empty() {
            return;
        }
        if let Some(patch) = selection_patch(file, view.selection(), PatchMode::Stage) {
            cx.write_to_clipboard(ClipboardItem::new_string(patch.to_str_lossy().into_owned()));
        }
    }

    /// "Restore file from this commit": the shown file as the diff's commit has it, to the index and
    /// the working tree.
    pub fn restore_version(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(file), Some(model)) = (
            self.file.as_ref(),
            self.model.as_ref().and_then(WeakEntity::upgrade),
        ) else {
            return;
        };
        let Some(commit) = restorable_commit(&file.source) else {
            return;
        };
        let path = file.path.clone();
        crate::patches::restore_file(&model, commit, path, cx);
    }

    /// "Open in diff tool": the shown file's two sides in the configured tool, as a Job
    /// that ends when the tool closes. Failures are posted as notices.
    pub fn open_in_diff_tool(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(file), Some(model)) = (
            self.file.as_ref(),
            self.model.as_ref().and_then(WeakEntity::upgrade),
        ) else {
            return;
        };
        let tool = diff_tool(cx);
        if tool.is_empty() {
            open_diff_tool_setting(cx);
            return;
        }
        let target = file.source.target();
        let path = file.path.clone();
        let name = crate::patches::file_name(path.as_bstr());
        let repo = model.read(cx).id;
        let job_tool = tool.clone();
        let job = Job::local(format!("Showing {name} in {tool}"), move |job| {
            job.repository()
                .run_diff_tool(&job_tool, &target, path.as_bstr(), job.interrupt())
        });
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.extra_job = Some(cx.spawn(async move |_, cx| {
            // Failures to run git at all are posted by the queue.
            let Ok(outcome) = task.await else {
                return;
            };
            let notice = match outcome.value {
                DiffToolOutcome::Closed => return,
                DiffToolOutcome::Unsupported => {
                    NewNotice::info(format!("{tool} can't open this diff of {name}"))
                }
                DiffToolOutcome::Failed { code, message } => {
                    let ended = match code {
                        Some(code) => format!("{tool} exited with code {code}"),
                        None => format!("{tool} was stopped"),
                    };
                    let detail =
                        message.map_or(ended, |message| message.to_str_lossy().into_owned());
                    NewNotice::warning(format!("Couldn't open {name} in {tool}")).detail(detail)
                }
            };
            cx.update(|cx| notices::post(notice.scope(repo), cx));
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_commits_file_has_a_version_to_restore() {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        let other: Oid = "cd".repeat(20).parse().unwrap();
        assert_eq!(restorable_commit(&DiffSource::Commit(oid)), Some(oid));
        assert_eq!(
            restorable_commit(&DiffSource::Range {
                from: other,
                to: oid
            }),
            Some(oid)
        );
        assert_eq!(restorable_commit(&DiffSource::Staged), None);
        assert_eq!(restorable_commit(&DiffSource::Stash(oid)), None);
    }

    #[test]
    fn a_diff_tool_needs_two_sides() {
        assert!(has_two_sides(&DiffSource::Unstaged));
        assert!(!has_two_sides(&DiffSource::Untracked("a".into())));
        assert!(!has_two_sides(&DiffSource::Conflict("a".into())));
    }
}
