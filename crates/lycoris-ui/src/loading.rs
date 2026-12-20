//! Loading feedback: the spinner and the timing rule behind every loading indicator.
//!
//! Work that finishes within [`motion::LOADING_DELAY`] shows nothing. Once an indicator is
//! visible it stays at least [`motion::LOADING_MINIMUM`], so it never flashes. [`Spinner`]
//! applies the delay itself; [`LoadingGate`] tells the owner of the work how long to keep the
//! indicator after the work ends.
//!
//! A spinner may turn for minutes (a CI job in progress), so it turns in the scene GPUI
//! already painted: the window moves the icon and presents again without rendering any view,
//! where an element animation would re-render and lay out the whole window every frame.

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, App, ElementId, Hsla, IntoElement, ParentElement as _, Pixels,
    RenderOnce, Styled as _, TimedTransformation, Transformation, Window, div, svg,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics, motion};

/// A turning `loader-circle` icon, 800 ms per turn.
///
/// It stays invisible for [`motion::LOADING_DELAY`] after it first renders, so quick work
/// never shows it (the only frames it asks the view for). The turning itself never
/// re-renders the view (see the module docs). Keep the same id while the work runs: a new id
/// restarts the delay.
#[derive(Clone, Debug, IntoElement)]
pub struct Spinner {
    id: ElementId,
    size: Pixels,
    color: Option<Hsla>,
    delayed: bool,
}

impl Spinner {
    /// A 14 px spinner in `icon.default`.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            size: metrics::ICON_SM,
            color: None,
            delayed: true,
        }
    }

    /// Sets the size; use one of the `metrics::ICON_*` sizes.
    #[must_use]
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Tints the spinner with `color` instead of `icon.default`.
    #[must_use]
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Shows the spinner at once, for callers that already waited (with a [`LoadingGate`]).
    #[must_use]
    pub fn immediate(mut self) -> Self {
        self.delayed = false;
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = self.color.unwrap_or(cx.theme().colors.icon_default);
        // Under reduced motion GPUI draws the icon still and skips the delay.
        let icon = svg()
            .path(IconName::LoaderCircle.path())
            .size(self.size)
            .flex_none()
            .text_color(color)
            .with_timed_transformation(TimedTransformation::rotation(
                motion::SPINNER_TURN,
                Transformation::default(),
            ));
        let frame = div().flex_none().size(self.size).child(icon);
        if !self.delayed {
            return frame.into_any_element();
        }
        frame
            .with_animation(
                (self.id, "delay"),
                Animation::new(motion::LOADING_DELAY),
                |frame, delta| frame.opacity(if delta < 1.0 { 0.0 } else { 1.0 }),
            )
            .into_any_element()
    }
}

/// The timing of one loading indicator: when it may appear and how long it must stay.
///
/// Call [`LoadingGate::start`] when work begins and show the indicator while
/// [`LoadingGate::is_visible`]. When the work ends, keep the indicator for
/// [`LoadingGate::linger`] (zero if it never appeared), then call [`LoadingGate::clear`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadingGate {
    started: Option<Instant>,
}

impl LoadingGate {
    /// Records that work began at `now`. Starting again while running keeps the first start.
    pub fn start(&mut self, now: Instant) {
        self.started.get_or_insert(now);
    }

    /// Whether work is running (visible or not).
    pub fn is_running(&self) -> bool {
        self.started.is_some()
    }

    /// Whether the indicator should show at `now`.
    pub fn is_visible(&self, now: Instant) -> bool {
        self.started
            .is_some_and(|started| now.saturating_duration_since(started) >= motion::LOADING_DELAY)
    }

    /// How much longer the indicator must stay if the work ends at `now`.
    pub fn linger(&self, now: Instant) -> Duration {
        let Some(started) = self.started else {
            return Duration::ZERO;
        };
        // Time the indicator has been visible; `None` while it has not appeared yet.
        match now
            .saturating_duration_since(started)
            .checked_sub(motion::LOADING_DELAY)
        {
            Some(shown) => motion::LOADING_MINIMUM.saturating_sub(shown),
            None => Duration::ZERO,
        }
    }

    /// Forgets the work; the indicator hides.
    pub fn clear(&mut self) {
        self.started = None;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Context, Render, TestAppContext, VisualTestContext};

    use super::*;

    /// A view showing a spinner, counting its renders.
    struct Running {
        renders: Rc<Cell<usize>>,
        delayed: bool,
    }

    impl Render for Running {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let spinner = Spinner::new("running");
            div().child(if self.delayed {
                spinner
            } else {
                spinner.immediate()
            })
        }
    }

    /// Delivers `frames` frames 16 ms apart and returns how often the view rendered.
    fn renders_over(frames: usize, delayed: bool, cx: &mut TestAppContext) -> usize {
        let renders = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| Running { renders, delayed }
        });
        let cx: &mut VisualTestContext = cx;
        cx.run_until_parked();
        // Past the delay, so only the turning could ask for frames.
        for _ in 0..40 {
            next_frame(cx);
        }
        let before = renders.get();
        for _ in 0..frames {
            next_frame(cx);
        }
        renders.get() - before
    }

    fn next_frame(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_millis(16));
        // Runs what the frame would: the callbacks an element animation queues to render
        // its view again.
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_turning_spinner_never_renders_its_view_again(cx: &mut TestAppContext) {
        assert_eq!(renders_over(120, false, cx), 0);
    }

    #[gpui::test]
    fn a_delayed_spinner_stops_rendering_once_it_shows(cx: &mut TestAppContext) {
        assert_eq!(renders_over(120, true, cx), 0);
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn quick_work_never_shows_an_indicator() {
        let start = Instant::now();
        let mut gate = LoadingGate::default();
        gate.start(start);
        assert!(gate.is_running());
        assert!(!gate.is_visible(start + ms(149)));
        assert_eq!(gate.linger(start + ms(149)), Duration::ZERO);
    }

    #[test]
    fn a_shown_indicator_stays_for_the_minimum() {
        let start = Instant::now();
        let mut gate = LoadingGate::default();
        gate.start(start);
        assert!(gate.is_visible(start + ms(150)));
        // Visible since 150 ms; ending at 200 ms means 250 ms more.
        assert_eq!(gate.linger(start + ms(200)), ms(250));
        // Long work owes nothing extra.
        assert_eq!(gate.linger(start + ms(2_000)), Duration::ZERO);
    }

    #[test]
    fn restarting_keeps_the_first_start_and_clear_resets() {
        let start = Instant::now();
        let mut gate = LoadingGate::default();
        gate.start(start);
        gate.start(start + ms(140));
        assert!(gate.is_visible(start + ms(160)));
        gate.clear();
        assert!(!gate.is_running());
        assert!(!gate.is_visible(start + ms(500)));
    }
}
