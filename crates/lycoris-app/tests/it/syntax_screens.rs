//! Fenced code in a Markdown body, rendered through the headless GPU renderer: one block in
//! each of the languages pull requests and issues hold most (shell, Rust, TypeScript, JSON,
//! YAML, Python), a diff, a suggested change and a block with no language, as one review
//! comment on a Rust file would hold them.
//!
//! - Goldens at 1280 (dark) and 1920 (light) wide (`syntax-<size>-<theme>`), with pixel checks
//!   that the code is drawn in the syntax colours and the diff's lines in the diff colours.
//!
//! Which fences are highlighted and which stay plain is unit tested in `markdown::model`.
//! Nothing is fetched: the body has no images.

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, HeadlessAppContext, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    px, size,
};
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets, Colors};

use crate::screens::{assert_golden, can_render, count_matching, save};
use crate::support::test_services;

/// The height of the golden windows: the whole body.
const TALL: u16 = 1040;

/// The width of the reading column the body sits in.
const COLUMN: u16 = 760;

/// The body: a fenced block per language, written as people write them on GitHub.
const BODY: &str = r#"### Reproduce

```console
$ cargo run --release -- export ~/report.pdf # writes report.json
```

The fix, in `export.rs`:

```rust title="crates/export/src/lib.rs"
/// Writes the pages.
pub fn export(pages: &[Page], out: &Path) -> Result<usize, Error> {
    let count = pages.len();
    std::fs::write(out, b"%PDF-1.7")?;
    Ok(count + 1)
}
```

```tsx
export function Pager({ pages }: { pages: number }) {
  const label = `Page ${pages}`;
  return <span className="pager">{label}</span>;
}
```

```jsonc
{ "pages": 42, "title": "Report", "draft": false, "author": null }
```

```yaml
# CI
on: [push]
jobs:
  test:
    runs-on: ubuntu-latest
```

```python
def pages(path: str) -> int:
    return len(open(path).read()) // 4096  # rough
```

```diff
@@ -1,3 +1,3 @@
 fn export() {
-    let count = 0;
+    let count = pages.len();
 }
```

```suggestion
    let count = pages.len();
```

Plain output stays plain:

```
error: could not export "report.pdf" (42 pages)
```
"#;

/// The page around the document: the panel colour and the reading column, scrolling.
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
                    .w(px(f32::from(COLUMN)))
                    .py(px(32.))
                    .child(MarkdownView::new("body", self.rendered.clone())),
            )
    }
}

/// Renders the body `width` × `height` in `theme`.
fn render(theme: ThemeSetting, (width, height): (u16, u16)) -> (image::RgbaImage, Colors) {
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
        markdown::render_review_comment(
            BODY,
            "",
            LinkContext::new("github.com", "acme", "widgets"),
            "crates/export/src/lib.rs",
            cx,
        )
    });
    cx.allow_parking();
    cx.run_until_parked();
    let window = cx
        .open_window(
            size(px(f32::from(width)), px(f32::from(height))),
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
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
    }
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let colors = cx.update(|cx| cx.theme().colors);
    (image, colors)
}

/// How many pixels of `image` show `color`.
fn count(image: &image::RgbaImage, color: Hsla) -> usize {
    let width = u16::try_from(image.width()).unwrap();
    let height = u16::try_from(image.height()).unwrap();
    count_matching(image, 0..width, 0..height, color)
}

/// Checks that every syntax colour the body's languages use is on screen, glyph cores drawn
/// in it rather than in the plain code colour, and that the diff's added and removed lines
/// sit on their tints.
fn assert_coloured(name: &str, image: &image::RgbaImage, colors: &Colors) {
    for (class, color, least) in [
        ("keyword", colors.syn_keyword, 40),
        ("function", colors.syn_function, 40),
        ("type", colors.syn_type, 40),
        ("string", colors.syn_string, 40),
        ("number", colors.syn_number, 40),
        ("comment", colors.syn_comment, 40),
        ("diff range", colors.diff_hunk_text, 20),
        ("added text", colors.diff_marker_add, 20),
        ("removed text", colors.diff_marker_del, 20),
        // The tint behind a line's text: about 14 px × the line's width.
        ("added line", colors.diff_add_bg, 1_000),
        ("removed line", colors.diff_del_bg, 1_000),
    ] {
        let pixels = count(image, color);
        assert!(
            pixels > least,
            "{name}: {pixels} pixels in the {class} colour; the code is not coloured"
        );
    }
}

#[test]
fn multi_language_body_at_two_widths() {
    if !can_render() {
        return;
    }
    for (name, window, theme) in [
        ("syntax-1280-dark", (1280, TALL), ThemeSetting::Dark),
        ("syntax-1920-light", (1920, TALL), ThemeSetting::Light),
    ] {
        let (image, colors) = render(theme, window);
        save(name, &image);
        assert_coloured(name, &image, &colors);
        assert_golden(name, &image);
    }
}
