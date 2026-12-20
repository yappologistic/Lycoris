//! The diff and code views, rendered like the gallery: the Changes diff area of the design
//! (unified with a selected line and the keyboard cursor), split layout with revealed
//! context, a read-only History diff with notices and find, the colour-blind palette, every
//! placeholder state, long lines wrapped in split layout, ligatures off and on side by side,
//! and the code view. Each page also checks, in theme colours, the state it was set up in.

use std::{fmt::Write as _, ops::Range, path::Path, sync::Arc};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, HeadlessAppContext, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, size,
};
use lycoris_assets::IconName;
use lycoris_diff::{FileDiff, LineId, LineSelection, PatchMode, parse};
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Theme, metrics};
use lycoris_ui::{
    CheckState, Checkbox, CodeView, DiffLayout, DiffView, FileChange, LineSelectionMode,
    ListHeader, ListRow, NavLabel, NavRow, PathLabel, RowSelection, Segmented, StatusLetter,
    StyledExt as _, diff_actions,
};

use super::{
    HEIGHT, WIDTH, assert_band, assert_color, can_render, check_inked, count_matching, matches,
    out_dir, pixel,
};

/// The Changes design's diff: two hunks of `crates/sync/src/fetch.rs`.
const FETCH_DIFF: &str = "diff --git a/crates/sync/src/fetch.rs b/crates/sync/src/fetch.rs
--- a/crates/sync/src/fetch.rs
+++ b/crates/sync/src/fetch.rs
@@ -38,8 +38,13 @@ impl Fetcher
     pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome> {
         let started = Instant::now();
-        let result = self.transport.fetch(remote).await?;
+        let result = self.transport.fetch(remote).await;
+        if let Err(FetchError::RateLimited { retry_after }) = &result {
+            self.backoff.defer(*retry_after);
+            return Ok(FetchOutcome::Deferred);
+        }
+        let result = result?;
         self.metrics.record(remote.name(), started.elapsed());
         self.backoff.reset();
         Ok(FetchOutcome::Updated(result.refs))
     }

@@ -112,12 +117,11 @@ fn next_delay
     /// Delay before the next scheduled fetch for this remote.
     fn next_delay(&self) -> Duration {
-        let base = Duration::from_secs(60);
-        if self.failures == 0 { return base; }
-        base * 2u32.pow(self.failures.min(5))
+        let base = Duration::from_secs(self.settings.fetch_interval_secs);
+        self.backoff.delay().unwrap_or(base)
     }

     /// Called by the shell when the window regains focus.
     pub fn on_focus(&mut self) {
         if self.last_fetch.elapsed() > Duration::from_secs(30) {
             self.schedule_now();
         }
";

/// The History design's file, renamed and made executable on the way.
const RENAMED_DIFF: &str = "diff --git a/crates/sync/src/poll.rs b/crates/sync/src/fetch.rs
old mode 100644
new mode 100755
similarity index 93%
rename from crates/sync/src/poll.rs
rename to crates/sync/src/fetch.rs
--- a/crates/sync/src/poll.rs
+++ b/crates/sync/src/fetch.rs
@@ -38,8 +38,13 @@ impl Fetcher
     pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome> {
         let started = Instant::now();
-        let result = self.transport.fetch(remote).await?;
+        let result = self.transport.fetch(remote).await;
+        if let Err(FetchError::RateLimited { retry_after }) = &result {
+            self.backoff.defer(*retry_after);
+            return Ok(FetchOutcome::Deferred);
+        }
+        let result = result?;
         self.metrics.record(remote.name(), started.elapsed());
         self.backoff.reset();
         Ok(FetchOutcome::Updated(result.refs))
     }

";

/// Long lines, for wrapping: a changed doc comment and a changed call with long arguments.
const LONG_DIFF: &str = "diff --git a/crates/sync/src/backoff.rs b/crates/sync/src/backoff.rs
--- a/crates/sync/src/backoff.rs
+++ b/crates/sync/src/backoff.rs
@@ -12,7 +12,8 @@ impl Backoff
     /// Returns how long to wait before the next attempt.
-    /// The delay doubles after every failure and is capped at five minutes so a long outage never stops polling.
+    /// The delay doubles after every failure, starts from the server's `Retry-After` when it sent one, and is capped at five minutes so a long outage never stops polling.
     pub fn delay(&self) -> Option<Duration> {
-        let delay = self.base.checked_mul(2u32.pow(self.failures.min(8)))?.min(Duration::from_secs(300));
+        let floor = self.retry_after.unwrap_or(self.base);
+        let delay = floor.checked_mul(2u32.pow(self.failures.min(8)))?.min(Duration::from_secs(MAX_DELAY_SECS));
         (self.failures > 0).then_some(delay)
     }
 }
";

/// Operators the code font draws as ligatures when they are on.
const OPERATORS_DIFF: &str = "diff --git a/src/compare.rs b/src/compare.rs
--- a/src/compare.rs
+++ b/src/compare.rs
@@ -1,6 +1,6 @@ fn compare
 fn compare(a: &Item, b: &Item) -> Ordering {
-    if a.rank != b.rank && a.rank >= 0 { return a.rank.cmp(&b.rank); }
+    if a.rank != b.rank && a.rank <= MAX { return a.rank.cmp(&b.rank); }
     let by_name = |x: &Item| x.name.as_str() == \"main\" || x.name.starts_with(\"www\");
-    items.iter().map(|i| i.score).filter(|s| *s > 0.5).count() // ->, =>, ::, ===, !==, |>
+    items.iter().map(|i| i.score).filter(|s| *s >= 0.5).count() // ->, =>, ::, ===, !==, |>
     by_name(a).cmp(&by_name(b))
 }
";

/// A source file for the code view.
const SOURCE: &str = include_str!("../../../src/diff_view/rows.rs");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Changes,
    Split,
    History,
    ColorBlind,
    States,
    Wrap,
    Ligatures,
    Code,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Changes => "diff-changes",
            Self::Split => "diff-split",
            Self::History => "diff-history",
            Self::ColorBlind => "diff-colorblind",
            Self::States => "diff-states",
            Self::Wrap => "diff-wrap",
            Self::Ligatures => "diff-ligatures",
            Self::Code => "code-view",
        }
    }
}

#[test]
fn diff_views_in_both_themes() {
    if !can_render() {
        return;
    }
    let out_dir = out_dir();
    std::fs::create_dir_all(&out_dir).unwrap();
    for page in [
        Page::Changes,
        Page::Split,
        Page::History,
        Page::ColorBlind,
        Page::States,
        Page::Wrap,
        Page::Ligatures,
        Page::Code,
    ] {
        for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
            let image = render(appearance, page);
            let name = format!("{}-{theme}", page.name());
            let path = out_dir.join(format!("{name}.png"));
            image.save(&path).unwrap();
            println!("wrote {}", path.display());
            check_inked(&name, &image);
            check_page(&name, &image, page, appearance);
        }
    }
}

/// The colours `page` is drawn with in `appearance`.
fn colors(page: Page, appearance: Appearance) -> lycoris_theme::Colors {
    let colors = Theme::new(appearance).colors;
    if page == Page::ColorBlind {
        colors.with_colorblind_diffs(appearance)
    } else {
        colors
    }
}

/// The state each page was set up in, at the places the views draw it.
fn check_page(name: &str, image: &image::RgbaImage, page: Page, appearance: Appearance) {
    let colors = colors(page, appearance);
    match page {
        Page::Changes | Page::ColorBlind => {
            // The keyboard cursor is the bar at the view's left edge, on the selected `+`
            // line (the fourth row, y 177 to 196); the rows around it carry the line colours
            // of this palette.
            let (top, bottom) = assert_band(
                name,
                "cursor",
                image,
                553,
                86..720,
                colors.accent_solid,
                16..=24,
            );
            assert!(
                (top..=bottom).contains(&186),
                "{name}: the cursor (y {top}–{bottom}) is not on the selected line"
            );
            assert_color(name, "removed line", image, (1300, 166), colors.diff_del_bg);
            assert_color(name, "added line", image, (1300, 206), colors.diff_add_bg);
            if page == Page::ColorBlind {
                let usual = Theme::new(appearance).colors.diff_add_bg;
                assert!(
                    !matches(pixel(image, 1300, 206), usual),
                    "{name}: the added line keeps the usual colour"
                );
            }
        }
        Page::Split => {
            // The old side (left of x 991) leaves filler where lines were only added, and
            // the three revealed context lines sit above the first hunk's header.
            assert_color(name, "filler", image, (800, 266), colors.diff_empty);
            assert_color(name, "hunk header", image, (800, 160), colors.diff_hunk_bg);
            assert_color(name, "revealed context", image, (800, 100), colors.bg_panel);
        }
        Page::History => {
            // "fetch" is found in several lines; one match is the current one.
            let rows = (660..1430, 140..460);
            let found = count_matching(image, rows.0.clone(), rows.1.clone(), colors.find_match);
            let current = count_matching(image, rows.0, rows.1, colors.find_match_current);
            assert!(found > 1_000, "{name}: only {found} pixels of find matches");
            assert!(
                current > 200,
                "{name}: only {current} pixels of the current match"
            );
        }
        Page::States => {
            // Every sample but the line-ending change (the card at x 241, y 683) shows a
            // placeholder instead of rows: the added-line colour is inside that card, apart
            // from a few anti-aliased text pixels that land on it (one row would be
            // thousands).
            let everywhere = count_matching(image, 225..1430, 40..890, colors.diff_add_bg);
            let card = count_matching(image, 241..801, 683..858, colors.diff_add_bg);
            assert!(
                card > 1_000,
                "{name}: the line-ending change shows no added rows"
            );
            let outside = everywhere - card;
            assert!(
                outside < 100,
                "{name}: {outside} pixels of added rows outside the line-ending change"
            );
        }
        Page::Wrap => {
            // The changed doc comment wraps: on the new side (right edge, x 1425) its added
            // row is several lines tall.
            assert_band(
                name,
                "wrapped added row",
                image,
                1425,
                150..260,
                colors.diff_add_bg,
                60..=120,
            );
        }
        Page::Ligatures => {
            // The right view (603 px right of the left one) draws the operators of rows 1 to
            // 4 as ligatures, so those rows differ; row 5 has none and is identical, which
            // also shows the two views line up.
            let differing = |ys: Range<u16>| {
                (330..828)
                    .flat_map(|x| ys.clone().map(move |y| (x, y)))
                    .filter(|&(x, y)| {
                        let (off, on) = (pixel(image, x, y), pixel(image, x + 603, y));
                        off.0.iter().zip(on.0).any(|(&a, b)| a.abs_diff(b) > 24)
                    })
                    .count()
            };
            let operators = differing(118..236);
            assert!(
                operators > 200,
                "{name}: ligatures change only {operators} pixels"
            );
            assert_eq!(differing(238..256), 0, "{name}: the views do not line up");
        }
        Page::Code => {
            // The line gone to (12) is the first row and carries the cursor bar, and "gap" is
            // found in lines 41 and 42, which only show once the view has scrolled there.
            let (top, _) = assert_band(
                name,
                "cursor",
                image,
                226,
                86..890,
                colors.accent_solid,
                16..=24,
            );
            assert!(
                top < 100,
                "{name}: line 12 is not at the top (cursor at y {top})"
            );
            let found = count_matching(image, 230..1430, 86..890, colors.find_match);
            assert!(found > 200, "{name}: only {found} pixels of find matches");
        }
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
        let mut theme = Theme::new(appearance);
        theme.colors = colors(page, appearance);
        cx.set_global(theme);
        cx.set_reduce_motion(true);
        lycoris_ui::init(cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
            |window, cx| -> Entity<Screen> { cx.new(|cx| Screen::new(page, window, cx)) },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Highlighting and find run in the background: let them land, then draw again.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let screen = root.downcast::<Screen>().unwrap();
        screen.update(cx, |screen, cx| screen.after_first_frame(window, cx));
        window.refresh();
    })
    .unwrap();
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

fn staging() -> LineSelectionMode {
    LineSelectionMode {
        hunk_action: "Stage hunk".into(),
        selected_word: "staged".into(),
        patch: PatchMode::Stage,
    }
}

struct Screen {
    page: Page,
    main: Option<Entity<DiffView>>,
    /// The second view of the ligatures page (ligatures on).
    second: Option<Entity<DiffView>>,
    states: Vec<Entity<DiffView>>,
    code: Option<Entity<CodeView>>,
}

impl Screen {
    fn new(page: Page, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let mut screen = Self {
            page,
            main: None,
            second: None,
            states: Vec::new(),
            code: None,
        };
        match page {
            Page::Changes | Page::ColorBlind | Page::Split => {
                let view = cx.new(|cx| {
                    let mut view = DiffView::new(cx);
                    view.set_file(file(FETCH_DIFF), cx);
                    view.set_line_selection(Some(staging()), cx);
                    let mut selection = LineSelection::new();
                    selection.insert(LineId { hunk: 0, line: 3 });
                    view.set_selection(&selection, cx);
                    if page == Page::Split {
                        view.set_layout(DiffLayout::Split, cx);
                        view.set_context_expansion(true, cx);
                        view.set_new_line_count(Some(160), cx);
                    }
                    view
                });
                window.focus(&view.focus_handle(cx), cx);
                screen.main = Some(view);
            }
            Page::History => {
                let view = cx.new(|cx| {
                    let mut view = DiffView::new(cx);
                    view.set_file(file(RENAMED_DIFF), cx);
                    view.find("fetch", cx);
                    view
                });
                screen.main = Some(view);
            }
            Page::States => screen.states = states(cx),
            Page::Wrap => {
                let view = cx.new(|cx| {
                    let mut view = DiffView::new(cx);
                    view.set_file(file(LONG_DIFF), cx);
                    view.set_line_selection(Some(staging()), cx);
                    view.set_layout(DiffLayout::Split, cx);
                    view.set_wrap(true, cx);
                    let mut selection = LineSelection::new();
                    selection.insert(LineId { hunk: 0, line: 2 });
                    view.set_selection(&selection, cx);
                    view
                });
                screen.main = Some(view);
            }
            Page::Ligatures => {
                let view = |ligatures: bool, cx: &mut Context<'_, Self>| {
                    cx.new(|cx| {
                        let mut view = DiffView::new(cx);
                        view.set_file(file(OPERATORS_DIFF), cx);
                        view.set_ligatures(ligatures, cx);
                        view
                    })
                };
                screen.main = Some(view(false, cx));
                screen.second = Some(view(true, cx));
            }
            Page::Code => {
                let code = cx.new(|cx| {
                    let mut code = CodeView::new(cx);
                    code.set_source(
                        Path::new("crates/lycoris-ui/src/diff_view/rows.rs"),
                        Arc::from(SOURCE.as_bytes()),
                        cx,
                    );
                    code.find("gap", cx);
                    code.go_to_line(12, cx);
                    code
                });
                screen.code = Some(code);
            }
        }
        screen
    }

    /// Steps that need a painted frame: the cursor moves by key actions, and the split page
    /// reveals context the way a click on an expand button would.
    fn after_first_frame(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(view) = self.main.clone() else {
            return;
        };
        match self.page {
            Page::Changes | Page::ColorBlind => {
                // Cursor on the selected `+` line (row 4).
                for _ in 0..4 {
                    window.dispatch_action(Box::new(diff_actions::CursorDown), cx);
                }
            }
            Page::Split => {
                window.dispatch_action(Box::new(diff_actions::CursorDown), cx);
                window.dispatch_action(Box::new(diff_actions::CursorDown), cx);
                view.update(cx, |view, cx| {
                    let lines = [
                        "    /// Fetches `remote` unless its backoff says to wait.",
                        "    ///",
                        "    /// Returns what changed so the caller can refresh views.",
                    ];
                    view.provide_context(
                        0,
                        35,
                        lines.iter().map(|line| SharedString::from(*line)).collect(),
                        cx,
                    );
                });
            }
            _ => {}
        }
    }
}

/// One diff view per placeholder state.
fn states(cx: &mut Context<'_, Screen>) -> Vec<Entity<DiffView>> {
    let mut large = String::from(
        "diff --git a/assets/data.json b/assets/data.json\n--- a/assets/data.json\n+++ b/assets/data.json\n@@ -1,24000 +1,24000 @@\n",
    );
    for line in 0..12_000 {
        let next = line + 1;
        writeln!(
            large,
            "-  \"item_{line}\": {line},\n+  \"item_{line}\": {next},"
        )
        .unwrap();
    }
    let mut refused = String::from(
        "diff --git a/dump.sql b/dump.sql\n--- a/dump.sql\n+++ b/dump.sql\n@@ -0,0 +1,520000 @@\n",
    );
    for _ in 0..520_000 {
        refused.push_str("+x\n");
    }
    let samples: [String; 8] = [
        "diff --git a/assets/icon.png b/assets/icon.png\nindex 1111111..2222222 100644\nGIT binary patch\nliteral 13412\nzcmc\n\nliteral 12127\nzcmd\n\n".to_owned(),
        "diff --git a/media/intro.mp4 b/media/intro.mp4\n--- a/media/intro.mp4\n+++ b/media/intro.mp4\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n-oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n-size 48213044\n+oid sha256:9f3c2e1614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n+size 51002113\n".to_owned(),
        "diff --git a/vendor/tree-sitter b/vendor/tree-sitter\nindex a1b2c3d..e4f5a6b 160000\n--- a/vendor/tree-sitter\n+++ b/vendor/tree-sitter\n@@ -1 +1 @@\n-Subproject commit a1b2c3d4e5f60718293a4b5c6d7e8f9012345678\n+Subproject commit e4f5a6b7c8d90718293a4b5c6d7e8f9012345678-dirty\n".to_owned(),
        large,
        refused,
        "diff --git a/scripts/release.sh b/scripts/release.sh\nold mode 100644\nnew mode 100755\n".to_owned(),
        "diff --git a/docs/notes.txt b/docs/notes.txt\n--- a/docs/notes.txt\n+++ b/docs/notes.txt\n@@ -1,2 +1,2 @@\n-First line\r\n-Second line\r\n+First line\n+Second line\n".to_owned(),
        "diff --git a/.gitkeep b/.gitkeep\nnew file mode 100644\nindex 0000000..e69de29\n".to_owned(),
    ];
    samples
        .into_iter()
        .map(|diff| {
            let diff = file(&diff);
            cx.new(|cx| {
                let mut view = DiffView::new(cx);
                view.set_file(diff, cx);
                view
            })
        })
        .collect()
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let sheet = match self.page {
            Page::Changes | Page::ColorBlind | Page::Split => self
                .main
                .clone()
                .map(|view| changes_sheet(&view, self.page == Page::Split, cx).into_any_element()),
            Page::History => self
                .main
                .clone()
                .map(|view| history_sheet(&view, cx).into_any_element()),
            Page::States => Some(states_sheet(&self.states, cx).into_any_element()),
            Page::Wrap => self
                .main
                .clone()
                .map(|view| wrap_sheet(&view, cx).into_any_element()),
            Page::Ligatures => self
                .main
                .clone()
                .zip(self.second.clone())
                .map(|(off, on)| ligatures_sheet(&off, &on, cx).into_any_element()),
            Page::Code => self.code.clone().map(|code| {
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_none()
                            .h(metrics::PANEL_HEADER_HEIGHT)
                            .px_4()
                            .border_b(metrics::HAIRLINE)
                            .border_color(colors.border_subtle)
                            .child(
                                PathLabel::new("crates/lycoris-ui/src/diff_view/rows.rs").medium(),
                            ),
                    )
                    .child(div().flex_1().min_h_0().child(code))
                    .into_any_element()
            }),
        };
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
                    .child(sidebar(self.page))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .mr(metrics::SHEET_MARGIN)
                            .mb(metrics::SHEET_MARGIN)
                            .rounded(metrics::RADIUS_SHEET)
                            .bg(colors.bg_panel)
                            .border(metrics::HAIRLINE)
                            .border_color(colors.border_subtle)
                            .overflow_hidden()
                            .children(sheet),
                    ),
            )
    }
}

fn sidebar(page: Page) -> impl IntoElement {
    let history = page == Page::History;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(metrics::SIDEBAR_WIDTH)
        .px_2()
        .child(NavLabel::new("Repository"))
        .child(NavRow::new("changes", IconName::File, "Changes").selected(!history))
        .child(NavRow::new("history", IconName::GitCommit, "History").selected(history))
        .child(NavRow::new("branches", IconName::GitBranch, "Branches"))
        .child(NavLabel::new("GitHub"))
        .child(NavRow::new(
            "prs",
            IconName::GitPullRequest,
            "Pull requests",
        ))
        .child(NavRow::new("issues", IconName::CircleDot, "Issues"))
}

/// The file column of the Changes screen, wide as in the design.
fn file_column(cx: &Context<'_, Screen>) -> impl IntoElement {
    let colors = cx.theme().colors;
    let files: [(&str, &str, FileChange, CheckState); 6] = [
        (
            "scheduler.rs",
            "crates/sync/src",
            FileChange::Modified,
            CheckState::Checked,
        ),
        (
            "fetch.rs",
            "crates/sync/src",
            FileChange::Modified,
            CheckState::Mixed,
        ),
        (
            "backoff.rs",
            "crates/sync/src",
            FileChange::Added,
            CheckState::Checked,
        ),
        (
            "lib.rs",
            "crates/sync/src",
            FileChange::Modified,
            CheckState::Unchecked,
        ),
        (
            "status_bar.rs",
            "crates/ui/src/shell",
            FileChange::Modified,
            CheckState::Unchecked,
        ),
        (
            "Cargo.lock",
            "",
            FileChange::Modified,
            CheckState::Unchecked,
        ),
    ];
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(328.))
        .h_full()
        .p_2()
        .border_r(metrics::HAIRLINE)
        .border_color(colors.border_subtle)
        .child(ListHeader::new("6 changed files"))
        .children(
            files
                .into_iter()
                .enumerate()
                .map(|(index, (name, dir, change, state))| {
                    ListRow::new(("file", index))
                        .leading(Checkbox::new(("check", index), state))
                        .label(name)
                        .secondary(dir)
                        .trailing(StatusLetter::new(change))
                        .when(index == 1, |row| row.selection(RowSelection::Focused))
                }),
        )
}

fn layout_toggle(split: bool) -> AnyElement {
    Segmented::new("layout")
        .segment("Unified")
        .segment("Split")
        .selected(usize::from(split))
        .into_any_element()
}

fn changes_sheet(
    view: &Entity<DiffView>,
    split: bool,
    cx: &Context<'_, Screen>,
) -> impl IntoElement {
    div().flex().size_full().child(file_column(cx)).child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(view.read(cx).header().child(layout_toggle(split)))
            .child(div().flex_1().min_h_0().child(view.clone())),
    )
}

fn history_sheet(view: &Entity<DiffView>, cx: &Context<'_, Screen>) -> impl IntoElement {
    let colors = cx.theme().colors;
    div()
        .flex()
        .size_full()
        .child(
            div()
                .flex_none()
                .w(px(432.))
                .h_full()
                .border_r(metrics::HAIRLINE)
                .border_color(colors.border_subtle),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(view.read(cx).header().child(layout_toggle(false)))
                .child(div().flex_1().min_h_0().child(view.clone())),
        )
}

fn states_sheet(states: &[Entity<DiffView>], cx: &Context<'_, Screen>) -> impl IntoElement {
    let colors = cx.theme().colors;
    div()
        .size_full()
        .p_4()
        .flex()
        .flex_wrap()
        .gap_4()
        .children(states.iter().map(|view| {
            div()
                .flex()
                .flex_col()
                .w(px(560.))
                .h(px(176.))
                .rounded(metrics::RADIUS_LG)
                .border(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
                .overflow_hidden()
                .child(view.read(cx).header())
                .child(div().flex_1().min_h_0().child(view.clone()))
        }))
}

/// Long lines wrapped in split layout, in the History design's narrow diff pane.
fn wrap_sheet(view: &Entity<DiffView>, cx: &Context<'_, Screen>) -> impl IntoElement {
    let colors = cx.theme().colors;
    div()
        .flex()
        .size_full()
        .child(
            div()
                .flex_none()
                .w(px(432.))
                .h_full()
                .border_r(metrics::HAIRLINE)
                .border_color(colors.border_subtle),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(view.read(cx).header().child(layout_toggle(true)))
                .child(div().flex_1().min_h_0().child(view.clone())),
        )
}

/// The same operators with ligatures off (left, the default) and on (right).
fn ligatures_sheet(
    off: &Entity<DiffView>,
    on: &Entity<DiffView>,
    cx: &Context<'_, Screen>,
) -> impl IntoElement {
    let colors = cx.theme().colors;
    let pane = |view: &Entity<DiffView>, label: &'static str| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                view.read(cx)
                    .header()
                    .child(div().text_color(colors.text_tertiary).child(label)),
            )
            .child(div().flex_1().min_h_0().child(view.clone()))
    };
    div()
        .flex()
        .size_full()
        .child(pane(off, "Ligatures off"))
        .child(
            div()
                .flex_none()
                .w(metrics::HAIRLINE)
                .bg(colors.border_subtle),
        )
        .child(pane(on, "Ligatures on"))
}
