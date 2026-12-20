//! Laying out the rows next to the viewport before they scroll into view: their text is shaped in
//! frames with time to spare rather than in the frame that scrolls them in.
//!
//! The list lays out only the rows in view and its overdraw, so the first frame to reach a
//! row shapes all of its text: for a long bot review that alone can take a frame's budget.
//! After each frame the timeline is drawn in, [`Lookahead`] lays out, off screen, the shown
//! rows below the ones the list drew (up to [`BELOW`] viewports) and above them (up to
//! [`ABOVE`]), and holds their lines across frames (`keep_shaped`); when they scroll in,
//! only their layout is left to do.
//!
//! - **Only in frames of its own.** A frame drawn for another reason (a scroll, a drag, new
//!   content) already has work: it only notes that rows are left and asks for the next frame.
//!   A frame it asked for in which the timeline moved, or while its scrollbar is dragged,
//!   counts as such too (a wheel or a drag delivers input every frame, so the frame asked for
//!   is also the next scroll's). In the
//!   frames it asked for and nothing moved, rows are laid out until [`FRAME_BUDGET`] is spent
//!   (at least one piece each); the rest wait for the next one.
//! - **No idle wakes.** It asks for another frame only while rows in the window are not yet
//!   laid out. Once they all are, it asks for nothing until the timeline is drawn again for
//!   another reason (a scroll, new content); a timeline not on screen is not drawn, so it
//!   does nothing.
//! - **Nothing drawn.** The rows are laid out and dropped: nothing is painted and no hitbox
//!   is registered, so what the user sees and can click is the list's alone.
//! - Rows laid out once are remembered with their height until the timeline's rows or their
//!   measurement change ([`Lookahead::forget`]) or the width does.
//!
//! Threading: the UI thread (it runs in the timeline's prepaint).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{AvailableSpace, Bounds, Context, Pixels, Window, size};

use super::{Timeline, glyphs};

/// How far below the rows the list drew rows are laid out ahead, in viewport heights.
const BELOW: f32 = 2.;

/// How far above the rows the list drew rows are laid out ahead, in viewport heights.
const ABOVE: f32 = 1.;

/// The time one frame spends laying out rows ahead, beyond the frame's own work: a quarter
/// of a 60 Hz frame, so a frame that also draws the screen stays well inside 16 ms.
const FRAME_BUDGET: Duration = Duration::from_millis(4);

/// The rows drawn this frame and the rows laid out ahead.
#[derive(Default)]
pub(super) struct Lookahead {
    /// The lowest and highest row the list drew (or measured) in the frame being drawn.
    drawn: Option<(usize, usize)>,
    /// Rows laid out ahead, with their heights, at [`Lookahead::width`].
    prepared: HashMap<usize, Pixels>,
    /// The row being laid out piece by piece: its index, the next piece and the height of
    /// the pieces so far.
    partial: Option<(usize, usize, Pixels)>,
    /// The width `prepared` was laid out at.
    width: Pixels,
    /// Whether this asked for the next frame: only such frames lay rows out.
    asked: bool,
    /// How far the timeline was scrolled in the last frame, to tell a frame it moved in.
    last_offset: Option<Pixels>,
    /// Until when this frame may prepare glyphs (`glyphs`), in frames this asked for.
    deadline: Option<Instant>,
    /// Rows laid out ahead so far, for the speed guards.
    laid_out: usize,
}

impl Lookahead {
    /// Starts a frame: no row drawn yet.
    pub(super) fn begin_frame(&mut self) {
        self.drawn = None;
    }

    /// Notes that the list drew (or measured) row `index` in this frame.
    pub(super) fn note_drawn(&mut self, index: usize) {
        self.drawn = Some(match self.drawn {
            Some((low, high)) => (low.min(index), high.max(index)),
            None => (index, index),
        });
    }

    /// Forgets every row laid out ahead: the rows, or what they draw, changed.
    pub(super) fn forget(&mut self) {
        self.prepared.clear();
        self.partial = None;
    }

    /// Forgets the rows in `rows` laid out ahead: they changed, or moved.
    pub(super) fn forget_rows(&mut self, rows: std::ops::Range<usize>) {
        self.prepared.retain(|index, _| !rows.contains(index));
        if self
            .partial
            .is_some_and(|(index, ..)| rows.contains(&index))
        {
            self.partial = None;
        }
    }

    /// How many rows have been laid out ahead since the timeline was made.
    pub(super) fn laid_out(&self) -> usize {
        self.laid_out
    }
}

impl Timeline {
    /// Lays out rows next to the ones the list drew this frame, in `bounds` (the list's),
    /// within the frame budget, and asks for another frame while some are left (module
    /// docs).
    pub(super) fn look_ahead(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A frame drawn for another reason, or one the timeline moved in (a scroll, a drag,
        // new content), has work of its own: it only finds out whether rows are left, and
        // asks for a frame to lay them out.
        let offset = self.list.scroll_px_offset_for_scrollbar().y;
        let moved = self.lookahead.last_offset.replace(offset) != Some(offset)
            || self.list.is_scrollbar_dragging();
        let budget = if std::mem::take(&mut self.lookahead.asked) && !moved {
            FRAME_BUDGET
        } else {
            Duration::ZERO
        };
        let Some((low, high)) = self.lookahead.drawn else {
            return;
        };
        let width = bounds.size.width;
        if self.lookahead.width != width {
            self.lookahead.width = width;
            self.lookahead.forget();
        }
        let viewport = bounds.size.height;
        let started = Instant::now();
        self.lookahead.deadline = (!budget.is_zero()).then(|| started + budget);
        let done = self.lay_out_ahead(
            high + 1..self.shown_rows.len(),
            viewport * BELOW,
            (started, budget),
            window,
            cx,
        ) && self.lay_out_ahead(
            (0..low).rev(),
            viewport * ABOVE,
            (started, budget),
            window,
            cx,
        );
        if !done {
            self.lookahead.asked = true;
            window.request_animation_frame();
        }
    }

    /// Prepares the glyphs of the texts laid out (`glyphs`) with what is left of this
    /// frame's budget, and asks for another frame while some are left; call it in the paint
    /// phase, after [`Timeline::look_ahead`].
    pub(super) fn prepare_glyphs(&mut self, window: &mut Window) {
        if let Some(deadline) = self.lookahead.deadline.take() {
            glyphs::prepare(deadline, window);
        }
        if glyphs::pending() && !self.lookahead.asked {
            self.lookahead.asked = true;
            window.request_animation_frame();
        }
    }

    /// Lays out `rows` in order until they reach `extent` in height, or the `budget`
    /// counted from `started` is spent (at least one piece is laid out while any budget is
    /// left; a row stopped halfway goes on at its next piece next time); returns whether
    /// they reached it. A row's height is the sum of its pieces', which is enough to tell
    /// how far ahead the rows reach.
    fn lay_out_ahead(
        &mut self,
        rows: impl Iterator<Item = usize>,
        extent: Pixels,
        (started, budget): (Instant, Duration),
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let mut reached = Pixels::ZERO;
        for index in rows {
            if reached >= extent {
                break;
            }
            if let Some(height) = self.lookahead.prepared.get(&index) {
                reached += *height;
                continue;
            }
            // Piece by piece, so one huge row is spread over frames.
            let (mut part, mut height) = match self.lookahead.partial {
                Some((row, part, height)) if row == index => (part, height),
                _ => (0, Pixels::ZERO),
            };
            loop {
                if budget.is_zero() || started.elapsed() >= budget {
                    self.lookahead.partial = Some((index, part, height));
                    return false;
                }
                let Some(mut piece) = self.row_part(index, part, window, cx) else {
                    break;
                };
                let space = size(
                    AvailableSpace::Definite(self.lookahead.width),
                    AvailableSpace::MinContent,
                );
                height += piece.layout_as_root(space, window, cx).height;
                part += 1;
            }
            self.lookahead.partial = None;
            self.lookahead.prepared.insert(index, height);
            self.lookahead.laid_out += 1;
            reached += height;
        }
        true
    }
}
