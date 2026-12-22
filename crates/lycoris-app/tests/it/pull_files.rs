//! The pull request Files tab over the full app.
//!
//! - **From GitHub** (octocat/Hello-World #1347, not the open repository): Alt+4 lists the
//!   files of `pull_files.json` as a tree with the viewer's ticks of `pull_files_viewed.json`;
//!   a file's patch shows in the diff; `V` ticks the selected file in the same frame, moves
//!   to the next file and sends `markFileAsViewed` with exactly the documented body; a
//!   listing of GitHub's 3,000-file limit says so.
//! - **From the clone** (ada/widgets, the open repository): the files of all commits, one
//!   commit and a range are what `git diff A..B` lists (the oracle), with the same line
//!   counts; the list is drawn before any patch is read, each file shown reads its own patch
//!   once, showing it again reads nothing, and the whole pull request's diff is never built.
//! - **Commits tab**: a commit row opens its diff in the Files tab, and Ctrl+C copies the
//!   highlighted commit's full SHA (the key is bound).
//!
//! GitHub answers are lycoris-github's replay fixtures (`pull_conversation.json`,
//! `pull_commits.json`, `pull_files.json`, `pull_files_viewed.json`, each with its `source`)
//! and the `markFileAsViewed` write of
//! <https://docs.github.com/en/graphql/reference/mutations#markfileasviewed>. Nothing goes to
//! the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::pull_request_list::detail::files::{CommitRange, PullFilesView};
use lycoris_app::pull_request_list::{DetailTab, PullRequestDetail, PullRequestsScreen};
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::{DiffSource, Screen};
use lycoris_git::{DiffRequest, DiffTarget, Oid, RemoteRepo};
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{ORIGIN, get, graphql, repository, review_thread_pages};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, active_model};

const CONVERSATION: &str =
    include_str!("../../../lycoris-github/tests/fixtures/pull_conversation.json");
const COMMITS: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_commits.json");
const FILES: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_files.json");
const VIEWED: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_files_viewed.json");

const NUMBER: u64 = 1347;
const PULL: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";
/// The pull request's node id in `pull_conversation.json`.
const PULL_ID: &str = "PR_kwDOAAABmc5xyz01";

// ---------------------------------------------------------------------------------------
// Fixtures

fn hello_world() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// The exchanges of a lycoris-github fixture file, `edit` applied to each.
fn fixture(file: &str, edit: impl Fn(&mut Value)) -> Vec<String> {
    let scenario: Value = serde_json::from_str(file).unwrap();
    scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|exchange| {
            let mut exchange = exchange.clone();
            edit(&mut exchange);
            exchange.to_string()
        })
        .collect()
}

/// The REST probe of the pull request
/// (<https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request>), without a validator:
/// the conversation, the files and the marks each send one.
fn probe_pull() -> String {
    get(
        PULL,
        json!({ "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" }),
    )
}

/// What opening the Pull requests screen over ada/widgets asks for its own list, and the
/// Inbox's first poll.
fn list() -> Vec<String> {
    vec![
        get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ]
}

/// [`files_tab`] over GitHub's listing of `pull_files.json`, for other suites that only need
/// the tab drawn.
pub(crate) fn github_files_tab() -> Vec<String> {
    files_tab(fixture(FILES, |_| {}))
}

/// The conversation of #1347, then its files and marks as the Files tab reads them.
fn files_tab(listing: Vec<String>) -> Vec<String> {
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |_| {}));
    exchanges.extend(review_thread_pages());
    exchanges.push(probe_pull());
    exchanges.extend(listing);
    exchanges.push(probe_pull());
    exchanges.extend(fixture(VIEWED, |_| {}));
    exchanges
}

/// The app over ada/widgets, signed in, serving the list and `rest`.
pub(crate) fn signed_in(
    repo: TestRepo,
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(list());
    all.extend(rest);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// The app over `repo`, signed in, serving the Inbox's first poll and `rest`: for a test that
/// hosts a Files tab on its own and never shows the Pull requests screen, so its list is not
/// asked for.
pub(crate) fn signed_in_elsewhere(
    repo: TestRepo,
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(list().into_iter().take(1));
    all.extend(rest);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

// ---------------------------------------------------------------------------------------
// Helpers

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &str, cx: &mut VisualTestContext) {
    redraw(cx);
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

pub(crate) fn open(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo: hello_world(),
                number: NUMBER,
            }),
            cx,
        );
    });
    redraw(cx);
}

fn detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestDetail> {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    });
    screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("the detail is shown")
}

fn files(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullFilesView> {
    detail(app, cx).read_with(cx, |detail, _| detail.files().clone())
}

/// The `(operationName, variables, query)` of every GraphQL mutation sent, in order.
fn mutations(transport: &ReplayTransport) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| {
            body["query"].as_str().is_some_and(|query| {
                query
                    .lines()
                    .any(|line| line.trim_start().starts_with("mutation "))
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// From GitHub

#[gpui::test]
fn github_lists_the_files_as_a_tree_and_a_tick_round_trips(cx: &mut TestAppContext) {
    let mut rest = files_tab(fixture(FILES, |_| {}));
    rest.push(graphql(
        "MarkFileAsViewed",
        json!({ "pullRequestId": PULL_ID, "path": "docs/guide.md" }),
        json!({ "markFileAsViewed": { "clientMutationId": null } }),
    ));
    // The marks are read again (after the probe) once GitHub confirmed the tick, and again
    // after the untick.
    let marks = |viewed: &'static str, unviewed: &'static str| {
        fixture(VIEWED, move |exchange| {
            if let Some(nodes) = exchange
                .pointer_mut("/response/body/data/repository/pullRequest/files/nodes")
                .and_then(Value::as_array_mut)
            {
                for node in nodes {
                    if node["path"] == viewed {
                        node["viewerViewedState"] = json!("VIEWED");
                    } else if node["path"] == unviewed {
                        node["viewerViewedState"] = json!("UNVIEWED");
                    }
                }
            }
        })
    };
    rest.push(probe_pull());
    rest.extend(marks("docs/guide.md", ""));
    rest.push(graphql(
        "UnmarkFileAsViewed",
        json!({ "pullRequestId": PULL_ID, "path": "README.md" }),
        json!({ "unmarkFileAsViewed": { "clientMutationId": null } }),
    ));
    rest.push(probe_pull());
    rest.extend(marks("docs/guide.md", "README.md"));
    let (app, transport, cx) = signed_in(widgets(), rest, cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    assert_eq!(
        detail(&app, cx).read_with(cx, |detail, _| detail.tab()),
        DetailTab::Files
    );

    // Folders first, each with its counts; GitHub's ticks.
    assert!(drawn("pull-files-folder docs", cx));
    assert!(drawn("pull-files-folder src", cx));
    assert!(
        drawn("pull-files-file docs/guide.md selected", cx),
        "the first file is selected"
    );
    assert!(drawn("pull-files-file README.md viewed", cx));
    assert!(drawn("pull-files-file src/backoff.rs viewed", cx));
    assert!(drawn("pull-files-file logo.png", cx));
    assert!(drawn("pull-files-summary 4 +5 -1", cx));
    assert!(drawn("pull-files-viewed 2/4", cx));
    assert!(!drawn("pull-files-capped", cx));
    let tab = files(&app, cx);
    assert!(
        !tab.read_with(cx, |tab, _| tab.is_local()),
        "not the open repository"
    );

    // A file's patch is its diff.
    click("pull-files-file README.md viewed", cx);
    let shown = tab.read_with(cx, |tab, cx| {
        tab.diff_view(cx)
            .read(cx)
            .file()
            .map(|file| (file.new_path.clone(), file.content.clone()))
    });
    let (path, content) = shown.expect("README.md's diff is shown");
    assert_eq!(
        path.as_ref().map(ToString::to_string),
        Some("README.md".to_owned())
    );
    let lycoris_diff::Content::Text(hunks) = content else {
        panic!("a text diff");
    };
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].lines.len(), 5, "the patch's lines");

    // `V` on the dismissed guide: ticked in the same frame, and the next file selected.
    tab.update(cx, |tab, cx| tab.select("docs/guide.md", cx));
    cx.update(|_, cx| {
        tab.update(cx, PullFilesView::toggle_selected_viewed);
        let tab = tab.read(cx);
        assert!(
            tab.is_viewed("docs/guide.md", cx),
            "ticked before any answer"
        );
        assert_eq!(
            tab.selected(),
            Some("src/backoff.rs"),
            "moved to the next file"
        );
    });
    redraw(cx);
    let document = include_str!("../../../lycoris-github/src/graphql/mark_file_viewed.graphql");
    assert_eq!(
        mutations(&transport),
        [json!({
            "query": document,
            "operationName": "MarkFileAsViewed",
            "variables": { "pullRequestId": PULL_ID, "path": "docs/guide.md" },
        })]
    );
    assert!(
        drawn("pull-files-file docs/guide.md viewed", cx),
        "kept after the refetch"
    );
    assert!(drawn("pull-files-viewed 3/4", cx));

    // Unticking README.md: unticked in the same frame, sent as `unmarkFileAsViewed`, and the
    // selection stays.
    tab.update(cx, |tab, cx| tab.select("README.md", cx));
    cx.update(|_, cx| {
        tab.update(cx, PullFilesView::toggle_selected_viewed);
        let tab = tab.read(cx);
        assert!(
            !tab.is_viewed("README.md", cx),
            "unticked before any answer"
        );
        assert_eq!(tab.selected(), Some("README.md"), "an untick stays put");
    });
    redraw(cx);
    let unmark = include_str!("../../../lycoris-github/src/graphql/unmark_file_viewed.graphql");
    assert_eq!(
        mutations(&transport)[1..],
        [json!({
            "query": unmark,
            "operationName": "UnmarkFileAsViewed",
            "variables": { "pullRequestId": PULL_ID, "path": "README.md" },
        })]
    );
    assert!(
        drawn("pull-files-file README.md selected", cx),
        "unticked after the refetch"
    );
    assert!(drawn("pull-files-viewed 2/4", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn the_key_v_ticks_the_selected_file(cx: &mut TestAppContext) {
    let mut rest = files_tab(fixture(FILES, |_| {}));
    rest.push(graphql(
        "MarkFileAsViewed",
        json!({ "pullRequestId": PULL_ID, "path": "docs/guide.md" }),
        json!({ "markFileAsViewed": { "clientMutationId": null } }),
    ));
    // The confirmed mark reads the marks again, the probe beside them.
    rest.push(probe_pull());
    rest.extend(fixture(VIEWED, |_| {}));
    let (app, _transport, cx) = signed_in(widgets(), rest, cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    click("pull-files-file docs/guide.md selected", cx);
    cx.simulate_keystrokes("v");
    let tab = files(&app, cx);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.selected().map(str::to_owned)),
        Some("src/backoff.rs".to_owned()),
        "V moves to the next file"
    );
}

/// "Since your last review" comes from the timeline: the viewer's (ada's)
/// submitted review on an earlier commit offers it in the picker, starting at that commit;
/// someone else's review offers nothing.
#[gpui::test]
fn the_viewers_last_review_offers_since_in_the_picker(cx: &mut TestAppContext) {
    // The fixture's review is mkovac's: nothing to offer ada.
    let (_app, transport, cx) = signed_in(widgets(), files_tab(fixture(FILES, |_| {})), cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    click("pull-files-commits", cx);
    assert!(drawn("pull-files-pick-all picked", cx));
    assert!(!drawn("pull-files-pick-since", cx), "not ada's review");
    assert!(
        transport.unmatched().is_empty(),
        "{:?}",
        transport.unmatched()
    );
}

/// The same pull request with its review by ada, the signed-in viewer.
#[gpui::test]
fn the_viewers_own_review_offers_since_in_the_picker(cx: &mut TestAppContext) {
    let reviewed = "7638417db6d59f3c431d3e1f261cc637155684cd";
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, |exchange| {
        let Some(nodes) = exchange
            .pointer_mut("/response/body/data/repository/pullRequest/timelineItems/nodes")
            .and_then(Value::as_array_mut)
        else {
            return;
        };
        for node in nodes {
            if node["__typename"] == "PullRequestReview" {
                assert_eq!(node["reviewCommit"]["oid"], reviewed);
                node["author"]["login"] = json!("ada");
            }
        }
    }));
    rest.extend(review_thread_pages());
    rest.push(probe_pull());
    rest.extend(fixture(FILES, |_| {}));
    rest.push(probe_pull());
    rest.extend(fixture(VIEWED, |_| {}));
    let (app, transport, cx) = signed_in(widgets(), rest, cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    click("pull-files-commits", cx);
    click("pull-files-pick-since", cx);
    assert_eq!(
        files(&app, cx).read_with(cx, |tab, _| tab.range().clone()),
        CommitRange::Since(reviewed.to_owned()),
        "the range starts at the commit ada reviewed"
    );
    assert!(
        transport.unmatched().is_empty(),
        "{:?}",
        transport.unmatched()
    );
}

/// GitHub's listing of exactly its limit: 30 full pages.
fn capped_listing() -> Vec<String> {
    let url = |page: usize| {
        if page == 1 {
            format!("{PULL}/files?per_page=100")
        } else {
            format!(
                "https://api.github.com/repositories/1296269/pulls/1347/files?per_page=100&page={page}"
            )
        }
    };
    (1..=lycoris_github::MAX_FILE_PAGES)
        .map(|page| {
            let files: Vec<Value> = (0..100)
                .map(|index| {
                    json!({
                        "filename": format!("src/file_{page:02}_{index:03}.rs"),
                        "status": "added", "additions": 1, "deletions": 0,
                        "patch": "@@ -0,0 +1 @@\n+x"
                    })
                })
                .collect();
            let mut request = json!({ "method": "GET" });
            request["url"] = json!(url(page));
            let mut exchange = json!({ "response": { "status": 200 } });
            exchange["request"] = request;
            exchange["response"]["headers"] =
                json!({ "link": format!("<{}>; rel=\"next\"", url(page + 1)) });
            exchange["response"]["body"] = json!(files);
            exchange.to_string()
        })
        .collect()
}

#[gpui::test]
fn a_listing_cut_at_three_thousand_files_says_so(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(widgets(), files_tab(capped_listing()), cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    assert!(drawn("pull-files-summary 3000 +3000 -0", cx));
    assert!(drawn("pull-files-capped", cx));
}

// ---------------------------------------------------------------------------------------
// From the clone

/// ada/widgets with `main` pushed (its remote-tracking ref) and `feature` four commits
/// ahead: a new file, an edit, a folder and a removal.
fn clone_with_feature() -> TestRepo {
    let repo = TestRepo::script(
        "write a.txt one
         write gone.txt bye
         commit First
         switch -c feature
         write b.txt two
         commit Add b
         write a.txt one\\nmore\\nlines
         commit Grow a
         write lib/c.rs fn c() {}
         commit Add lib
         rm gone.txt
         commit Drop gone",
    );
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "main"]);
    repo
}

/// `git diff --numstat A..B` (or `A^!` for one commit): each file's path and counts, by path.
fn oracle(repo: &TestRepo, range: &str) -> Vec<(String, u64, u64)> {
    let mut files: Vec<(String, u64, u64)> = repo
        .git(&["diff", "--numstat", "--no-renames", range])
        .lines()
        .map(|line| {
            let mut parts = line.split('\t');
            let added = parts.next().unwrap().parse().unwrap();
            let removed = parts.next().unwrap().parse().unwrap();
            (parts.next().unwrap().to_owned(), added, removed)
        })
        .collect();
    files.sort();
    files
}

fn listed(tab: &Entity<PullFilesView>, cx: &mut VisualTestContext) -> Vec<(String, u64, u64)> {
    let mut files: Vec<(String, u64, u64)> = tab.read_with(cx, |tab, _| {
        tab.entries()
            .iter()
            .map(|entry| (entry.path.clone(), entry.additions, entry.deletions))
            .collect()
    });
    files.sort();
    files
}

/// What the files and marks scopes ask GitHub for ada/widgets #7: no files, no marks. The
/// clone's diff replaces GitHub's listing.
pub(crate) fn clone_github() -> Vec<String> {
    let pull = "https://api.github.com/repos/ada/widgets/pulls/7";
    vec![
        get(pull, json!({ "number": 7 })),
        get(pull, json!({ "number": 7 })),
        get(&format!("{pull}/files?per_page=100"), json!([])),
        graphql(
            "ViewedFiles",
            json!({ "number": 7 }),
            json!({ "repository": { "pullRequest": { "files": {
                "pageInfo": { "endCursor": null, "hasNextPage": false }, "nodes": [] } } } }),
        ),
    ]
}

/// The Files tab of ada/widgets #7 hosted on its own, its head `feature`, compared (as
/// GitHub's `baseRefOid` says) with `main`'s tip.
fn clone_tab(repo: &TestRepo, cx: &mut VisualTestContext) -> Entity<PullFilesView> {
    let head = repo.rev_parse("feature");
    let base = repo.rev_parse("main");
    let widgets = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    let tab = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut tab = PullFilesView::for_pull(widgets, 7, CommitRange::All, window, cx);
            tab.set_head("PR_7", &head, "main", &base, 4, cx);
            tab.set_shown(true, cx);
            tab
        })
    });
    cx.run_until_parked();
    tab
}

#[gpui::test]
fn the_clone_lists_what_git_diff_lists_for_all_one_and_a_range_of_commits(cx: &mut TestAppContext) {
    let repo = clone_with_feature();
    let commits: Vec<String> = repo
        .git(&["rev-list", "--reverse", "main..feature"])
        .lines()
        .map(str::to_owned)
        .collect();
    let oracle_all = oracle(&repo, "main...feature");
    let oracle_one = oracle(&repo, &format!("{}^!", commits[1]));
    let oracle_range = oracle(&repo, &format!("{}^..{}", commits[1], commits[2]));
    let rest = clone_github();
    let (app, _transport, cx) = signed_in_elsewhere(repo, rest, cx);
    let tab = clone_tab(app.repo(), cx);
    assert!(
        tab.read_with(cx, |tab, _| tab.is_local()),
        "the clone's diff"
    );
    assert_eq!(listed(&tab, cx), oracle_all, "all commits: main...feature");

    tab.update(cx, |tab, cx| {
        tab.set_range(CommitRange::One(commits[1].clone()), cx);
    });
    cx.run_until_parked();
    assert_eq!(listed(&tab, cx), oracle_one, "one commit");

    tab.update(cx, |tab, cx| {
        tab.set_range(
            CommitRange::Range {
                first: commits[1].clone(),
                last: commits[2].clone(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(listed(&tab, cx), oracle_range, "a range");

    tab.update(cx, |tab, cx| tab.set_range(CommitRange::All, cx));
    cx.run_until_parked();
    assert_eq!(listed(&tab, cx), oracle_all, "all commits again");
}

/// The branch merged newer base commits, and the clone's `origin/main` is from before them:
/// "All commits" still lists what GitHub lists (the head against its merge base with GitHub's
/// base commit), not the merged-in base commits too.
#[gpui::test]
fn all_commits_list_what_github_lists_when_the_branch_merged_a_base_the_clone_has_not_fetched(
    cx: &mut TestAppContext,
) {
    let repo = clone_with_feature();
    let stale = repo.rev_parse("main");
    repo.git(&["switch", "-q", "main"]);
    repo.write("m.txt", "from main\n");
    repo.git(&["add", "m.txt"]);
    repo.git(&["commit", "-q", "-m", "Main moves on"]);
    repo.git(&["switch", "-q", "feature"]);
    repo.git(&["merge", "-q", "--no-edit", "main"]);
    assert_eq!(repo.rev_parse("refs/remotes/origin/main"), stale);
    let github = oracle(&repo, "main...feature");
    assert!(
        oracle(&repo, "origin/main...feature")
            .iter()
            .any(|(path, ..)| path == "m.txt"),
        "against the stale ref the base's own file would be listed"
    );
    assert!(github.iter().all(|(path, ..)| path != "m.txt"));

    let (app, _transport, cx) = signed_in_elsewhere(repo, clone_github(), cx);
    let tab = clone_tab(app.repo(), cx);
    assert!(
        tab.read_with(cx, |tab, _| tab.is_local()),
        "the clone's diff"
    );
    assert_eq!(listed(&tab, cx), github, "GitHub's files: main...feature");
}

/// Counts the engine's patch reads (`Repository::diff`, by its tracing span) made on this
/// thread while it lives: the test executor runs the app's background work here.
struct PatchReads {
    count: Arc<AtomicUsize>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl PatchReads {
    fn start() -> PatchReads {
        use tracing_subscriber::layer::SubscriberExt as _;

        let count = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CountPatches(Arc::clone(&count)));
        PatchReads {
            count,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

struct CountPatches(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountPatches {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let metadata = attrs.metadata();
        if metadata.name() == "diff" && metadata.target() == "lycoris_git::diff" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// The listed files: each one's path and its old path (a rename's).
fn listed_paths(
    tab: &Entity<PullFilesView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, Option<String>)> {
    tab.read_with(cx, |tab, _| {
        tab.entries()
            .iter()
            .map(|entry| (entry.path.clone(), entry.previous_path.clone()))
            .collect()
    })
}

/// Whether the model's diff cache holds `request` (a cache hit answers at once). A miss
/// starts a read, dropped at once, before it runs.
fn cached(request: DiffRequest, cx: &mut VisualTestContext) -> bool {
    let model = active_model(cx).expect("ada/widgets is open");
    model.update(cx, |model, cx| model.diff(request, cx).is_ready())
}

/// The request the diff pane makes for one listed file of `target`: its paths alone.
fn file_request(target: DiffTarget, (path, old): &(String, Option<String>)) -> DiffRequest {
    DiffRequest::new(target).paths(old.iter().chain([path]).map(String::as_str))
}

fn range_target(from: &str, to: &str) -> DiffTarget {
    DiffTarget::Range {
        from: from.parse::<Oid>().unwrap(),
        to: to.parse::<Oid>().unwrap(),
    }
}

/// The clone's list is drawn before any patch is read (it comes from
/// `git diff --name-status`, so its first frame does not grow with the pull request), only
/// the shown file's patch is read, and the whole pull request's diff is never built.
#[gpui::test]
fn the_clone_draws_its_list_before_any_patch_and_never_reads_the_whole_diff(
    cx: &mut TestAppContext,
) {
    let repo = clone_with_feature();
    let oracle_all = oracle(&repo, "main...feature");
    let (app, _transport, cx) = signed_in_elsewhere(repo, clone_github(), cx);
    let repo = app.repo();
    let (base, head) = (repo.rev_parse("main"), repo.rev_parse("feature"));
    let widgets = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    let reads = PatchReads::start();
    let tab = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut tab = PullFilesView::for_pull(widgets, 7, CommitRange::All, window, cx);
            tab.set_head("PR_7", &head, "main", &base, 4, cx);
            tab.set_shown(true, cx);
            tab
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !tab.read_with(cx, |tab, _| tab.is_local() && !tab.entries().is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the clone's list came"
        );
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    assert_eq!(
        reads.count(),
        0,
        "the list is drawn before any patch is read"
    );

    cx.run_until_parked();
    assert_eq!(
        listed(&tab, cx),
        oracle_all,
        "the counts came after the list"
    );
    assert_eq!(reads.count(), 1, "the first file's patch, and nothing else");
    let shown = tab
        .read_with(cx, |tab, _| tab.selected().map(str::to_owned))
        .expect("the first file is selected");
    let first = listed_paths(&tab, cx)
        .into_iter()
        .find(|(path, _)| *path == shown)
        .unwrap();
    assert!(
        cached(file_request(range_target(&base, &head), &first), cx),
        "the shown file was read alone"
    );
    assert!(
        !cached(DiffRequest::new(range_target(&base, &head)), cx),
        "the whole pull request's diff was never read"
    );
}

/// Each file shown reads its own patch, once; showing it again, or after picking other
/// commits and coming back, reads nothing.
#[gpui::test]
fn each_file_shown_reads_its_patch_once_and_showing_it_again_reads_nothing(
    cx: &mut TestAppContext,
) {
    let repo = clone_with_feature();
    let commits: Vec<String> = repo
        .git(&["rev-list", "--reverse", "main..feature"])
        .lines()
        .map(str::to_owned)
        .collect();
    let (app, _transport, cx) = signed_in_elsewhere(repo, clone_github(), cx);
    let repo = app.repo();
    let (base, head) = (repo.rev_parse("main"), repo.rev_parse("feature"));
    let reads = PatchReads::start();
    let tab = clone_tab(repo, cx);
    assert_eq!(reads.count(), 1, "the first file shown, read once");

    // Shows every file in list order, checking that each was read on its own the first time
    // (and not before), and that a file shown before reads nothing.
    let visit = |target: DiffTarget,
                 source: DiffSource,
                 shown: &mut std::collections::HashSet<String>,
                 cx: &mut VisualTestContext| {
        let files = listed_paths(&tab, cx);
        assert_ne!(files.len(), 0);
        for file in &files {
            let before = reads.count();
            let again = shown.contains(&file.0);
            assert_eq!(
                cached(file_request(target.clone(), file), cx),
                again,
                "{}: read before it was shown only if it was shown",
                file.0
            );
            tab.update(cx, |tab, cx| tab.select(&file.0, cx));
            cx.run_until_parked();
            assert_eq!(
                reads.count(),
                before + usize::from(!again),
                "{}: one read the first time, none after",
                file.0
            );
            let (pane_source, pane_path) = tab.read_with(cx, |tab, cx| {
                let view = tab.diff_view(cx);
                let path = view.read(cx).file().and_then(|diff| diff.new_path.clone());
                (tab.diff_file(cx).map(|file| file.source), path)
            });
            assert_eq!(pane_source.as_ref(), Some(&source), "{}", file.0);
            if let Some(path) = pane_path {
                assert_eq!(path, file.0.as_str(), "the pane shows the file picked");
            }
            shown.insert(file.0.clone());
        }
    };
    let all = (
        range_target(&base, &head),
        DiffSource::Range {
            from: base.parse().unwrap(),
            to: head.parse().unwrap(),
        },
    );
    let mut shown_all = std::collections::HashSet::new();
    shown_all.extend(tab.read_with(cx, |tab, _| tab.selected().map(str::to_owned)));
    visit(all.0.clone(), all.1.clone(), &mut shown_all, cx);
    let read_once = reads.count();
    assert_eq!(read_once, shown_all.len(), "one read per file");
    visit(all.0.clone(), all.1.clone(), &mut shown_all, cx);
    assert_eq!(reads.count(), read_once, "showing them again read nothing");

    // One commit: its parent to it, one read per file shown.
    let parent = repo.rev_parse(&format!("{}^", commits[0]));
    tab.update(cx, |tab, cx| {
        tab.set_range(CommitRange::One(commits[0].clone()), cx);
    });
    cx.run_until_parked();
    let mut shown_one = std::collections::HashSet::new();
    shown_one.extend(tab.read_with(cx, |tab, _| tab.selected().map(str::to_owned)));
    let before_one = reads.count();
    visit(
        range_target(&parent, &commits[0]),
        DiffSource::Range {
            from: parent.parse().unwrap(),
            to: commits[0].parse().unwrap(),
        },
        &mut shown_one,
        cx,
    );
    assert!(reads.count() <= before_one + shown_one.len());

    // Back to all commits: listed with its counts as soon as the clone answers (the counted
    // list is kept), and every file is still in the cache.
    let oracle_all = oracle(repo, "main...feature");
    tab.update(cx, |tab, cx| tab.set_range(CommitRange::All, cx));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !tab.read_with(cx, |tab, _| tab.is_local() && !tab.entries().is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the clone's list came"
        );
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    assert_eq!(
        listed(&tab, cx),
        oracle_all,
        "commits shown before come back with their counts at once"
    );
    cx.run_until_parked();
    let back = reads.count();
    visit(all.0, all.1, &mut shown_all, cx);
    assert_eq!(reads.count(), back, "coming back read nothing");
}

// ---------------------------------------------------------------------------------------
// The Commits tab

#[gpui::test]
fn a_commit_row_opens_its_diff_here_and_ctrl_c_copies_its_sha(cx: &mut TestAppContext) {
    // The conversation (with its threads) and, once Enter shows it, the Files tab's reads.
    let mut rest = files_tab(fixture(FILES, |_| {}));
    rest.extend(fixture(COMMITS, |_| {}));
    let (app, _transport, cx) = signed_in(widgets(), rest, cx);
    open(cx);
    cx.simulate_keystrokes("alt-2");
    redraw(cx);
    // The first commit, by keyboard: Down highlights it, Ctrl+C copies its full id.
    click("pull-commits", cx);
    cx.simulate_keystrokes("down");
    redraw(cx);
    assert!(drawn("pull-commit-0 highlighted", cx));
    cx.simulate_keystrokes("ctrl-c");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    let first: Value = serde_json::from_str(COMMITS).unwrap();
    let oid = first
        .pointer(
            "/exchanges/0/response/body/data/repository/pullRequest/commits/nodes/0/commit/oid",
        )
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    assert_eq!(copied.as_deref(), Some(oid.as_str()), "the full SHA");
    assert_eq!(oid.len(), 40);

    // Enter opens it in the Files tab, picked there.
    cx.simulate_keystrokes("enter");
    redraw(cx);
    let detail = detail(&app, cx);
    assert_eq!(
        detail.read_with(cx, |detail, _| detail.tab()),
        DetailTab::Files
    );
    let range = files(&app, cx).read_with(cx, |tab, _| tab.range().clone());
    assert_eq!(range, CommitRange::One(oid));
}

#[test]
fn ctrl_c_on_a_commit_row_is_bound() {
    let binding =
        "keys = \"ctrl-c\"\naction = \"pull_requests::CopySha\"\ncontext = \"PullCommits\"";
    assert!(
        lycoris_assets::default_keymap().contains(binding),
        "Ctrl+C copies the SHA in the Commits tab"
    );
}

// ---------------------------------------------------------------------------------------
// Speed

/// How many times the listing's first page went to GitHub.
fn listing_reads(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/repos/octocat/Hello-World/pulls/1347/files")
        .count()
}

/// A pull request read before: a new Files tab has its rows and ticks from the cache before
/// it is first shown, so the frame that shows it lists them, and GitHub is not asked again.
#[gpui::test]
fn a_cached_listing_is_ready_before_the_tab_is_shown(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(widgets(), files_tab(fixture(FILES, |_| {})), cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    assert!(drawn("pull-files-file README.md viewed", cx));
    assert_eq!(listing_reads(&transport), 1);

    let fresh = cx.update(|window, cx| {
        cx.new(|cx| PullFilesView::for_pull(hello_world(), NUMBER, CommitRange::All, window, cx))
    });
    cx.run_until_parked();
    fresh.read_with(cx, |tab, cx| {
        assert_eq!(tab.entries().len(), 4, "the cached listing");
        assert!(!tab.rows().is_empty(), "its rows are built");
        assert!(tab.is_viewed("README.md", cx), "the cached ticks");
    });
    assert_eq!(
        listing_reads(&transport),
        1,
        "nothing asked before it is shown"
    );
}

// ---------------------------------------------------------------------------------------
// Review threads in the diff

/// hubot's thread, moved to line 2 of `src/backoff.rs` so the file's three-line patch shows
/// it; the viewer replied in it.
const BACKOFF_THREAD: &str = "thread-PRRT_kwDOAAABmc000001";
/// The resolved thread on the old side of README.md, line 3 (context in the patch).
const README_THREAD: &str = "thread-PRRT_kwDOAAABmc000003";

/// `files_tab` with hubot's thread on line 2 of `src/backoff.rs`.
fn files_tab_with_threads() -> Vec<String> {
    let threads: Vec<String> = review_thread_pages()
        .into_iter()
        .map(|page| {
            let mut page: Value = serde_json::from_str(&page).unwrap();
            if let Some(nodes) = page
                .pointer_mut("/response/body/data/repository/pullRequest/reviewThreads/nodes")
                .and_then(Value::as_array_mut)
            {
                for node in nodes {
                    if node["id"] == "PRRT_kwDOAAABmc000001" {
                        node["line"] = json!(2);
                        node["originalLine"] = json!(2);
                    }
                }
            }
            page.to_string()
        })
        .collect();
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |_| {}));
    exchanges.extend(threads);
    exchanges.push(probe_pull());
    exchanges.extend(fixture(FILES, |_| {}));
    exchanges.push(probe_pull());
    exchanges.extend(fixture(VIEWED, |_| {}));
    exchanges
}

/// Each file's threads are drawn under their lines as rows of the diff, and the filter bar
/// in the toolbar (one filter with the conversation's) hides the ones it excludes.
#[gpui::test]
fn review_threads_sit_under_their_lines_and_the_toolbar_filters_hide_them(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(widgets(), files_tab_with_threads(), cx);
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    assert!(
        drawn("pull-files-threads-unresolved", cx),
        "the bar is in the toolbar"
    );

    click("pull-files-file README.md viewed", cx);
    assert!(
        drawn(README_THREAD, cx),
        "the resolved thread under old line 3"
    );
    let tab = files(&app, cx);
    let placed = |cx: &mut VisualTestContext| {
        tab.read_with(cx, |tab, cx| {
            let view = tab.diff_view(cx);
            let view = view.read(cx);
            (view.annotations().len(), view.unplaced_annotations().len())
        })
    };
    assert_eq!(
        placed(cx),
        (1, 0),
        "one annotation, on a line the diff shows"
    );

    click("pull-files-threads-unresolved", cx);
    assert!(!drawn(README_THREAD, cx), "resolved, so hidden");
    assert_eq!(placed(cx), (0, 0));
    let detail = detail(&app, cx);
    assert!(
        detail.read_with(cx, |detail, cx| detail
            .threads()
            .read(cx)
            .filter()
            .unresolved),
        "the conversation's threads follow the same filter"
    );
    click("pull-files-threads-unresolved", cx);
    assert!(drawn(README_THREAD, cx), "shown again");

    click("pull-files-file src/backoff.rs viewed", cx);
    assert!(drawn(BACKOFF_THREAD, cx), "hubot's thread under new line 2");
    assert!(
        !drawn(README_THREAD, cx),
        "another file's thread is not drawn here"
    );
    click("pull-files-threads-outdated", cx);
    assert!(!drawn(BACKOFF_THREAD, cx), "not outdated, so hidden");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
