//! Motion tokens: durations and easing curves.
//!
//! Only opacity and transforms animate, and frequent or keyboard-driven changes (menus, the
//! palette, selection, view switches) never do. GPUI's `with_animation` honours
//! `App::reduce_motion`: one-shot animations jump to their end and loops (the spinner) stand
//! still.

use std::time::Duration;

/// The hover fill of a row, button or segment fading in. Leaving it is instant.
pub const HOVER_IN: Duration = Duration::from_millis(80);
/// Toggle knob slide.
pub const KNOB_SLIDE: Duration = Duration::from_millis(80);
/// Dialog open: opacity 0 to 1.
pub const DIALOG_OPEN: Duration = Duration::from_millis(150);
/// Dialog close: the scrim's opacity back to 0.
pub const DIALOG_CLOSE: Duration = Duration::from_millis(100);
/// Toast enter: opacity and an 8 px rise.
pub const TOAST_ENTER: Duration = Duration::from_millis(180);
/// Toast exit: opacity to 0.
pub const TOAST_EXIT: Duration = Duration::from_millis(120);
/// A progress bar easing to each new fraction.
pub const PROGRESS: Duration = Duration::from_millis(120);
/// How long the pointer rests on a control before its tooltip shows.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// The first tooltip fading in.
pub const TOOLTIP_ENTER: Duration = Duration::from_millis(120);
/// For this long after a tooltip hid, the next one appears at once.
pub const TOOLTIP_WARM: Duration = Duration::from_secs(1);
/// How long a copy button shows that it copied.
pub const COPIED: Duration = Duration::from_millis(1200);
/// The copied mark fading in.
pub const COPIED_ENTER: Duration = Duration::from_millis(100);
/// How long a toast stays without an action.
pub const TOAST_DISMISS: Duration = Duration::from_secs(5);
/// How long a toast with an action stays.
pub const TOAST_DISMISS_WITH_ACTION: Duration = Duration::from_secs(8);
/// One turn of the spinner.
pub const SPINNER_TURN: Duration = Duration::from_millis(800);
/// Work shorter than this shows no loading indicator at all.
pub const LOADING_DELAY: Duration = Duration::from_millis(150);
/// A loading indicator, once shown, stays at least this long so it never flashes.
pub const LOADING_MINIMUM: Duration = Duration::from_millis(300);
/// Overlay scrollbars fade out this long after scrolling stops.
pub const SCROLLBAR_FADE: Duration = Duration::from_millis(800);
/// How long an overlay scrollbar takes to fade out once [`SCROLLBAR_FADE`] has passed.
pub const SCROLLBAR_FADE_OUT: Duration = Duration::from_millis(200);

/// `ease.out`, `cubic-bezier(0.23, 1, 0.32, 1)`: for things entering and for hover.
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.23, 1.0, 0.32, 1.0, t)
}

/// `ease.in-out`, `cubic-bezier(0.77, 0, 0.175, 1)`: for things moving on screen.
pub fn ease_in_out(t: f32) -> f32 {
    cubic_bezier(0.77, 0.0, 0.175, 1.0, t)
}

/// The CSS `cubic-bezier(x1, y1, x2, y2)` timing function at progress `t` in `0..=1`.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    // One coordinate of the curve through (0, 0), (a, _), (b, _), (1, 1) at parameter `s`.
    fn coordinate(a: f32, b: f32, s: f32) -> f32 {
        let inverse = 1.0 - s;
        3.0 * inverse * inverse * s * a + 3.0 * inverse * s * s * b + s * s * s
    }

    let t = t.clamp(0.0, 1.0);
    // Solve x(s) = t by bisection: x is monotonic for control points inside 0..=1, and 24
    // halvings give far more precision than a frame needs.
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if coordinate(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    coordinate(y1, y2, f32::midpoint(low, high))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_start_at_zero_and_end_at_one() {
        for curve in [ease_out, ease_in_out] {
            assert!(curve(0.0).abs() < 1e-4);
            assert!((curve(1.0) - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn ease_out_front_loads_and_ease_in_out_is_slow_at_both_ends() {
        // Most of an ease-out happens early.
        assert!(ease_out(0.25) > 0.75);
        // An ease-in-out barely moves at either end and covers most ground in the middle.
        assert!(ease_in_out(0.1) < 0.05);
        assert!((0.4..0.7).contains(&ease_in_out(0.5)));
        assert!(ease_in_out(0.9) > 0.95);
    }

    #[test]
    fn curves_never_go_backwards() {
        for curve in [ease_out, ease_in_out] {
            let mut previous = 0.0;
            for step in 0..=100 {
                #[expect(clippy::cast_precision_loss, reason = "step is at most 100")]
                let value = curve(step as f32 / 100.0);
                assert!(value + 1e-5 >= previous);
                previous = value;
            }
        }
    }

    #[test]
    fn the_loading_minimum_outlasts_the_delay() {
        assert!(LOADING_MINIMUM > LOADING_DELAY);
    }
}
