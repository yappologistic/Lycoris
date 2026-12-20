//! Renders of a representative pull request body through `MarkdownView`, in
//! both themes, on a reading column like the one pull request pages will use.

use std::{ops::Range, sync::Arc};

use gpui::{
    AppContext as _, Context, HeadlessAppContext, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    px, size,
};
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets, Colors};

use super::{HEIGHT, WIDTH, assert_color, can_render, inked, save};
use crate::support::test_services;

/// Every kind of block and inline a pull request body commonly has.
const BODY: &str = r"## Summary

Adds **streaming** parsing to the `lexer`, so large files no longer stall the *preview*.
Follow-up to #482 and acme/tokens#17; thanks @octocat for the review, cc @acme/parsers.
See the [design notes](https://example.com/notes) and the [local copy](docs/notes.md).

***Breaking:*** token spans now count bytes, not characters.

> [!NOTE]
> The old `parse_all` entry point stays until 2.0 :tada:

### Changes

- [x] Split the tokenizer into `Lexer` and `Cursor`
- [x] Parse incrementally[^bench]
- [ ] Update the ~~old~~ migration guide

1. Run `cargo bench`
2. Compare with `main`

```rust
pub fn next_token(&mut self) -> Option<Token> {
    let start = self.cursor.offset();
    // Skip whitespace before the token.
    self.cursor.eat_while(char::is_whitespace);
    Some(Token::new(start, self.cursor.offset()))
}
```

| File | Before | After |
|:-----|-------:|------:|
| `small.rs` | 0.4 ms | 0.3 ms |
| `huge.rs` | 1,840 ms | 92 ms |

> Streaming keeps memory flat: the peak stays under 40 MB.

<details><summary>Raw HTML stays text</summary>

[^bench]: Measured on a 50k-line file, median of 10 runs.
";

/// The page around the document: the panel colour and a 760 px reading column.
struct Page {
    rendered: Rendered,
    _render: Task<()>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .id("page")
            .size_full()
            .overflow_y_scroll()
            .bg(colors.bg_panel)
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(760.))
                    .py(px(32.))
                    .child(MarkdownView::new("body", self.rendered.clone())),
            )
    }
}

/// Renders the markdown `body` at 1440 × 900 in `theme`.
fn render_body(theme: ThemeSetting, body: &str) -> (image::RgbaImage, Colors) {
    render_page(
        theme,
        body,
        LinkContext::new("github.com", "acme", "lexer"),
        HEIGHT,
    )
}

/// Renders the markdown `body`, its links resolved in `context`, 1440 px wide and `height`
/// tall in `theme`.
fn render_page(
    theme: ThemeSetting,
    body: &str,
    context: LinkContext,
    height: u16,
) -> (image::RgbaImage, Colors) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = theme;
    lycoris_store::save_settings(&paths, &settings).unwrap();
    let task = cx.update(|cx| {
        let services = test_services(Some(paths), None, cx);
        lycoris_app::init(services, cx);
        markdown::render(body, context, cx)
    });
    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(height))),
            |_, cx| {
                cx.new(|cx| Page {
                    rendered: Rendered::default(),
                    _render: cx.spawn(async move |page, cx| {
                        let rendered = task.await;
                        page.update(cx, |page: &mut Page, cx| {
                            page.rendered = rendered;
                            cx.notify();
                        })
                        .ok();
                    }),
                })
            },
        )
        .unwrap();
    cx.allow_parking();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Icons rasterize on the background executor: let them finish, then draw again.
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let colors = cx.update(|cx| cx.theme().colors);
    (image, colors)
}

#[test]
fn markdown_in_both_themes() {
    if !can_render() {
        return;
    }
    for (theme, name) in [
        (ThemeSetting::Dark, "markdown-dark"),
        (ThemeSetting::Light, "markdown-light"),
    ] {
        let (image, colors) = render_body(theme, BODY);
        save(name, &image);
        // The page is the panel; the column starts 340 px in ((1440 − 760) / 2).
        assert_color(name, "page", &image, (100, 450), colors.bg_panel);
    }
}

/// The bodies the markdown oracle compares with GitHub's own rendering
/// (`tests/fixtures/markdown/`): two real pull requests, every GitHub Flavored Markdown
/// feature, and GitHub's math rules. Each renders tall enough to show it whole, to set beside
/// the same body on github.com.
#[test]
fn oracle_fixtures_in_both_themes() {
    if !can_render() {
        return;
    }
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/markdown");
    for (fixture, (owner, repo), height) in [
        ("cui-181", ("acme", "cui"), 1900),
        ("paperkit-4142", ("acme", "paperkit"), 3000),
        ("gfm", ("acme", "paperkit"), 2700),
        ("math", ("acme", "paperkit"), 1000),
    ] {
        let body = std::fs::read_to_string(fixtures.join(format!("{fixture}.md"))).unwrap();
        for (theme, suffix) in [(ThemeSetting::Dark, "dark"), (ThemeSetting::Light, "light")] {
            let name = format!("markdown-{fixture}-{suffix}");
            let context = LinkContext::new("github.com", owner, repo);
            let (image, colors) = render_page(theme, &body, context, height);
            save(&name, &image);
            assert_color(&name, "page", &image, (100, 450), colors.bg_panel);
        }
    }
}

/// A code line far wider than the column scrolls sideways instead of being cut off: the
/// block shows a scrollbar thumb under its text, and a block that fits shows none.
#[test]
fn a_long_code_line_scrolls_sideways() {
    if !can_render() {
        return;
    }
    let long = format!("```text\nstart {} end\n```\n", "wide ".repeat(80));
    let short = "```text\nfits\n```\n";
    let (wide, colors) = render_body(ThemeSetting::Dark, &long);
    let (narrow, _) = render_body(ThemeSetting::Dark, short);
    save("markdown-code-scroll-dark", &wide);
    // The thumb starts at the bar's left end: rows that are a solid run of its colour under
    // the first characters (text never fills a run that long).
    let thumb = |image: &image::RgbaImage| {
        (0..300)
            .filter(|&y| {
                inked(
                    image,
                    350..380,
                    y..y + 1,
                    colors.border_strong,
                    colors.bg_inset,
                ) == 30
            })
            .count()
    };
    assert!(thumb(&wide) >= 4, "a thumb shows under the long line");
    assert_eq!(thumb(&narrow), 0, "no thumb when the line fits");
}

/// One paragraph per face (regular, italic, semibold, semibold italic) over letters whose
/// stems stand straight when upright.
const FACES: &str = "Illl Illl Illl Illl\n\n*Illl Illl Illl Illl*\n\n\
                     **Illl Illl Illl Illl**\n\n***Illl Illl Illl Illl***\n";

/// Emphasis draws in Inter's own italic faces: the italic and the bold italic runs lean right,
/// the regular and bold runs stand straight, and each italic run is as heavy as its upright
/// weight (a missing face would fall back to the other italic weight, still leaning).
#[test]
fn emphasis_draws_slanted_faces_in_both_themes() {
    if !can_render() {
        return;
    }
    for theme in [ThemeSetting::Dark, ThemeSetting::Light] {
        let (image, colors) = render_body(theme, FACES);
        let lines: [Range<u32>; 4] = text_lines(&image, colors.bg_panel)
            .try_into()
            .unwrap_or_else(|lines| panic!("{theme:?}: one line per face: {lines:?}"));
        let slants = lines
            .clone()
            .map(|rows| slant(&image, rows, colors.bg_panel));
        for (face, slant) in ["regular", "italic", "bold", "bold italic"]
            .iter()
            .zip(&slants)
        {
            let leans = face.ends_with("italic");
            assert!(
                if leans {
                    *slant > 0.4
                } else {
                    slant.abs() < 0.1
                },
                "{theme:?}: the {face} run leans {slant:.2} px (top half right of the bottom \
                 half); all: {slants:?}"
            );
        }
        let weights = lines.map(|rows| centre_of_ink(&image, rows, colors.bg_panel).1);
        let [regular, italic, bold, bold_italic] = weights;
        let heavier = |light: f64, heavy: f64| heavy > light * 1.15;
        assert!(
            heavier(regular, bold) && heavier(italic, bold_italic),
            "{theme:?}: semibold runs draw more ink than regular ones: {weights:?}"
        );
        assert!(
            !heavier(regular, italic) && !heavier(italic, regular),
            "{theme:?}: the italic run is regular weight: {weights:?}"
        );
        assert!(
            !heavier(bold, bold_italic) && !heavier(bold_italic, bold),
            "{theme:?}: the bold italic run is semibold: {weights:?}"
        );
    }
}

/// The reading column's horizontal extent (the page centres a 760 px column in 1440 px).
const COLUMN: Range<u32> = 340..1100;

/// How strongly the pixel at (`x`, `y`) differs from the background `over`, 0 to 1, by
/// luminance: ink in either theme, anti-aliased edges in between.
fn ink(image: &image::RgbaImage, x: u32, y: u32, over: gpui::Hsla) -> f32 {
    let luminance = |[r, g, b]: [f32; 3]| 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let got = image.get_pixel(x, y);
    let got = [got[0], got[1], got[2]].map(|channel| f32::from(channel) / 255.);
    let over = gpui::Rgba::from(over);
    (luminance(got) - luminance([over.r, over.g, over.b])).abs()
}

/// The row ranges of the column that hold text, top to bottom.
fn text_lines(image: &image::RgbaImage, over: gpui::Hsla) -> Vec<Range<u32>> {
    let mut lines: Vec<Range<u32>> = Vec::new();
    for y in 0..image.height() {
        if !COLUMN.clone().any(|x| ink(image, x, y, over) > 0.25) {
            continue;
        }
        match lines.last_mut() {
            Some(line) if line.end == y => line.end = y + 1,
            _ => lines.push(y..y + 1),
        }
    }
    lines
}

/// How far right, in pixels, the ink of the upper half of `rows` sits from the ink of the
/// lower half: about 0 for upright stems, positive for a run that leans right.
fn slant(image: &image::RgbaImage, rows: Range<u32>, over: gpui::Hsla) -> f64 {
    let middle = rows.start.midpoint(rows.end);
    centre_of_ink(image, rows.start..middle, over).0
        - centre_of_ink(image, middle..rows.end, over).0
}

/// The mean column of the ink in `rows`, weighted by how strong it is, and the ink's total.
fn centre_of_ink(image: &image::RgbaImage, rows: Range<u32>, over: gpui::Hsla) -> (f64, f64) {
    let (mut weighted, mut total) = (0., 0.);
    for y in rows {
        for x in COLUMN {
            let ink = f64::from(ink(image, x, y, over));
            weighted += ink * f64::from(x);
            total += ink;
        }
    }
    (weighted / total, total)
}
