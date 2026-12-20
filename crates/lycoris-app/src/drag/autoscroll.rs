//! Scrolling a list while a drag rests in its edge band: the step for a pointer height and the
//! timer that applies it.
//!
//! The timer exists only while it has work: the list starts it when the pointer enters a band
//! ([`super::ListDrag::wants_autoscroll`]), each tick scrolls by the current step and places
//! the drop again, and the first tick that finds the pointer out of the band (or the drag
//! over) lets it go. Ending the drag drops it at once, so an idle list never wakes.

use std::time::Duration;

use gpui::{Context, Pixels, Task};
use lycoris_theme::metrics;

/// The time between two autoscroll steps: about one frame at 60 Hz.
pub(crate) const AUTOSCROLL_TICK: Duration = Duration::from_millis(16);

/// The slowest step, as a share of [`metrics::DRAG_AUTOSCROLL_STEP`], at the band's inner
/// edge: entering the band already moves the list, so the user sees that it will scroll.
const SLOWEST: f32 = 0.25;

/// How far to scroll per tick for a pointer `y` inside a list `height` high: up (negative)
/// in the top band, down in the bottom band, faster nearer the edge; zero in the middle and
/// outside the list. The bands shrink to a quarter of a short list each.
pub(crate) fn edge_step(y: Pixels, height: Pixels) -> Pixels {
    let band = metrics::DRAG_EDGE_BAND.min(height / 4.);
    if band <= Pixels::ZERO || y < Pixels::ZERO || y > height {
        return Pixels::ZERO;
    }
    let speed = |depth: Pixels| metrics::DRAG_AUTOSCROLL_STEP * (depth / band).max(SLOWEST);
    if y < band {
        -speed(band - y)
    } else if y > height - band {
        speed(y - (height - band))
    } else {
        Pixels::ZERO
    }
}

/// Starts an autoscroll timer for the view: every [`AUTOSCROLL_TICK`], `tick` scrolls the
/// view's list and returns whether to go on. The view keeps the task in its
/// [`super::ListDrag`]; the loop ends when `tick` says so or the view is gone.
pub(crate) fn autoscroll<V: 'static>(
    cx: &mut Context<'_, V>,
    tick: fn(&mut V, &mut Context<'_, V>) -> bool,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(AUTOSCROLL_TICK).await;
            let go = this.update(cx, tick).unwrap_or(false);
            if !go {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn deeper_into_the_band_is_faster_and_the_middle_is_still() {
        let height = px(400.);
        let near_bottom = edge_step(px(399.), height);
        let entering_bottom = edge_step(px(361.), height);
        assert!(near_bottom > entering_bottom && entering_bottom > Pixels::ZERO);
        assert!(near_bottom <= metrics::DRAG_AUTOSCROLL_STEP);
        assert!(edge_step(px(1.), height) < edge_step(px(39.), height));
        assert!(edge_step(px(39.), height) < Pixels::ZERO);
        assert_eq!(edge_step(px(200.), height), Pixels::ZERO);
        assert_eq!(edge_step(px(-3.), height), Pixels::ZERO, "outside the list");
        assert_eq!(
            edge_step(px(401.), height),
            Pixels::ZERO,
            "outside the list"
        );
    }

    #[test]
    fn a_short_list_keeps_a_middle() {
        let height = px(80.);
        assert_eq!(edge_step(px(40.), height), Pixels::ZERO);
        assert!(edge_step(px(10.), height) < Pixels::ZERO);
    }
}
