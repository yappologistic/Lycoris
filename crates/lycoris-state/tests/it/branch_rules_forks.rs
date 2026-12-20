//! Branch rules and forks at the state layer: rules are asked once per (repository, branch)
//! per run, revalidated across runs, and never again for a repository that hides them; the
//! wait for a new fork asks every two seconds and stops when the fork answers, on cancel,
//! when its owner drops it, and after a minute. GitHub answers from `lycoris-github`'s
//! `branch_rules_main`, `forks_create` and `forks_sync` fixtures.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, ReplayTransport, RepoRef, Secret, SyncKind};
use lycoris_state::{
    BranchRulesCache, FORK_POLL_INTERVAL, FORK_POLL_LIMIT, ForkState, Forking, GitHubWrites,
    Session, WindowActivity, WriteError, sync_fork,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore, Paths};
use serde_json::{Value, json};

use crate::support::{FakeGh, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEbranchrulestoken";

/// The exchanges of one of `lycoris-github`'s fixtures.
fn fixture(name: &str) -> Vec<Value> {
    let path = format!(
        "{}/../lycoris-github/tests/fixtures/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let scenario: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    scenario["exchanges"].as_array().unwrap().clone()
}

fn account() -> AccountKey {
    AccountKey {
        host: "github.com".into(),
        login: "octofork".into(),
    }
}

/// A session signed in to github.com over GitHub answering `exchanges`.
fn signed_in(
    cx: &mut TestAppContext,
    exchanges: Vec<Value>,
) -> (Entity<Session>, Arc<ReplayTransport>) {
    let mut all = vec![viewer_exchange(TOKEN, "octofork")];
    all.extend(exchanges);
    let transport =
        Arc::new(ReplayTransport::from_json(&json!({ "exchanges": all }).to_string()).unwrap());
    let (_notices, session) = session(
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
    (session, transport)
}

fn remote(owner: &str, name: &str) -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: owner.to_owned(),
        name: name.to_owned(),
    }
}

/// How many requests asked for branch rules.
fn rule_requests(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path().contains("/rules/branches/"))
        .count()
}

struct Rules {
    cache: Entity<BranchRulesCache>,
    activity: Entity<WindowActivity>,
    transport: Arc<ReplayTransport>,
}

fn rules_over(cx: &mut TestAppContext, exchanges: Vec<Value>, paths: &Paths) -> Rules {
    let (session, transport) = signed_in(cx, exchanges);
    let activity = cx.new(|_| WindowActivity::new());
    let db = Arc::new(CacheDb::open(paths).unwrap());
    let for_cache = activity.clone();
    let cache = cx.new(|_| BranchRulesCache::new(session, db, for_cache));
    Rules {
        cache,
        activity,
        transport,
    }
}

fn load(rules: &Rules, repo: &RemoteRepo, branch: &str, cx: &mut TestAppContext) {
    rules
        .cache
        .update(cx, |cache, cx| cache.load(repo, branch, cx));
    cx.run_until_parked();
}

fn blocks(rules: &Rules, repo: &RemoteRepo, branch: &str, cx: &mut TestAppContext) -> Option<bool> {
    rules.cache.read_with(cx, |cache, _| {
        cache
            .rules(repo, branch)
            .map(|rules| rules.blocks_direct_push())
    })
}

/// However often a branch is switched to, its rules are asked once per run; another branch
/// is one more request.
#[gpui::test]
fn the_rules_of_a_branch_are_asked_once_per_run(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let exchanges = fixture("branch_rules_main");
    let rules = rules_over(cx, vec![exchanges[0].clone(), exchanges[3].clone()], &paths);
    let hello = remote("octocat", "Hello-World");
    assert_eq!(
        blocks(&rules, &hello, "main", cx),
        None,
        "nothing known yet"
    );

    for _ in 0..5 {
        load(&rules, &hello, "main", cx);
    }
    assert_eq!(rule_requests(&rules.transport), 1);
    assert_eq!(blocks(&rules, &hello, "main", cx), Some(true));

    load(&rules, &hello, "scratch", cx);
    load(&rules, &hello, "main", cx);
    load(&rules, &hello, "scratch", cx);
    assert_eq!(rule_requests(&rules.transport), 2, "one per branch");
    assert_eq!(blocks(&rules, &hello, "scratch", cx), Some(false));
    assert_eq!(rules.transport.unmatched(), Vec::<String>::new());
}

/// The next run shows the kept answer at once and revalidates it with its ETag; a 304 keeps
/// it.
#[gpui::test]
fn the_next_run_revalidates_the_kept_rules(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let exchanges = fixture("branch_rules_main");
    let hello = remote("octocat", "Hello-World");
    {
        let rules = rules_over(cx, vec![exchanges[0].clone()], &paths);
        load(&rules, &hello, "main", cx);
        assert_eq!(blocks(&rules, &hello, "main", cx), Some(true));
    }

    // A new session and a new model over the same cache file: the next run.
    let rules = rules_over(cx, vec![exchanges[1].clone()], &paths);
    load(&rules, &hello, "main", cx);

    assert_eq!(blocks(&rules, &hello, "main", cx), Some(true));
    let requests = rules.transport.requests();
    let asked = requests
        .iter()
        .find(|request| request.url().path().contains("/rules/branches/"))
        .expect("the rules were revalidated");
    assert_eq!(
        asked
            .headers()
            .get("if-none-match")
            .and_then(|value| value.to_str().ok()),
        Some("W/\"rules-main-1\"")
    );
    assert_eq!(rules.transport.unmatched(), Vec::<String>::new());
}

/// A repository that answers 404 or 403 shows nothing and is not asked again this run, for
/// any branch.
#[gpui::test]
fn a_repository_that_hides_its_rules_is_asked_once(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let exchanges = fixture("branch_rules_main");
    let rules = rules_over(cx, vec![exchanges[4].clone(), exchanges[5].clone()], &paths);
    let (private, locked) = (remote("octocat", "Private"), remote("octocat", "Locked"));

    load(&rules, &private, "main", cx);
    load(&rules, &private, "main", cx);
    load(&rules, &private, "feature", cx);
    assert_eq!(blocks(&rules, &private, "main", cx), None);
    assert_eq!(
        rule_requests(&rules.transport),
        1,
        "404: the repository is left alone"
    );

    load(&rules, &locked, "main", cx);
    load(&rules, &locked, "topic", cx);
    assert_eq!(blocks(&rules, &locked, "main", cx), None);
    assert_eq!(rule_requests(&rules.transport), 2, "403 likewise");
    assert_eq!(rules.transport.unmatched(), Vec::<String>::new());
}

/// A read that fails (here: GitHub answers nothing) is not repeated by later calls for the
/// same branch; after `forget_failed` (the app calls it on a branch switch) it is asked again.
#[gpui::test]
fn a_failed_read_is_not_repeated_until_the_branch_changes(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let rules = rules_over(cx, Vec::new(), &paths);
    // Intentional: empty replay simulates failed branch-rules reads to verify backoff/forget_failed.
    rules
        .transport
        .allow_unmatched("empty replay simulates failed branch-rules reads");
    let hello = remote("octocat", "Hello-World");

    for _ in 0..4 {
        load(&rules, &hello, "main", cx);
    }
    assert_eq!(
        rule_requests(&rules.transport),
        1,
        "asked once, failed once"
    );
    assert_eq!(blocks(&rules, &hello, "main", cx), None, "nothing is shown");

    rules.cache.update(cx, |cache, _| cache.forget_failed());
    load(&rules, &hello, "main", cx);
    load(&rules, &hello, "main", cx);
    assert_eq!(rule_requests(&rules.transport), 2, "asked again once");
}

/// Nothing is asked while the window is hidden; the next call once it shows asks.
#[gpui::test]
fn no_rules_are_asked_while_the_window_is_hidden(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let exchanges = fixture("branch_rules_main");
    let rules = rules_over(cx, vec![exchanges[0].clone()], &paths);
    let hello = remote("octocat", "Hello-World");
    rules
        .activity
        .update(cx, |activity, cx| activity.set_visible(false, cx));

    load(&rules, &hello, "main", cx);
    assert_eq!(rule_requests(&rules.transport), 0);

    rules
        .activity
        .update(cx, |activity, cx| activity.set_visible(true, cx));
    load(&rules, &hello, "main", cx);
    assert_eq!(rule_requests(&rules.transport), 1);
}

// Forks

struct Forks {
    session: Entity<Session>,
    writes: Entity<GitHubWrites>,
    transport: Arc<ReplayTransport>,
    _root: tempfile::TempDir,
}

fn forks_over(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Forks {
    let (session, transport) = signed_in(cx, exchanges);
    let (root, paths) = temp_paths();
    let data = Arc::new(DataDb::open(&paths).unwrap());
    let for_writes = session.clone();
    let writes = cx.new(|_| GitHubWrites::new(for_writes, data));
    Forks {
        session,
        writes,
        transport,
        _root: root,
    }
}

fn start_fork(forks: &Forks, cx: &mut TestAppContext) -> Entity<Forking> {
    let (session, writes) = (forks.session.clone(), forks.writes.clone());
    let forking = cx.new(|cx| {
        Forking::start(
            session,
            &writes,
            account(),
            &RepoRef::new("octocat", "Hello-World"),
            None,
            cx,
        )
    });
    cx.run_until_parked();
    forking
}

fn tick(cx: &mut TestAppContext) {
    cx.executor().advance_clock(FORK_POLL_INTERVAL);
    cx.run_until_parked();
}

/// How many requests asked for the fork itself.
fn looks(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/repos/octofork/Hello-World")
        .count()
}

/// `GET /repos/octofork/Hello-World` answering 404, `count` times.
fn not_yet(count: usize) -> Vec<Value> {
    vec![fixture("forks_create")[1].clone(); count]
}

/// The fork is asked for every two seconds, not before, and no more once it answers.
#[gpui::test]
fn a_new_fork_is_waited_for_until_it_answers(cx: &mut TestAppContext) {
    let forks = forks_over(cx, fixture("forks_create")[..3].to_vec());
    let forking = start_fork(&forks, cx);

    let state = forking.read_with(cx, |forking, _| forking.state().clone());
    assert!(
        matches!(&state, ForkState::Creating { looks: 0, fork } if fork.full_name.owner == "octofork"),
        "{state:?}"
    );
    assert_eq!(
        looks(&forks.transport),
        0,
        "the first look waits two seconds"
    );

    tick(cx);
    assert_eq!(looks(&forks.transport), 1);
    let state = forking.read_with(cx, |forking, _| forking.state().clone());
    assert!(
        matches!(state, ForkState::Creating { looks: 1, .. }),
        "{state:?}"
    );

    tick(cx);
    let state = forking.read_with(cx, |forking, _| forking.state().clone());
    let ForkState::Ready(fork) = state else {
        panic!("expected the fork to be ready, got {state:?}");
    };
    assert_eq!(
        fork.clone_url,
        "https://github.com/octofork/Hello-World.git"
    );

    for _ in 0..5 {
        tick(cx);
    }
    assert_eq!(looks(&forks.transport), 2, "nothing asks once it is ready");
    assert_eq!(forks.transport.unmatched(), Vec::<String>::new());
}

/// Cancelling stops the requests; so does dropping the entity (its dialog closed).
#[gpui::test]
fn the_wait_for_a_fork_stops_on_cancel_and_when_dropped(cx: &mut TestAppContext) {
    let mut cancel_exchanges = vec![fixture("forks_create")[0].clone()];
    cancel_exchanges.extend(not_yet(1));
    let forks = forks_over(cx, cancel_exchanges);
    let forking = start_fork(&forks, cx);
    tick(cx);
    assert_eq!(looks(&forks.transport), 1);

    forking.update(cx, Forking::cancel);
    for _ in 0..5 {
        tick(cx);
    }
    assert_eq!(looks(&forks.transport), 1, "cancelled: no further request");
    assert_eq!(
        forking.read_with(cx, |forking, _| forking.state().clone()),
        ForkState::Cancelled
    );

    let mut drop_exchanges = vec![fixture("forks_create")[0].clone()];
    drop_exchanges.extend(not_yet(2));
    let forks = forks_over(cx, drop_exchanges);
    let forking = start_fork(&forks, cx);
    tick(cx);
    tick(cx);
    assert_eq!(looks(&forks.transport), 2);
    drop(forking);
    // The app releases a dropped entity (and with it the wait) when it next settles.
    cx.update(|_| ());
    cx.run_until_parked();
    for _ in 0..5 {
        tick(cx);
    }
    assert_eq!(looks(&forks.transport), 2, "dropped: no further request");
}

/// A fork that never answers is given up on after a minute: thirty looks, then none.
#[gpui::test]
fn the_wait_for_a_fork_ends_after_a_minute(cx: &mut TestAppContext) {
    let limit = FORK_POLL_LIMIT.as_secs() / FORK_POLL_INTERVAL.as_secs();
    let mut exchanges = vec![fixture("forks_create")[0].clone()];
    exchanges.extend(not_yet(usize::try_from(limit).unwrap()));
    let forks = forks_over(cx, exchanges);
    let forking = start_fork(&forks, cx);

    for _ in 0..limit + 10 {
        tick(cx);
    }

    assert_eq!(looks(&forks.transport) as u64, limit);
    let state = forking.read_with(cx, |forking, _| forking.state().clone());
    assert!(matches!(state, ForkState::TimedOut(_)), "{state:?}");
}

/// A refused fork says so in the write queue's words and asks for nothing.
#[gpui::test]
fn a_refused_fork_is_reported_and_not_waited_for(cx: &mut TestAppContext) {
    let refused = json!({
        "request": { "method": "POST",
                     "url": "https://api.github.com/repos/octocat/Hello-World/forks" },
        "response": { "status": 403, "body": { "message": "Forking is disabled" } }
    });
    let forks = forks_over(cx, vec![refused]);
    let forking = start_fork(&forks, cx);
    for _ in 0..3 {
        tick(cx);
    }
    assert_eq!(
        forking.read_with(cx, |forking, _| forking.state().clone()),
        ForkState::Refused(WriteError::NoAccess.to_string())
    );
    assert_eq!(looks(&forks.transport), 0);
}

/// Syncing a fork is one write; a conflict comes back as "changed".
#[gpui::test]
fn syncing_a_fork_reports_how_the_branch_moved_or_the_conflict(cx: &mut TestAppContext) {
    let exchanges = fixture("forks_sync");
    let forks = forks_over(cx, vec![exchanges[0].clone(), exchanges[2].clone()]);
    let fork = RepoRef::new("octofork", "Hello-World");

    let writes = forks.writes.clone();
    let task = cx.update(|cx| sync_fork(&writes, account(), &fork, "main", None, cx));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    let outcome = cx.foreground_executor().block_test(task).unwrap();
    assert_eq!(outcome.kind, SyncKind::FastForward);

    let task = cx.update(|cx| sync_fork(&writes, account(), &fork, "main", None, cx));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    let conflict = cx.foreground_executor().block_test(task);
    assert_eq!(conflict, Err(WriteError::Changed));
    assert_eq!(forks.transport.unmatched(), Vec::<String>::new());
}
