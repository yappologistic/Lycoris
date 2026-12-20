//! Preparing the glyphs of rows before they are first drawn, so the frame that scrolls a
//! row in does not meet its glyphs for the first time.
//!
//! The first time a glyph is drawn at a font, size and horizontal subpixel position, GPUI
//! asks the font for its raster bounds and rasterizes it (about 0.1 ms per glyph and
//! position): a screen of new text can spend 20–40 ms on that alone. The texts the timeline
//! lays out (its Markdown and diff snippets, on screen, in the list's overdraw and laid out
//! ahead by `lookahead`) are noted once each ([`note_glyphs`]); in the lookahead's own
//! frames their glyphs are drawn at every subpixel position under an empty content mask,
//! so GPUI prepares and keeps them and nothing appears on screen.
//!
//! - Newest first: the texts noted last (the rows the list just reached, or laid out
//!   ahead) are the next to scroll in; the oldest are dropped when too many wait.
//! - Each text is noted once (by a hash of it, its size and its fonts); the same text laid
//!   out again costs a hash.
//! - Bounded: at most [`MAX_TEXTS`] texts and [`MAX_GLYPHS`] glyphs wait (the rest are
//!   prepared when drawn, as before); the texts noted and the glyphs
//!   prepared are remembered up to [`MAX_REMEMBERED`] each, then forgotten (noting a text
//!   twice only finds glyphs already prepared, a cache lookup in GPUI).
//! - The texts are shaped again to find their glyphs: GPUI's line cache usually answers,
//!   since the same lines were just laid out.
//! - Waiting glyphs only ask for frames from the timeline (`lookahead`), and only while it
//!   is drawn: nothing wakes once they are prepared.
//!
//! Threading: the UI thread (thread-local; noted during layout, prepared in the timeline's
//! paint).
//!
//! Font ids belong to one app's text system. The app has one per process, but a test may run
//! two apps on one thread, one after the other: the glyphs waiting and those remembered are
//! dropped when another text system prepares (a font id of the first app would index past
//! the second's fonts). The texts noted stay, since they name their fonts by family.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::{Arc, Weak};
use std::time::Instant;

use gpui::{
    Bounds, ContentMask, Font, FontId, FontWeight, GlyphId, Pixels, SUBPIXEL_VARIANTS_X,
    SharedString, TextRun, TextSystem, Window, black, point, px,
};

/// The most texts waiting to have their glyphs found.
const MAX_TEXTS: usize = 512;

/// The most glyphs waiting to be prepared.
const MAX_GLYPHS: usize = 16 * 1024;

/// The most texts noted and glyphs prepared remembered (8–16 bytes each), each, before
/// they are forgotten.
const MAX_REMEMBERED: usize = 64 * 1024;

/// A glyph of a font at a size (the size as its bits, to be hashable).
type Glyph = (FontId, GlyphId, u32);

#[derive(Default)]
struct Queue {
    /// Texts noted while collecting, with their font size and runs.
    texts: VecDeque<(SharedString, Pixels, Vec<TextRun>)>,
    /// Glyphs found in them, not yet prepared.
    glyphs: VecDeque<Glyph>,
    /// Glyphs prepared (or queued) already.
    prepared: HashSet<Glyph>,
    /// Hashes of the texts noted already.
    noted: HashSet<u64>,
    /// The text system the font ids in `glyphs` and `prepared` belong to (held weakly, so
    /// its address is not given to another while it is compared).
    owner: Weak<TextSystem>,
}

impl Queue {
    /// Drops the glyphs of another text system: their font ids mean nothing in `system`.
    fn belong_to(&mut self, system: &Arc<TextSystem>) {
        if !std::ptr::eq(self.owner.as_ptr(), Arc::as_ptr(system)) {
            self.glyphs.clear();
            self.prepared.clear();
            self.owner = Arc::downgrade(system);
        }
    }
}

thread_local! {
    static QUEUE: RefCell<Queue> = RefCell::default();
}

/// Notes a text the timeline lays out, at `font_size` in `runs`, for its glyphs to be
/// prepared, unless it was noted before (module docs).
pub(crate) fn note_glyphs(text: &SharedString, font_size: Pixels, runs: &[TextRun]) {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    f32::from(font_size).to_bits().hash(&mut hasher);
    for run in runs {
        (run.len, &run.font).hash(&mut hasher);
    }
    let hash = hasher.finish();
    QUEUE.with_borrow_mut(|queue| {
        if queue.noted.len() > MAX_REMEMBERED {
            queue.noted.clear();
        }
        if queue.noted.insert(hash) {
            if queue.texts.len() >= MAX_TEXTS {
                queue.texts.pop_front();
            }
            queue
                .texts
                .push_back((text.clone(), font_size, runs.to_vec()));
        }
    });
}

/// Runs over a text of `len` bytes in `font`, with the bytes in `weighted` (in order, not
/// overlapping) at their own weight: how a code line with syntax weights is drawn, for
/// [`note_glyphs`] (colour plays no part in glyphs).
pub(super) fn weighted_runs(
    len: usize,
    font: &Font,
    weighted: impl IntoIterator<Item = (Range<usize>, FontWeight)>,
) -> Vec<TextRun> {
    let run = |len: usize, weight: FontWeight| TextRun {
        len,
        font: Font {
            weight,
            ..font.clone()
        },
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let mut runs = Vec::new();
    let mut at = 0;
    for (range, weight) in weighted {
        let (start, end) = (range.start.max(at), range.end.min(len));
        if start >= end {
            continue;
        }
        if start > at {
            runs.push(run(start - at, font.weight));
        }
        runs.push(run(end - start, weight));
        at = end;
    }
    if at < len {
        runs.push(run(len - at, font.weight));
    }
    runs
}

/// Whether glyphs are waiting to be prepared.
pub(super) fn pending() -> bool {
    QUEUE.with_borrow(|queue| !queue.texts.is_empty() || !queue.glyphs.is_empty())
}

/// Prepares waiting glyphs until `deadline`; call it in a paint phase. Returns whether
/// some are left.
pub(super) fn prepare(deadline: Instant, window: &mut Window) -> bool {
    let empty = Some(ContentMask {
        bounds: Bounds::default(),
    });
    let system: &Arc<TextSystem> = window.text_system();
    QUEUE.with_borrow_mut(|queue| queue.belong_to(system));
    window.with_content_mask(empty, |window| {
        while Instant::now() < deadline {
            let next = QUEUE.with_borrow_mut(|queue| queue.glyphs.pop_back());
            if let Some((font, glyph, size)) = next {
                prepare_glyph(font, glyph, f32::from_bits(size), window);
                continue;
            }
            let Some((text, size, runs)) = QUEUE.with_borrow_mut(|queue| queue.texts.pop_back())
            else {
                break;
            };
            find_glyphs(&text, size, &runs, window);
        }
    });
    pending()
}

/// Draws one glyph at every horizontal subpixel position, where the content mask hides it.
fn prepare_glyph(font: FontId, glyph: GlyphId, size: f32, window: &mut Window) {
    let scale = window.scale_factor();
    for variant in 0..SUBPIXEL_VARIANTS_X {
        let x = f32::from(variant) / f32::from(SUBPIXEL_VARIANTS_X) / scale;
        // Nothing to do on failure: the glyph is prepared when it is drawn.
        let _ = window.paint_glyph(point(px(x), Pixels::ZERO), font, glyph, px(size), black());
    }
}

/// Shapes `text` line by line, as GPUI does, and queues the glyphs not prepared yet.
fn find_glyphs(text: &str, size: Pixels, runs: &[TextRun], window: &mut Window) {
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let line_runs = runs_within(runs, start, end);
        if !line.is_empty() && !line_runs.is_empty() {
            let layout = window
                .text_system()
                .layout_line(line, size, &line_runs, None);
            QUEUE.with_borrow_mut(|queue| {
                if queue.prepared.len() > MAX_REMEMBERED {
                    queue.prepared.clear();
                }
                for run in &layout.runs {
                    for glyph in run.glyphs.iter().filter(|glyph| !glyph.is_emoji) {
                        let key = (run.font_id, glyph.id, f32::from(size).to_bits());
                        if queue.glyphs.len() < MAX_GLYPHS && queue.prepared.insert(key) {
                            queue.glyphs.push_back(key);
                        }
                    }
                }
            });
        }
        start = end + 1;
    }
}

/// The parts of `runs` (covering a text from byte 0) within bytes `start..end`.
fn runs_within(runs: &[TextRun], start: usize, end: usize) -> Vec<TextRun> {
    let mut within = Vec::new();
    let mut at = 0;
    for run in runs {
        let (from, to) = (at.max(start), (at + run.len).min(end));
        if from < to {
            within.push(TextRun {
                len: to - from,
                ..run.clone()
            });
        }
        at += run.len;
        if at >= end {
            break;
        }
    }
    within
}

#[cfg(test)]
mod tests {
    use gpui::{Font, font};

    use super::*;

    fn run(len: usize, font: &Font) -> TextRun {
        TextRun {
            len,
            font: font.clone(),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    #[test]
    fn a_line_takes_the_parts_of_the_runs_it_covers() {
        let (a, b) = (font("A"), font("B"));
        let runs = [run(3, &a), run(5, &b)];
        let lens = |start, end| -> Vec<(usize, SharedString)> {
            runs_within(&runs, start, end)
                .into_iter()
                .map(|run| (run.len, run.font.family))
                .collect()
        };
        assert_eq!(lens(0, 2), [(2, "A".into())]);
        assert_eq!(lens(2, 6), [(1, "A".into()), (3, "B".into())]);
        assert_eq!(lens(4, 8), [(4, "B".into())]);
        assert_eq!(lens(8, 8), Vec::<(usize, SharedString)>::new());
    }

    #[test]
    fn weighted_bytes_get_runs_of_their_own_and_the_rest_the_font_weight() {
        let code = font("Mono");
        let runs = weighted_runs(
            10,
            &code,
            [
                (2..4, FontWeight::BOLD),
                (4..5, FontWeight::MEDIUM),
                (8..12, FontWeight::BOLD),
            ],
        );
        let shape: Vec<_> = runs.iter().map(|run| (run.len, run.font.weight)).collect();
        assert_eq!(
            shape,
            [
                (2, FontWeight::NORMAL),
                (2, FontWeight::BOLD),
                (1, FontWeight::MEDIUM),
                (3, FontWeight::NORMAL),
                (2, FontWeight::BOLD),
            ]
        );
    }

    #[test]
    fn a_text_is_noted_once() {
        let runs = [run(5, &font("A"))];
        let text = SharedString::from("hello");
        note_glyphs(&text, px(13.), &runs);
        note_glyphs(&text, px(13.), &runs);
        note_glyphs(&text, px(12.), &runs);
        assert_eq!(QUEUE.with_borrow(|queue| queue.texts.len()), 2);
    }

    /// An app drawing with the bundled fonts, and a window of it.
    fn app_with_fonts() -> (gpui::TestAppContext, gpui::AnyWindowHandle) {
        let text = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
            lycoris_assets::UI_FONT_FAMILY,
        ));
        let mut cx =
            gpui::TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, text);
        cx.update(|cx| lycoris_theme::load_bundled_fonts(cx))
            .unwrap();
        let window = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        (cx, window)
    }

    /// Runs [`prepare`] in a paint phase of `window` until nothing waits.
    fn prepare_all(cx: &mut gpui::TestAppContext, window: gpui::AnyWindowHandle) {
        let mut cx = gpui::VisualTestContext::from_window(window, cx);
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(100.), px(100.)),
            |_, _| {
                gpui::canvas(
                    |_, _, _| (),
                    |_, (), window, _| {
                        let minute = std::time::Duration::from_secs(60);
                        assert!(!prepare(Instant::now() + minute, window));
                    },
                )
            },
        );
    }

    /// Tests may run one app after another on a thread (a screen rendered dark, then
    /// light). The glyphs the first left waiting carry its font ids, which the second app's
    /// text system never handed out: they are dropped, not drawn.
    #[test]
    fn glyphs_waiting_from_one_app_are_not_drawn_in_the_next() {
        let size = px(13.);
        let code = font(lycoris_assets::CODE_FONT_FAMILY);
        {
            let (mut cx, window) = app_with_fonts();
            // The first app resolves several fonts, so the one queued last has a high id.
            let ui = font(lycoris_assets::UI_FONT_FAMILY);
            note_glyphs(&"plain".into(), size, &[run(5, &ui)]);
            note_glyphs(&"heavy".into(), size, &[run(5, &ui.bold())]);
            prepare_all(&mut cx, window);
            // A frame that ran out of time: glyphs found, none prepared.
            gpui::VisualTestContext::from_window(window, &cx).update(|window, _| {
                find_glyphs("code", size, &[run(4, &code)], window);
            });
            assert!(pending());
            let waiting = QUEUE.with_borrow(|queue| queue.glyphs.back().copied());
            assert!(waiting.is_some_and(|(font, ..)| font.0 >= 2), "{waiting:?}");
            cx.quit();
        }

        let (mut cx, window) = app_with_fonts();
        note_glyphs(&"next".into(), size, &[run(4, &code)]);
        prepare_all(&mut cx, window);
        // Only the second app's text was prepared: four glyphs of one font, its first.
        let prepared: Vec<Glyph> =
            QUEUE.with_borrow(|queue| queue.prepared.iter().copied().collect());
        assert_eq!(prepared.len(), 4, "{prepared:?}");
        let fonts: HashSet<FontId> = prepared.iter().map(|(font, ..)| *font).collect();
        assert_eq!(fonts.len(), 1);
        cx.quit();
    }
}
