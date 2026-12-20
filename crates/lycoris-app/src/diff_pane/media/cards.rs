//! The cards of binary files that are not drawn as images: "Video file" with its size and a
//! way to open it (github.com plays no video in a diff), and "Binary file not shown" with
//! the sizes of both sides, as github.com says it.

use gpui::{
    AnyElement, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_diff::FileStatus;
use lycoris_theme::{Colors, Typography, metrics};
use lycoris_ui::{Button, ButtonSize, Icon, StyledExt as _};

use super::{MediaFile, MediaKind, OpenTarget};

/// A size as people read it: `512 B`, `1.2 KB`, `24.0 MB` (powers of 1024, one decimal).
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "one decimal of a size is all that is shown"
    )]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS.get(unit).copied().unwrap_or("TB"))
}

/// The card's title and detail line for `file` with the sides' `sizes` (old, new).
pub(super) fn words(file: &MediaFile, sizes: (Option<u64>, Option<u64>)) -> (String, String) {
    let title = match file.kind {
        MediaKind::Video => "Video file",
        MediaKind::Image | MediaKind::Svg | MediaKind::Other => "Binary file not shown",
    };
    let change = match file.status {
        FileStatus::Added => Some("Added"),
        FileStatus::Deleted => Some("Deleted"),
        FileStatus::Modified | FileStatus::Renamed | FileStatus::Copied => None,
    };
    let sizes = match (file.status, sizes) {
        (FileStatus::Added, (_, new)) => new.map(format_size),
        (FileStatus::Deleted, (old, _)) => old.map(format_size),
        (_, (Some(old), Some(new))) if old != new => {
            Some(format!("{} → {}", format_size(old), format_size(new)))
        }
        (_, (old, new)) => new.or(old).map(format_size),
    };
    let detail = change
        .map(str::to_owned)
        .into_iter()
        .chain(sizes)
        .collect::<Vec<_>>()
        .join(" · ");
    (title.to_owned(), detail)
}

/// The card for a video or another binary file; `open` is where "Open file" goes.
pub(super) fn card(
    file: &MediaFile,
    sizes: (Option<u64>, Option<u64>),
    open: Option<OpenTarget>,
    colors: &Colors,
    typography: &Typography,
) -> AnyElement {
    let (title, detail) = words(file, sizes);
    let icon = match file.kind {
        MediaKind::Video => IconName::CirclePlay,
        MediaKind::Image | MediaKind::Svg | MediaKind::Other => IconName::File,
    };
    let selector = match file.kind {
        MediaKind::Video => "diff-media-video",
        MediaKind::Image | MediaKind::Svg | MediaKind::Other => "diff-media-binary",
    };
    let button = open.map(|target| {
        let label = match target {
            OpenTarget::Disk(_) => "Open file",
            OpenTarget::Web(_) => "Open on GitHub",
        };
        Button::new("diff-media-open", label)
            .size(ButtonSize::Md)
            .on_click(move |_, _, cx| match &target {
                OpenTarget::Disk(path) => {
                    crate::integrations::open_with_default_app(path, cx).detach();
                }
                OpenTarget::Web(url) => crate::github_status::open_web(url, cx),
            })
    });
    div()
        .flex()
        .flex_col()
        .items_start()
        .p(metrics::DIFF_HUNK_INSET)
        .child(
            div()
                .debug_selector(move || selector.into())
                .flex()
                // In a narrow pane the button wraps below the words rather than squeezing them
                // out of sight.
                .flex_wrap()
                .items_center()
                .gap_3()
                .min_w_0()
                .max_w_full()
                .px_3()
                .py_3()
                .rounded(metrics::RADIUS_LG)
                .bg(colors.bg_field)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics::ICON_MD * 2.)
                        .rounded(metrics::RADIUS_MD)
                        .bg(colors.chip_fill)
                        .child(
                            Icon::new(icon)
                                .size(metrics::ICON_MD)
                                .color(colors.icon_strong),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .type_style(typography.md_medium())
                                .text_color(colors.text_primary)
                                .child(SharedString::from(title)),
                        )
                        .when(!detail.is_empty(), |card| {
                            card.child(
                                div()
                                    .truncate()
                                    .type_style(typography.sm())
                                    .font_features(Typography::tabular_features())
                                    .text_color(colors.text_secondary)
                                    .child(SharedString::from(detail)),
                            )
                        }),
                )
                .children(button.map(|button| div().flex_none().child(button))),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: MediaKind, status: FileStatus) -> MediaFile {
        MediaFile {
            kind,
            status,
            old: None,
            new: None,
            github: None,
        }
    }

    #[test]
    fn videos_and_other_binaries_say_what_github_says_with_sizes() {
        let mb = 1024 * 1024;
        assert_eq!(
            words(
                &file(MediaKind::Video, FileStatus::Added),
                (None, Some(5 * mb))
            ),
            ("Video file".to_owned(), "Added · 5.0 MB".to_owned())
        );
        assert_eq!(
            words(
                &file(MediaKind::Other, FileStatus::Modified),
                (Some(12 * 1024), Some(14 * 1024 + 205))
            ),
            (
                "Binary file not shown".to_owned(),
                "12.0 KB → 14.2 KB".to_owned()
            )
        );
        assert_eq!(
            words(
                &file(MediaKind::Other, FileStatus::Deleted),
                (Some(900), None)
            )
            .1,
            "Deleted · 900 B"
        );
        assert_eq!(
            words(&file(MediaKind::Other, FileStatus::Modified), (None, None)).1,
            "",
            "sizes not known yet: no detail"
        );
    }
}
