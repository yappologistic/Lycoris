//! The log viewer, rendered like the gallery: a failed job's log with its steps, the failed
//! step expanded, a `##[group]` open, SGR colours, the error jumped to (marked, with its copy
//! buttons), and "spinning" found. Each theme's render checks, in theme colours, the error and
//! warning tints, the find matches and a coloured cargo verb.

use std::{fmt::Write as _, sync::Arc};

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, HeadlessAppContext, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div, px, size,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Theme};
use lycoris_ui::log_view::SectionClock;
use lycoris_ui::{LogBody, LogContent, LogSection, LogView, StateTone};

use super::{HEIGHT, WIDTH, assert_band, can_render, check_inked, count_matching, out_dir};

/// 2026-12-04T06:20:00Z.
const BASE: i64 = 1_796_365_200;

fn step(
    number: u32,
    title: &str,
    (icon, tone): (IconName, StateTone),
    seconds: (i64, i64),
    expanded: bool,
) -> LogSection {
    LogSection {
        number,
        title: title.to_owned().into(),
        icon,
        tone,
        spinning: false,
        trailing: format!("{}s", seconds.1 - seconds.0 + 1).into(),
        empty_text: "No output.".into(),
        expanded,
        clock: SectionClock {
            started: Some(BASE + seconds.0),
            completed: Some(BASE + seconds.1),
            skipped: false,
        },
    }
}

/// A failed `cargo test` job: setup, checkout, then the test step's build (a group with a
/// warning), the test run and the error.
fn job_log() -> LogContent {
    let lines: &[(i64, &str)] = &[
        (0, "Current runner version: '2.330.0'"),
        (0, "##[group]Operating System"),
        (0, "Ubuntu 24.04.3 LTS"),
        (0, "##[endgroup]"),
        (2, "##[group]Run actions/checkout@v5"),
        (2, "with:"),
        (2, "  repository: ada/widgets"),
        (2, "##[endgroup]"),
        (3, "Syncing repository: ada/widgets"),
        (5, "##[group]Run cargo test --workspace"),
        (5, "\u{1b}[36;1mcargo test --workspace\u{1b}[0m"),
        (5, "##[endgroup]"),
        (
            6,
            "\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m widgets-core v0.4.0 (/home/runner/work/widgets/widgets/core)",
        ),
        (
            8,
            "\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m widgets v0.4.0 (/home/runner/work/widgets/widgets)",
        ),
        (9, "##[warning]unused variable: `delay` in src/spin.rs:41"),
        (
            12,
            "\u{1b}[1m\u{1b}[32m    Finished\u{1b}[0m `test` profile [unoptimized + debuginfo] target(s) in 6.12s",
        ),
        (
            12,
            "\u{1b}[1m\u{1b}[32m     Running\u{1b}[0m unittests src/lib.rs (target/debug/deps/widgets-3f1c)",
        ),
        (13, ""),
        (13, "running 4 tests"),
        (13, "test spin::starts ... \u{1b}[32mok\u{1b}[0m"),
        (13, "test spin::stops ... \u{1b}[32mok\u{1b}[0m"),
        (
            14,
            "test spin::keeps_spinning_after_sleep ... \u{1b}[31mFAILED\u{1b}[0m",
        ),
        (
            14,
            "test fetch::defers_when_rate_limited ... \u{1b}[32mok\u{1b}[0m",
        ),
        (14, ""),
        (14, "failures:"),
        (14, ""),
        (14, "---- spin::keeps_spinning_after_sleep stdout ----"),
        (
            14,
            "thread 'spin::keeps_spinning_after_sleep' panicked at src/spin.rs:58:9:",
        ),
        (14, "assertion failed: widget.is_spinning()"),
        (15, ""),
        (
            15,
            "test result: \u{1b}[31mFAILED\u{1b}[0m. 3 passed; 1 failed; 0 ignored; finished in 0.41s",
        ),
        (15, "##[error]Process completed with exit code 101."),
    ];
    let mut text = String::new();
    for (second, line) in lines {
        writeln!(text, "2026-12-04T06:20:{second:02}.0000000Z {line}").unwrap();
    }
    let ok = (IconName::CircleCheck, StateTone::Success);
    LogContent {
        key: 40,
        sections: vec![
            step(1, "Set up job", ok, (0, 1), false),
            step(2, "Run actions/checkout@v5", ok, (2, 4), false),
            step(
                3,
                "Run cargo test --workspace",
                (IconName::CircleX, StateTone::Danger),
                (5, 15),
                true,
            ),
            step(
                4,
                "Post Run actions/checkout@v5",
                (IconName::CircleSlash, StateTone::Neutral),
                (16, 16),
                false,
            ),
            step(5, "Complete job", ok, (16, 17), false),
        ],
        body: LogBody::Whole(Arc::from(text.into_bytes())),
        link_base: Some("https://github.com/ada/widgets/actions/runs/30/job/40".into()),
    }
}

struct Screen {
    log: Entity<LogView>,
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(cx.theme().colors.bg_inset)
            .child(self.log.clone())
    }
}

fn render(appearance: Appearance) -> image::RgbaImage {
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
            |window, cx| -> Entity<Screen> {
                let log = cx.new(|cx| {
                    let mut log = LogView::new(window, cx);
                    log.show(job_log(), cx);
                    log
                });
                window.focus(&log.focus_handle(cx), cx);
                cx.new(|_| Screen { log })
            },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Parsing runs in the background: let it land, then jump and find.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let screen = root.downcast::<Screen>().unwrap();
        let log = screen.read(cx).log.clone();
        log.update(cx, |log, cx| {
            log.toggle_group(9, cx);
            log.next_error(cx);
            log.open_find(window, cx);
            log.set_query("spinning", cx);
        });
        window.refresh();
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    cx.capture_screenshot(window.into())
        .expect("headless render")
}

#[test]
fn the_log_viewer_in_both_themes() {
    if !can_render() {
        return;
    }
    for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
        let image = render(appearance);
        let name = format!("log-view-{theme}");
        let path = out_dir().join(format!("{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        check_inked(&name, &image);

        let colors = Theme::new(appearance).colors;
        // The error line (marked) and the warning line carry their tints across the row.
        assert_band(
            name.as_str(),
            "error line",
            &image,
            1000,
            40..890,
            colors.danger_subtle,
            14..=40,
        );
        assert_band(
            name.as_str(),
            "warning line",
            &image,
            1000,
            40..890,
            colors.warning_subtle,
            14..=40,
        );
        // "spinning" is found in four lines.
        let found = count_matching(&image, 0..1440, 0..900, colors.find_match)
            + count_matching(&image, 0..1440, 0..900, colors.find_match_current);
        assert!(found > 200, "{name}: only {found} pixels of find matches");
        // Cargo's green verbs (SGR 32) draw in the syntax palette's string colour.
        let verbs = count_matching(&image, 0..1440, 0..900, colors.syn_string);
        assert!(verbs > 100, "{name}: only {verbs} pixels of coloured verbs");
    }
}
