//! Shared runs-list pollers: two views of the same repository and filter (the sidebar badge
//! and the Actions list) share one `ScopeSync`, which is asked once per poll, polls while
//! either is shown, and stops when the last shown one hides or goes away.
//!
//! Exchanges are `lycoris-github`'s `actions_runs` fixture (the first page, with a run in
//! progress, then its 304); repositories are fictional.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, ReplayTransport, RunFilter, Secret};
use lycoris_state::{
    Capabilities, GitHubContext, GitHubWrites, RunListScope, RunListWatch, RunLists, WindowActivity,
};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use serde_json::Value;

use crate::support::{FakeGh, advance, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKErunstoken";

/// The first page of runs, then `revalidations` 304s.
fn exchanges(revalidations: usize) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_runs.json"
    ))
    .unwrap();
    let all = fixture["exchanges"].as_array().unwrap();
    let mut exchanges = vec![viewer_exchange(TOKEN, "octocat"), all[0].clone()];
    exchanges.extend((0..revalidations).map(|_| all[1].clone()));
    exchanges
}

fn runs_requests(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path().ends_with("/actions/runs"))
        .count()
}

fn set_shown(watch: &Entity<RunListWatch>, shown: bool, cx: &mut TestAppContext) {
    watch.update(cx, |watch, cx| watch.set_shown(shown, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn views_of_one_runs_list_share_one_poller(cx: &mut TestAppContext) {
    let transport = replay(Value::Array(exchanges(4)));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let (_root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let context = GitHubContext {
        session: session.clone(),
        cache: Arc::new(CacheDb::open(&paths).unwrap()),
        writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
        activity: cx.new(|_| WindowActivity::new()),
        capabilities: cx.new(|_| Capabilities::new()),
    };
    let lists = cx.new(|_| RunLists::new(context));
    let scope = RunListScope {
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        filter: RunFilter::default(),
    };
    let badge = lists.update(cx, |lists, cx| lists.watch(scope.clone(), cx));
    let screen = lists.update(cx, |lists, cx| lists.watch(scope, cx));
    assert_eq!(
        badge.read_with(cx, |watch, _| watch.sync().clone()),
        screen.read_with(cx, |watch, _| watch.sync().clone()),
        "one poller for both"
    );

    set_shown(&badge, true, cx);
    set_shown(&screen, true, cx);
    assert_eq!(runs_requests(&transport), 1, "shown twice, asked once");
    // A run is in progress: every 30 s, once.
    advance(cx, 60_000);
    assert_eq!(runs_requests(&transport), 3);

    // The badge hides; the screen still shows the list.
    set_shown(&badge, false, cx);
    advance(cx, 30_000);
    assert_eq!(runs_requests(&transport), 4);

    // The screen's list goes away while shown: nobody shows the list any more.
    drop(screen);
    // GPUI releases entities when it next flushes its effects, at the end of an update.
    cx.update(|_| {});
    cx.run_until_parked();
    advance(cx, 5 * 60_000);
    assert_eq!(
        runs_requests(&transport),
        4,
        "a dropped watch stops polling"
    );

    // Shown again, the list is asked at once.
    set_shown(&badge, true, cx);
    assert_eq!(runs_requests(&transport), 5);
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
