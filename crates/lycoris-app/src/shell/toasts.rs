//! The toast layer: the current toast, anchored 16 px above the status bar at the sheet's left
//! edge, and the one that just left, fading out behind it.
//!
//! The notice centre drops a toast the moment it is dismissed, acted on or expired. The layer
//! keeps what it said for [`motion::TOAST_EXIT`] more, as a picture: its button does nothing
//! and it takes no part in hovering. The next toast does not wait for it.

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use lycoris_state::Notice;
use lycoris_theme::motion;

use super::Shell;
use crate::{AppState, notices};

/// What the layer showed last (module docs).
#[derive(Default)]
pub(super) struct ToastLayer {
    /// The toast of the last frame.
    shown: Option<Notice>,
    /// The toast fading out, and when it left.
    leaving: Option<(Notice, Instant)>,
}

impl ToastLayer {
    /// Takes note of the toast this frame shows. The one of the last frame starts to leave when
    /// it is another one.
    fn follow(&mut self, current: Option<&Notice>, now: Instant) {
        let same = self.shown.as_ref().map(|notice| notice.id) == current.map(|notice| notice.id);
        if !same && let Some(gone) = self.shown.take() {
            self.leaving = Some((gone, now));
        }
        self.shown = current.cloned();
    }

    /// The leaving toast and how opaque it still is at `now`; `None` once it is gone.
    fn leaving(&mut self, now: Instant) -> Option<(&Notice, f32)> {
        let progress = self.leaving.as_ref().map(|(_, left)| {
            now.saturating_duration_since(*left).as_secs_f32() / motion::TOAST_EXIT.as_secs_f32()
        })?;
        if progress >= 1.0 {
            self.leaving = None;
        }
        self.leaving
            .as_ref()
            .map(|(notice, _)| (notice, 1.0 - motion::ease_out(progress)))
    }

    /// The layer's elements, bottom to top. Hovering the current toast pauses its timer.
    pub(super) fn render(
        &mut self,
        window: &Window,
        cx: &mut Context<'_, Shell>,
    ) -> Vec<AnyElement> {
        let notices = AppState::global(cx).notices.clone();
        let current = notices.read(cx).current_toast().cloned();
        let now = cx.background_executor().now();
        self.follow(current.as_ref(), now);
        if cx.reduce_motion() {
            self.leaving = None;
        }
        let leaving = self
            .leaving(now)
            .map(|(notice, opacity)| anchored(notices::toast(notice).leaving(opacity)));
        if leaving.is_some() {
            window.request_animation_frame();
        }
        let current = current.map(|notice| {
            let id = notice.id;
            anchored(notices::toast(&notice))
                // One id per toast: a toast that takes the place of a hovered one is hovered
                // itself, and says so.
                .id(notices::element_id("toast-layer", id))
                .debug_selector(|| "toast".into())
                .on_hover(move |hovered, _, cx| {
                    notices.update(cx, |notices, cx| {
                        notices.set_toast_hovered(id, *hovered, cx);
                    });
                })
                .into_any_element()
        });
        leaving
            .map(IntoElement::into_any_element)
            .into_iter()
            .chain(current)
            .collect()
    }
}

/// `toast` at the layer's place.
fn anchored(toast: impl IntoElement) -> gpui::Div {
    div().absolute().bottom_4().left_4().child(toast)
}
