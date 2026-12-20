//! The 24-hour push memory across restarts: a push from the app is written
//! through to the cache database, a workflow run that finishes after a restart still raises
//! its desktop notification while the push is less than a day old, an older push no longer
//! counts and is dropped at start, and the threads already listed at start never notify
//! again. git does the push (to a bare remote behind a GitHub-shaped URL); the notification
//! listings are hand-written from docs.github.com "REST API endpoints for notifications".

use std::sync::Arc;

use chrono::{Duration, Utc};
use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::{AppState, Shell};
use lycoris_github::ReplayTransport;
use lycoris_store::{CacheDb, RecentPush};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::repositories::{identity, sign_in, viewer};
use crate::support::{Dirs, test_services};

const ORIGIN: &str = "https://github.com/octo-org/scheduler.git";
const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// A workflow-run thread of `octo-org/scheduler`: "CI failed" on `branch`.
fn run_thread(id: &str, branch: &str, minute: u32) -> Value {
    json!({
        "id": id,
        "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
        "subject": {
            "title": format!("CI workflow run failed for {branch} branch"),
            "url": null,
            "latest_comment_url": null,
            "type": "CheckSuite"
        },
        "reason": "ci_activity",
        "unread": true,
        "updated_at": format!("2026-12-04T15:{minute:02}:00Z"),
        "last_read_at": null
    })
}

fn listing(if_none_match: Option<&str>, etag: &str, threads: &[Value]) -> String {
    let mut request = json!({ "method": "GET", "url": LISTING });
    if let Some(tag) = if_none_match {
        request["headers"] = json!({ "if-none-match": tag });
    }
    json!({
        "request": request,
        "response": {
            "status": 200,
            "headers": { "etag": etag, "x-poll-interval": "60" },
            "body": threads
        }
    })
    .to_string()
}

/// Starts the app over `dirs` (a restart when they were used before), with `repo` listed,
/// workflow-run notifications turned on and the transport serving `exchanges`.
fn start<'a>(
    dirs: &Dirs,
    repo: Option<&TestRepo>,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (Arc<ReplayTransport>, &'a mut VisualTestContext) {
    dirs.write_settings("[notifications]\nworkflow_runs = true\n");
    let home = repo.map_or_else(|| dirs.home(), |repo| repo.home().to_owned());
    identity(&home);
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    );
    let (paths, served) = (dirs.paths.clone(), transport.clone());
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        if let Some(repo) = repo {
            let id = services.data.add_repo(repo.path(), Utc::now()).unwrap();
            services.data.mark_opened(id, Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    let (_shell, cx): (Entity<Shell>, _) = cx.add_window_view(Shell::new);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (transport, cx)
}

fn stored_pushes(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    let cache = cx.update(|_, cx| AppState::global(cx).cache.clone());
    cache
        .recent_pushes(Utc::now() - Duration::days(365))
        .unwrap()
        .into_iter()
        .map(|push| {
            (
                format!("{}/{}/{}", push.host, push.owner, push.name),
                push.branch,
            )
        })
        .collect()
}

fn advance(cx: &mut VisualTestContext, seconds: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    cx.run_until_parked();
}

#[gpui::test]
fn a_run_that_finishes_after_a_restart_still_notifies_and_old_threads_never_repeat(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    // `origin` names GitHub; the push reaches a bare remote through `insteadOf`.
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.run("write a.txt one\ncommit first\ngit push -q origin HEAD\nswitch -c topic\nwrite t.txt topic\ncommit topic work");
    repo.git(&["remote", "set-url", "origin", ORIGIN]);
    let rewrite = format!("url.{}.insteadOf", origin.path().display());
    repo.git(&["config", "--global", &rewrite, ORIGIN]);
    let dirs = Dirs::new();

    // First run: push `topic` from the app.
    let (_transport, cx) = start(&dirs, Some(&repo), &[], cx_a);
    cx.simulate_keystrokes("ctrl-shift-up");
    cx.run_until_parked();
    assert_eq!(origin.rev_parse("topic"), repo.rev_parse("topic"), "pushed");
    assert_eq!(
        stored_pushes(cx),
        [(
            "github.com/octo-org/scheduler".to_owned(),
            "topic".to_owned()
        )],
        "the push is in the cache database before the app quits"
    );

    // Second run, over the same directories. A run that had already finished is listed at
    // start; another one finishes a minute later, and so does one on a branch never pushed.
    let old_run = run_thread("70", "topic", 10);
    let new_run = run_thread("71", "topic", 20);
    let other_run = run_thread("72", "main", 21);
    let mut exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", std::slice::from_ref(&old_run)),
        listing(Some("W/\"e1\""), "W/\"e2\"", &[other_run, new_run, old_run]),
    ];
    // The branch indicator follows the pushed `topic` once signed in.
    exchanges.extend(crate::branches::quiet_followed_branch(
        "octo-org/scheduler",
        "topic",
        &repo.rev_parse("origin/topic"),
    ));
    let (transport, cx) = start(&dirs, Some(&repo), &exchanges, cx_b);
    sign_in(cx);
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(
        cx.shown_system_notifications().is_empty(),
        "what was already listed at start is not announced again"
    );

    advance(cx, 60);
    let shown = cx.shown_system_notifications();
    let [notification] = shown.as_slice() else {
        panic!("one notification for the run on the pushed branch, got {shown:?}");
    };
    assert_eq!(notification.title, "CI failed on topic");
    assert_eq!(notification.body, "octo-org/scheduler");
    let unexpected: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.contains("/notifications"))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
}

#[gpui::test]
fn a_push_older_than_a_day_is_dropped_at_start_and_does_not_notify(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    {
        // What two earlier runs of the app left behind.
        let cache = CacheDb::open(&dirs.paths).unwrap();
        for (branch, hours) in [("stale", 25), ("fresh", 23)] {
            cache
                .record_push(&RecentPush {
                    host: "github.com".to_owned(),
                    owner: "octo-org".to_owned(),
                    name: "scheduler".to_owned(),
                    branch: branch.to_owned(),
                    pushed_at: Utc::now() - Duration::hours(hours),
                })
                .unwrap();
        }
    }
    let exchanges = [
        viewer(),
        // No repository: the first-run screen lists the account's repositories.
        crate::pull_requests::get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
        listing(None, "W/\"e1\"", &[]),
        listing(
            Some("W/\"e1\""),
            "W/\"e2\"",
            &[run_thread("81", "stale", 20), run_thread("82", "fresh", 21)],
        ),
    ];
    let (_transport, cx) = start(&dirs, None, &exchanges, cx);
    assert_eq!(
        stored_pushes(cx),
        [(
            "github.com/octo-org/scheduler".to_owned(),
            "fresh".to_owned()
        )],
        "the day-old push was deleted when the app started"
    );
    sign_in(cx);
    cx.deactivate_window();

    advance(cx, 60);
    let titles: Vec<String> = cx
        .shown_system_notifications()
        .into_iter()
        .map(|notification| notification.title.to_string())
        .collect();
    assert_eq!(titles, ["CI failed on fresh"]);
}
