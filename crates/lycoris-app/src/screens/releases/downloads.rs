//! The files of a release in the list, and saving them.
//!
//! - **A click** on a file saves it in the download folder ([`DownloadFolder`]), under a name
//!   nothing there has yet. While it runs the row counts and offers to cancel; then it says
//!   where the file went, and a click shows it in the file manager. A failed one says why,
//!   and a click tries again.
//! - **"Save as…"**, in the file's menu, asks with the desktop's save dialog.
//! - **From the keyboard**, [`DownloadFile`](super::DownloadFile) opens a menu of the files of
//!   the release under the cursor; choosing one does what a click does.
//!
//! The downloads are the app's own ([`Downloads`](lycoris_state::Downloads)), which send the
//! account's token to GitHub and to no other host, so files of private repositories work.
//! Source archives, and the files of a list cached before releases had ids, open in the
//! browser.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Global, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, WeakEntity, div,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{Release, ReleaseAsset, ReleaseId, safe_file_name};
use lycoris_state::{AssetRequest, Destination, DownloadState, NewNotice};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    HoverFill as _, HoverFilled, Icon, IconButton, IconButtonSize, MenuEntry, StyledExt as _,
    Surface, count,
};

use super::ReleasesScreen;
use crate::browse::size_text;
use crate::github_status::open_web;
use crate::integrations::reveal_in_file_manager;
use crate::screens::actions::artifacts::{NO_SAVE_DIALOG, SaveAnswer, downloads};
use crate::{AppState, notices};

/// The folder downloads are saved in, instead of the desktop's download folder.
#[derive(Clone, Debug)]
pub struct DownloadFolder(pub PathBuf);

impl Global for DownloadFolder {}

/// The desktop's download folder: `XDG_DOWNLOAD_DIR` of `user-dirs.dirs`, else `Downloads`
/// in the home folder. The file is read in the background.
fn download_folder(cx: &App) -> Task<PathBuf> {
    if let Some(folder) = cx.try_global::<DownloadFolder>() {
        return Task::ready(folder.0.clone());
    }
    // Lycoris's own folder is in the desktop's configuration folder, beside this file.
    let paths = AppState::global(cx).paths.as_ref();
    let names = paths.map(|paths| paths.config.with_file_name("user-dirs.dirs"));
    cx.background_spawn(async move {
        let home = std::env::home_dir().unwrap_or_default();
        names
            .and_then(|names| std::fs::read_to_string(names).ok())
            .and_then(|text| folder_in(&text, &home))
            .unwrap_or_else(|| home.join("Downloads"))
    })
}

/// The download folder a `user-dirs.dirs` names: a path in the home folder or an absolute one.
fn folder_in(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))
        .next_back()?
        .trim()
        .trim_matches('"');
    if let Some(rest) = value.strip_prefix("$HOME") {
        return Some(home.join(rest.trim_start_matches('/')));
    }
    value.starts_with('/').then(|| PathBuf::from(value))
}

/// One uploaded file of a listed release.
#[derive(Clone, Debug)]
pub(super) struct ReleaseFileRow {
    repo: RemoteRepo,
    /// `None` in a list cached before releases had ids: such a file opens in the browser.
    release: Option<ReleaseId>,
    name: String,
    size: u64,
    url: String,
}

impl ReleaseFileRow {
    pub(super) fn of(repo: &RemoteRepo, release: &Release, asset: &ReleaseAsset) -> Self {
        ReleaseFileRow {
            repo: repo.clone(),
            release: release.id,
            name: asset.name.clone(),
            size: asset.size,
            url: asset.url.clone(),
        }
    }

    fn state(&self, cx: &mut App) -> Option<DownloadState> {
        let release = self.release?;
        let downloads = downloads(cx).read(cx);
        downloads
            .asset_state(&self.repo, release, &self.name)
            .cloned()
    }

    fn save_to(&self, destination: Destination, cx: &mut App) {
        let Some(release) = self.release else {
            return;
        };
        let request = AssetRequest {
            repo: self.repo.clone(),
            release,
            name: self.name.clone(),
            size: self.size,
            destination,
        };
        downloads(cx).update(cx, |downloads, cx| downloads.start_asset(request, cx));
    }

    /// Saves the file in the download folder.
    fn save(&self, cx: &mut App) {
        if self.release.is_none() {
            open_web(&self.url, cx);
            return;
        }
        let (file, folder) = (self.clone(), download_folder(cx));
        cx.spawn(async move |cx| {
            let folder = folder.await;
            cx.update(|cx| file.save_to(Destination::Folder(folder), cx));
        })
        .detach();
    }

    /// Asks where to save the file, starting in the download folder.
    fn save_as(&self, cx: &mut App) {
        let (file, folder) = (self.clone(), download_folder(cx));
        cx.spawn(async move |cx| {
            let folder = folder.await;
            let answer =
                cx.update(|cx| cx.prompt_for_new_path(&folder, Some(&safe_file_name(&file.name))));
            let answer = SaveAnswer::of(answer.await);
            cx.update(|cx| match answer {
                SaveAnswer::Chosen(path) => file.save_to(Destination::File(path), cx),
                SaveAnswer::Dismissed => {}
                SaveAnswer::NoDialog => {
                    let notice = NewNotice::error(NO_SAVE_DIALOG)
                        .detail("\"Download\" saves the file in the download folder without one.");
                    notices::post(notice, cx);
                }
            });
        })
        .detach();
    }

    fn cancel(&self, cx: &mut App) {
        if let Some(release) = self.release {
            downloads(cx).update(cx, |downloads, cx| {
                downloads.cancel_asset(&self.repo, release, &self.name, cx);
            });
        }
    }

    /// What a click does: shows a file that was saved, saves any other.
    fn activate(&self, cx: &mut App) {
        match self.state(cx) {
            Some(DownloadState::Running { .. }) => {}
            Some(DownloadState::Saved { path, .. }) => reveal_in_file_manager(&path, cx).detach(),
            _ => self.save(cx),
        }
    }

    /// The file in the menu of a release's files.
    pub(super) fn in_files_menu(self, cx: &mut App) -> MenuEntry {
        match self.state(cx) {
            Some(DownloadState::Running { .. }) => {
                MenuEntry::new(format!("Cancel {}", self.name), move |_, cx| {
                    self.cancel(cx);
                })
            }
            Some(DownloadState::Saved { .. }) => {
                MenuEntry::new(format!("Show {} in folder", self.name), move |_, cx| {
                    self.activate(cx);
                })
            }
            _ => MenuEntry::new(self.name.clone(), move |_, cx| self.activate(cx)),
        }
    }

    /// The file's own menu, without what cannot be done now.
    pub(super) fn menu_entries(&self, cx: &mut App) -> Vec<MenuEntry> {
        let entry = |label: &'static str, run: fn(&ReleaseFileRow, &mut App)| {
            let file = self.clone();
            MenuEntry::new(label, move |_, cx| run(&file, cx))
        };
        let mut entries = Vec::new();
        match self.state(cx) {
            _ if self.release.is_none() => {}
            Some(DownloadState::Running { .. }) => {
                entries.push(entry("Cancel download", Self::cancel));
            }
            state => {
                if matches!(state, Some(DownloadState::Saved { .. })) {
                    entries.push(entry("Show in folder", Self::activate));
                }
                entries.push(entry("Download", Self::save));
                entries.push(entry("Save as…", Self::save_as));
            }
        }
        entries.push(entry("Copy link", |file, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(file.url.clone()));
        }));
        entries.push(entry("Download in browser", |file, cx| {
            open_web(&file.url, cx);
        }));
        entries
    }

    /// The file's row: `id` is its release's place in the list and its own in the release.
    pub(super) fn render(
        self,
        id: (usize, usize),
        downloaded: u64,
        screen: &WeakEntity<ReleasesScreen>,
        cx: &mut App,
    ) -> AnyElement {
        let state = self.state(cx);
        let times = if downloaded == 1 {
            "download"
        } else {
            "downloads"
        };
        let size = size_text(self.size);
        let (detail, note) = match &state {
            Some(DownloadState::Running {
                cancelling: true, ..
            }) => ("Cancelling…".to_owned(), None),
            Some(DownloadState::Running {
                received, total, ..
            }) => (
                format!("{} of {}", size_text(*received), size_text(*total)),
                None,
            ),
            Some(DownloadState::Saved { path, .. }) => {
                let saved = path.file_name().unwrap_or_default().to_string_lossy();
                (size, Some((format!("Saved as {saved}").into(), false)))
            }
            Some(DownloadState::Failed(reason)) => (size, Some((reason.clone(), true))),
            Some(DownloadState::Expired) => (
                size,
                Some(("The file is no longer on the release.".into(), true)),
            ),
            Some(DownloadState::Cancelled) | None => {
                (format!("{size} · {} {times}", count(downloaded, cx)), None)
            }
        };
        let (icon, hint) = match &state {
            Some(DownloadState::Running { .. }) => (IconName::X, "Cancel download"),
            Some(DownloadState::Saved { .. }) => (IconName::Folder, "Show in folder"),
            Some(DownloadState::Failed(_) | DownloadState::Expired) => {
                (IconName::RefreshCw, "Try again")
            }
            _ => (IconName::Download, "Download"),
        };
        let running = state.as_ref().is_some_and(DownloadState::is_running);
        let (release, row) = id;
        let (pressed, clicked, screen) = (self.clone(), self.clone(), screen.clone());
        let button = IconButton::new(
            SharedString::from(format!("release-asset-button-{release}-{row}")),
            icon,
        )
        .size(IconButtonSize::Sm)
        .surface(Surface::Panel)
        .tooltip(hint, None)
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            if running {
                pressed.cancel(cx);
            } else {
                pressed.activate(cx);
            }
        });
        let menu_of = self.clone();
        asset_line(id, IconName::Package, self.name, detail, note, cx)
            .on_click(move |_, _, cx| clicked.activate(cx))
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    let entries = menu_of.menu_entries(cx);
                    screen
                        .update(cx, |screen, cx| {
                            screen.open_menu(event.position, entries, window, cx);
                        })
                        .ok();
                },
            )
            .child(button)
            .into_any_element()
    }
}

/// One line of a release's assets, without what it ends with: the name, `note` under it (and
/// whether that is a problem), and the facts.
pub(super) fn asset_line(
    id: (usize, usize),
    icon: IconName,
    name: String,
    detail: String,
    note: Option<(SharedString, bool)>,
    cx: &App,
) -> HoverFilled<gpui::Stateful<gpui::Div>> {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let (release, row) = id;
    div()
        .id(SharedString::from(format!("release-asset-{release}-{row}")))
        .debug_selector(move || format!("release-asset-{release}-{row}"))
        .flex()
        .items_center()
        .gap_2()
        .min_h(theme.list_row_height())
        .px(theme.row_padding())
        .rounded(metrics::RADIUS_MD)
        .hover_fill(colors.hover_panel)
        .child(
            Icon::new(icon)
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
                        .text_color(colors.text_primary)
                        .child(name),
                )
                // Read whole, so it wraps.
                .children(note.map(|(note, problem)| {
                    div()
                        .debug_selector(move || format!("release-asset-note-{release}-{row}"))
                        .type_style(typography.sm())
                        .text_color(if problem {
                            colors.danger
                        } else {
                            colors.text_secondary
                        })
                        .child(note)
                })),
        )
        .child(
            div()
                .flex_none()
                .type_style(typography.sm())
                .font_features(Typography::tabular_features())
                .text_color(colors.text_tertiary)
                .child(detail),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktops_download_folder_is_read_from_its_own_file() {
        let home = Path::new("/home/ada");
        let of = |text: &str| folder_in(text, home);
        assert_eq!(
            of("# comment\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_DOWNLOAD_DIR=\"$HOME/Reçus\"\n"),
            Some(PathBuf::from("/home/ada/Reçus"))
        );
        assert_eq!(
            of("XDG_DOWNLOAD_DIR=\"/data/files\""),
            Some(PathBuf::from("/data/files"))
        );
        assert_eq!(of("#XDG_DOWNLOAD_DIR=\"$HOME/x\""), None);
        assert_eq!(of("XDG_DOWNLOAD_DIR=\"relative\""), None);
    }
}
