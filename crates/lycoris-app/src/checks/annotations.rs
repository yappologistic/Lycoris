//! Annotations as rows: the files and lines a check run commented on, drawn
//! the same way by the Actions run detail (its jobs' annotations) and by [`super::ChecksView`]
//! (another app's check run, under its output).
//!
//! A row shows the level's icon, the file and line, and the first line of the message; a
//! message of several lines opens under the row with its chevron. A click opens the file at
//! its line in the editor ([`open`]), which needs the repository's working tree: the active
//! repository must be the one the annotations came from.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{Annotation, AnnotationLevel};
use lycoris_state::NewNotice;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    HoverFill as _, Icon, IconButton, IconButtonSize, StateTone, StyledExt as _, Surface,
};

use crate::{AppState, active_github_repository, integrations, notices};

/// How many annotation rows show before their block scrolls: the half row says there are
/// more, and the rest of the pane stays in view (a run can carry dozens).
pub(crate) const ANNOTATION_ROWS_SHOWN: f32 = 4.5;

/// What a click on an annotation says when its repository is not the active one.
pub(crate) const CLONE_TO_OPEN: &str = "Clone this repository to open files";

/// Opens `path` at `line` in the editor, from the active repository's working tree. When the
/// active repository is not `repo` there is no working tree for it here, and a notice says so.
pub(crate) fn open(repo: &RemoteRepo, path: &str, line: u32, cx: &mut App) {
    if active_github_repository(cx).as_ref() != Some(repo) {
        notices::post(NewNotice::info(CLONE_TO_OPEN), cx);
        return;
    }
    let Some(model) = AppState::global(cx).workspace.read(cx).active(cx) else {
        return;
    };
    let file = model.read(cx).path().join(path);
    integrations::open_in_editor(&file, Some(line), cx).detach();
}

/// One annotation as a row, with its whole message under it when `open`.
///
/// `prefix` and `index` name it: the row is `{prefix}-{index}`, its chevron
/// `{prefix}-more-{index}` and the opened message `{prefix}-message-{index}` (element ids and
/// debug selectors). `on_click` runs for a click on the row, `on_toggle` for one on the
/// chevron (which the row then does not see).
pub(crate) fn annotation_row(
    prefix: impl Into<SharedString>,
    index: usize,
    annotation: &Annotation,
    open: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let prefix: SharedString = prefix.into();
    let theme = cx.theme();
    let colors = theme.colors;
    let (icon, tone) = match annotation.level {
        AnnotationLevel::Failure => (IconName::CircleX, StateTone::Danger),
        AnnotationLevel::Warning => (IconName::TriangleAlert, StateTone::Warning),
        AnnotationLevel::Notice => (IconName::Info, StateTone::Neutral),
    };
    let line = annotation.start_line;
    let message = match &annotation.title {
        Some(title) => format!("{title}: {}", annotation.message),
        None => annotation.message.clone(),
    };
    let message = message.trim_end();
    let first = message.lines().next().unwrap_or_default().to_owned();
    let more = message.contains('\n');
    let open = more && open;
    let named =
        |part: &str| ElementId::from((SharedString::from(format!("{prefix}{part}")), index));
    let row_id = named("");
    let row_selector = row_id.to_string();
    let message_selector = named("-message").to_string();
    let row = div()
        .id(row_id)
        .debug_selector(move || row_selector)
        .flex()
        .items_center()
        .gap_2()
        .h(theme.list_row_height())
        .px_2()
        .rounded(metrics::RADIUS_SM)
        .cursor_pointer()
        .hover_fill(colors.hover_panel)
        .on_click(on_click)
        .child(
            Icon::new(icon)
                .size(metrics::ICON_SM)
                .color(tone.color(&colors)),
        )
        .child(
            div()
                .flex_none()
                .max_w(gpui::relative(0.5))
                .truncate()
                .font_family(theme.typography.code_family.clone())
                .type_style(theme.typography.sm())
                .text_color(colors.text_primary)
                .child(format!("{}:{line}", annotation.path)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_style(theme.typography.sm())
                .text_color(colors.text_secondary)
                .child(first),
        )
        .when(more, |row| {
            row.child(
                IconButton::new(
                    named("-more"),
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                )
                .size(IconButtonSize::Sm)
                .surface(Surface::Panel)
                .tooltip(if open { "Show less" } else { "Show all" }, None)
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    on_toggle(event, window, cx);
                }),
            )
        });
    div()
        .flex()
        .flex_col()
        .flex_none()
        .child(row)
        .when(open, |annotation| {
            annotation.child(
                div()
                    .debug_selector(move || message_selector)
                    // Under the file name: past the row's padding, icon and gap.
                    .ml_4()
                    .pl(metrics::ICON_SM)
                    .pr_2()
                    .pb_1()
                    .font_family(theme.typography.code_family.clone())
                    .type_style(theme.typography.sm())
                    .text_color(colors.text_secondary)
                    .child(message.to_owned()),
            )
        })
        .into_any_element()
}
