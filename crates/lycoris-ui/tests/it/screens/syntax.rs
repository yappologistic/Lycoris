//! Syntax highlighting beyond Rust in the diff view: a C diff and a C++ diff (the C++ one
//! runs the C grammar with C++'s keywords), in both themes. Each page checks that the
//! keyword, string, comment, function and type colours all appear in the diff, which they
//! cannot when the language goes undetected or its grammar is missing.

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px, size,
};
use lycoris_diff::{FileDiff, parse};
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Colors, Theme, metrics};
use lycoris_ui::{DiffView, PathLabel, StyledExt as _};

use super::{HEIGHT, WIDTH, can_render, check_inked, count_matching, out_dir};

/// A change to a C source file: a hash table's grow step.
const C_DIFF: &str = r#"diff --git a/src/table.c b/src/table.c
--- a/src/table.c
+++ b/src/table.c
@@ -40,17 +40,22 @@ static unsigned hash_bytes(const char *key, size_t len)

 /* Doubles the table, rehashing every live entry. */
 static int table_grow(table_t *table) {
-    size_t capacity = table->capacity * 2;
-    struct entry *entries = malloc(capacity * sizeof *entries);
+    size_t capacity = table->capacity ? table->capacity * TABLE_GROWTH : 16;
+    struct entry *entries = calloc(capacity, sizeof *entries);
     if (entries == NULL) {
-        return -1;
+        fprintf(stderr, "table: out of memory (%zu entries)\n", capacity);
+        return -1; // the old table stays usable
     }
     for (size_t i = 0; i < table->capacity; i++) {
         struct entry *old = &table->entries[i];
         if (old->key == NULL) continue;
-        entries[old->hash % capacity] = *old;
+        size_t slot = old->hash & (capacity - 1);
+        while (entries[slot].key != NULL) slot = (slot + 1) & (capacity - 1);
+        entries[slot] = *old;
     }
     free(table->entries);
     table->entries = entries;
     table->capacity = capacity;
     return 0;
 }
"#;

/// A change to a C++ source file: a widget class gains a move constructor.
const CPP_DIFF: &str = r#"diff --git a/src/widget.cpp b/src/widget.cpp
--- a/src/widget.cpp
+++ b/src/widget.cpp
@@ -8,16 +8,21 @@ namespace ui {
 #include <string>
 #include <vector>

 namespace ui {

 // A labelled widget with child items.
 class Widget : public Base {
 public:
-    Widget(std::string label) : label_(label) {}
+    explicit Widget(std::string label) : label_(std::move(label)) {}
+    Widget(Widget&& other) noexcept = default;
     virtual ~Widget() = default;

-    int count() const { return items_.size(); }
+    std::size_t count() const noexcept override { return items_.size(); }
+    void add(const char *name) { items_.push_back(name); }

 private:
     std::string label_ = "untitled";
     std::vector<std::string> items_;
 };

 template <typename T> T twice(T value) { return value * 2; }

 }  // namespace ui
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    C,
    Cpp,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::C => "syntax-c-diff",
            Self::Cpp => "syntax-cpp-diff",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::C => "src/table.c",
            Self::Cpp => "src/widget.cpp",
        }
    }

    fn diff(self) -> &'static str {
        match self {
            Self::C => C_DIFF,
            Self::Cpp => CPP_DIFF,
        }
    }
}

#[test]
fn c_and_cpp_diffs_in_both_themes() {
    if !can_render() {
        return;
    }
    let out_dir = out_dir();
    std::fs::create_dir_all(&out_dir).unwrap();
    for page in [Page::C, Page::Cpp] {
        for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
            let image = render(appearance, page);
            let name = format!("{}-{theme}", page.name());
            let path = out_dir.join(format!("{name}.png"));
            image.save(&path).unwrap();
            println!("wrote {}", path.display());
            check_inked(&name, &image);
            check_highlighted(&name, &image, &Theme::new(appearance).colors);
        }
    }
}

/// Every token colour the highlighter gives C and C++ shows in the diff rows (below the
/// header, right of the line-number gutters and the +/- markers). Plain text never has these
/// colours, so even the one string of a sample counts.
fn check_highlighted(name: &str, image: &image::RgbaImage, colors: &Colors) {
    for (what, color) in [
        ("keyword", colors.syn_keyword),
        ("string", colors.syn_string),
        ("comment", colors.syn_comment),
        ("function", colors.syn_function),
        ("type", colors.syn_type),
    ] {
        let pixels = count_matching(image, 120..1430, 90..890, color);
        assert!(
            pixels > 50,
            "{name}: only {pixels} pixels of {what} colour; is the language highlighted?"
        );
    }
}

fn render(appearance: Appearance, page: Page) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(Theme::new(appearance));
        cx.set_reduce_motion(true);
        lycoris_ui::init(cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
            |_, cx| -> Entity<Screen> { cx.new(|cx| Screen::new(page, cx)) },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Highlighting runs in the background: let it land, then draw again.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    assert_eq!(
        (image.width(), image.height()),
        (u32::from(WIDTH), u32::from(HEIGHT))
    );
    image
}

fn file(diff: &str) -> Arc<FileDiff> {
    Arc::new(parse(diff.as_bytes()).files.remove(0))
}

/// The window: a diff sheet with its path header, the way the History screen shows one.
struct Screen {
    page: Page,
    view: Entity<DiffView>,
}

impl Screen {
    fn new(page: Page, cx: &mut Context<'_, Self>) -> Self {
        let view = cx.new(|cx| {
            let mut view = DiffView::new(cx);
            view.set_file(file(page.diff()), cx);
            view
        });
        Self { page, view }
    }
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.bg_app)
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            .child(div().flex_none().h(metrics::TITLEBAR_HEIGHT))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .mx(metrics::SHEET_MARGIN)
                    .mb(metrics::SHEET_MARGIN)
                    .rounded(metrics::RADIUS_SHEET)
                    .bg(colors.bg_panel)
                    .border(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_none()
                            .h(metrics::PANEL_HEADER_HEIGHT)
                            .px_4()
                            .border_b(metrics::HAIRLINE)
                            .border_color(colors.border_subtle)
                            .child(PathLabel::new(self.page.path()).medium()),
                    )
                    .child(div().flex_1().min_h_0().child(self.view.clone())),
            )
    }
}
