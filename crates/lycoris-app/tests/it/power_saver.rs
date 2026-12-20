//! The desktop's power saver holds background fetching, with git as the
//! oracle: after the power-saver signal no fetch runs over two intervals and no fetch
//! timer exists, the status bar says "Auto-fetch paused (power saver)", fetching by hand
//! still works, and fetching resumes when the saver goes off. With
//! `behaviour.pause_fetch_on_power_saver` off the signal changes nothing.
//!
//! The signal is [`PowerSaver::install`], which is exactly what the portal watcher calls;
//! no test talks to the desktop's portal.

use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::sync::{AutoFetchPause, SyncController};
use lycoris_app::{AppState, PowerSaver};
use lycoris_testkit::TestRepo;

use crate::support::TestApp;

/// A bare remote whose `main` holds one commit, the clone that pushed it (to move the
/// remote behind the app's back), and a second clone for the app.
fn remote_and_clones() -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    (origin, seed, repo)
}

/// Adds a commit on the remote's `main` through `seed`.
fn move_remote(seed: &TestRepo, file: &str) {
    seed.run(&format!(
        "git pull -q --ff-only\nwrite {file} remote\ncommit remote {file}\ngit push -q origin HEAD"
    ));
}

fn controller(cx: &mut VisualTestContext) -> Entity<SyncController> {
    cx.update(|_, cx| SyncController::global(cx))
        .expect("the sync controller is installed")
}

/// One auto-fetch interval and a second.
fn interval(cx: &mut VisualTestContext) -> Duration {
    let minutes = cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .auto_fetch_minutes
    });
    Duration::from_secs(u64::from(minutes) * 60 + 1)
}

/// The desktop reports its power saver, as the portal's signal does.
fn power_saver(on: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| PowerSaver(on).install(cx));
    cx.run_until_parked();
}

fn wait(time: Duration, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

fn paused_shown(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("auto-fetch-paused").is_some()
}

#[gpui::test]
fn the_power_saver_holds_auto_fetch_until_it_goes_off_and_fetching_by_hand_still_works(
    cx: &mut TestAppContext,
) {
    let (origin, seed, repo) = remote_and_clones();
    let (app, cx) = TestApp::with(repo, cx);
    let controller = controller(cx);
    let interval = interval(cx);
    let pause_by_default = cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .pause_fetch_on_power_saver
    });
    assert!(pause_by_default, "the pause is on by default");
    assert!(controller.read_with(cx, |controller, _| controller.auto_fetch_scheduled()));
    assert!(!paused_shown(cx));

    // The power saver comes on: two intervals pass without a fetch.
    power_saver(true, cx);
    assert_eq!(
        controller.read_with(cx, SyncController::auto_fetch_pause),
        Some(AutoFetchPause::PowerSaver)
    );
    assert!(
        !controller.read_with(cx, |controller, _| controller.auto_fetch_scheduled()),
        "held means no timer: nothing wakes the app to look"
    );
    assert!(paused_shown(cx), "the status bar says so");
    let seen = app.repo().rev_parse("origin/main");
    move_remote(&seed, "b.txt");
    wait(interval, cx);
    wait(interval, cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        seen,
        "no fetch over two intervals"
    );
    assert_ne!(origin.rev_parse("main"), seen);

    // Fetching by hand still works.
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main"),
        "a manual fetch runs while the saver is on"
    );
    assert!(paused_shown(cx), "and the pause stays");

    // The saver goes off: the next interval fetches again.
    move_remote(&seed, "c.txt");
    power_saver(false, cx);
    assert_eq!(
        controller.read_with(cx, SyncController::auto_fetch_pause),
        None
    );
    assert!(controller.read_with(cx, |controller, _| controller.auto_fetch_scheduled()));
    assert!(!paused_shown(cx));
    wait(interval, cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main"),
        "fetching resumed"
    );
}

#[gpui::test]
fn with_the_setting_off_the_power_saver_changes_nothing(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    let (app, cx) = TestApp::with(repo, cx);
    let controller = controller(cx);
    let interval = interval(cx);
    cx.update(|_, cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.pause_fetch_on_power_saver = false,
                cx,
            );
        });
    });
    cx.run_until_parked();

    power_saver(true, cx);
    assert_eq!(
        controller.read_with(cx, SyncController::auto_fetch_pause),
        None
    );
    assert!(!paused_shown(cx));
    move_remote(&seed, "b.txt");
    wait(interval, cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main"),
        "auto-fetch runs with the saver on"
    );

    // Turning the setting on while the saver is on holds it at once.
    cx.update(|_, cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.pause_fetch_on_power_saver = true,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(!controller.read_with(cx, |controller, _| controller.auto_fetch_scheduled()));
    assert!(paused_shown(cx));
}
