//! "Apply patch…": choose a file, see what it holds, apply it as one undoable Job.
//!
//! The file is read and summarised (`git apply --numstat`) on a background thread; nothing
//! is written until the preview's "Apply patch". A mailbox (`From <sha>` headers, what
//! `git format-patch` writes) goes through `git am --3way` and is reported like every other
//! integrating operation: a conflict stops in the operation banner, whose Abort puts `HEAD`
//! back. A plain diff goes through `git apply --index --3way`: it lands staged, or with
//! conflict markers in the files that needed a merge, or not at all. Both are recorded as
//! [`OpKind::ApplyPatch`], so one Undo takes the whole patch back.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, SharedString, Styled as _, Task,
    Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{CaptureScope, DiffApplyOutcome, ImportOutcome, OpKind, PatchKind, PatchSummary};
use lycoris_state::{Job, JobOutcome, NewNotice, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, DiffStat, PathLabel, StyledExt as _};

use super::export::commits_text;
use super::on_main_window;
use crate::Shell;
use crate::notices;
use crate::shell::close_dialog;

/// The largest patch file read: a patch past this is almost certainly not one.
const MAX_PATCH_BYTES: u64 = 64 * 1024 * 1024;

/// How many commit subjects and files the preview lists before "and N more".
const LISTED: usize = 6;

/// Asks for a patch file, reads and summarises it off the UI thread, then shows the
/// preview. Nothing is written until the preview's Apply.
pub(super) fn choose_and_preview(model: Entity<RepositoryModel>, cx: &mut App) -> Task<()> {
    let Some(repository) = model.read(cx).repository().cloned() else {
        return Task::ready(());
    };
    let repo = model.read(cx).id;
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Apply patch".into()),
    });
    cx.spawn(async move |cx| {
        let path = match chosen.await {
            Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                Some(path) => path,
                None => return,
            },
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the file chooser failed");
                let notice = NewNotice::error("Couldn't open the file chooser")
                    .detail(format!("{error:#}"))
                    .scope(repo);
                cx.update(|cx| notices::post(notice, cx));
                return;
            }
        };
        let preview = cx.update(|cx| preview(model, repository, path, cx));
        preview.await;
    })
}

/// Reads and summarises the patch file at `path` off the UI thread, then shows the preview
/// over the main window, or a notice when the file isn't a patch.
pub(super) fn preview(
    model: Entity<RepositoryModel>,
    repository: Arc<lycoris_git::Repository>,
    path: PathBuf,
    cx: &mut App,
) -> Task<()> {
    let repo = model.read(cx).id;
    cx.spawn(async move |cx| {
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let read = cx
            .background_spawn(async move { read_and_summarise(&repository, &path) })
            .await;
        cx.update(|cx| match read {
            Ok((bytes, summary)) => on_main_window(
                move |window, cx| {
                    ApplyPatchDialog::open(model, name, bytes, summary, window, cx);
                },
                cx,
            ),
            Err(message) => {
                notices::post(
                    NewNotice::error(format!("Couldn't read {name} as a patch"))
                        .detail(message)
                        .scope(repo),
                    cx,
                );
            }
        });
    })
}

/// The file's bytes and what they hold. Blocks.
fn read_and_summarise(
    repository: &lycoris_git::Repository,
    path: &PathBuf,
) -> Result<(Arc<Vec<u8>>, PatchSummary), String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_PATCH_BYTES {
        return Err("The file is too large to be a patch.".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let summary = repository
        .patch_summary(&bytes)
        .map_err(|error| error.to_string())?;
    if summary.files.is_empty() {
        return Err("The patch changes no files.".to_owned());
    }
    Ok((Arc::new(bytes), summary))
}

/// The preview of a patch file before it is applied.
pub(crate) struct ApplyPatchDialog {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    name: SharedString,
    bytes: Arc<Vec<u8>>,
    summary: PatchSummary,
}

impl std::fmt::Debug for ApplyPatchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApplyPatchDialog")
            .field("name", &self.name)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl ApplyPatchDialog {
    /// Opens the preview of `bytes` (read from the file `name`, summarised as `summary`).
    pub(crate) fn open(
        model: Entity<RepositoryModel>,
        name: String,
        bytes: Arc<Vec<u8>>,
        summary: PatchSummary,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        Shell::open_dialog(window, cx, |_, cx| ApplyPatchDialog {
            focus_handle: cx.focus_handle(),
            model,
            name: name.into(),
            bytes,
            summary,
        })
    }

    /// The preview's file list: up to [`LISTED`] rows, each the path (its directory cut in
    /// the middle when the row is narrow) and, on one shared right edge, the app's diffstat
    /// (`+3 −1` in green and red), or "binary" for a file without lines. Then "and N more".
    fn file_rows(&self, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (colors, small) = (theme.colors, theme.typography.sm());
        let rows: Vec<_> = self
            .summary
            .files
            .iter()
            .take(LISTED)
            .enumerate()
            .map(|(index, file)| {
                let stat = match file.lines {
                    Some((added, removed)) => {
                        DiffStat::new(added.into(), removed.into()).into_any_element()
                    }
                    None => div()
                        .type_style(small)
                        .text_color(colors.text_tertiary)
                        .child("binary")
                        .into_any_element(),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .child(
                        div()
                            .debug_selector(move || format!("apply-patch-path-{index}"))
                            .flex_1()
                            .min_w_0()
                            .child(PathLabel::new(file.path.to_str_lossy().into_owned())),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("apply-patch-stat-{index}"))
                            .flex_none()
                            .child(stat),
                    )
            })
            .collect();
        let more = self.summary.files.len().saturating_sub(LISTED);
        div()
            .flex()
            .flex_col()
            .children(rows)
            .when(more > 0, |list| list.child(format!("and {more} more")))
    }

    /// The sentence under the title: what kind of patch, and how much.
    pub(crate) fn headline(&self) -> String {
        let files = match self.summary.files.len() {
            1 => "1 file".to_owned(),
            n => format!("{n} files"),
        };
        match self.summary.kind {
            PatchKind::Mailbox => format!(
                "{} adds {}, changing {files}.",
                self.name,
                commits_text(self.summary.subjects.len().max(1))
            ),
            PatchKind::Diff => {
                format!("{} stages changes to {files}.", self.name)
            }
        }
    }

    fn apply(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        let task = apply_patch_bytes(
            &self.model,
            self.name.to_string(),
            self.bytes.clone(),
            &self.summary,
            cx,
        );
        cx.global_mut::<super::Running>().apply = Some(task);
    }
}

impl Focusable for ApplyPatchDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Up to [`LISTED`] of `lines`, then "and N more".
fn listed(lines: Vec<String>) -> Vec<String> {
    let more = lines.len().saturating_sub(LISTED);
    let mut shown: Vec<String> = lines.into_iter().take(LISTED).collect();
    if more > 0 {
        shown.push(format!("and {more} more"));
    }
    shown
}

impl Render for ApplyPatchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let this = cx.weak_entity();
        let accept = Rc::new(move |window: &mut Window, cx: &mut App| {
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.apply(window, cx));
            }
        });
        let (on_key, on_click) = (accept.clone(), accept);
        let subjects = listed(self.summary.subjects.clone());
        let files = self.file_rows(cx);
        let section = |items: Vec<String>| {
            div().flex().flex_col().children(
                items
                    .into_iter()
                    .map(|line| div().text_ellipsis().overflow_hidden().child(line)),
            )
        };
        let mut body = div()
            .track_focus(&self.focus_handle)
            .debug_selector(|| "apply-patch-dialog".into())
            .flex()
            .flex_col()
            .gap_2()
            .text_color(colors.text_secondary)
            .child(div().text_color(colors.text_primary).child(self.headline()));
        if !subjects.is_empty() {
            body = body.child(section(subjects));
        }
        body = body.child(files);
        Dialog::new("apply-patch", "Apply patch")
            .on_confirm(move |window, cx| on_key(window, cx))
            .on_cancel(close_dialog)
            .child(body)
            .footer(
                Button::new("apply-patch-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("apply-patch-apply", "Apply patch")
                    .primary()
                    .on_click(move |_, window, cx| on_click(window, cx)),
            )
    }
}

/// Applies `bytes` (the file `name`, summarised as `summary`) to `model`'s repository as one
/// Job recorded as [`OpKind::ApplyPatch`], and reports how it ended. A mailbox refused for local
/// changes in the way offers "Stash and retry", which applies it again. The returned task does
/// the reporting; keep it, as the latest apply wins.
pub(crate) fn apply_patch_bytes(
    model: &Entity<RepositoryModel>,
    name: String,
    bytes: Arc<Vec<u8>>,
    summary: &PatchSummary,
    cx: &mut App,
) -> Task<()> {
    let kind = summary.kind;
    // A mailbox moves HEAD and `reset --keep` takes it back; a diff only writes its files.
    let scope = match kind {
        PatchKind::Mailbox => CaptureScope::new(),
        PatchKind::Diff => CaptureScope::apply_patch(summary.touched_paths()),
    };
    let count = summary.subjects.len().max(1);
    let rerun: crate::operations::Rerun = {
        let (model, name, bytes, summary) =
            (model.clone(), name.clone(), bytes.clone(), summary.clone());
        Rc::new(move |_: &mut Window, cx: &mut App| {
            apply_patch_bytes(&model, name.clone(), bytes.clone(), &summary, cx).detach();
        })
    };
    let job = Job::local(format!("Applying {name}"), move |job| {
        job.repository().import_patch(&bytes, kind)
    })
    .destructive(OpKind::ApplyPatch, scope);
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        // Failures to run git at all are posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| report(&model, &name, count, outcome, rerun, cx));
    })
}

/// Shows how applying the file `name` ended; `rerun` applies it again (for "Stash and retry").
fn report(
    model: &Entity<RepositoryModel>,
    name: &str,
    count: usize,
    outcome: JobOutcome<ImportOutcome>,
    rerun: crate::operations::Rerun,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let JobOutcome {
        value,
        head,
        oplog,
        task,
    } = outcome;
    match value {
        ImportOutcome::Mailbox(integration) => {
            let outcome = JobOutcome {
                value: integration,
                head,
                oplog,
                task,
            };
            let label = format!("Applied {} from {name}", commits_text(count));
            let model = model.clone();
            on_main_window(
                move |window, cx| {
                    crate::operations::report_integration(
                        &model,
                        label,
                        &outcome,
                        Some(rerun.clone()),
                        window,
                        cx,
                    );
                },
                cx,
            );
        }
        ImportOutcome::Diff(applied) => {
            let notice = match applied {
                DiffApplyOutcome::Applied => {
                    with_undo(NewNotice::success(format!("Applied {name}")), oplog)
                }
                DiffApplyOutcome::Conflicted { paths } => {
                    let files = paths
                        .iter()
                        .map(|path| path.to_str_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(", ");
                    with_undo(
                        NewNotice::warning(format!("Applied {name} with conflicts"))
                            .detail(format!("Resolve the conflicts in {files}.")),
                        oplog,
                    )
                }
                DiffApplyOutcome::Rejected { message } => {
                    NewNotice::error(format!("{name} doesn't apply here")).detail(message)
                }
            };
            notices::post(notice.scope(repo), cx);
        }
    }
}

fn with_undo(notice: NewNotice, entry: Option<lycoris_store::OplogId>) -> NewNotice {
    match entry {
        Some(entry) => notice.undo(entry),
        None => notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lists_end_with_how_many_more() {
        let lines: Vec<String> = (0..9).map(|n| format!("f{n}")).collect();
        let shown = listed(lines);
        assert_eq!(shown.len(), LISTED + 1);
        assert_eq!(shown.last().map(String::as_str), Some("and 3 more"));
        assert_eq!(listed(vec!["a".into()]), ["a"]);
    }
}
