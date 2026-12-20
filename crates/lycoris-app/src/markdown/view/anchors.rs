//! Links that stay in the app: `#heading` anchors that scroll the host's column to a
//! heading, and links to a file or folder of the clone that open it in the Code screen
//! (`repo_files`).
//!
//! A heading's anchor is the slug github.com gives it: the text in lower case, without
//! punctuation, spaces as hyphens, and `-1`, `-2`… after a slug already used above it. A view
//! that scrolls to anchors ([`MarkdownView::scroll_anchors`](super::MarkdownView::scroll_anchors))
//! records where each heading was last drawn; a click on `#slug` moves the host's scroll
//! offset so that heading sits at the top of the column (as far as the column can scroll).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, Bounds, Pixels, ScrollHandle, SharedString, Window, point};

use crate::browse::OpenCode;
use crate::markdown::sources::percent_decoded;

/// What a click on a link does.
#[derive(Clone, Debug)]
pub(super) enum LinkAction {
    /// An address on the web: the app opens what it can show, the browser the rest.
    Web(SharedString),
    /// A file or folder of the clone, opened in the Code screen.
    Code(OpenCode),
    /// A heading of this document (the fragment as written, without `#`).
    Anchor(SharedString),
}

/// Where the headings of one view were last drawn, by slug; kept across frames.
pub(super) type HeadingBounds = Rc<RefCell<HashMap<SharedString, Bounds<Pixels>>>>;

/// The anchors of one drawing of a view: the host's scroll handle, the headings' bounds and
/// the slugs handed out so far in document order.
pub(super) struct Anchors {
    scroll: ScrollHandle,
    headings: HeadingBounds,
    used: RefCell<HashMap<String, usize>>,
}

impl Anchors {
    /// Anchors scrolling `scroll`, recording into `headings`.
    pub(super) fn new(scroll: ScrollHandle, headings: HeadingBounds) -> Self {
        Self {
            scroll,
            headings,
            used: RefCell::new(HashMap::new()),
        }
    }

    /// The slug of the next heading in document order, whose text is `text`.
    pub(super) fn next_slug(&self, text: &str) -> SharedString {
        let base = slug(text);
        let mut used = self.used.borrow_mut();
        let count = used.entry(base.clone()).or_insert(0);
        let slug = if *count == 0 {
            base
        } else {
            format!("{base}-{count}")
        };
        *count += 1;
        slug.into()
    }

    /// The listener that records where the heading `slug` (the only child) was drawn.
    pub(super) fn recorder(
        &self,
        slug: SharedString,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let headings = self.headings.clone();
        move |bounds, _, _| {
            if let Some(bounds) = bounds.first() {
                headings.borrow_mut().insert(slug.clone(), *bounds);
            }
        }
    }

    /// Scrolls the host's column so the heading `fragment` names sits at its top; nothing
    /// when no heading has that anchor.
    pub(super) fn scroll_to(&self, fragment: &str, window: &mut Window) {
        let wanted = percent_decoded(fragment);
        let headings = self.headings.borrow();
        let Some(heading) = headings
            .get(wanted.as_str())
            .or_else(|| headings.get(wanted.to_lowercase().as_str()))
        else {
            return;
        };
        let offset = self.scroll.offset();
        let lowest = -self.scroll.max_offset().y;
        let target = offset.y - (heading.top() - self.scroll.bounds().top());
        let target = if target < lowest {
            lowest
        } else if target > Pixels::ZERO {
            Pixels::ZERO
        } else {
            target
        };
        self.scroll.set_offset(point(offset.x, target));
        window.refresh();
    }
}

/// github.com's anchor for a heading reading `text`: lower case, letters, digits, `_`, `-`
/// and spaces kept (spaces become `-`), everything else dropped.
pub(super) fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_follow_githubs_anchors() {
        for (text, expected) in [
            ("Install", "install"),
            ("Getting started", "getting-started"),
            ("What's new in 2.0?", "whats-new-in-20"),
            ("  API: `foo_bar()`  ", "api-foo_bar"),
            ("Über uns", "über-uns"),
            ("A -- B", "a----b"),
        ] {
            assert_eq!(slug(text), expected, "{text}");
        }
    }

    #[test]
    fn a_repeated_heading_gets_a_number() {
        let anchors = Anchors::new(ScrollHandle::new(), HeadingBounds::default());
        let slugs: Vec<SharedString> = ["Usage", "Notes", "Usage", "Usage"]
            .into_iter()
            .map(|text| anchors.next_slug(text))
            .collect();
        assert_eq!(slugs, ["usage", "notes", "usage-1", "usage-2"]);
    }
}
