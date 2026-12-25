//! The files of the release in the editor: the ones it has, the ones being uploaded and the
//! ones added since, in one list under the notes.
//!
//! - **Adding.** "Add files…" opens the desktop's file chooser, and files dropped anywhere on
//!   the dialog are added. Each is looked at in the background; one GitHub would refuse
//!   (empty, 2 GiB or more, a folder, a name the release already has) is not added, and the
//!   reason shows under the list.
//! - **Removing.** A file just added goes at once. One that is on the release is only marked:
//!   it is deleted when the form is saved, before anything is uploaded, so a file can be
//!   replaced by one of the same name.
//! - **Saving with files** is a [`ReleaseUploads`](lycoris_state::ReleaseUploads) job, which
//!   publishes last. The dialog stays open and shows it; closing the dialog leaves it
//!   running. When a file fails, the dialog goes on as the editor of the draft: "Retry" sends
//!   that file again, and the primary button saves the form and sends what is missing. Once
//!   the form or the list was changed, "Retry" does what the button does.
//!   While the job runs, no file is added and none on the release is marked: the job would
//!   end, and publish, without that change. Nor is a form saved while files are looked at.
//!
//! # Dropping
//!
//! GPUI counts nothing as hovered between a key press and the next pointer move, and a drag
//! from another window is no such move, so its own `on_drop` misses a drop made straight
//! after typing. The dialog takes the drop itself, by where the pointer is
//! (`ReleaseEditor::drop_target`), as the comment composer does.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, DispatchPhase, ExternalPaths, HitboxBehavior,
    InteractiveElement as _, IntoElement, MouseUpEvent, ParentElement as _, PathPromptOptions,
    SharedString, Styled as _, Window, canvas, deferred, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{ReleaseForm, RepoRef, SavedRelease};
use lycoris_state::{
    LocalFile, NewReleaseJob, ReleaseDraft, ReleaseFile, ReleaseFileId, ReleaseFileState,
    ReleaseJob, ReleaseJobId, ReleaseUploadsEvent, SaveWrite,
};
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{Button, ButtonSize, Icon, IconButton, IconButtonSize, StyledExt as _, Surface};

use super::{Editing, ReleaseEditor, SaveKind, refusal};
use crate::browse::size_text;
use crate::screens::releases::uploads::{self, Watching};
use crate::shell::close_dialog;

/// Where a row's file is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// On the release; `marked` to be deleted when the form is saved.
    Release { marked: bool },
    /// In the job.
    Job(ReleaseFileId, ReleaseFileState),
    /// Added, not saved yet: its index in [`Files::added`].
    Added(usize),
}

/// One row of the list.
#[derive(Clone, Debug)]
struct Row {
    name: String,
    size: u64,
    place: Place,
}

/// Said of files added while a job runs.
const UPLOAD_RUNNING: &str = "Files can be added once this upload has ended.";

/// The files part of the editor (module docs).
#[derive(Default)]
pub(super) struct Files {
    /// The files the release had when the editor opened, or that a job put there since.
    on_release: Vec<(String, u64)>,
    /// The names among them to delete on save.
    marked: Vec<String>,
    /// Files added and not handed to a job yet.
    added: Vec<LocalFile>,
    /// The files the job was given, until GitHub has saved the form: they are added again if
    /// it refuses a new release.
    handed: Vec<LocalFile>,
    /// How many times files are being looked at now.
    looking: usize,
    /// Why the last files were not added.
    refused: Vec<String>,
    job: Option<(ReleaseJobId, Rc<Watching>)>,
    /// The form the job saves, which the draft then holds.
    sent: Option<ReleaseForm>,
    /// The files of the drag over the window (module docs, "Dropping").
    dragged: Rc<RefCell<Option<ExternalPaths>>>,
}

impl Files {
    pub(super) fn of(on_release: Vec<(String, u64)>) -> Files {
        Files {
            on_release,
            ..Files::default()
        }
    }

    /// Whether saving the form has files to add or delete.
    fn has_changes(&self) -> bool {
        !self.added.is_empty() || !self.marked.is_empty()
    }
}

impl ReleaseEditor {
    /// Follows the app's jobs, and takes up the unfinished one of the release edited.
    pub(super) fn follow_uploads(&mut self, cx: &mut Context<'_, Self>) {
        let uploads = uploads::uploads(cx);
        self.subscriptions.push(cx.observe(&uploads, |this, _, cx| {
            if this.files.job.is_some() {
                cx.notify();
            }
        }));
        self.subscriptions
            .push(cx.subscribe(&uploads, |this, _, event, cx| {
                this.on_uploads_event(event, cx);
            }));
        let Some(release) = self.editing.as_ref().map(|editing| editing.id) else {
            return;
        };
        if let Some(job) = uploads.read(cx).job_of(&self.repo, release) {
            self.files.job = Some((job, uploads::watch(job, cx)));
            self.take_stopped(cx);
        }
    }

    fn with_job<R>(&self, cx: &mut App, read: impl FnOnce(&ReleaseJob) -> R) -> Option<R> {
        let (id, _) = self.files.job.as_ref()?;
        uploads::uploads(cx).read(cx).job(*id).map(read)
    }

    /// Whether a job of this editor is running.
    pub fn is_uploading(&self, cx: &mut App) -> bool {
        self.with_job(cx, |job| !job.is_stopped()).unwrap_or(false)
    }

    /// The rows as they are drawn: each file's name with what is said about it.
    pub fn file_rows(&self, cx: &mut App) -> Vec<(String, String)> {
        self.rows(cx)
            .into_iter()
            .map(|row| {
                let (detail, _) = said(&row);
                (row.name, detail.to_string())
            })
            .collect()
    }

    /// Why the last files offered were not added, one sentence each.
    pub fn refused_files(&self) -> &[String] {
        &self.files.refused
    }

    fn rows(&self, cx: &mut App) -> Vec<Row> {
        let in_job: Vec<Row> = self
            .with_job(cx, |job| {
                job.files()
                    .iter()
                    .map(|file: &ReleaseFile| Row {
                        name: file.name.clone(),
                        size: file.size(),
                        place: Place::Job(file.id, file.state.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let marked = |name: &String| self.files.marked.contains(name);
        let mut rows: Vec<Row> = self
            .files
            .on_release
            .iter()
            // A list read since the job uploaded a file has it too.
            .filter(|(name, _)| {
                !in_job.iter().any(|row| {
                    row.name == *name
                        && matches!(&row.place, Place::Job(_, ReleaseFileState::Uploaded))
                })
            })
            .map(|(name, size)| Row {
                name: name.clone(),
                size: *size,
                place: Place::Release {
                    marked: marked(name),
                },
            })
            .collect();
        rows.extend(in_job.into_iter().map(|mut row| {
            if matches!(&row.place, Place::Job(_, ReleaseFileState::Uploaded)) && marked(&row.name)
            {
                row.place = Place::Release { marked: true };
            }
            row
        }));
        rows.extend(
            self.files
                .added
                .iter()
                .enumerate()
                .map(|(index, file)| Row {
                    name: file.name().to_owned(),
                    size: file.size(),
                    place: Place::Added(index),
                }),
        );
        rows
    }

    /// "Add files…": the desktop's file chooser.
    fn choose_files(cx: &mut Context<'_, Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add files".into()),
        });
        cx.spawn(async move |this, cx| {
            let chosen = chosen.await;
            this.update(cx, |this, cx| match chosen {
                Ok(Ok(Some(paths))) => this.add_files(paths, cx),
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "the file chooser failed");
                    this.files.refused =
                        vec!["Couldn't open the file chooser. Drop the files here instead.".into()];
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Looks at `paths` in the background and adds the files GitHub would take.
    pub fn add_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<'_, Self>) {
        if self.is_uploading(cx) {
            self.files.refused = vec![UPLOAD_RUNNING.into()];
            cx.notify();
            return;
        }
        self.files.looking += 1;
        let looking = cx.background_spawn(async move {
            paths
                .iter()
                .map(|path| LocalFile::inspect(path))
                .collect::<Vec<_>>()
        });
        self.files.refused.clear();
        cx.spawn(async move |this, cx| {
            let looked = looking.await;
            this.update(cx, |this, cx| {
                this.files.looking -= 1;
                // "Retry" on a row starts the job without saving the form.
                if this.is_uploading(cx) {
                    this.files.refused = vec![UPLOAD_RUNNING.into()];
                    cx.notify();
                    return;
                }
                for file in looked {
                    let taken = file.and_then(|file| this.name_is_free(file, cx));
                    match taken {
                        Ok(file) => this.files.added.push(file),
                        Err(reason) => this.files.refused.push(reason),
                    }
                }
                this.edited(cx);
            })
            .ok();
        })
        .detach();
    }

    fn name_is_free(&self, file: LocalFile, cx: &mut App) -> Result<LocalFile, String> {
        let name = file.name();
        match self.rows(cx).into_iter().find(|row| row.name == name) {
            None
            | Some(Row {
                place: Place::Release { marked: true },
                ..
            }) => {
                // Marked and already replaced: the replacement has the name now.
                if self.files.added.iter().any(|added| added.name() == name) {
                    return Err(format!("{name} is already in the list."));
                }
                Ok(file)
            }
            Some(Row {
                place: Place::Release { .. } | Place::Job(_, ReleaseFileState::Uploaded),
                ..
            }) => Err(format!(
                "The release already has a file named {name}. Remove that one first, or rename \
                 this file."
            )),
            Some(_) => Err(format!("{name} is already in the list.")),
        }
    }

    /// Whether files dropped or chosen are still being looked at.
    pub(super) fn is_looking(&self) -> bool {
        self.files.looking > 0
    }

    /// The button at a row's end: takes the file away, or a mark back.
    fn remove_row(&mut self, name: &str, place: &Place, cx: &mut Context<'_, Self>) {
        match place {
            // The button is off then; the job may have begun since it was drawn.
            Place::Release { .. } | Place::Job(_, ReleaseFileState::Uploaded)
                if self.is_uploading(cx) => {}
            Place::Release { marked: true } => self.files.marked.retain(|each| each != name),
            Place::Release { marked: false } | Place::Job(_, ReleaseFileState::Uploaded) => {
                self.files.marked.push(name.to_owned());
            }
            Place::Added(index) => {
                if *index < self.files.added.len() {
                    self.files.added.remove(*index);
                }
            }
            Place::Job(file, state) => {
                if let Some((job, _)) = self.files.job {
                    let running = matches!(
                        state,
                        ReleaseFileState::Waiting | ReleaseFileState::Sending { .. }
                    );
                    uploads::uploads(cx).update(cx, |uploads, cx| {
                        if running {
                            uploads.cancel_file(job, *file, cx);
                        } else {
                            uploads.remove_file(job, *file, cx);
                        }
                    });
                    self.take_stopped(cx);
                }
            }
        }
        cx.notify();
    }

    /// Whether the form or the files say something else than the job does, which ends (and
    /// may publish) as it was begun.
    fn differs_from_job(&self, cx: &mut Context<'_, Self>) -> bool {
        let publishes = self.with_job(cx, ReleaseJob::publishes);
        let unchanged = self.editing.as_ref().is_some_and(|editing| {
            self.form(cx).is_ok_and(|form| {
                let form = ReleaseForm {
                    draft: editing.read.draft,
                    ..form
                };
                form == editing.read
            })
        });
        self.files.has_changes()
            || !unchanged
            || publishes != Some(self.save_kind() == SaveKind::Publish)
    }

    fn retry_row(&mut self, file: ReleaseFileId, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.is_uploading(cx) && self.differs_from_job(cx) {
            self.save(window, cx);
            return;
        }
        if let Some((job, _)) = self.files.job {
            self.error = None;
            uploads::uploads(cx).update(cx, |uploads, cx| uploads.retry_file(job, file, cx));
        }
        cx.notify();
    }

    /// Whether saving goes through a job rather than one write: there are files to add or
    /// delete, or a job to finish.
    pub(super) fn saves_with_files(&self) -> bool {
        self.files.has_changes() || self.files.job.is_some()
    }

    /// Saves `form` and then the files (module docs).
    pub(super) fn save_with_files(
        &mut self,
        form: ReleaseForm,
        account: AccountKey,
        cx: &mut Context<'_, Self>,
    ) {
        if self.is_uploading(cx) {
            return;
        }
        let publish = self.save_kind() == SaveKind::Publish;
        let form = ReleaseForm {
            draft: form.draft || publish,
            ..form
        };
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let save = match &self.editing {
            Some(editing) => SaveWrite {
                label: format!("Edit release {}", editing.tag),
                request: form.update(&editing.read, &repo, editing.id),
            },
            None => SaveWrite {
                label: format!("Create release {}", form.tag_name),
                request: form.create(&repo),
            },
        };
        let (remove, files) = (
            self.files.marked.clone(),
            std::mem::take(&mut self.files.added),
        );
        self.files.handed.clone_from(&files);
        let tag = form.tag_name.clone();
        self.files.sent = Some(form);
        self.error = None;
        let uploads = uploads::uploads(cx);
        if let Some((job, _)) = self.files.job {
            uploads.update(cx, |uploads, cx| {
                uploads.resume(job, save, remove, files, publish, cx);
            });
        } else {
            let new = NewReleaseJob {
                repo: self.repo.clone(),
                account,
                sync_key: self.sync_key.clone(),
                tag,
                release: self.editing.as_ref().map(|editing| editing.id),
                save,
                remove,
                files,
                publish,
            };
            let job = uploads.update(cx, |uploads, cx| uploads.start(new, cx));
            self.files.job = Some((job, uploads::watch(job, cx)));
        }
        if let (Some((job, _)), Some(key), Some(form)) =
            (&self.files.job, self.kept.clone(), self.to_keep(cx))
        {
            uploads::forget_when_saved(*job, key, form, cx);
        }
        cx.notify();
    }

    fn on_uploads_event(&mut self, event: &ReleaseUploadsEvent, cx: &mut Context<'_, Self>) {
        let Some(own) = self.files.job.as_ref().map(|(job, _)| *job) else {
            return;
        };
        match event {
            ReleaseUploadsEvent::Saved(job) if *job == own => {
                let saved = self.with_job(cx, |job| job.saved().cloned()).flatten();
                if let Some(saved) = saved {
                    self.form_saved(&saved, cx);
                }
            }
            ReleaseUploadsEvent::SaveRefused(job, error) if *job == own => {
                self.error = Some(refusal(error, "saving the release"));
                // The files stay in the form: a job that created nothing is gone.
                if self.with_job(cx, |_| ()).is_none() {
                    self.files.job = None;
                    self.files.added = std::mem::take(&mut self.files.handed);
                }
            }
            ReleaseUploadsEvent::Stopped(job) if *job == own => self.take_stopped(cx),
            ReleaseUploadsEvent::Done(done) if done.job == own => {
                self.files.job = None;
                self.finished = true;
            }
            _ => return,
        }
        cx.notify();
    }

    /// GitHub has the form: from here on this is the editor of that release.
    fn form_saved(&mut self, saved: &SavedRelease, cx: &mut Context<'_, Self>) {
        self.files.handed.clear();
        self.forget_draft(cx);
        self.restored = false;
        self.restored_from = None;
        self.conflict = false;
        self.kept = super::draft_key(&self.repo, Some(lycoris_github::ReleaseId(saved.id)), cx);
        let Some(read) = self.files.sent.take() else {
            return;
        };
        self.opened = ReleaseDraft {
            tag: read.tag_name.clone(),
            target: String::new(),
            title: read.name.clone(),
            notes: read.body.clone(),
            draft: saved.draft,
            prerelease: read.prerelease,
            opened: None,
        };
        self.editing = Some(Editing {
            id: lycoris_github::ReleaseId(saved.id),
            tag: saved.tag_name.clone(),
            was_draft: saved.draft,
            read: ReleaseForm {
                draft: saved.draft,
                target_commitish: None,
                ..read
            },
        });
    }

    /// The job stopped: says why, and keeps marked only what is still to delete.
    fn take_stopped(&mut self, cx: &mut Context<'_, Self>) {
        let stopped = self
            .with_job(cx, |job| {
                job.is_stopped()
                    .then(|| (job.problem(), job.removals().to_vec()))
            })
            .flatten();
        let Some((problem, still_marked)) = stopped else {
            return;
        };
        let done = std::mem::take(&mut self.files.marked);
        self.files
            .on_release
            .retain(|(name, _)| !done.contains(name) || still_marked.contains(name));
        self.files.marked = still_marked;
        if self.error.is_none() || problem.is_some() {
            self.error = problem;
        }
    }

    /// Closes the dialog once its job is done. Called while drawing, where there is a window.
    pub(super) fn close_when_finished(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        if std::mem::take(&mut self.finished) {
            window.defer(cx, close_dialog);
        }
    }

    /// The dialog's `can_drop`: remembers the files of the drag in progress.
    pub(super) fn remember_drag(
        &self,
    ) -> impl Fn(&dyn std::any::Any, &mut Window, &mut App) -> bool + use<> {
        let dragged = self.files.dragged.clone();
        move |value, _, _| {
            *dragged.borrow_mut() = value.downcast_ref::<ExternalPaths>().cloned();
            true
        }
    }

    /// Takes files dropped inside the element it covers (module docs, "Dropping"). A child
    /// after the dialog.
    pub(super) fn drop_target(&self, cx: &Context<'_, Self>) -> impl IntoElement + use<> {
        let editor = cx.weak_entity();
        let dragged = self.files.dragged.clone();
        let target = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || !cx.has_active_drag()
                        || !hitbox.is_hovered_at(event.position, window)
                    {
                        return;
                    }
                    let Some(paths) = dragged.borrow_mut().take() else {
                        return;
                    };
                    // Nothing behind the dialog adds them as repositories.
                    cx.stop_active_drag(window);
                    cx.stop_propagation();
                    editor
                        .update(cx, |editor, cx| {
                            editor.add_files(paths.paths().to_vec(), cx);
                        })
                        .ok();
                });
            },
        )
        .absolute()
        .inset_0();
        // The dialog is deferred and lets no pointer through to what is behind it.
        deferred(target)
    }

    pub(super) fn render_files(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let uploading = self.is_uploading(cx);
        let rows: Vec<AnyElement> = self
            .rows(cx)
            .into_iter()
            .enumerate()
            .map(|(index, row)| Self::render_row(index, row, uploading, cx))
            .collect();
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let empty = rows.is_empty().then(|| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child("Drop files here, or add them. Each can be up to 2 GiB.")
        });
        let refused = self.files.refused.iter().map(|reason| {
            div()
                .debug_selector(|| "release-file-refused".into())
                .type_style(typography.sm())
                .text_color(colors.danger)
                .child(reason.clone())
        });
        div()
            .debug_selector(|| "release-files".into())
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_style(typography.sm_medium())
                            .text_color(colors.text_secondary)
                            .child("Files"),
                    )
                    .child(
                        Button::new("release-add-files", "Add files…")
                            .ghost()
                            .size(ButtonSize::Sm)
                            .icon(IconName::Plus)
                            .disabled(uploading)
                            .on_click(cx.listener(|_, _, _, cx| Self::choose_files(cx))),
                    ),
            )
            .children(empty)
            .children(rows)
            .children(refused)
            .into_any_element()
    }

    /// `uploading` is whether the job runs, so that a file on the release cannot be marked.
    fn render_row(
        index: usize,
        row: Row,
        uploading: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let (detail, problem) = said(&row);
        let struck = matches!(row.place, Place::Release { marked: true });
        let retry = match &row.place {
            Place::Job(file, ReleaseFileState::Failed(_) | ReleaseFileState::Cancelled) => {
                let file = *file;
                Some(
                    IconButton::new(("release-file-retry", index), IconName::RefreshCw)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Raised)
                        .tooltip("Retry this file", None)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.retry_row(file, window, cx);
                        })),
                )
            }
            _ => None,
        };
        let hint = match &row.place {
            Place::Release { marked: true } => "Keep",
            Place::Job(_, ReleaseFileState::Waiting | ReleaseFileState::Sending { .. }) => {
                "Cancel upload"
            }
            _ => "Remove",
        };
        let fixed = uploading
            && matches!(
                row.place,
                Place::Release { .. } | Place::Job(_, ReleaseFileState::Uploaded)
            );
        let icon = if struck { IconName::Plus } else { IconName::X };
        let (name, place) = (row.name.clone(), row.place);
        let remove = IconButton::new(("release-file-remove", index), icon)
            .size(IconButtonSize::Sm)
            .surface(Surface::Raised)
            .tooltip(hint, None)
            .disabled(fixed)
            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(&name, &place, cx)));
        div()
            .debug_selector(move || format!("release-file-{index}"))
            .flex()
            .items_center()
            .gap_2()
            .min_h(theme.list_row_height())
            .child(
                Icon::new(IconName::Package)
                    .size(metrics::ICON_SM)
                    .color(colors.text_tertiary),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .type_style(typography.md())
                            .text_color(if struck {
                                colors.text_tertiary
                            } else {
                                colors.text_primary
                            })
                            .when(struck, gpui::Styled::line_through)
                            .child(row.name),
                    )
                    // A sentence is read whole, so it wraps under the name.
                    .children(problem.then(|| {
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.danger)
                            .child(detail.clone())
                    })),
            )
            .children((!problem).then(|| {
                div()
                    .flex_none()
                    .type_style(typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(colors.text_tertiary)
                    .child(detail)
            }))
            .children(retry)
            .child(remove)
            .into_any_element()
    }
}

/// What a row says beside its name, and whether that is a problem.
fn said(row: &Row) -> (SharedString, bool) {
    let size = size_text(row.size);
    match &row.place {
        Place::Release { marked: true } => ("Deleted on save".into(), false),
        Place::Release { marked: false } | Place::Added(_) => (size.into(), false),
        Place::Job(_, state) => match state {
            ReleaseFileState::Waiting => (format!("{size} · Waiting").into(), false),
            // GitHub still has to store the file after its last byte.
            ReleaseFileState::Sending { sent } if *sent >= row.size => ("Finishing…".into(), false),
            ReleaseFileState::Sending { sent } => {
                (format!("{} of {size}", size_text(*sent)).into(), false)
            }
            ReleaseFileState::Uploaded => (format!("{size} · Uploaded").into(), false),
            ReleaseFileState::Failed(reason) => (reason.clone(), true),
            ReleaseFileState::Cancelled => ("Cancelled".into(), false),
        },
    }
}
