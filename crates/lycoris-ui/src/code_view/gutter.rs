//! The code view's gutter slot: a fixed-width column left of the line numbers that the
//! owner draws, one cell per row (blame's commit, author and age).
//!
//! The view asks for a cell only when it draws that row, so a gutter over a 50,000-line file
//! costs what the rows on screen cost: the owner shapes text for
//! [`CodeView::drawn_rows`](super::CodeView::drawn_rows) and nothing else, and must not
//! prepare cells ahead of the callback.

use std::rc::Rc;

use gpui::{AnyElement, App, Context, Pixels, Window};

use super::CodeView;

/// Draws the gutter cell of one row (a 0-based line index). Called while that row is being
/// drawn, on the UI thread.
type RenderCell = Rc<dyn Fn(usize, &mut Window, &mut App) -> AnyElement>;

/// A column of owner-drawn cells left of the line numbers.
#[derive(Clone)]
pub struct CodeGutter {
    pub(super) width: Pixels,
    pub(super) render: RenderCell,
}

impl CodeGutter {
    /// A gutter `width` wide whose cell for row `index` is `render(index, ..)`. The cell is
    /// laid out in a box of that width and the row's height; it scrolls with its row and
    /// stays put when the code scrolls sideways.
    pub fn new(
        width: Pixels,
        render: impl Fn(usize, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> CodeGutter {
        CodeGutter {
            width,
            render: Rc::new(render),
        }
    }
}

impl std::fmt::Debug for CodeGutter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeGutter")
            .field("width", &self.width)
            .finish_non_exhaustive()
    }
}

impl CodeView {
    /// Sets or removes the gutter. Call it again (with a new callback or the same one) when
    /// what the cells show changed; the rows on screen are drawn again.
    pub fn set_gutter(&mut self, gutter: Option<CodeGutter>, cx: &mut Context<'_, Self>) {
        self.gutter = gutter;
        cx.notify();
    }

    /// The gutter's width; zero without one.
    pub(super) fn gutter_width(&self) -> Pixels {
        self.gutter
            .as_ref()
            .map_or(Pixels::ZERO, |gutter| gutter.width)
    }
}
