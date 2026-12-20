//! Properties of the rebase editor and the conversation timeline:
//! - dragging a commit and `Alt+↑` produce the same `TodoList`, also across an autosquash
//!   `Reword` group;
//! - switching the `Timeline` density remeasures off-screen rows instead of keeping their
//!   old heights (`list.remeasure()` keeps earlier `size_hint`s).

use gpui::{
    BorrowAppContext as _, Entity, Modifiers, MouseButton, PlatformInput, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, point, px,
};
use lycoris_app::rebase_editor::{EditBase, Open, RebaseEditor};
use lycoris_git::Verb;
use lycoris_github::TimelineItem;
use lycoris_theme::{Density, Theme};

use crate::operations::dialog;
use crate::support::TestApp;
use crate::timeline_speed::comment;
use crate::timeline_stutter::{CountingText, app_with, body, settle, timeline_of};

const AUTOSQUASH_REWORD_REPO: &str = "git config rebase.autoSquash true
write a.txt zero
commit c0
write b.txt one
commit c1
write b.txt amended
commit amend! c1\\n\\nc1 amended
write c.txt two
commit c2";

fn open_above(app: &TestApp, base: &str, cx: &mut VisualTestContext) -> Entity<RebaseEditor> {
    cx.dispatch_action(Open {
        base: EditBase::Above(app.repo().rev_parse(base)),
    });
    cx.run_until_parked();
    dialog::<RebaseEditor>(app, cx).expect("the rebase editor opens")
}

fn plan_shape(editor: &Entity<RebaseEditor>, cx: &mut VisualTestContext) -> Vec<(String, Verb)> {
    editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| (item.summary.to_string(), item.verb.clone()))
            .collect()
    })
}

/// Counterexample: `rebase_editor/drag.rs:5-7` states that dragging a commit
/// between rows reaches the same plan as moving it step-by-step with `Alt+↑`/`Alt+↓`.
/// Moving `c2` before an autosquash `[c1: Reword, amend! c1: Fixup]` group via `Alt+↑` × 2
/// passes through the intermediate split state, permanently stripping `c1`'s `Verb::Reword`
/// to `Verb::Pick`, whereas dragging `c2` directly before `c1` preserves `Verb::Reword`.
#[gpui::test]
fn rebase_drag_matches_keyboard_moves_on_autosquash_reword(cx: &mut TestAppContext) {
    // 1. Move c2 (row 2) to index 0 using Alt+↑ twice.
    let key_plan = {
        let (app, cx) = TestApp::with_repo(AUTOSQUASH_REWORD_REPO, cx);
        let editor = open_above(&app, "HEAD~3", cx);
        cx.simulate_keystrokes("down down alt-up alt-up");
        cx.run_until_parked();
        plan_shape(&editor, cx)
    };

    // 2. Move c2 (row 2) to before row 0 using pointer drag.
    let drag_plan = {
        let (app, cx) = TestApp::with_repo(AUTOSQUASH_REWORD_REPO, cx);
        let editor = open_above(&app, "HEAD~3", cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let row2 = cx.debug_bounds("rebase-row-2").expect("row 2 is drawn");
        let row0 = cx.debug_bounds("rebase-row-0").expect("row 0 is drawn");
        let start = row2.center();
        let drop_before_0 = point(row0.center().x, row0.top() + px(2.));

        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            start + point(px(0.), px(-6.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(drop_before_0, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(drop_before_0, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        plan_shape(&editor, cx)
    };

    assert_eq!(
        drag_plan, key_plan,
        "dragging c2 above the autosquash group must produce the same TodoList as Alt+↑ × 2"
    );
}

/// Counterexample: after scrolling to
/// measure off-screen comments at `Density::Comfortable`, returning to the top and switching
/// back to `Density::Default` leaves stale `Comfortable` heights cached as `size_hint`s in
/// GPUI's `ListState::remeasure()`, inflating `scroll_extent()` relative to the original
/// `Default` measurement.
#[test]
fn timeline_density_switch_drops_measured_offscreen_heights() {
    const COMMENTS: usize = 40;
    let (mut app, _dispatcher) = app_with(CountingText::new());
    let items: Vec<TimelineItem> = (0..COMMENTS)
        .map(|index| TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index))))
        .collect();
    let (timeline, cx) = timeline_of(comment("PR_1", &body(1000)), items, 1000., &mut app);
    cx.run_until_parked();
    settle(cx);

    let set_density = |density: Density, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            cx.update_global::<Theme, _>(|theme, _| theme.typography.density = density);
        });
        cx.run_until_parked();
        settle(cx);
    };

    // Scroll all the way down and back at Default so every row is measured at Default.
    let wheel = |dy: f32, cx: &mut VisualTestContext| {
        for _ in 0..80 {
            cx.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(500.), px(450.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                        ..Default::default()
                    }),
                    cx,
                );
            });
            cx.run_until_parked();
        }
        settle(cx);
    };

    set_density(Density::Default, cx);
    // The fix: the extent of a fresh timeline at the top, before any row off
    // screen was measured; rows off screen count at the timeline's estimate. A density
    // change lets go of measured heights, so this is what the way back must show again.
    let fresh_default: f32 = timeline
        .read_with(cx, |timeline, _| timeline.scroll_extent())
        .into();
    wheel(-700., cx);
    wheel(700., cx);
    let measured_default: f32 = timeline
        .read_with(cx, |timeline, _| timeline.scroll_extent())
        .into();

    // Switch to Comfortable and scroll through the entire list so off-screen rows are measured
    // at Comfortable height, then return to the top.
    set_density(Density::Comfortable, cx);
    wheel(-700., cx);
    wheel(700., cx);
    let measured_comfortable: f32 = timeline
        .read_with(cx, |timeline, _| timeline.scroll_extent())
        .into();
    assert!(
        measured_comfortable > measured_default + 20.,
        "Comfortable must be taller than Default ({measured_comfortable} vs {measured_default})"
    );

    // Switch back to Default while at the top (so rows 10..40 are off-screen).
    // If off-screen measured heights were truly discarded, scroll_extent would no longer carry
    // Comfortable heights on those 30+ off-screen rows.
    set_density(Density::Default, cx);
    let after_return: f32 = timeline
        .read_with(cx, |timeline, _| timeline.scroll_extent())
        .into();

    // Compared with `fresh_default`, not `measured_default`: right after a change the rows
    // off screen are unmeasured and count at the estimate, as in a timeline just opened.
    assert!(
        (after_return - fresh_default).abs() < 1.,
        "after switching Comfortable -> Default at top, off-screen rows must not retain \
         Comfortable heights: fresh Default={fresh_default}, measured Default={measured_default}, \
         Comfortable={measured_comfortable}, returned Default={after_return}"
    );
}
