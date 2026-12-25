//! Forks: "Fork and push…" after a push the account may not
//! make, "Sync fork" and its local fallback, the pull request list starting on the target a
//! fork remembers, and the clone dialog offering to fork a repository the account can't push
//! to. Also: a clone asked for while another runs says so.
//!
//! The GitHub repositories are local bare repositories reached through `url.<bare>.insteadOf`,
//! so nothing goes to the network; GitHub's answers come from replay fixtures
//! (`lycoris-github/tests/fixtures/forks_create.json`, `forks_sync.json`,
//! `forks_clone_offer.json`, `forks_clone_writable.json`).

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::forks::{ForkDialog, SYNC_LOCALLY_ACTION, SyncFork};
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::repositories::{CloneDialog, CloneRequest, CloneSource, Clones};
use lycoris_app::{Screen, sync::Push};
use lycoris_git::{CloneOptions, GitEnv, RemoteRepo, config_set_global};
use lycoris_github::ReplayTransport;
use lycoris_state::{FORK_POLL_INTERVAL, Notice, NoticeAction};
use lycoris_store::{ContributionTarget, DataDb};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::actions::click;
use crate::operations::{all_notices, banners, dialog, press};
use crate::pull_requests::get;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, active_model};

/// The repository the account may read but not push to.
const PARENT: &str = "https://github.com/octocat/Hello-World.git";
/// The account's fork of it, as `forks_create.json` names it.
const FORK: &str = "https://github.com/octofork/Hello-World.git";
/// The two over SSH, the way "Fork and push…" reaches a fork of a remote cloned over SSH.
const PARENT_SSH: &str = "git@github.com:octocat/Hello-World.git";
const FORK_SSH: &str = "git@github.com:octofork/Hello-World.git";

/// The exchanges of a recorded fixture of `lycoris-github`, as `open_app` takes them.
fn recorded(name: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lycoris-github/tests/fixtures")
        .join(format!("{name}.json"));
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    file["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// Points `url` at the local bare repository `bare` for git's fetches and pushes. The rule
/// is in the home's configuration, which the app's repository reads leave out, so the
/// remotes still name GitHub.
fn reach(repo: &TestRepo, url: &str, bare: &TestRepo) {
    let rewrite = format!("url.{}.insteadOf", bare.path().display());
    repo.git(&["config", "--global", "--add", &rewrite, url]);
}

fn banner(title: &str, cx: &mut VisualTestContext) -> Notice {
    let banners = banners(cx);
    banners
        .iter()
        .find(|notice| notice.title.as_ref() == title)
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no banner “{title}” among {:?}",
                banners.iter().map(|n| &n.title).collect::<Vec<_>>()
            )
        })
}

fn titles(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect()
}

fn requests_to(transport: &ReplayTransport, method: &str, path: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().path() == path)
        .count()
}

/// What the branch indicator asks while it follows `main` of `repo` (`owner/name`) at the
/// pushed commit `pushed`: none of each (`branches::quiet_followed_branch`).
fn followed_main(repo: &str, pushed: &str) -> Vec<String> {
    crate::branches::quiet_followed_branch(repo, "main", pushed)
}

// Fork and push

/// A repository on `main` tracking `origin/main`, whose `origin` is octocat/Hello-World over
/// SSH; its SSH command answers as GitHub does to an account without push access. And an
/// empty bare repository standing in for the fork-to-be.
fn denied_remote() -> (TestRepo, TestRepo) {
    let fork = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", PARENT_SSH]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    repo.git(&["branch", "-q", "-u", "origin/main", "main"]);
    let ssh = repo.home().join("github-ssh");
    std::fs::write(
        &ssh,
        "#!/bin/sh\necho 'ERROR: Permission to octocat/Hello-World.git denied to ada.' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["config", "core.sshCommand", &ssh.to_string_lossy()]);
    reach(&repo, FORK_SSH, &fork);
    (repo, fork)
}

/// octocat/Hello-World as the account sees it: readable, not writable.
fn readable_parent() -> String {
    get(
        "https://api.github.com/repos/octocat/Hello-World",
        json!({
            "id": 1_296_269, "node_id": "R_1", "name": "Hello-World",
            "owner": { "login": "octocat" }, "full_name": "octocat/Hello-World",
            "private": false, "fork": false, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/octocat/Hello-World",
            "clone_url": PARENT, "ssh_url": "git@github.com:octocat/Hello-World.git",
            "parent": null,
            "permissions": { "admin": false, "push": false, "pull": true }
        }),
    )
}

/// A push GitHub refuses for lack of permission offers "Fork and push…"; the dialog forks,
/// waits for the fork every two seconds, makes it `origin` (the parent becomes `upstream`)
/// and pushes the branch there with its upstream set.
#[gpui::test]
fn a_push_without_permission_forks_and_pushes_to_the_fork(cx: &mut TestAppContext) {
    let (repo, fork) = denied_remote();
    repo.run("write b.txt two\ncommit second");
    let head = repo.rev_parse("HEAD");
    let mut exchanges = vec![readable_parent()];
    // The 202, a 404 while GitHub makes the fork, then the fork.
    exchanges.extend(recorded("forks_create").into_iter().take(3));
    // The branch indicator follows `main` on the parent, then on the fork once pushed there.
    exchanges.extend(followed_main(
        "octocat/Hello-World",
        &repo.rev_parse("origin/main"),
    ));
    exchanges.extend(followed_main("octofork/Hello-World", &head));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);

    cx.dispatch_action(Push);
    cx.run_until_parked();
    let denied = banner(
        "You don't have permission to push to octocat/Hello-World.",
        cx,
    );
    assert_eq!(
        denied.actions,
        [NoticeAction::Custom("Fork and push…".into())]
    );
    press(&denied, &NoticeAction::Custom("Fork and push…".into()), cx);
    let asking = dialog::<ForkDialog>(&app, cx).expect("the dialog opens");
    assert_eq!(
        asking.read_with(cx, |dialog, _| dialog.question()),
        "You don't have permission to push to octocat/Hello-World. Fork it to your account and \
         push there?"
    );
    assert_eq!(
        asking.read_with(cx, |dialog, _| dialog.layout_lines()),
        [
            "origin → ada/Hello-World (your fork)",
            "upstream → octocat/Hello-World"
        ]
    );

    asking.update_in(cx, ForkDialog::fork);
    cx.run_until_parked();
    let forks = "/repos/octocat/Hello-World/forks";
    let looks = "/repos/octofork/Hello-World";
    assert_eq!(requests_to(&transport, "POST", forks), 1);
    assert_eq!(
        requests_to(&transport, "GET", looks),
        0,
        "the first look waits"
    );
    for _ in 0..2 {
        cx.executor().advance_clock(FORK_POLL_INTERVAL);
        cx.run_until_parked();
    }
    assert_eq!(
        requests_to(&transport, "GET", looks),
        2,
        "404, then the fork"
    );

    assert_eq!(fork.rev_parse("main"), head, "pushed to the fork");
    let config = |key: &str| app.repo().git(&["config", key]).trim().to_owned();
    assert_eq!(config("remote.origin.url"), FORK_SSH);
    assert_eq!(config("remote.upstream.url"), PARENT_SSH);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "@{upstream}"])
            .trim(),
        "origin/main"
    );
    assert!(dialog::<ForkDialog>(&app, cx).is_none(), "done: it closes");
    assert!(
        titles(cx)
            .iter()
            .any(|title| title == "Forked to octofork/Hello-World and pushed main"),
        "{:?}",
        titles(cx)
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
}

// Sync fork

/// A clone of the fork octofork/Hello-World (`origin`) of octocat/Hello-World (`upstream`),
/// both local bare repositories holding `main`, on branch `branch`; and the two bares.
fn fork_clone(branch: &str) -> (TestRepo, TestRepo, TestRepo) {
    let (fork, parent) = (TestRepo::new_bare(), TestRepo::new_bare());
    let repo = TestRepo::script("write a.txt one\ncommit first");
    for (name, url, bare) in [("origin", FORK, &fork), ("upstream", PARENT, &parent)] {
        repo.git(&["remote", "add", name, url]);
        reach(&repo, url, bare);
        repo.git(&["push", "-q", name, "main"]);
    }
    repo.git(&["fetch", "-q", "--all"]);
    repo.git(&["branch", "-q", "-u", "origin/main", "main"]);
    repo.git(&["remote", "set-head", "origin", "main"]);
    if branch != "main" {
        repo.git(&["switch", "-q", "-c", branch]);
    }
    (repo, fork, parent)
}

fn fetches() -> usize {
    lycoris_git::command_log()
        .entries()
        .iter()
        .filter(|entry| entry.line.starts_with("git fetch"))
        .count()
}

/// "Sync fork" asks GitHub to bring the fork's default branch up to date, exactly once with
/// `{ "branch": "main" }`, says so, and fetches.
#[gpui::test]
fn sync_fork_asks_github_once_then_fetches(cx: &mut TestAppContext) {
    let (repo, _fork, _parent) = fork_clone("main");
    let mut exchanges = vec![recorded("forks_sync").remove(0)];
    exchanges.extend(followed_main(
        "octofork/Hello-World",
        &repo.rev_parse("origin/main"),
    ));
    let (_app, transport, cx) = signed_in(repo, exchanges, cx);
    let fetched = fetches();

    cx.dispatch_action(SyncFork);
    cx.run_until_parked();

    let sent: Vec<Value> = transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/repos/octofork/Hello-World/merge-upstream")
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(sent, [json!({ "branch": "main" })], "{:?}", titles(cx));
    assert!(
        titles(cx)
            .iter()
            .any(|title| title == "Synced octofork/Hello-World's main with its parent"),
        "{:?}",
        titles(cx)
    );
    assert!(fetches() > fetched, "the fork's new commits are fetched");
}

/// "Sync fork" fetches the repository it was asked in, also when another one is on screen by
/// the time GitHub has answered.
#[gpui::test]
fn sync_fork_fetches_its_own_repository_after_a_switch(cx: &mut TestAppContext) {
    let (repo, fork, _parent) = fork_clone("main");
    // What GitHub merges into the fork.
    TestRepo::clone_of(&fork)
        .run("write a.txt two\ncommit from the parent\ngit push -q origin main");
    let merged = fork.rev_parse("main");
    assert_ne!(repo.rev_parse("origin/main"), merged);
    let mut exchanges = vec![recorded("forks_sync").remove(0)];
    for pushed in [&repo.rev_parse("origin/main"), &merged] {
        exchanges.extend(followed_main("octofork/Hello-World", pushed));
    }
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    transport.allow_unused("which commits the branch indicator follows is not what this checks");
    let here = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let other = TestRepo::script("write b.txt one\ncommit other");
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let there = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let workspace = crate::support::app_state(cx, |state, _| state.workspace.clone());
    workspace.update(cx, |workspace, cx| workspace.activate(here, cx));
    cx.run_until_parked();

    cx.update(|window, cx| window.dispatch_action(Box::new(SyncFork), cx));
    cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(there, cx)));
    cx.run_until_parked();

    assert_eq!(
        requests_to(
            &transport,
            "POST",
            "/repos/octofork/Hello-World/merge-upstream"
        ),
        1,
        "{:?}",
        titles(cx)
    );
    assert_eq!(app.repo().rev_parse("origin/main"), merged, "fetched");
}

/// A conflicting sync (409) offers the local way: fetch `upstream` and move `main` (not
/// checked out) forward to it, as one undoable step.
#[gpui::test]
fn a_conflicting_sync_offers_to_fast_forward_locally(cx: &mut TestAppContext) {
    let (repo, _fork, parent) = fork_clone("topic");
    // The parent moved on.
    let other = TestRepo::clone_of(&parent);
    other.run("write u.txt upstream\ncommit upstream change");
    other.git(&["push", "-q", "origin", "main"]);
    let moved = other.rev_parse("HEAD");
    let conflict = recorded("forks_sync").remove(2);
    let (app, _transport, cx) = signed_in(repo, vec![conflict], cx);

    cx.dispatch_action(SyncFork);
    cx.run_until_parked();
    let offered = banner(
        "Your fork's main has changes the parent doesn't; sync locally",
        cx,
    );
    assert_eq!(
        offered.actions,
        [NoticeAction::Custom(SYNC_LOCALLY_ACTION.into())]
    );
    let model = active_model(cx).expect("a repository is active");
    let id = model.read_with(cx, |model, _| model.id);
    let entries = || {
        DataDb::open(&app.dirs.paths)
            .unwrap()
            .oplog(id, 1_000)
            .unwrap()
            .len()
    };
    let before = entries();

    press(
        &offered,
        &NoticeAction::Custom(SYNC_LOCALLY_ACTION.into()),
        cx,
    );

    assert_eq!(app.repo().rev_parse("main"), moved, "main moved forward");
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "topic",
        "nothing checked out changed"
    );
    assert_eq!(entries(), before + 1, "one undoable step");
}

/// `GET /repos/octofork/Hello-World`: a fork of octocat/Hello-World.
fn fork_repository() -> String {
    get(
        "https://api.github.com/repos/octofork/Hello-World",
        json!({
            "id": 1_296_270, "node_id": "R_2", "name": "Hello-World",
            "owner": { "login": "octofork" }, "full_name": "octofork/Hello-World",
            "private": false, "fork": true, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/octofork/Hello-World",
            "clone_url": FORK, "ssh_url": "git@github.com:octofork/Hello-World.git",
            "parent": {
                "id": 1_296_269, "node_id": "R_1", "name": "Hello-World",
                "owner": { "login": "octocat" }, "full_name": "octocat/Hello-World",
                "private": false, "fork": false, "archived": false, "default_branch": "main",
                "html_url": "https://github.com/octocat/Hello-World",
                "clone_url": PARENT, "ssh_url": "git@github.com:octocat/Hello-World.git"
            },
            "permissions": { "admin": true, "push": true, "pull": true }
        }),
    )
}

/// The repository the Pull requests screen lists.
fn listed(app: &TestApp, cx: &mut VisualTestContext) -> Option<RemoteRepo> {
    app.shell.read_with(cx, |shell, cx| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
            .read(cx)
            .list()
            .read(cx)
            .repository()
            .cloned()
    })
}

/// What showing the Open tab of `owner`/Hello-World asks: the probe and the first page, sent
/// together (no ETag stored yet). It has no pull requests.
fn open_tab_reads(owner: &str) -> Vec<String> {
    let rate_limit = json!({ "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" });
    let empty = json!({ "endCursor": null, "hasNextPage": false });
    vec![
        get(
            &format!(
                "https://api.github.com/repos/{owner}/Hello-World/pulls?state=all&sort=updated&direction=desc&per_page=1"
            ),
            json!([]),
        ),
        crate::pull_requests::graphql(
            "PullRequestList",
            json!({
                "owner": owner, "name": "Hello-World", "states": ["OPEN"], "after": null
            }),
            json!({
                "rateLimit": rate_limit,
                "repository": { "pullRequests": {
                    "totalCount": 0, "pageInfo": empty, "nodes": []
                } }
            }),
        ),
    ]
}

/// The sidebar's "Needs my review" count while the Pull requests screen shows: a search in
/// the repository the list shows (`list/badge.rs`), here the fork, octofork/Hello-World.
/// Nothing waits for review.
fn review_count_read() -> String {
    review_count_read_in("octofork")
}

/// [`review_count_read`] in `owner`/Hello-World.
fn review_count_read_in(owner: &str) -> String {
    let rate_limit = json!({ "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" });
    let empty = json!({ "endCursor": null, "hasNextPage": false });
    crate::pull_requests::graphql(
        "SearchPullRequests",
        json!({
            "search": format!(
                "is:pr repo:{owner}/Hello-World review-requested:@me is:open \
                 archived:false sort:updated-desc"
            ),
            "after": null
        }),
        json!({
            "rateLimit": rate_limit,
            "search": { "issueCount": 0, "pageInfo": empty, "nodes": [] }
        }),
    )
}

/// What showing the Open tab of octofork/Hello-World asks, with the "Needs my review" count.
fn fork_list_reads() -> Vec<String> {
    let mut reads = open_tab_reads("octofork");
    reads.push(review_count_read());
    reads
}

/// A fork's pull request list starts on the target the repository remembers
/// (`DataDb::contribution_target`): the fork itself here, not the parent.
#[gpui::test]
fn the_pull_request_list_starts_on_the_remembered_target(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", FORK]);
    let mut all = vec![viewer(), fork_repository()];
    all.extend(fork_list_reads());
    let (app, _transport, cx) = open_app(Some(repo), &all, None, cx);
    let id = active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    DataDb::open(&app.dirs.paths)
        .unwrap()
        .set_contribution_target(id, ContributionTarget::Fork)
        .unwrap();
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();

    let shown = listed(&app, cx);
    assert_eq!(
        shown,
        Some(RemoteRepo {
            host: "github.com".into(),
            owner: "octofork".into(),
            name: "Hello-World".into(),
        }),
        "the fork, as remembered"
    );
}

/// A push to the new fork that fails leaves the remotes arranged; "Fork and
/// push" again uses them as they are and pushes, never "remote upstream already exists".
#[gpui::test]
fn fork_and_push_again_after_a_failed_push_reuses_the_remotes(cx: &mut TestAppContext) {
    let (repo, fork) = denied_remote();
    repo.run("write b.txt two\ncommit second");
    let head = repo.rev_parse("HEAD");
    let mut exchanges = vec![readable_parent()];
    // Each try: the 202, a 404 while GitHub makes the fork, then the fork.
    exchanges.extend(recorded("forks_create").into_iter().take(3));
    exchanges.extend(recorded("forks_create").into_iter().take(3));
    // The branch indicator follows `main` on the parent, then on the fork once pushed there.
    exchanges.extend(followed_main(
        "octocat/Hello-World",
        &repo.rev_parse("origin/main"),
    ));
    exchanges.extend(followed_main("octofork/Hello-World", &head));
    let (app, _transport, cx) = signed_in(repo, exchanges, cx);
    cx.dispatch_action(Push);
    cx.run_until_parked();
    let denied = banner(
        "You don't have permission to push to octocat/Hello-World.",
        cx,
    );
    press(&denied, &NoticeAction::Custom("Fork and push…".into()), cx);
    let asking = dialog::<ForkDialog>(&app, cx).expect("the dialog opens");

    // The fork's git side is not there yet: the push fails.
    let hidden = fork.path().with_extension("away");
    std::fs::rename(fork.path(), &hidden).unwrap();
    asking.update_in(cx, ForkDialog::fork);
    cx.run_until_parked();
    for _ in 0..2 {
        cx.executor().advance_clock(FORK_POLL_INTERVAL);
        cx.run_until_parked();
    }
    let stopped = asking.read_with(cx, |dialog, _| dialog.status().map(|s| s.to_string()));
    assert!(
        stopped
            .as_deref()
            .is_some_and(|why| why.starts_with("The fork exists, but the push didn't finish")),
        "{stopped:?}"
    );
    let config = |app: &TestApp, key: &str| app.repo().git(&["config", key]).trim().to_owned();
    assert_eq!(config(&app, "remote.origin.url"), FORK_SSH);

    std::fs::rename(&hidden, fork.path()).unwrap();
    asking.update_in(cx, ForkDialog::fork);
    cx.run_until_parked();
    for _ in 0..2 {
        cx.executor().advance_clock(FORK_POLL_INTERVAL);
        cx.run_until_parked();
    }
    assert_eq!(fork.rev_parse("main"), head, "pushed to the fork");
    assert_eq!(config(&app, "remote.origin.url"), FORK_SSH);
    assert_eq!(config(&app, "remote.upstream.url"), PARENT_SSH);
    assert!(dialog::<ForkDialog>(&app, cx).is_none(), "done: it closes");
}

/// Choosing "Fork" in a fork's pull request list is remembered
/// (`DataDb::contribution_target`), which is what the list starts on next time
/// (`the_pull_request_list_starts_on_the_remembered_target`).
#[gpui::test]
fn choosing_the_fork_target_is_remembered(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", FORK]);
    // Each list is read once, when it is shown: the parent's once GitHub said `origin` is a
    // fork (the default target, nothing listed before that answer), the fork's when it is
    // chosen. The review count follows the list.
    let mut all = vec![viewer(), fork_repository(), review_count_read_in("octocat")];
    all.extend(open_tab_reads("octocat"));
    all.extend(open_tab_reads("octofork"));
    all.push(review_count_read_in("octofork"));
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    let review_counts = |transport: &ReplayTransport| -> Vec<String> {
        transport
            .requests()
            .iter()
            .filter_map(|request| {
                let body: Value = serde_json::from_slice(request.body_bytes()).ok()?;
                let search = body["variables"]["search"].as_str()?;
                search
                    .contains("review-requested:@me")
                    .then(|| search.split(' ').nth(1).unwrap_or_default().to_owned())
            })
            .collect()
    };
    let id = active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();
    let remembered = || {
        DataDb::open(&app.dirs.paths)
            .unwrap()
            .contribution_target(id)
            .unwrap()
    };
    assert_eq!(
        remembered(),
        ContributionTarget::Parent,
        "the parent by default"
    );
    assert_eq!(
        listed(&app, cx).map(|repo| repo.owner),
        Some("octocat".into())
    );
    assert_eq!(
        review_counts(&transport),
        ["repo:octocat/Hello-World"],
        "the review count is the parent's, as the list"
    );

    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let fork = cx
        .debug_bounds("pull-target segment-1")
        .expect("a fork's list offers Parent and Fork");
    cx.simulate_click(fork.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        listed(&app, cx).map(|repo| repo.owner),
        Some("octofork".into())
    );
    assert_eq!(remembered(), ContributionTarget::Fork, "the choice is kept");
    assert_eq!(
        review_counts(&transport),
        ["repo:octocat/Hello-World", "repo:octofork/Hello-World"],
        "the count follows the switch"
    );
}

// Fork from the clone dialog

/// The account's fork of [`PARENT`], as `forks_clone_offer.json` names it.
const OWN_FORK: &str = "https://github.com/ada/Hello-World.git";
/// The repository the account may push to, as `forks_clone_writable.json` names it.
const WRITABLE: &str = "https://github.com/octo-org/tools.git";

/// A bare repository whose `main` holds one commit, different for each `word`; and that
/// commit.
fn hosted(word: &str) -> (TestRepo, String) {
    let bare = TestRepo::new_bare();
    let source = TestRepo::script(&format!("write README.md {word}\ncommit {word}"));
    let url = bare.path().to_string_lossy().into_owned();
    source.git(&["push", "-q", &url, "main"]);
    (bare, source.rev_parse("HEAD"))
}

/// An app signed in as `ada` with no repository open, whose git reaches each URL of
/// `reached` at the local bare repository beside it. Its transport serves the (empty) list
/// of the account's repositories, then `exchanges`.
fn signed_in_without_a_repository<'a>(
    exchanges: Vec<String>,
    reached: &[(&str, &TestRepo)],
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    let mut all = vec![
        viewer(),
        get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
    ];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(None, &all, None, cx);
    let env = GitEnv::hermetic(&app.dirs.home());
    for (url, bare) in reached {
        let rewrite = format!("url.{}.insteadOf", bare.path().display());
        config_set_global(&rewrite, Some(url), &env).unwrap();
    }
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// Opens the clone dialog (Ctrl+Shift+O) on its URL tab, with `url` typed and `dest` as the
/// folder. The URL field has focus.
fn clone_form(
    app: &TestApp,
    url: &str,
    dest: &Path,
    cx: &mut VisualTestContext,
) -> Entity<CloneDialog> {
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    let dest = dest.display().to_string();
    clone.update_in(cx, |clone, window, cx| {
        clone.set_source(CloneSource::Url, window, cx);
        clone
            .url_input()
            .update(cx, |input, cx| input.set_text(url, cx));
        clone
            .path_input()
            .update(cx, |input, cx| input.set_text(&dest, cx));
    });
    cx.run_until_parked();
    clone
}

/// The folder the active repository is in.
fn active_path(cx: &mut VisualTestContext) -> Option<std::path::PathBuf> {
    active_model(cx).map(|model| model.read_with(cx, |model, _| model.path().to_owned()))
}

/// The oracle: `git remote -v` in `dir`, read without the home's `insteadOf` rules, so the
/// URLs are the ones the repository is configured with.
fn remotes(dir: &Path) -> Vec<String> {
    lycoris_testkit::git_in(dir, &["remote", "-v"])
        .lines()
        .map(|line| line.replace('\t', " "))
        .collect()
}

fn head_of(dir: &Path) -> String {
    lycoris_testkit::git_in(dir, &["rev-parse", "HEAD"])
        .trim()
        .to_owned()
}

/// What GitHub was asked from request number `from` on, as `METHOD /path`.
fn asked(transport: &ReplayTransport, from: usize) -> Vec<String> {
    transport
        .requests()
        .iter()
        .skip(from)
        .map(|request| format!("{} {}", request.method(), request.url().path()))
        .collect()
}

/// Puts a file into `dest`, so a clone into it stops before git runs and no repository
/// opens: every request made meanwhile is the clone dialog's own.
fn occupy(dest: &Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dest).unwrap();
    let file = dest.join("taken");
    std::fs::write(&file, "taken").unwrap();
    file
}

/// Whether the clone dialog shows that its folder is in the way: the clone was started.
fn ran_into_the_folder(clone: &Entity<CloneDialog>, cx: &mut VisualTestContext) -> bool {
    clone.read_with(cx, |clone, _| {
        clone
            .path_error()
            .is_some_and(|error| error.ends_with("already exists and isn't empty"))
    })
}

/// Clone on a repository the account can read but not push to asks GitHub once,
/// then asks the user. "Fork and clone" forks it (one `POST`, no body), waits for the fork,
/// clones the fork and adds the original as `upstream`.
#[gpui::test]
fn cloning_a_repository_without_write_access_offers_to_fork_and_clones_the_fork(
    cx: &mut TestAppContext,
) {
    let (parent, parent_head) = hosted("parent");
    let (fork, fork_head) = hosted("fork");
    assert_ne!(parent_head, fork_head, "the two can be told apart");
    let mut exchanges = recorded("forks_clone_offer");
    // The clone opens on `main`, which the branch indicator then follows.
    exchanges.extend(followed_main("ada/Hello-World", &fork_head));
    let (app, transport, cx) =
        signed_in_without_a_repository(exchanges, &[(PARENT, &parent), (OWN_FORK, &fork)], cx);
    let dest = app.dirs.home().join("code").join("Hello-World");
    let clone = clone_form(&app, "octocat/Hello-World", &dest, cx);
    let clones = cx.update(|_, cx| Clones::global(cx));
    let before = transport.requests().len();

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    // GitHub said the account can't push: the question, and nothing forked or cloned yet.
    assert_eq!(
        clone
            .read_with(cx, |clone, _| clone.fork_question())
            .as_deref(),
        Some(
            "You don't have permission to push to octocat/Hello-World. Fork it to your account \
             and clone the fork?"
        )
    );
    assert_eq!(
        clone.read_with(cx, |clone, _| clone.fork_remotes()),
        [
            "origin → ada/Hello-World (your fork)",
            "upstream → octocat/Hello-World"
        ]
    );
    let forks = "/repos/octocat/Hello-World/forks";
    assert_eq!(
        asked(&transport, before),
        ["GET /repos/octocat/Hello-World"],
        "the permissions read, and no fork before the answer"
    );
    assert!(!clones.read_with(cx, |clones, _| clones.is_running()));
    assert!(!dest.exists());

    click("clone-fork", cx);
    let sent: Vec<Vec<u8>> = transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "POST" && request.url().path() == forks)
        .map(|request| request.body_bytes().to_vec())
        .collect();
    assert_eq!(sent, [Vec::<u8>::new()], "one fork, into the account");
    assert_eq!(
        clone
            .read_with(cx, |clone, _| clone.fork_status())
            .as_deref(),
        Some("Creating the fork on GitHub…")
    );
    assert!(!dest.exists(), "the clone waits for the fork");
    cx.executor().advance_clock(FORK_POLL_INTERVAL);
    cx.run_until_parked();

    let dest = std::fs::canonicalize(&dest).expect("the clone's folder exists");
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert_eq!(head_of(&dest), fork_head, "cloned from the fork");
    assert_eq!(
        remotes(&dest),
        [
            format!("origin {OWN_FORK} (fetch)"),
            format!("origin {OWN_FORK} (push)"),
            format!("upstream {PARENT} (fetch)"),
            format!("upstream {PARENT} (push)"),
        ]
    );
    assert!(
        dialog::<CloneDialog>(&app, cx).is_none(),
        "done: the dialog closes"
    );
    assert_eq!(requests_to(&transport, "POST", forks), 1, "forked once");
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// hubot's fork of [`PARENT`].
const HUBOT_FORK: &str = "https://github.com/hubot/Hello-World.git";

/// `exchange` with ada's fork made hubot's, sent with hubot's token: as ada (the host's
/// default) it does not match.
fn as_hubot(exchange: &str) -> String {
    let exchange = exchange
        .replace("ada/Hello-World", "hubot/Hello-World")
        .replace("\"login\":\"ada\"", "\"login\":\"hubot\"");
    let mut exchange: Value = serde_json::from_str(&exchange).unwrap();
    exchange["request"]["headers"] = json!({
        "authorization": format!("Bearer {}", crate::bound_account::BOUND_TOKEN)
    });
    exchange.to_string()
}

/// With two accounts on github.com and octocat/Hello-World bound to the second
/// (hubot, through a clone of it already in the list), Clone asks GitHub and forks as hubot:
/// the fork lands in hubot's account, which the app cannot undo, and the remote line names
/// hubot. ada stays the host's default.
#[gpui::test]
fn cloning_a_repository_bound_to_the_second_account_forks_into_that_account(
    cx: &mut TestAppContext,
) {
    let (parent, _) = hosted("parent");
    let (fork, fork_head) = hosted("fork");
    let bound = TestRepo::script("write a.txt one\ncommit first");
    bound.git(&["remote", "add", "origin", PARENT]);
    // With a repository open, git runs with that repository's home: reach both URLs there.
    for (url, bare) in [(PARENT, &parent), (HUBOT_FORK, &fork)] {
        let rewrite = format!("url.{}.insteadOf", bare.path().display());
        bound.git(&["config", "--global", &rewrite, url]);
    }
    let mut all = vec![
        viewer(),
        crate::bound_account::bound_viewer(),
        get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
    ];
    all.extend(
        recorded("forks_clone_offer")
            .iter()
            .map(|exchange| as_hubot(exchange)),
    );
    // The rest is asked of GitHub too, and served: the Inbox polls once for the host, as ada
    // (`open_app`'s quiet inbox; hubot polls nothing); the clone dialog lists the account's
    // repositories when it opens, signed in, the list not read yet (`user/repos` above); the
    // open repository's `main` tracks nothing, so the branch indicator asks nothing until
    // the clone opens on `main` and it follows that.
    all.extend(followed_main("hubot/Hello-World", &fork_head));
    let (app, transport, cx) = open_app(Some(bound), &all, None, cx);
    let env = GitEnv::hermetic(&app.dirs.home());
    for (url, bare) in [(PARENT, &parent), (HUBOT_FORK, &fork)] {
        let rewrite = format!("url.{}.insteadOf", bare.path().display());
        config_set_global(&rewrite, Some(url), &env).unwrap();
    }
    sign_in(cx);
    cx.run_until_parked();
    let session = crate::support::app_state(cx, |state, _| state.session.clone());
    let signed = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            lycoris_github::Host::new("github.com").unwrap(),
            lycoris_github::Secret::new(crate::bound_account::BOUND_TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed).unwrap();
    let hubot = lycoris_store::AccountKey::new("github.com", "hubot");
    let id = active_model(cx)
        .expect("the bound clone is open")
        .read_with(cx, |model, _| model.id);
    cx.update(|_, cx| {
        let workspace = lycoris_app::AppState::global(cx).workspace.clone();
        workspace
            .update(cx, |workspace, cx| {
                workspace.bind_account(id, Some(hubot.clone()), cx)
            })
            .detach();
    });
    cx.run_until_parked();
    let (default, chosen) = crate::support::app_state(cx, |state, cx| {
        let session = state.session.read(cx);
        let parent = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        };
        (
            session
                .account_for_host("github.com")
                .map(|account| account.key.clone()),
            session
                .account_for_repo(&parent)
                .map(|account| account.key.clone()),
        )
    });
    assert_ne!(default, Some(hubot.clone()), "ada stays the host's default");
    assert_eq!(chosen, Some(hubot), "octocat/Hello-World is hubot's");

    let dest = app.dirs.home().join("code").join("Hello-World");
    let clone = clone_form(&app, "octocat/Hello-World", &dest, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        clone.read_with(cx, |clone, _| clone.fork_remotes()),
        [
            "origin → hubot/Hello-World (your fork)",
            "upstream → octocat/Hello-World"
        ]
    );
    click("clone-fork", cx);
    cx.executor().advance_clock(FORK_POLL_INTERVAL);
    cx.run_until_parked();

    let hubot_token = format!("Bearer {}", crate::bound_account::BOUND_TOKEN);
    let forks = "https://api.github.com/repos/octocat/Hello-World/forks";
    let read = "https://api.github.com/repos/octocat/Hello-World";
    assert_eq!(
        crate::bound_account::tokens(&transport, |url| url == forks),
        std::slice::from_ref(&hubot_token),
        "one fork, as hubot"
    );
    let reads = crate::bound_account::tokens(&transport, |url| url == read);
    assert!(!reads.is_empty(), "the permissions were read");
    assert!(
        reads.iter().all(|token| *token == hubot_token),
        "every read of it went out as hubot: {reads:?}"
    );
    let stray: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| line.ends_with(read) || line.ends_with(forks))
        .collect();
    assert_eq!(
        stray,
        Vec::<String>::new(),
        "neither the read nor the fork went out as ada"
    );
    assert!(
        dest.exists(),
        "the fork is cloned; asked {:?}, clone {}",
        asked(&transport, 0),
        cx.update(|_, cx| Clones::global(cx))
            .read_with(cx, |clones, _| format!("{:?}", clones.run())),
    );
    let dest = std::fs::canonicalize(&dest).unwrap();
    assert_eq!(head_of(&dest), fork_head, "cloned from hubot's fork");
    assert_eq!(
        remotes(&dest),
        [
            format!("origin {HUBOT_FORK} (fetch)"),
            format!("origin {HUBOT_FORK} (push)"),
            format!("upstream {PARENT} (fetch)"),
            format!("upstream {PARENT} (push)"),
        ]
    );
}

/// "Clone without forking" clones the repository itself: nothing is forked and no
/// `upstream` is added.
#[gpui::test]
fn declining_the_fork_clones_the_original(cx: &mut TestAppContext) {
    let (parent, parent_head) = hosted("parent");
    let mut exchanges: Vec<String> = recorded("forks_clone_offer").into_iter().take(1).collect();
    // The clone opens on `main`, which the branch indicator then follows.
    exchanges.extend(followed_main("octocat/Hello-World", &parent_head));
    let (app, transport, cx) = signed_in_without_a_repository(exchanges, &[(PARENT, &parent)], cx);
    let dest = app.dirs.home().join("code").join("Hello-World");
    let clone = clone_form(&app, PARENT, &dest, cx);

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        clone.read_with(cx, |clone, _| clone.fork_question().is_some()),
        "the fork is offered"
    );
    assert!(!dest.exists(), "nothing is cloned before the answer");

    click("clone-original", cx);

    let dest = std::fs::canonicalize(&dest).expect("the clone's folder exists");
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert_eq!(head_of(&dest), parent_head);
    assert_eq!(
        remotes(&dest),
        [
            format!("origin {PARENT} (fetch)"),
            format!("origin {PARENT} (push)")
        ]
    );
    assert_eq!(
        requests_to(&transport, "POST", "/repos/octocat/Hello-World/forks"),
        0,
        "nothing was forked"
    );
    assert!(dialog::<CloneDialog>(&app, cx).is_none(), "it closes");
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// The question takes the keyboard when it replaces the form. Enter is not a
/// default (forking changes the account on GitHub), and Esc closes the dialog with nothing
/// forked or cloned.
#[gpui::test]
fn the_fork_question_takes_the_keyboard_and_enter_forks_nothing(cx: &mut TestAppContext) {
    let read = recorded("forks_clone_offer").into_iter().take(1).collect();
    let (app, transport, cx) = signed_in_without_a_repository(read, &[], cx);
    let dest = app.dirs.home().join("code").join("Hello-World");
    let clone = clone_form(&app, PARENT, &dest, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(clone.read_with(cx, |clone, _| clone.fork_question().is_some()));
    let before = transport.requests().len();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(asked(&transport, before), Vec::<String>::new());
    assert!(
        clone.read_with(cx, |clone, _| clone.fork_question().is_some()),
        "Enter answers nothing"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        dialog::<CloneDialog>(&app, cx).is_none(),
        "Esc reaches the question and closes the dialog"
    );
    assert_eq!(asked(&transport, before), Vec::<String>::new());
    assert!(!dest.exists());
}

/// When the one read says the account may push, the clone starts with no question
/// in between and GitHub is asked nothing more; the clone has `origin` alone.
#[gpui::test]
fn with_write_access_no_fork_is_offered_and_nothing_is_asked(cx: &mut TestAppContext) {
    let (tools, head) = hosted("tools");
    // The read, once for each of the two presses below.
    let mut reads = recorded("forks_clone_writable");
    reads.extend(recorded("forks_clone_writable"));
    // The clone opens on `main`, which the branch indicator then follows.
    reads.extend(followed_main("octo-org/tools", &head));
    let (app, transport, cx) = signed_in_without_a_repository(reads, &[(WRITABLE, &tools)], cx);
    let dest = app.dirs.home().join("code").join("tools");
    let taken = occupy(&dest);
    let clone = clone_form(&app, "octo-org/tools", &dest, cx);
    let before = transport.requests().len();

    // Enter is the only input: a question would leave the clone waiting for an answer.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        asked(&transport, before),
        ["GET /repos/octo-org/tools"],
        "asked once, and nothing more"
    );
    assert_eq!(clone.read_with(cx, |clone, _| clone.fork_question()), None);
    assert!(
        ran_into_the_folder(&clone, cx),
        "the clone started without a question"
    );

    // With the folder free, the same press clones the repository itself: the form is drawn
    // again after the failure, with the keyboard still in it.
    std::fs::remove_file(taken).unwrap();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let dest = std::fs::canonicalize(&dest).expect("the clone's folder exists");
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert_eq!(head_of(&dest), head);
    assert_eq!(
        remotes(&dest),
        [
            format!("origin {WRITABLE} (fetch)"),
            format!("origin {WRITABLE} (push)")
        ]
    );
    assert!(dialog::<CloneDialog>(&app, cx).is_none(), "it closes");
    assert_eq!(
        requests_to(&transport, "POST", "/repos/octo-org/tools/forks"),
        0
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// A repository the account owns is known to be writable without GitHub: the clone
/// starts in the same step as the press, and GitHub is asked nothing.
#[gpui::test]
fn cloning_your_own_repository_asks_github_nothing(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in_without_a_repository(Vec::new(), &[], cx);
    let dest = app.dirs.home().join("code").join("engine");
    occupy(&dest);
    let clone = clone_form(&app, "ada/engine", &dest, cx);
    let clones = cx.update(|_, cx| Clones::global(cx));
    let before = transport.requests().len();

    clone.update(cx, CloneDialog::clone_repository);
    assert!(
        clones.read_with(cx, |clones, _| clones.is_running()),
        "nothing waits for GitHub"
    );
    cx.run_until_parked();

    assert_eq!(asked(&transport, before), Vec::<String>::new());
    assert!(ran_into_the_folder(&clone, cx), "the clone was started");
}

/// A clone asked for while another runs is not started, and a notice names
/// both instead of dropping it silently; the running clone carries on.
#[gpui::test]
fn a_second_clone_while_one_runs_says_so(cx: &mut TestAppContext) {
    let (first, _) = hosted("first");
    let (second, _) = hosted("second");
    let (app, cx) = TestApp::new(cx);
    let home = app.dirs.home();
    let request = |bare: &TestRepo, name: &'static str| CloneRequest {
        name: name.into(),
        url: bare.path().to_string_lossy().into_owned(),
        dest: home.join(name),
        options: CloneOptions::default(),
    };
    let clones = cx.update(|_, cx| Clones::global(cx));
    let said = |cx: &mut VisualTestContext| -> Vec<(String, Option<String>)> {
        all_notices(cx)
            .iter()
            .map(|notice| {
                (
                    notice.title.to_string(),
                    notice.detail.as_ref().map(ToString::to_string),
                )
            })
            .collect()
    };

    clones.update(cx, |clones, cx| clones.start(request(&first, "first"), cx));
    assert_eq!(said(cx), [], "a clone that starts says nothing");
    clones.update(cx, |clones, cx| {
        clones.start(request(&second, "second"), cx);
    });

    assert_eq!(
        said(cx),
        [(
            "second wasn't cloned".to_owned(),
            Some(
                "first is still being cloned, and one clone runs at a time. Clone it again when \
                 that ends."
                    .to_owned()
            )
        )]
    );
    let running = clones.read_with(cx, |clones, _| {
        clones
            .run()
            .filter(|_| clones.is_running())
            .map(|run| run.request.name.to_string())
    });
    assert_eq!(running.as_deref(), Some("first"), "the first carries on");

    // The clone that is running, asked for again, is only named.
    clones.update(cx, |clones, cx| clones.start(request(&first, "first"), cx));
    assert_eq!(
        said(cx).last().map(|(title, _)| title.as_str()),
        Some("first is already being cloned")
    );

    cx.run_until_parked();
    assert!(home.join("first").join("README.md").exists());
    assert!(!home.join("second").exists(), "the second never started");
}
