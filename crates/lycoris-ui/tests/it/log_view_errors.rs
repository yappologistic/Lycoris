//! The log viewer's Ctrl+E: it steps through every error and wraps back to the first, and in
//! a log with no errors it jumps to the warnings instead, unfolding the group that hides them.

use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{Entity, Focusable as _, KeyBinding, TestAppContext, VisualTestContext, px, size};
use lycoris_assets::IconName;
use lycoris_ui::log_view::{NextError, SectionClock};
use lycoris_ui::{LogBody, LogContent, LogSection, LogView, StateTone};

use crate::support::init;

const BASE: i64 = 1_796_365_200;

fn log(lines: &[&str]) -> Arc<[u8]> {
    let mut text = String::new();
    for (second, line) in lines.iter().enumerate() {
        writeln!(text, "2026-12-04T06:20:{second:02}.0000000Z {line}").unwrap();
    }
    Arc::from(text.into_bytes())
}

/// One step whose lines are `lines`, starting expanded.
fn job(lines: &[&str]) -> LogContent {
    LogContent {
        key: 9,
        sections: vec![LogSection {
            number: 1,
            title: "Run cargo test".into(),
            icon: IconName::CircleCheck,
            tone: StateTone::Success,
            spinning: false,
            trailing: "1s".into(),
            empty_text: "No output.".into(),
            expanded: true,
            clock: SectionClock {
                started: Some(BASE),
                completed: Some(BASE + 59),
                skipped: false,
            },
        }],
        body: LogBody::Whole(log(lines)),
        link_base: None,
    }
}

fn setup(cx: &mut TestAppContext) -> (Entity<LogView>, &mut VisualTestContext) {
    init(cx);
    cx.update(|cx| cx.bind_keys([KeyBinding::new("ctrl-e", NextError, Some("LogView"))]));
    let (view, cx) = cx.add_window_view(LogView::new);
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
    });
    (view, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(gpui::Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

fn press_ctrl_e(view: &Entity<LogView>, cx: &mut VisualTestContext) -> Option<usize> {
    cx.simulate_keystrokes("ctrl-e");
    draw(cx);
    view.read_with(cx, |view, _| view.marked())
}

#[gpui::test]
fn ctrl_e_steps_through_every_error_and_wraps_to_the_first(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |view, cx| {
        view.show(
            job(&[
                "running 2 tests",
                "##[error]test spins failed",
                "test turns ... ok",
                "##[error]Process completed with exit code 101.",
            ]),
            cx,
        );
    });
    draw(cx);
    let errors = view.read_with(cx, |view, _| view.errors().to_vec());
    assert_eq!(errors.len(), 2, "{errors:?}");
    let marks: Vec<_> = (0..3).map(|_| press_ctrl_e(&view, cx)).collect();
    assert_eq!(
        marks,
        [Some(errors[0]), Some(errors[1]), Some(errors[0])],
        "after the last error the next press goes back to the first"
    );
}

#[gpui::test]
fn without_errors_ctrl_e_jumps_to_a_warning_inside_a_folded_group(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    view.update(cx, |view, cx| {
        view.show(
            job(&[
                "##[group]Compiling",
                "   Compiling widgets v0.1.0",
                "##[warning]unused variable: `x`",
                "##[endgroup]",
                "test result: ok",
            ]),
            cx,
        );
    });
    draw(cx);
    assert!(view.read_with(cx, |view, _| view.errors().is_empty()));
    let warnings = view.read_with(cx, |view, _| view.warnings().to_vec());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = warnings[0];
    assert!(
        !view
            .read_with(cx, |view, _| view.visible_lines())
            .contains(&warning),
        "the warning's group starts folded"
    );

    assert_eq!(press_ctrl_e(&view, cx), Some(warning));
    assert!(
        view.read_with(cx, |view, _| view.visible_lines())
            .contains(&warning),
        "the jump unfolds its group"
    );
}
