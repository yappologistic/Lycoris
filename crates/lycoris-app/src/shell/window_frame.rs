//! Client-side window decorations: rounded corners, the border, the shadow band and the
//! resize handles around the content.

use gpui::{
    AnyElement, App, Decorations, Global, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Point, ResizeEdge, Size, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::metrics;

/// Draws the client-side frame even when the platform reports server-side decorations.
/// Headless test windows always report server-side decorations; screenshot tests set this so
/// the render matches what a user sees.
#[derive(Clone, Copy, Debug, Default)]
pub struct ForceClientDecorations(pub bool);

impl Global for ForceClientDecorations {}

/// The decorations to draw: the platform's choice unless [`ForceClientDecorations`] is set.
pub(crate) fn decorations(window: &Window, cx: &App) -> Decorations {
    match window.window_decorations() {
        Decorations::Server
            if cx
                .try_global::<ForceClientDecorations>()
                .is_some_and(|f| f.0) =>
        {
            Decorations::Client {
                tiling: gpui::Tiling::default(),
            }
        }
        other => other,
    }
}

/// Wraps `content` in the client-side frame when the platform asked for client-side
/// decorations; otherwise the content fills the window as is. The forced mode only adds the
/// window controls (see [`decorations`]), never the shadow band.
pub(super) fn render(content: impl IntoElement, window: &mut Window, _: &mut App) -> AnyElement {
    let Decorations::Client { tiling } = window.window_decorations() else {
        return content.into_any_element();
    };
    window.set_client_inset(metrics::WINDOW_SHADOW_BAND);

    let frame = div()
        .size_full()
        .overflow_hidden()
        .when(!(tiling.top || tiling.left), |d| d.rounded_tl(metrics::RADIUS_SHEET))
        .when(!(tiling.top || tiling.right), |d| d.rounded_tr(metrics::RADIUS_SHEET))
        .when(!(tiling.bottom || tiling.left), |d| d.rounded_bl(metrics::RADIUS_SHEET))
        .when(!(tiling.bottom || tiling.right), |d| d.rounded_br(metrics::RADIUS_SHEET))
        // The shadow marks a floating window's edge, and a compositor that draws borders
        // draws its own: no hairline of ours.
        .when(!tiling.is_tiled(), gpui::Styled::shadow_lg)
        // Clicks inside the frame must not reach the resize handler around it.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(content);

    div()
        .size_full()
        .when(!tiling.top, |d| d.pt(metrics::WINDOW_SHADOW_BAND))
        .when(!tiling.bottom, |d| d.pb(metrics::WINDOW_SHADOW_BAND))
        .when(!tiling.left, |d| d.pl(metrics::WINDOW_SHADOW_BAND))
        .when(!tiling.right, |d| d.pr(metrics::WINDOW_SHADOW_BAND))
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            let size = window.window_bounds().get_bounds().size;
            if let Some(edge) = resize_edge(event.position, metrics::WINDOW_SHADOW_BAND, size) {
                window.start_window_resize(edge);
            }
        })
        .child(frame)
        .into_any_element()
}

/// Maps a pointer position to the window edge it resizes, if it lies within `band` of an edge.
pub(crate) fn resize_edge(
    pos: Point<Pixels>,
    band: Pixels,
    size: Size<Pixels>,
) -> Option<ResizeEdge> {
    let left = pos.x < band;
    let right = pos.x > size.width - band;
    let top = pos.y < band;
    let bottom = pos.y > size.height - band;
    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, ..) => ResizeEdge::Top,
        (_, true, ..) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::*;

    #[track_caller]
    fn check(x: f32, y: f32, expected: Option<ResizeEdge>) {
        let window = size(px(800.), px(600.));
        assert_eq!(resize_edge(point(px(x), px(y)), px(10.), window), expected);
    }

    #[test]
    fn corners_win_over_edges() {
        check(2., 2., Some(ResizeEdge::TopLeft));
        check(798., 2., Some(ResizeEdge::TopRight));
        check(2., 598., Some(ResizeEdge::BottomLeft));
        check(798., 598., Some(ResizeEdge::BottomRight));
    }

    #[test]
    fn edges_and_interior() {
        check(400., 3., Some(ResizeEdge::Top));
        check(400., 597., Some(ResizeEdge::Bottom));
        check(4., 300., Some(ResizeEdge::Left));
        check(796., 300., Some(ResizeEdge::Right));
        check(400., 300., None);
        check(10., 10., None);
    }
}
