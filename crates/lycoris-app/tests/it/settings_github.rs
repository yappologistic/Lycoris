//! Settings → Advanced, GitHub rows over the full app: the cache's size on disk, "Clear" emptying
//! the cache file and the job-log directory (unsent writes stay), and the changes a previous run
//! left unsent listed with Retry and Discard; Retry asks first when the change may already be on
//! GitHub and a second copy would make it twice.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_state::{GitHubWrites, WriteError, WriteEvent, WriteState};
use lycoris_store::{AccountKey, CachedResponse, DataDb, JobLogKey, NewPendingWrite};

use crate::operations::last_toast;
use crate::support::{TestApp, app_state};

/// Opens Settings on Advanced and returns its view.
fn open_advanced(app: &TestApp, cx: &mut VisualTestContext) -> Entity<SettingsScreen> {
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Settings)
            .and_then(|view| view.downcast::<SettingsScreen>().ok())
            .expect("the settings screen is shown")
    });
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Advanced, window, cx);
    });
    cx.run_until_parked();
    screen
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

fn writes(cx: &mut VisualTestContext) -> Entity<GitHubWrites> {
    app_state(cx, |state, _| state.github.writes.clone())
}

fn writes_entity(cx: &gpui::App) -> Entity<GitHubWrites> {
    lycoris_app::AppState::global(cx).github.writes.clone()
}

/// Records a write as a run that quit before GitHub answered would have left it, then reads
/// the records again as the next start does. The record is the format earlier runs wrote, so
/// it must keep loading.
fn leave_unsent_write(app: &TestApp, cx: &mut VisualTestContext) {
    leave_record(
        app,
        &serde_json::json!({
            "label": "Close issue 7",
            "request": {
                "api": "rest",
                "method": "PATCH",
                "path": ["repos", "octo", "widgets", "issues", "7"],
                "body": { "state": "closed" }
            },
            "scopes": []
        }),
        cx,
    );
}

/// Records a new issue that was on its way to GitHub when the app quit: it may have been
/// created, and creating it again would make a second one.
fn leave_issue_that_may_have_been_sent(app: &TestApp, cx: &mut VisualTestContext) {
    leave_record(
        app,
        &serde_json::json!({
            "label": "Create an issue in octo/widgets",
            "request": {
                "api": "rest",
                "method": "POST",
                "path": ["repos", "octo", "widgets", "issues"],
                "body": { "title": "Spinner stops" }
            },
            "scopes": [],
            "sending_since": "2026-12-04T09:00:00Z"
        }),
        cx,
    );
}

/// Stores `record` as a pending write and loads the queue as the next start does.
fn leave_record(app: &TestApp, record: &serde_json::Value, cx: &mut VisualTestContext) {
    let data = DataDb::open(&app.dirs.paths).unwrap();
    data.queue_write(&NewPendingWrite {
        account: &AccountKey::new("github.com", "octocat"),
        repo: None,
        kind: "github",
        created_at: chrono::Utc::now(),
        record: &serde_json::to_vec(record).unwrap(),
    })
    .unwrap();
    let writes = writes(cx);
    writes.update(cx, GitHubWrites::load);
    cx.run_until_parked();
}

#[gpui::test]
fn the_cache_row_shows_the_size_and_clear_empties_the_cache_and_its_logs(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let cache = app_state(cx, |state, _| state.cache.clone());
    // xorshift64 noise, which the cache's zlib cannot shrink.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let noise: Vec<u8> = (0..400_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    cache
        .put_response(
            "https://api.github.com/repos/octo/widgets",
            &CachedResponse {
                etag: Some("W/\"1\"".to_owned()),
                last_modified: None,
                fetched_at: chrono::Utc::now(),
                status: 200,
                body: Some(noise),
            },
        )
        .unwrap();
    let log = cache
        .store_job_log(
            &JobLogKey {
                host: "github.com".to_owned(),
                owner: "octo".to_owned(),
                name: "widgets".to_owned(),
                job_id: 1,
                attempt: 1,
            },
            b"step one\nstep two\n",
            chrono::Utc::now(),
        )
        .unwrap();
    leave_unsent_write(&app, cx);

    let screen = open_advanced(&app, cx);
    assert!(drawn("settings-row-advanced-cache", cx));
    let before = screen
        .read_with(cx, |screen, _| screen.cache_size())
        .unwrap();
    assert!(before > 0);

    click("advanced-clear-cache", cx);

    assert!(
        cache
            .get_response("https://api.github.com/repos/octo/widgets")
            .unwrap()
            .is_none()
    );
    assert!(!log.exists(), "job logs go too");
    assert_eq!(last_toast(cx).unwrap().title, "Cleared the GitHub cache");
    let after = screen
        .read_with(cx, |screen, _| screen.cache_size())
        .unwrap();
    assert!(after < before, "measured again: {before} → {after}");
    assert_eq!(
        writes(cx).read_with(cx, |writes, _| writes.entries().len()),
        1,
        "unsent writes are not cache"
    );
}

#[gpui::test]
fn writes_left_unsent_are_listed_with_retry_and_discard(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    leave_unsent_write(&app, cx);
    let entries = writes(cx).read_with(cx, |writes, _| writes.entries());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, WriteState::NotSent);

    open_advanced(&app, cx);
    assert!(drawn("advanced-write-0", cx));
    assert!(drawn("advanced-write-retry-0", cx));

    click("advanced-write-discard-0", cx);

    assert_eq!(
        writes(cx).read_with(cx, |writes, _| writes.entries().len()),
        0
    );
    assert!(
        !drawn("advanced-write-0", cx),
        "the section goes with its last row"
    );
    let data = DataDb::open(&app.dirs.paths).unwrap();
    assert_eq!(data.pending_writes().unwrap(), [], "the record is deleted");
}

#[gpui::test]
fn retrying_a_change_that_may_already_be_on_github_asks_first(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    leave_issue_that_may_have_been_sent(&app, cx);
    let entry = writes(cx).read_with(cx, |writes, _| writes.entries()[0].clone());
    assert!(entry.may_have_been_sent && entry.retry_needs_confirmation());

    open_advanced(&app, cx);
    click("advanced-write-retry-0", cx);
    assert!(
        drawn("confirm-dialog", cx),
        "Retry asks before sending it again"
    );
    assert_eq!(
        writes(cx).read_with(cx, |writes, _| writes.entries()[0].state),
        WriteState::NotSent,
        "nothing is sent while the question is open"
    );

    // Cancel keeps it listed, unsent.
    click("confirm-cancel", cx);
    assert!(!drawn("confirm-dialog", cx));
    assert_eq!(
        writes(cx).read_with(cx, |writes, _| writes.entries()[0].state),
        WriteState::NotSent
    );

    // "Send again" sends it: here nobody is signed in, so it fails. Signed out is an outage the
    // write can outlive (nothing reached GitHub), so it stays listed, unsent, for a retry once
    // signed in; and since the earlier run's attempt may still have arrived, that retry asks
    // first again.
    let failed = Rc::new(RefCell::new(Vec::new()));
    let seen = failed.clone();
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&writes_entity(cx), move |_, event: &WriteEvent, _| {
            if let WriteEvent::Failed { error, .. } = event {
                seen.borrow_mut().push(error.clone());
            }
        })
    });
    click("advanced-write-retry-0", cx);
    click("confirm-accept", cx);
    assert_eq!(
        *failed.borrow(),
        [WriteError::SignedOut {
            host: "github.com".to_owned()
        }],
        "the write went to the queue and was sent"
    );
    let kept = writes(cx).read_with(cx, |writes, _| writes.entries());
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].state, WriteState::NotSent);
    assert!(kept[0].retry_needs_confirmation(), "{kept:?}");
    assert!(
        drawn("advanced-write-retry-0", cx),
        "Retry is offered again"
    );
}
