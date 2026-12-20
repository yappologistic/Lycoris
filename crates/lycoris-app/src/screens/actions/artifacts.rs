//! The artifacts of the run shown, under its jobs, and downloading them.
//!
//! "Download" asks where to save with the desktop's save dialog (the XDG portal), starting
//! in the Downloads folder with `<artifact>.zip`, then hands the artifact to the app's
//! [`Downloads`]: the zip streams to `<file>.part` off the UI thread and takes its name once
//! whole. The row shows the progress (at most four changes a second) with a cancel button;
//! the task centre shows the same download. An artifact retention removed says "Expired"
//! and offers nothing. Where no save dialog can open (no portal on the session), the row
//! says so and offers the artifact's page on GitHub instead.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use futures::channel::oneshot::Canceled;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{Artifact, WorkflowRun};
use lycoris_state::{ArtifactRequest, DownloadState, Downloads, RunDetailScope, ScopeSync};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{Icon, IconButton, IconButtonSize, StyledExt as _, Surface};

use super::detail::{section_label, size_text};
use crate::checks::status::now;
use crate::{AppState, github_status};

/// What a row says when the desktop has no save dialog to offer.
pub(crate) const NO_SAVE_DIALOG: &str = "Couldn't open a save dialog";

struct DownloadsGlobal(Entity<Downloads>);

impl Global for DownloadsGlobal {}

/// The app's artifact downloads, made on first use.
pub(crate) fn downloads(cx: &mut App) -> Entity<Downloads> {
    if let Some(global) = cx.try_global::<DownloadsGlobal>() {
        return global.0.clone();
    }
    let state = AppState::global(cx);
    let (github, tasks) = (state.github.clone(), state.tasks.clone());
    let downloads = cx.new(|_| Downloads::new(github, tasks));
    cx.set_global(DownloadsGlobal(downloads.clone()));
    downloads
}

/// What the save dialog answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SaveAnswer {
    /// Save here.
    Chosen(PathBuf),
    /// The dialog was closed without a choice.
    Dismissed,
    /// No dialog could open.
    NoDialog,
}

impl SaveAnswer {
    /// Sorts the platform's answer: an error means the dialog itself could not open.
    pub(crate) fn of(answer: Result<anyhow::Result<Option<PathBuf>>, Canceled>) -> SaveAnswer {
        match answer {
            Ok(Ok(Some(path))) => SaveAnswer::Chosen(path),
            Ok(Ok(None)) | Err(_) => SaveAnswer::Dismissed,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the save dialog failed");
                SaveAnswer::NoDialog
            }
        }
    }
}

/// The file name the save dialog starts with: the artifact's name with `.zip`. A character
/// that cannot be in a file name becomes a dash.
pub(crate) fn suggested_name(artifact: &str) -> String {
    file_name(artifact, "zip")
}

/// `name` with `extension`, as a save dialog suggests it: a character that cannot be in a
/// file name becomes a dash.
pub(crate) fn file_name(name: &str, extension: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    format!("{name}.{extension}")
}

/// Where the save dialog starts: the home folder's Downloads. The dialog itself falls back
/// when there is none.
pub(crate) fn downloads_folder() -> PathBuf {
    std::env::home_dir().map_or_else(PathBuf::new, |home| home.join("Downloads"))
}

/// What a download says under the artifact's name, and whether it is a problem.
fn download_line(state: &DownloadState) -> Option<(SharedString, bool)> {
    match state {
        DownloadState::Running {
            cancelling: true, ..
        } => Some(("Cancelling…".into(), false)),
        DownloadState::Running {
            received, total, ..
        } => Some((
            format!("{} of {}", size_text(*received), size_text(*total)).into(),
            false,
        )),
        DownloadState::Saved { path, .. } => {
            let name = path
                .file_name()
                .map_or_default(|name| name.to_string_lossy().into_owned());
            Some((format!("Saved as {name}").into(), false))
        }
        DownloadState::Failed(message) => Some((message.clone(), true)),
        DownloadState::Cancelled | DownloadState::Expired => None,
    }
}

/// The artifacts block of one run. See the module docs.
pub(crate) struct ArtifactsPanel {
    repo: RemoteRepo,
    sync: Entity<ScopeSync<RunDetailScope>>,
    downloads: Entity<Downloads>,
    /// Save dialogs that are open, by artifact.
    prompts: HashMap<u64, Task<()>>,
    /// Artifacts whose save dialog could not open.
    no_dialog: HashSet<u64>,
    _changes: Subscription,
}

impl ArtifactsPanel {
    /// The artifacts of the run `sync` reads in `repo`.
    pub(crate) fn new(
        repo: RemoteRepo,
        sync: Entity<ScopeSync<RunDetailScope>>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let downloads = downloads(cx);
        // The run's own changes redraw the detail, which draws this panel.
        let changes = cx.observe(&downloads, |_, _, cx| cx.notify());
        Self {
            repo,
            sync,
            downloads,
            prompts: HashMap::new(),
            no_dialog: HashSet::new(),
            _changes: changes,
        }
    }

    /// Asks where to save `artifact`, then starts its download.
    pub(crate) fn download(&mut self, artifact: &Artifact, cx: &mut Context<'_, Self>) {
        let id = artifact.id;
        if self.prompts.contains_key(&id) {
            return;
        }
        let answer =
            cx.prompt_for_new_path(&downloads_folder(), Some(&suggested_name(&artifact.name)));
        let (name, size) = (artifact.name.clone(), artifact.size_in_bytes);
        let task = cx.spawn(async move |this, cx| {
            let answer = SaveAnswer::of(answer.await);
            this.update(cx, |this, cx| {
                this.prompts.remove(&id);
                match answer {
                    SaveAnswer::Chosen(target) => {
                        this.no_dialog.remove(&id);
                        let request = ArtifactRequest {
                            repo: this.repo.clone(),
                            artifact_id: id,
                            name,
                            size,
                            target,
                        };
                        this.downloads
                            .update(cx, |downloads, cx| downloads.start(request, cx));
                    }
                    SaveAnswer::Dismissed => {}
                    SaveAnswer::NoDialog => {
                        this.no_dialog.insert(id);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.prompts.insert(id, task);
    }

    fn cancel(&mut self, artifact_id: u64, cx: &mut Context<'_, Self>) {
        let repo = self.repo.clone();
        self.downloads.update(cx, |downloads, cx| {
            downloads.cancel(&repo, artifact_id, cx);
        });
    }

    fn render_row(
        &self,
        index: usize,
        run: &WorkflowRun,
        artifact: &Artifact,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let state = self.downloads.read(cx).state(&self.repo, artifact.id);
        let expired = artifact.expired || state == Some(&DownloadState::Expired);
        let running = state.is_some_and(DownloadState::is_running);
        let no_dialog = self.no_dialog.contains(&artifact.id);
        let today = now();
        let expiry = match artifact.expires_at {
            _ if expired => "Expired".to_owned(),
            Some(at) if at > today => {
                format!("Expires in {} days", (at - today).num_days().max(1))
            }
            _ => String::new(),
        };
        let note = if no_dialog {
            Some((SharedString::from(NO_SAVE_DIALOG), true))
        } else {
            state.and_then(download_line)
        };
        let id = artifact.id;
        let button: Option<AnyElement> = if expired {
            None
        } else if running {
            Some(
                IconButton::new(("actions-artifact-cancel", index), IconName::X)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Cancel download", None)
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel(id, cx)))
                    .into_any_element(),
            )
        } else if no_dialog {
            let url = run.artifact_url(artifact);
            Some(
                IconButton::new(("actions-artifact-open", index), IconName::ExternalLink)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Open on GitHub", None)
                    .on_click(move |_, _, cx| github_status::open_web(&url, cx))
                    .into_any_element(),
            )
        } else {
            let artifact = artifact.clone();
            Some(
                IconButton::new(("actions-artifact-download", index), IconName::Download)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Download…", None)
                    .on_click(cx.listener(move |this, _, _, cx| this.download(&artifact, cx)))
                    .into_any_element(),
            )
        };
        div()
            .id(("actions-artifact", index))
            .debug_selector(move || format!("actions-artifact-{index}"))
            .flex()
            .items_center()
            .gap_2()
            .min_h(cx.theme().two_line_row_height())
            .px_2()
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
                            .type_style(theme.typography.md())
                            .text_color(if expired {
                                colors.text_tertiary
                            } else {
                                colors.text_primary
                            })
                            .child(artifact.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .type_style(theme.typography.sm())
                            .font_features(Typography::tabular_features())
                            .text_color(colors.text_secondary)
                            .child(format!("{}  {expiry}", size_text(artifact.size_in_bytes))),
                    )
                    .children(note.map(|(text, problem)| {
                        div()
                            .debug_selector(move || format!("actions-artifact-note-{index}"))
                            .truncate()
                            .type_style(theme.typography.sm())
                            .font_features(Typography::tabular_features())
                            .text_color(if problem {
                                colors.danger
                            } else {
                                colors.text_secondary
                            })
                            .child(text)
                    })),
            )
            .children(button)
            .into_any_element()
    }
}

impl Render for ArtifactsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let detail = self.sync.read(cx).latest_arc();
        let rows: Vec<AnyElement> = detail.as_ref().map_or_default(|detail| {
            detail
                .artifacts
                .iter()
                .enumerate()
                .map(|(index, artifact)| self.render_row(index, &detail.run, artifact, cx))
                .collect()
        });
        div()
            .flex()
            .flex_col()
            .gap_px()
            .pt_3()
            .child(section_label("Artifacts", cx))
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_save_dialog_starts_with_the_artifacts_name_as_a_zip() {
        assert_eq!(suggested_name("coverage-report"), "coverage-report.zip");
        assert_eq!(suggested_name("build (linux/x64)"), "build (linux-x64).zip");
    }

    #[test]
    fn a_dialog_that_cannot_open_is_told_apart_from_one_that_was_closed() {
        let target = PathBuf::from("coverage.zip");
        assert_eq!(
            SaveAnswer::of(Ok(Ok(Some(target.clone())))),
            SaveAnswer::Chosen(target)
        );
        assert_eq!(SaveAnswer::of(Ok(Ok(None))), SaveAnswer::Dismissed);
        assert_eq!(SaveAnswer::of(Err(Canceled)), SaveAnswer::Dismissed);
        assert_eq!(
            SaveAnswer::of(Ok(Err(anyhow::anyhow!("no portal")))),
            SaveAnswer::NoDialog
        );
    }

    #[test]
    fn a_download_says_how_far_it_is_and_where_it_went() {
        let line = |state: &DownloadState| download_line(state).map(|(text, _)| text.to_string());
        assert_eq!(
            line(&DownloadState::Running {
                received: 12 * 1024 * 1024,
                total: 46 * 1024 * 1024,
                cancelling: false
            })
            .as_deref(),
            Some("12 MB of 46 MB")
        );
        assert_eq!(
            line(&DownloadState::Saved {
                path: PathBuf::from("coverage.zip"),
                bytes: 22
            })
            .as_deref(),
            Some("Saved as coverage.zip")
        );
        assert_eq!(line(&DownloadState::Cancelled), None);
    }
}
