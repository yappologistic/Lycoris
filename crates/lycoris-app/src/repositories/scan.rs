//! Scan a folder for repositories: choose a folder, see every repository under
//! it as it is found, tick the ones to add.
//!
//! # The walk
//!
//! [`walk`] goes through the folder breadth first, so repositories near the top are found
//! first, at most [`MAX_DEPTH`] levels down. A folder with a `.git` entry is a repository:
//! it is reported and not entered (what is nested in it, submodules included, is its own
//! business). Hidden folders, `node_modules` and `target` are skipped, and symbolic links
//! are not followed. It costs one directory listing and one `stat` per folder and starts no
//! process.
//!
//! # Speed
//!
//! The walk runs on the background executor and sends each repository over a channel the
//! moment it is found; the dialog appends what has arrived and redraws, so the first result
//! shows as soon as it exists and the list never waits for the walk to end. A [`Walk`]
//! reports a repository before it reads anything further, which is what makes that true
//! (guarded by counting folders, not by a clock).
//!
//! Closing the dialog or "Stop" sets a flag the walk checks before every folder: that flag
//! is the only thing that ends a walk early, so the walk's task is detached rather than
//! kept (dropping a task cannot interrupt a blocking loop). Once the flag is set no further
//! folder is read. The list draws only its visible rows.
//!
//! # Keyboard
//!
//! The list has a cursor row: ↑/↓, Home/End move it, Space ticks or unticks it, a click on
//! a row does both. Enter adds the ticked repositories, Esc closes.
//!
//! # Adding
//!
//! Repositories already in the list are marked and cannot be ticked. "Add N repositories"
//! adds the ticked ones through [`Workspace::add`](lycoris_state::Workspace::add), one
//! after another in the order shown; the last one ends up active.
//!
//! # Testing
//!
//! [`open_gated`] opens the dialog with a [`WalkGate`] in its walk: the walk then stands
//! still after each repository it reports until the test lets it pass, and the test can
//! read how many folders it has looked at. That is how "results arrive while the walk
//! runs" and "closing stops the walk" are proven without a clock.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    App, AppContext as _, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollStrategy, SharedString, Styled as _, Task,
    UniformListScrollHandle, Window, div, uniform_list,
};
use lycoris_state::NewNotice;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, DialogWidth, ListRow, RowSelection, StyledExt as _,
    Surface, menu_actions,
};

use super::add::{chosen_or_typed_folder, folder_prompt};
use super::{folder_name, home_dir, shown_path};
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};
use crate::{AppState, Shell, notices};

/// How many levels below the chosen folder the walk looks for repositories.
pub const MAX_DEPTH: usize = 6;

/// Folders that are never entered, besides hidden ones: dependency and build trees, which
/// are large and hold no repositories of the user's.
const SKIPPED: [&str; 2] = ["node_modules", "target"];

/// A walk of a folder in progress: each call of [`Walk::next_repository`] reads on until
/// the next repository and returns it, so a caller can show one before the rest of the tree
/// has been read. The order and the folders skipped are described in the module
/// documentation.
#[derive(Debug)]
pub struct Walk {
    /// Folders still to look at, each with its depth below the root.
    queue: VecDeque<(PathBuf, usize)>,
    looked_at: usize,
}

impl Walk {
    /// A walk of `root` that has read nothing yet.
    pub fn new(root: &Path) -> Walk {
        Walk {
            queue: VecDeque::from([(root.to_owned(), 0)]),
            looked_at: 0,
        }
    }

    /// Looks at folders until one is a repository and returns it; `None` when every folder
    /// has been looked at, or as soon as `stop` is set: no folder is read after that.
    /// Folders that cannot be read are skipped. Blocks; call it on the background executor.
    pub fn next_repository(&mut self, stop: &AtomicBool) -> Option<PathBuf> {
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let (folder, depth) = self.queue.pop_front()?;
            self.looked_at += 1;
            if folder.join(".git").symlink_metadata().is_ok() {
                return Some(folder);
            }
            if depth >= MAX_DEPTH {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                // `file_type` does not follow links: a linked folder is not entered.
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_none_or(|name| !name.starts_with('.') && !SKIPPED.contains(&name))
                })
                .map(|entry| entry.path())
                .collect();
            children.sort();
            self.queue
                .extend(children.into_iter().map(|child| (child, depth + 1)));
        }
    }

    /// How many folders have been looked at so far.
    pub fn looked_at(&self) -> usize {
        self.looked_at
    }
}

/// Walks `root` to its end and calls `found` with each repository's folder, in the order
/// described in the module documentation. Returns early once `stop` is set: no folder is
/// looked at after that. Returns how many folders it looked at. Blocks; run it on the
/// background executor.
pub fn walk(root: &Path, stop: &AtomicBool, mut found: impl FnMut(PathBuf)) -> usize {
    let mut walk = Walk::new(root);
    while let Some(folder) = walk.next_repository(stop) {
        found(folder);
    }
    walk.looked_at()
}

/// A seam for tests: a gate in a [`ScanDialog`]'s walk ([`open_gated`]). After each
/// repository the walk reports it waits at the gate for one [`WalkGateHandle::pass`]; when
/// the handle is dropped the gate stays open. The app itself never makes one.
#[derive(Debug)]
pub struct WalkGate {
    passes: mpsc::UnboundedReceiver<()>,
    looked_at: Arc<AtomicUsize>,
}

/// The test's side of a [`WalkGate`].
#[derive(Debug)]
pub struct WalkGateHandle {
    passes: mpsc::UnboundedSender<()>,
    looked_at: Arc<AtomicUsize>,
}

impl WalkGate {
    /// A closed gate and the handle that opens it.
    pub fn pair() -> (WalkGate, WalkGateHandle) {
        let (sender, receiver) = mpsc::unbounded();
        let looked_at = Arc::new(AtomicUsize::new(0));
        (
            WalkGate {
                passes: receiver,
                looked_at: looked_at.clone(),
            },
            WalkGateHandle {
                passes: sender,
                looked_at,
            },
        )
    }

    /// Records how far the walk got, without waiting.
    fn record(&self, looked_at: usize) {
        self.looked_at.store(looked_at, Ordering::Relaxed);
    }
}

impl WalkGateHandle {
    /// Lets the walk go on until it has reported one more repository.
    pub fn pass(&self) {
        // The walk has ended when nobody listens.
        let _ = self.passes.unbounded_send(());
    }

    /// How many folders the walk had looked at when it last reported a repository or
    /// ended.
    pub fn looked_at(&self) -> usize {
        self.looked_at.load(Ordering::Relaxed)
    }
}

/// One repository the scan found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanRow {
    /// Its folder.
    pub path: PathBuf,
    /// The folder's name.
    pub name: SharedString,
    /// The folder as shown, with `~` for the home directory.
    pub shown_path: SharedString,
    /// It is in the repository list already.
    pub already_added: bool,
    /// It is ticked: "Add" adds it.
    pub checked: bool,
}

/// Sets the walk's stop flag when the dialog goes away.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The "Scan folder" dialog.
pub struct ScanDialog {
    focus_handle: FocusHandle,
    root: PathBuf,
    rows: Vec<ScanRow>,
    /// The folders of the repositories listed when the scan started.
    listed: HashSet<PathBuf>,
    home: Option<PathBuf>,
    scanning: bool,
    /// The keyboard cursor: an index into `rows`.
    cursor: usize,
    stop: StopOnDrop,
    scroll: UniformListScrollHandle,
    /// Takes what the walk sends; the walk itself is detached and ends by `stop`.
    _results: Task<()>,
}

impl std::fmt::Debug for ScanDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanDialog")
            .field("root", &self.root)
            .field("rows", &self.rows.len())
            .field("scanning", &self.scanning)
            .finish_non_exhaustive()
    }
}

/// Asks for a folder and opens the scan of it.
pub(crate) fn choose_and_scan(cx: &mut App) {
    let chosen = cx.prompt_for_paths(folder_prompt("Scan folder"));
    cx.spawn(async move |cx| {
        if let Some(path) = chosen_or_typed_folder(chosen.await, "Scan folder", cx).await {
            cx.update(|cx| open(path, cx));
        }
    })
    .detach();
}

/// Opens the scan dialog over `root` and starts walking it.
pub fn open(root: PathBuf, cx: &mut App) {
    open_with(root, None, cx);
}

/// [`open`] with `gate` in the walk: a seam for tests (see [`WalkGate`]).
pub fn open_gated(root: PathBuf, gate: WalkGate, cx: &mut App) {
    open_with(root, Some(gate), cx);
}

fn open_with(root: PathBuf, gate: Option<WalkGate>, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |_, cx| ScanDialog::new(root, gate, cx));
    });
}

impl ScanDialog {
    fn new(root: PathBuf, mut gate: Option<WalkGate>, cx: &mut Context<'_, Self>) -> Self {
        let workspace = AppState::global(cx).workspace.read(cx);
        let listed = workspace
            .repositories()
            .iter()
            .map(|model| model.read(cx).path().to_owned())
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, mut receiver) = mpsc::unbounded::<PathBuf>();
        // Detached: only the stop flag ends a walk early (module docs), and `StopOnDrop`
        // sets it when the dialog goes away.
        cx.background_spawn({
            let (root, stop) = (root.clone(), stop.clone());
            async move {
                // The list holds canonical folders; walking the canonical root makes what is
                // found comparable.
                let root = std::fs::canonicalize(&root).unwrap_or(root);
                let mut walk = Walk::new(&root);
                while let Some(folder) = walk.next_repository(&stop) {
                    // Sent before anything further is read, so the dialog can show it while
                    // the walk goes on. The dialog is gone when nobody listens; the stop
                    // flag then ends the walk.
                    let _ = sender.unbounded_send(folder);
                    if let Some(gate) = &mut gate {
                        gate.record(walk.looked_at());
                        gate.passes.next().await;
                    }
                }
                if let Some(gate) = &gate {
                    gate.record(walk.looked_at());
                }
            }
        })
        .detach();
        let results = cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.next().await {
                // Everything that arrived meanwhile goes in with one redraw.
                let mut batch = vec![first];
                while let Ok(next) = receiver.try_recv() {
                    batch.push(next);
                }
                if this.update(cx, |this, cx| this.append(batch, cx)).is_err() {
                    return;
                }
            }
            // The walk dropped its sender: it has ended.
            this.update(cx, |this, cx| {
                this.scanning = false;
                cx.notify();
            })
            .ok();
        });
        ScanDialog {
            focus_handle: cx.focus_handle(),
            root,
            rows: Vec::new(),
            listed,
            home: home_dir(cx),
            scanning: true,
            cursor: 0,
            stop: StopOnDrop(stop),
            scroll: UniformListScrollHandle::new(),
            _results: results,
        }
    }

    fn append(&mut self, folders: Vec<PathBuf>, cx: &mut Context<'_, Self>) {
        for path in folders {
            let already_added = self.listed.contains(&path);
            let shown = match &self.home {
                Some(home) => shown_path(&path, home),
                None => path.display().to_string(),
            };
            self.rows.push(ScanRow {
                name: folder_name(&path),
                shown_path: shown.into(),
                already_added,
                checked: !already_added,
                path,
            });
        }
        cx.notify();
    }

    /// The repositories found so far, in the order found.
    pub fn rows(&self) -> &[ScanRow] {
        &self.rows
    }

    /// Whether the walk is still running.
    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    /// How many repositories "Add" would add.
    pub fn selected_count(&self) -> usize {
        self.rows.iter().filter(|row| row.checked).count()
    }

    /// Ticks or unticks the row at `index`. A repository already in the list stays unticked.
    pub fn set_checked(&mut self, index: usize, checked: bool, cx: &mut Context<'_, Self>) {
        if let Some(row) = self.rows.get_mut(index)
            && !row.already_added
        {
            row.checked = checked;
            cx.notify();
        }
    }

    /// The row the keyboard cursor is on.
    pub fn cursor(&self) -> usize {
        self.cursor.min(self.rows.len().saturating_sub(1))
    }

    /// Puts the cursor on row `index` (the last row when there are fewer) and scrolls it
    /// into view.
    fn set_cursor(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.cursor = index.min(self.rows.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Moves the cursor one row down or up, stopping at the ends.
    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let cursor = self.cursor();
        let next = if forward {
            cursor.saturating_add(1)
        } else {
            cursor.saturating_sub(1)
        };
        self.set_cursor(next, cx);
    }

    /// Ticks or unticks the row under the cursor (Space).
    pub fn toggle_cursor(&mut self, cx: &mut Context<'_, Self>) {
        let cursor = self.cursor();
        if let Some(checked) = self.rows.get(cursor).map(|row| row.checked) {
            self.set_checked(cursor, !checked, cx);
        }
    }

    /// Ticks or unticks every repository that can be added.
    pub fn set_all(&mut self, checked: bool, cx: &mut Context<'_, Self>) {
        for row in &mut self.rows {
            row.checked = checked && !row.already_added;
        }
        cx.notify();
    }

    /// Ends the walk; what was found stays.
    pub fn stop(&mut self, cx: &mut Context<'_, Self>) {
        self.stop.0.store(true, Ordering::Relaxed);
        cx.notify();
    }

    /// Adds the ticked repositories and closes the dialog.
    pub fn add_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let folders: Vec<PathBuf> = self
            .rows
            .iter()
            .filter(|row| row.checked)
            .map(|row| row.path.clone())
            .collect();
        if folders.is_empty() {
            return;
        }
        close_dialog(window, cx);
        add_all(folders, cx);
    }
}

/// Adds `folders` to the repository list one after another and says how many were added.
fn add_all(folders: Vec<PathBuf>, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    cx.spawn(async move |cx| {
        let (mut added, mut failed) = (0_usize, 0_usize);
        for folder in folders {
            let adding = workspace.update(cx, |workspace, cx| workspace.add(folder.clone(), cx));
            match adding.await {
                Ok(_) => added += 1,
                Err(error) => {
                    tracing::warn!(%error, folder = %folder.display(), "couldn't add a scanned repository");
                    failed += 1;
                }
            }
        }
        cx.update(|cx| {
            if added > 0 {
                notices::post(NewNotice::success(added_title(added)), cx);
            }
            if failed > 0 {
                notices::post(
                    NewNotice::error(match failed {
                        1 => "Couldn't add 1 folder".to_owned(),
                        count => format!("Couldn't add {count} folders"),
                    }),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// "Added 1 repository" or "Added N repositories".
fn added_title(count: usize) -> String {
    match count {
        1 => "Added 1 repository".to_owned(),
        count => format!("Added {count} repositories"),
    }
}

/// The primary button's label for `count` ticked repositories.
pub fn add_label(count: usize) -> String {
    match count {
        0 => "Add repositories".to_owned(),
        1 => "Add 1 repository".to_owned(),
        count => format!("Add {count} repositories"),
    }
}

impl Focusable for ScanDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ScanDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let count = self.rows.len();
        let selected = self.selected_count();
        let status = match (self.scanning, count) {
            (true, 0) => "Looking for repositories\u{2026}".to_owned(),
            (true, 1) => "1 repository so far\u{2026}".to_owned(),
            (true, count) => format!("{count} repositories so far\u{2026}"),
            (false, 0) => "No repositories in this folder".to_owned(),
            (false, 1) => "1 repository".to_owned(),
            (false, count) => format!("{count} repositories"),
        };
        let view = cx.entity();
        let cursor = self.cursor();
        let list = uniform_list("scan-rows", count, move |range, _, cx| {
            let rows: Vec<(usize, ScanRow)> = {
                let this = view.read(cx);
                range
                    .filter_map(|index| Some((index, this.rows.get(index)?.clone())))
                    .collect()
            };
            let theme = cx.theme();
            let (colors, typography) = (theme.colors, theme.typography.clone());
            rows.into_iter()
                .map(|(index, row)| {
                    let view = view.downgrade();
                    let state = if row.checked {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    };
                    // The whole row is the hit target: the box only shows the state.
                    let line = ListRow::new(("scan-row", index))
                        .debug_selector(move || format!("scan-row-{index}"))
                        .surface(Surface::Raised)
                        .leading(
                            Checkbox::new(("scan-check", index), state)
                                .disabled(row.already_added),
                        )
                        .label(row.name.clone())
                        // Two repositories with one name differ in their folders: keep both
                        // ends of the path.
                        .secondary(row.shown_path.clone())
                        .secondary_middle()
                        .selection(if index == cursor {
                            RowSelection::Focused
                        } else {
                            RowSelection::None
                        })
                        .disabled(row.already_added)
                        .on_click(move |_, _, cx| {
                            // A dialog that is gone has nothing to tick.
                            let _ = view.update(cx, |this, cx| {
                                this.set_cursor(index, cx);
                                this.toggle_cursor(cx);
                            });
                        });
                    if row.already_added {
                        line.trailing(
                            div()
                                .flex_none()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child("Already added"),
                        )
                    } else {
                        line
                    }
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .h(metrics::TEMPLATE_LIST_HEIGHT);
        let shown_root = match &self.home {
            Some(home) => shown_path(&self.root, home),
            None => self.root.display().to_string(),
        };
        let body = div()
            .track_focus(&self.focus_handle)
            .key_context("Menu")
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.step(true, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step(false, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &menu_actions::SelectFirst, _, cx| {
                this.set_cursor(0, cx);
            }))
            .on_action(cx.listener(|this, _: &menu_actions::SelectLast, _, cx| {
                this.set_cursor(usize::MAX, cx);
            }))
            .on_action(cx.listener(|this, _: &menu_actions::Confirm, window, cx| {
                this.add_selected(window, cx);
            }))
            .on_action(|_: &menu_actions::Cancel, window, cx| close_dialog(window, cx))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                    this.toggle_cursor(cx);
                    cx.stop_propagation();
                }
            }))
            .debug_selector(|| "scan-folder".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(div().flex_1().min_w_0().truncate().child(shown_root))
                    .child(div().flex_none().child(status)),
            )
            .child(list);
        let all_ticked =
            selected > 0 && selected == self.rows.iter().filter(|row| !row.already_added).count();
        Dialog::new("scan-folder", "Scan folder for repositories")
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::add_selected))
            .on_cancel(close_dialog)
            .child(body)
            .footer(if self.scanning {
                Button::new("scan-stop", "Stop")
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
            } else {
                Button::new(
                    "scan-all",
                    if all_ticked {
                        "Select none"
                    } else {
                        "Select all"
                    },
                )
                .ghost()
                .disabled(count == 0)
                .on_click(cx.listener(move |this, _, _, cx| this.set_all(!all_ticked, cx)))
            })
            .footer(
                Button::new("scan-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("scan-add", add_label(selected))
                    .primary()
                    .disabled(selected == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.add_selected(window, cx))),
            )
    }
}
