//! Which releases a frame draws: those in view and a screenful around them. The others keep
//! their place as an empty box of the height they had when they were last drawn, so scrolling
//! or hovering over one release does not lay out the notes of every other one.
//!
//! The heights come from the scroll handle, which knows where the last frame put each
//! release. They hold for as long as nothing they depend on ([`Layout`]) changes; the frame
//! after a change draws every release again.

use std::ops::Range;

use gpui::{App, Pixels, ScrollHandle, Window};
use lycoris_theme::{ActiveTheme as _, Theme};

/// Everything the height of a release depends on.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Layout {
    /// How wide the last frame drew the list.
    width: Pixels,
    rem: Pixels,
    theme: Theme,
    /// Counts what the screen itself changed: the releases listed, their notes, the lines
    /// under their files.
    content: u64,
}

/// What the last frame drew.
#[derive(Debug, Default)]
pub(super) struct Places {
    layout: Option<Layout>,
    content: u64,
    /// The release the next frame scrolls to.
    target: Option<usize>,
}

impl Places {
    /// Something a height may depend on changed: the next frame draws every release.
    pub(super) fn changed(&mut self) {
        self.content += 1;
    }

    /// The next frame puts release `index` at the top.
    pub(super) fn scroll_to(&mut self, index: usize) {
        self.target = Some(index);
    }

    /// The heights of the `count` releases this frame may leave out, by index: `None` for one
    /// to draw.
    pub(super) fn left_out(
        &mut self,
        count: usize,
        scroll: &ScrollHandle,
        window: &Window,
        cx: &App,
    ) -> Vec<Option<Pixels>> {
        let view = scroll.bounds();
        let layout = Layout {
            width: view.size.width,
            rem: window.rem_size(),
            theme: cx.theme().clone(),
            content: self.content,
        };
        let settled = self.layout.as_ref() == Some(&layout);
        self.layout = Some(layout);
        let target = self.target.take();
        let tops: Option<Vec<Pixels>> = (0..count)
            .map(|index| scroll.bounds_for_item(index).map(|item| item.top()))
            .collect();
        let (true, Some(mut edges)) = (settled, tops) else {
            return vec![None; count];
        };
        // From top to top, so that rounded positions add up to the same whole.
        let last = count
            .checked_sub(1)
            .and_then(|it| scroll.bounds_for_item(it));
        edges.extend(last.map(|last| last.bottom()));
        let top = match target.and_then(|index| edges.get(index)) {
            // Where the frame will scroll to, as far as the list's end lets it.
            Some(&top) => {
                let end = view.top() + scroll.max_offset().y;
                top.min(end)
            }
            None => view.top() - scroll.offset().y,
        };
        let height = view.size.height;
        let near = (top - height)..(top + height + height);
        heights_outside(&edges, &near)
    }
}

/// The heights of the items between `edges` (each one's top, then the last one's bottom) that
/// lie wholly outside `near`; `None` for the others.
fn heights_outside(edges: &[Pixels], near: &Range<Pixels>) -> Vec<Option<Pixels>> {
    edges
        .windows(2)
        .map(|item| match item {
            &[top, bottom] if bottom < near.start || top > near.end => {
                Some((bottom - top).max(Pixels::ZERO))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn only_items_wholly_outside_are_left_out_with_their_height() {
        let edges = [0., 100., 250., 300., 900.].map(px);
        assert_eq!(
            heights_outside(&edges, &(px(120.)..px(280.))),
            [Some(px(100.)), None, None, Some(px(600.))]
        );
        assert_eq!(
            heights_outside(&[], &(px(0.)..px(10.))),
            Vec::<Option<Pixels>>::new()
        );
    }
}
