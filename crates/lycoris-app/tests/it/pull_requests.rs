//! Pull requests and CI: the title-bar indicator, the create dialog (push first, request
//! bodies, the toast, the indicator updating at once, Enter and Esc in the reviewer field),
//! the Changes tab against git's own `base...head`, and "Re-run failed" in the checks
//! popover.
//!
//! GitHub answers come from hand-written replay fixtures. The repository's `origin` names
//! `https://github.com/ada/widgets.git`; pushes reach a local bare repository through
//! `url.<bare>.pushInsteadOf`, so nothing goes to the network.

use std::sync::Arc;

use gpui::{
    Entity, Focusable as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput,
    TestAppContext, VisualTestContext,
};
use lycoris_app::pull_requests::{CreatePullRequestDialog, Preview, Tab};
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::operations::{all_notices, dialog, last_toast};
use crate::pull_request_detail::{Gate, gated_in};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

pub(crate) const ORIGIN: &str = "https://github.com/ada/widgets.git";
pub(crate) const PULLS: &str = "https://api.github.com/repos/ada/widgets/pulls?head=ada%3Afeature&state=all&sort=updated&direction=desc&per_page=10";
const PULL_URL: &str = "https://github.com/ada/widgets/pull/12";
/// The head commit the pull request fixtures report (GitHub's, not the local one).
pub(crate) const PR_HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// A repository with `main` (pushed) and `feature` one commit ahead, published when
/// `publish` is set, and the bare repository its pushes land in.
pub(crate) fn fixture(publish: bool) -> (TestRepo, TestRepo) {
    let bare = TestRepo::new_bare();
    let repo = TestRepo::script(
        "write a.txt one
         commit First
         switch -c feature
         write b.txt two
         commit Add the widget\\n\\nIt spins.",
    );
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let rewrite = format!("url.{}.pushInsteadOf", bare.path().display());
    repo.git(&["config", &rewrite, ORIGIN]);
    repo.git(&["push", "-q", "origin", "main"]);
    if publish {
        repo.git(&["push", "-q", "-u", "origin", "feature"]);
    }
    (repo, bare)
}

pub(crate) fn exchange(request: Value, status: u16, body: Value) -> String {
    let mut exchange = json!({ "response": { "status": status } });
    exchange["request"] = request;
    exchange["response"]["body"] = body;
    exchange.to_string()
}

pub(crate) fn get(url: &str, body: Value) -> String {
    exchange(json!({ "method": "GET", "url": url }), 200, body)
}

/// The commit statuses of the commit at REST URL `commit`
/// (`…/repos/{owner}/{repo}/commits/{sha}`), as a commit's checks read them beside its check
/// runs: `statuses` in GitHub's combined status.
pub(crate) fn commit_statuses(commit: &str, statuses: Value) -> String {
    let mut combined = json!({ "state": "pending" });
    combined["statuses"] = statuses;
    get(&format!("{commit}/status?per_page=100"), combined)
}

/// The rules of `branch` in `ada/widgets` (read once when the branch is followed):
/// none.
pub(crate) fn no_rules(branch: &str) -> String {
    get(
        &format!("https://api.github.com/repos/ada/widgets/rules/branches/{branch}?per_page=100"),
        json!([]),
    )
}

pub(crate) fn pull(number: u64, draft: bool) -> Value {
    json!({
        "number": number,
        "title": "Add the widget",
        "state": "open",
        "draft": draft,
        "html_url": format!("https://github.com/ada/widgets/pull/{number}"),
        "user": { "login": "ada" },
        "base": { "ref": "main" },
        "head": {
            "ref": "feature",
            "sha": PR_HEAD,
            "repo": { "name": "widgets", "owner": { "login": "ada" } }
        },
        "updated_at": "2026-12-03T10:00:00Z",
        "merged_at": null,
    })
}

pub(crate) fn check_run(name: &str, conclusion: &str, run: u64) -> Value {
    json!({
        "name": name,
        "status": "completed",
        "conclusion": conclusion,
        "started_at": "2026-12-03T10:00:00Z",
        "completed_at": "2026-12-03T10:01:12Z",
        "details_url": format!("https://github.com/ada/widgets/actions/runs/{run}/job/1"),
        "html_url": null,
        "app": { "slug": "github-actions" }
    })
}

/// The rollup of [`PR_HEAD`]: `runs` as check runs, no commit statuses.
pub(crate) fn checks(runs: Vec<Value>) -> Vec<String> {
    let base = format!("https://api.github.com/repos/ada/widgets/commits/{PR_HEAD}");
    let mut check_runs = json!({ "total_count": runs.len() });
    check_runs["check_runs"] = Value::Array(runs);
    vec![
        get(&format!("{base}/check-runs?per_page=100"), check_runs),
        get(
            &format!("{base}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
    ]
}

pub(crate) fn graphql(operation: &str, variables: Value, data: Value) -> String {
    let mut request = json!({
        "method": "POST",
        "url": "https://api.github.com/graphql",
        "body": { "operationName": operation }
    });
    request["body"]["variables"] = variables;
    let mut body = json!({});
    body["data"] = data;
    exchange(request, 200, body)
}

/// The two `ReviewThreads` pages of octocat/Hello-World#1347 (lycoris-github's
/// `review_threads.json`, with its docs `source`): the pull request detail reads them after
/// each complete conversation read that shows a review with inline comments.
pub(crate) fn review_thread_pages() -> Vec<String> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/review_threads.json"
    ))
    .unwrap();
    fixture["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect()
}

pub(crate) fn no_collaborators() -> String {
    graphql(
        "AssignableUsers",
        json!({ "owner": "ada", "name": "widgets", "search": "" }),
        json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    )
}

pub(crate) fn no_templates() -> String {
    graphql(
        "PullTemplates",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({ "repository": { "pullRequestTemplates": [] } }),
    )
}

pub(crate) fn repository() -> String {
    get(
        "https://api.github.com/repos/ada/widgets",
        json!({
            "id": 7, "node_id": "R_7", "name": "widgets", "owner": { "login": "ada" },
            "full_name": "ada/widgets",
            "private": false, "fork": false, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/ada/widgets",
            "clone_url": ORIGIN, "ssh_url": "git@github.com:ada/widgets.git", "parent": null,
            "permissions": { "admin": true, "push": true, "pull": true }
        }),
    )
}

/// Opens the app over `repo`, signed in, serving `exchanges` after the sign-in.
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

fn followed_pull(cx: &mut VisualTestContext) -> Option<u64> {
    app_state(cx, |state, cx| {
        state
            .sync
            .read(cx)
            .branch()
            .pull
            .as_ref()
            .map(|pull| pull.number)
    })
}

fn requests_to(transport: &ReplayTransport, path: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str().contains(path))
        .count()
}

#[gpui::test]
fn the_indicator_shows_the_open_pull_request_and_opens_it(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let mut exchanges = vec![get(PULLS, json!([pull(12, false)])), no_rules("feature")];
    exchanges.extend(checks(vec![check_run("build", "success", 41)]));
    let (_app, transport, cx) = signed_in(repo, exchanges, cx);

    assert_eq!(followed_pull(cx), Some(12));
    let number = cx
        .debug_bounds("pull-request-number")
        .expect("the indicator shows the pull request");
    assert!(cx.debug_bounds("pull-request-checks").is_some());
    // Record what the click asks for in place of the detail opening (its own tests are in
    // `pull_request_detail`).
    let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.on_action(
            move |action: &lycoris_app::pull_requests::OpenPullRequest, _| {
                sink.borrow_mut().push((
                    action.repo.owner.clone(),
                    action.repo.name.clone(),
                    action.number,
                ));
            },
        );
    });
    cx.simulate_click(number.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        *opened.borrow(),
        [("ada".to_owned(), "widgets".to_owned(), 12)],
        "the click opens the detail of {PULL_URL}"
    );
    assert_eq!(cx.opened_url(), None, "not the browser");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn an_unpublished_branch_shows_nothing_and_asks_nothing(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    let (_app, transport, cx) = signed_in(repo, Vec::new(), cx);

    assert!(app_state(cx, |state, cx| state
        .sync
        .read(cx)
        .target()
        .is_none()));
    assert!(cx.debug_bounds("pull-request-number").is_none());
    assert!(cx.debug_bounds("pull-request-create").is_none());
    assert_eq!(requests_to(&transport, "/pulls"), 0);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_published_branch_without_a_pull_request_offers_to_create_one(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    // No pull request: the pushed commit's checks are asked for instead.
    let pushed = repo.rev_parse("feature");
    let base = format!("https://api.github.com/repos/ada/widgets/commits/{pushed}");
    let exchanges = vec![
        get(PULLS, json!([])),
        get(
            &format!("{base}/check-runs?per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{base}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules("feature"),
    ];
    let (_app, transport, cx) = signed_in(repo, exchanges, cx);
    assert!(cx.debug_bounds("pull-request-create").is_some());
    assert!(
        cx.debug_bounds("pull-request-checks").is_none(),
        "no checks, no dot"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// POST requests sent to `url`.
fn posts_to(transport: &ReplayTransport, url: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.method() == "POST" && request.url().as_str() == url)
        .count()
}

#[gpui::test]
fn enter_in_the_reviewer_field_adds_the_reviewer_and_esc_clears_it(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let people = |search: &str, nodes: Value| {
        graphql(
            "AssignableUsers",
            json!({ "owner": "ada", "name": "widgets", "search": search }),
            json!({ "repository": { "assignableUsers": { "nodes": nodes } } }),
        )
    };
    let monalisa = json!({ "login": "monalisa", "databaseId": 2, "name": "Mona Lisa",
                           "avatarUrl": "https://avatars.example.com/u/2" });
    let octocat = json!({ "login": "octocat", "databaseId": 583_231, "name": "",
                          "avatarUrl": "https://avatars.example.com/u/583231" });
    // The published `feature` is followed: no pull request yet, its tip (the fixture's
    // "Add the widget" commit; the test repository pins dates and identities) has no checks,
    // and the branch has no rules.
    let tip =
        "https://api.github.com/repos/ada/widgets/commits/3247ed3c8f2067c8215aaf483319e25e1b3b9a69";
    let mut exchanges = vec![
        get(PULLS, json!([])),
        get(
            &format!("{tip}/check-runs?per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{tip}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules("feature"),
        repository(),
        no_templates(),
        people("", json!([octocat, monalisa])),
        people("m", json!([monalisa])),
        people("o", json!([octocat])),
    ];
    // Enter in the empty field submits: the pull request (its title and body from the one
    // commit), monalisa asked to review it, then the branch shows its new pull request at
    // once, asking only for its head's checks (`SyncService::pull_created`: no list re-read).
    exchanges.push(exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/repos/ada/widgets/pulls",
            "body": {
                "title": "Add the widget",
                "head": "feature",
                "base": "main",
                "body": "It spins.",
                "draft": false,
                "maintainer_can_modify": true
            }
        }),
        201,
        pull(12, false),
    ));
    exchanges.push(exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/repos/ada/widgets/pulls/12/requested_reviewers",
            "body": { "reviewers": ["monalisa"] }
        }),
        201,
        pull(12, false),
    ));
    exchanges.extend(checks(Vec::new()));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    let creates = "https://api.github.com/repos/ada/widgets/pulls";

    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    let field = form.read_with(cx, CreatePullRequestDialog::reviewer_field);
    cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    cx.run_until_parked();

    // Enter with a query adds the matching person and creates nothing.
    cx.simulate_input("m");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        dialog::<CreatePullRequestDialog>(&app, cx).is_some(),
        "the dialog stays open"
    );
    assert_eq!(
        posts_to(&transport, creates),
        0,
        "Enter never created the pull request"
    );
    assert_eq!(field.read_with(cx, |field, _| field.text().to_owned()), "");
    assert!(
        cx.debug_bounds("remove-reviewer-monalisa").is_some(),
        "monalisa is asked to review"
    );

    // Esc with a query clears it; the dialog stays.
    cx.simulate_input("o");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(field.read_with(cx, |field, _| field.text().to_owned()), "");
    assert!(
        dialog::<CreatePullRequestDialog>(&app, cx).is_some(),
        "Esc only cleared the query"
    );

    // With the field empty, Enter submits the form as from any other field.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        posts_to(&transport, creates),
        1,
        "an empty field lets Enter through"
    );
}

/// From a fork, the form asks whether the parent's maintainers may push to the branch (on by
/// default) and sends the answer; a head in the base's own repository is never asked about.
#[gpui::test]
fn a_pull_request_from_a_fork_sends_whether_maintainers_may_edit(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let parent = json!({
        "id": 3, "node_id": "R_3", "name": "widgets", "owner": { "login": "octo" },
        "full_name": "octo/widgets",
        "private": false, "fork": false, "archived": false, "default_branch": "main",
        "html_url": "https://github.com/octo/widgets",
        "clone_url": "https://github.com/octo/widgets.git",
        "ssh_url": "git@github.com:octo/widgets.git", "parent": null,
        "permissions": { "admin": false, "push": false, "pull": true }
    });
    let fork = get(
        "https://api.github.com/repos/ada/widgets",
        json!({
            "id": 7, "node_id": "R_7", "name": "widgets", "owner": { "login": "ada" },
            "full_name": "ada/widgets",
            "private": false, "fork": true, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/ada/widgets",
            "clone_url": ORIGIN, "ssh_url": "git@github.com:ada/widgets.git",
            "parent": parent,
            "permissions": { "admin": true, "push": true, "pull": true }
        }),
    );
    let created = exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/repos/octo/widgets/pulls",
            "body": {
                "title": "Add the widget",
                "head": "ada:feature",
                "base": "main",
                "body": "",
                "draft": false,
                "maintainer_can_modify": false
            }
        }),
        201,
        pull(12, false),
    );
    // The parent's own default branch is read for the base.
    let parent_read = get("https://api.github.com/repos/octo/widgets", parent);
    // Around the dialog: the followed `feature` (no pull request yet, its tip without checks,
    // no rules), the head repository's templates (none) and one read of assignable people, then
    // the new pull request's head checks once it is created (`SyncService::pull_created`).
    let tip =
        "https://api.github.com/repos/ada/widgets/commits/3247ed3c8f2067c8215aaf483319e25e1b3b9a69";
    let mut exchanges = vec![
        fork,
        parent_read,
        created,
        get(PULLS, json!([])),
        get(
            &format!("{tip}/check-runs?per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{tip}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules("feature"),
        no_templates(),
        exchange(
            json!({
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "body": { "operationName": "AssignableUsers" }
            }),
            200,
            json!({ "data": { "repository": { "assignableUsers": { "nodes": [] } } } }),
        ),
    ];
    exchanges.extend(checks(Vec::new()));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);

    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    form.read_with(cx, |form, _| {
        assert_eq!(form.head_ref(), "ada:feature");
        assert!(form.head_is_elsewhere());
        assert!(
            form.allows_maintainer_edits(),
            "on by default, as on GitHub"
        );
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let toggle = cx
        .debug_bounds("pr-maintainer-edits")
        .expect("a fork's pull request asks");
    cx.simulate_click(toggle.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(!form.read_with(cx, |form, _| form.allows_maintainer_edits()));
    // The parent's base isn't fetched, so no commit fills the title: the user types it.
    let title = form.read_with(cx, |form, _| form.title_field().clone());
    title.update(cx, |title, cx| title.set_text("Add the widget", cx));
    // Ctrl+Enter is the other test's subject; this one submits directly.
    form.update_in(cx, CreatePullRequestDialog::submit);
    cx.run_until_parked();
    assert_eq!(
        posts_to(
            &transport,
            "https://api.github.com/repos/octo/widgets/pulls"
        ),
        1,
        "created in the parent: {:?}",
        form.read_with(cx, |form, cx| (
            form.title_field().read(cx).text().to_owned(),
            form.error().cloned(),
            form.base(),
            form.listed_commits(cx),
            form.needs_fetch(),
            transport.unmatched(),
        ))
    );
    let sent: Vec<Value> = transport
        .requests()
        .iter()
        .filter(|request| {
            request.url().as_str() == "https://api.github.com/repos/octo/widgets/pulls"
        })
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(sent[0]["maintainer_can_modify"], json!(false));
}

#[gpui::test]
fn creating_pushes_first_then_shows_the_new_pull_request(cx: &mut TestAppContext) {
    let (repo, bare) = fixture(false);
    let created = exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/repos/ada/widgets/pulls",
            "body": {
                "title": "Add the widget",
                "head": "feature",
                "base": "main",
                "body": "It spins.",
                "draft": true,
                "maintainer_can_modify": true
            }
        }),
        201,
        pull(12, true),
    );
    let mut exchanges = vec![
        repository(),
        no_templates(),
        no_collaborators(),
        created,
        // Once pushed the branch is followed.
        get(PULLS, json!([pull(12, true)])),
        no_rules("feature"),
    ];
    exchanges.extend(checks(vec![check_run("build", "success", 41)]));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);

    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    form.read_with(cx, |form, cx| {
        assert_eq!(form.tab(), Tab::Write);
        assert_eq!(form.title_field().read(cx).text(), "Add the widget");
        assert_eq!(form.body_field().read(cx).text(), "It spins.");
        assert_eq!(form.head_ref(), "feature");
        assert_eq!(form.base().1.as_deref(), Some("main"));
        assert!(!form.head_is_elsewhere());
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pr-maintainer-edits").is_none(),
        "a branch of the base's own repository is not asked about"
    );
    // Ctrl+Enter in the body submits (Enter there breaks the line), once.
    form.update(cx, |form, cx| form.set_draft(true, cx));
    let body = form.read_with(cx, |form, _| form.body_field().clone());
    cx.update(|window, cx| window.focus(&body.focus_handle(cx), cx));
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();

    assert!(
        dialog::<CreatePullRequestDialog>(&app, cx).is_none(),
        "closed on success"
    );
    assert_eq!(
        posts_to(&transport, "https://api.github.com/repos/ada/widgets/pulls"),
        1,
        "one pull request was created"
    );
    let pushes = app_state(cx, |state, cx| {
        state
            .tasks
            .read(cx)
            .tasks()
            .filter(|task| task.label.starts_with("Pushing"))
            .count()
    });
    assert_eq!(pushes, 1, "the branch was pushed once");
    assert_eq!(
        bare.rev_parse("refs/heads/feature"),
        app.repo().rev_parse("feature"),
        "pushed before creating"
    );
    assert_eq!(followed_pull(cx), Some(12));
    let toast = last_toast(cx).expect("a toast says so");
    assert_eq!(toast.title.as_ref(), "Created #12");
    assert!(
        !transport
            .unused()
            .contains(&"POST https://api.github.com/repos/ada/widgets/pulls".to_owned()),
        "the create request was sent with the expected body"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The requests that create a pull request.
fn creations(transport: &ReplayTransport) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str().ends_with("/repos/ada/widgets/pulls"))
        .count()
}

/// Submits `form` and closes it when GitHub has been asked for the pull request, but before
/// GitHub answers.
fn close_while_github_answers(
    app: &TestApp,
    gate: &Gate,
    form: Entity<CreatePullRequestDialog>,
    cx: &mut VisualTestContext,
) {
    gate.hold();
    form.update_in(cx, CreatePullRequestDialog::submit);
    drop(form);
    cx.run_until_parked();
    assert!(gate.holds("POST", "/repos/ada/widgets/pulls"));
    assert!(dialog::<CreatePullRequestDialog>(app, cx).is_some());
    app.shell.update_in(cx, lycoris_app::Shell::close_dialog);
    gate.release();
    cx.run_until_parked();
}

/// Cancelling while git still pushes the branch cancels the pull request: nobody is told of
/// one that was not wanted any more. The branch is on the remote, which is said.
#[gpui::test]
fn cancelling_while_the_branch_is_pushed_creates_no_pull_request(cx: &mut TestAppContext) {
    let (repo, bare) = fixture(false);
    let exchanges = vec![
        repository(),
        no_templates(),
        no_collaborators(),
        get(PULLS, json!([])),
        no_rules("feature"),
    ];
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    transport.allow_unmatched("what is read about the pushed branch is not what this is about");
    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    form.update_in(cx, CreatePullRequestDialog::submit);
    drop(form);
    app.shell.update_in(cx, lycoris_app::Shell::close_dialog);
    cx.run_until_parked();

    assert_eq!(creations(&transport), 0, "a pull request was asked for");
    assert_eq!(bare.rev_parse("feature"), app.repo().rev_parse("feature"));
    let said: Vec<String> = all_notices(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect();
    let expected = "feature was pushed; no pull request was created";
    assert!(said.contains(&expected.to_owned()), "{said:?}");
}

/// Closing the dialog while it sends stops nothing: the pull request is made with its
/// notice, not half made in silence.
#[gpui::test]
fn closing_the_create_dialog_while_it_sends_still_says_what_was_created(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    let created = exchange(
        json!({ "method": "POST", "url": "https://api.github.com/repos/ada/widgets/pulls" }),
        201,
        pull(12, false),
    );
    let mut exchanges = vec![
        repository(),
        no_templates(),
        no_collaborators(),
        created,
        get(PULLS, json!([pull(12, false)])),
        no_rules("feature"),
    ];
    exchanges.extend(checks(vec![check_run("build", "success", 41)]));
    let (app, gate, cx) = gated_in(repo, exchanges, cx);
    gate.replay
        .allow_unmatched("the branch's checks are not what this is about");
    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    close_while_github_answers(&app, &gate, form, cx);

    let toast = last_toast(cx).expect("a toast says so");
    assert_eq!(toast.title.as_ref(), "Created #12");
    assert_eq!(followed_pull(cx), Some(12));
}

/// The same when GitHub refuses it: the reason is not lost with the dialog.
#[gpui::test]
fn a_pull_request_refused_after_the_dialog_closed_says_why(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let refused = exchange(
        json!({ "method": "POST", "url": "https://api.github.com/repos/ada/widgets/pulls" }),
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{
                "resource": "PullRequest", "code": "custom",
                "message": "No commits between main and feature"
            }]
        }),
    );
    let exchanges = vec![
        get(PULLS, json!([])),
        no_rules("feature"),
        repository(),
        no_templates(),
        no_collaborators(),
        refused,
    ];
    let (app, gate, cx) = gated_in(repo, exchanges, cx);
    gate.replay
        .allow_unmatched("the branch's checks are not what this is about");
    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    close_while_github_answers(&app, &gate, form, cx);

    let notices = all_notices(cx);
    assert!(
        notices.iter().any(|notice| {
            notice
                .title
                .starts_with("Couldn't create the pull request from feature: ")
                && notice.title.contains("No commits between main and feature")
        }),
        "{notices:?}"
    );
}

#[gpui::test]
fn the_changes_tab_lists_what_git_says_the_branch_adds(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    // main moves on and is merged into feature: its commits are not the pull request's.
    repo.run(
        "switch main
         write c.txt three
         commit Main moves on
         switch feature
         merge main
         write b.txt four
         commit Tune the widget",
    );
    repo.git(&["push", "-q", "origin", "main"]);
    let expected: Vec<String> = repo
        .git(&[
            "log",
            "--format=%H",
            "--right-only",
            "origin/main...feature",
        ])
        .lines()
        .map(str::to_owned)
        .collect();
    let exchanges = vec![repository(), no_templates(), no_collaborators()];
    let (app, _transport, cx) = signed_in(repo, exchanges, cx);

    cx.dispatch_action(Preview);
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the dialog opens");
    form.read_with(cx, |form, cx| {
        assert_eq!(form.tab(), Tab::Changes);
        let listed: Vec<String> = form
            .listed_commits(cx)
            .expect("the comparison was read")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(listed, expected);
        assert!(!form.needs_fetch());
        // Three commits: the title is the branch name read as words.
        assert_eq!(form.title_field().read(cx).text(), "Feature");
    });
}

#[gpui::test]
fn the_changes_tab_draws_only_the_files_in_view(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    for file in 0..120 {
        repo.write(&format!("src/f{file:03}.txt"), "new");
    }
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "Add many files"]);
    let exchanges = vec![repository(), no_templates(), no_collaborators()];
    let (_app, _transport, cx) = signed_in(repo, exchanges, cx);
    cx.dispatch_action(Preview);
    cx.run_until_parked();
    assert!(cx.debug_bounds("pr-file-1").is_some());
    assert!(cx.debug_bounds("pr-file-110").is_none());
}

#[gpui::test]
fn the_changes_tab_asks_to_fetch_a_missing_base(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
    let (app, _transport, cx) = signed_in(
        repo,
        vec![repository(), no_templates(), no_collaborators()],
        cx,
    );
    cx.dispatch_action(Preview);
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the dialog opens");
    form.read_with(cx, |form, cx| {
        assert!(form.needs_fetch());
        assert_eq!(form.listed_commits(cx), None);
    });
}

/// Runs 41 (two failed jobs) and 42 (one) failed and are re-run, then the checks are read
/// again.
fn two_failed_runs() -> Vec<String> {
    let mut exchanges = vec![get(PULLS, json!([pull(12, false)]))];
    // Two failed jobs in run 41, one in run 42, and a passing run 43.
    exchanges.extend(checks(vec![
        check_run("build", "failure", 41),
        check_run("lint", "failure", 41),
        check_run("test", "failure", 42),
        check_run("docs", "success", 43),
    ]));
    for run in [41, 42] {
        exchanges.push(exchange(
            json!({
                "method": "POST",
                "url": format!("https://api.github.com/repos/ada/widgets/actions/runs/{run}/rerun-failed-jobs")
            }),
            201,
            json!({}),
        ));
    }
    // The followed branch's rules, and its checks read again once the re-runs are
    // sent: the failed jobs queued again.
    exchanges.push(no_rules("feature"));
    let queued = |name: &str, run: u64| {
        let mut check = check_run(name, "success", run);
        check["status"] = json!("queued");
        check["conclusion"] = Value::Null;
        check["completed_at"] = Value::Null;
        check
    };
    exchanges.extend(checks(vec![
        queued("build", 41),
        queued("lint", 41),
        queued("test", 42),
        check_run("docs", "success", 43),
    ]));
    exchanges
}

/// Opens the checks from the title bar and returns where "Re-run failed" is.
fn rerun_button(cx: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    let dot = cx
        .debug_bounds("pull-request-checks")
        .expect("the checks show");
    cx.simulate_click(dot.center(), Modifiers::none());
    cx.run_until_parked();
    cx.debug_bounds("checks-rerun-failed")
        .expect("failed runs can be re-run")
        .center()
}

#[gpui::test]
fn rerun_failed_sends_one_request_per_failed_run(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let (_app, transport, cx) = signed_in(repo, two_failed_runs(), cx);
    let rerun = rerun_button(cx);
    cx.simulate_click(rerun, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(requests_to(&transport, "rerun-failed-jobs"), 2);
}

/// Closing the checks right after "Re-run failed" re-ran only the first failed run, and said
/// nothing.
#[gpui::test]
fn closing_the_checks_still_reruns_every_failed_run(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(true);
    let (_app, transport, cx) = signed_in(repo, two_failed_runs(), cx);
    let rerun = rerun_button(cx);
    let dot = cx.debug_bounds("pull-request-checks").unwrap().center();
    // Both in one update: the checks are closed before the first request is sent.
    cx.update(|window, cx| {
        for position in [rerun, dot] {
            let (modifiers, button, click_count) = (Modifiers::none(), MouseButton::Left, 1);
            let down = MouseDownEvent {
                position,
                modifiers,
                button,
                click_count,
                first_mouse: false,
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            let up = MouseUpEvent {
                position,
                modifiers,
                button,
                click_count,
            };
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        }
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("checks-rerun-failed").is_none());
    assert_eq!(requests_to(&transport, "rerun-failed-jobs"), 2);
    assert!(
        all_notices(cx)
            .iter()
            .any(|notice| notice.title == "Re-running 2 workflow runs"),
        "{:?}",
        all_notices(cx)
    );
}

// ---------------------------------------------------------------------------------------
// Checking out a pull request whose branch already exists locally.
// ---------------------------------------------------------------------------------------

/// The exchanges of checking out pull request #31 (`fix-login` by alice) from the branch
/// switcher, after the sign-in's: the shared scenario fixture.
fn checkout_exchanges() -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/scenarios_team/checkout_pull_from_switcher.json");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut exchanges = vec![viewer()];
    exchanges.extend(
        file["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(ToString::to_string),
    );
    exchanges
}

/// A shared remote whose `fix-login` (pull request #31) alice pushed, my clone with a local
/// `fix-login` tracking it (plus `mine`, a script run on it; may be empty) while I work on
/// `scratch`, and alice's
/// clone. My `origin` names GitHub; fetches reach the bare remote through `insteadOf`.
fn tracked_pull_branch(mine: &str) -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let alice = TestRepo::clone_of(&origin);
    alice.run(
        "write a.txt base
         commit Start the project
         git push -q origin HEAD
         switch -c fix-login
         write login.txt redirect fixed
         commit Fix the login redirect
         git push -q origin fix-login",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.run("git checkout -q -b fix-login --track origin/fix-login");
    if !mine.is_empty() {
        repo.run(mine);
    }
    repo.run("switch -c scratch");
    repo.git(&["remote", "set-url", "origin", ORIGIN]);
    let rewrite = format!("url.{}.insteadOf", origin.path().display());
    repo.git(&["config", "--global", &rewrite, ORIGIN]);
    (origin, alice, repo)
}

/// Picks pull request #31 in the switcher's Pull requests tab and checks it out.
fn check_out_pull_31(cx: &mut VisualTestContext) {
    for keys in ["ctrl-b", "ctrl-tab"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }
    cx.simulate_input("redirect");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
}

fn current_branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

#[gpui::test]
fn checking_out_a_pull_request_fast_forwards_its_stale_local_branch_undoably(
    cx: &mut TestAppContext,
) {
    let (origin, alice, repo) = tracked_pull_branch("");
    let stale = repo.rev_parse("fix-login");
    alice.run("write login.txt redirect fixed twice\ncommit Handle the edge case\ngit push -q origin fix-login");
    let (app, transport, cx) = open_app(Some(repo), &checkout_exchanges(), None, cx);
    sign_in(cx);
    cx.run_until_parked();

    check_out_pull_31(cx);

    assert_eq!(current_branch(app.repo()), "fix-login");
    assert_eq!(
        app.repo().rev_parse("fix-login"),
        origin.rev_parse("fix-login"),
        "at alice's latest commit, not the stale one"
    );
    assert_eq!(app.repo().read("login.txt"), b"redirect fixed twice\n");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    // The checkout moved HEAD, but the commit box was never used: its collaborators are not
    // asked for (the first HEAD change after signing in asked for them).
    let collaborators = transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "AssignableUsers")
        .count();
    assert_eq!(collaborators, 0);

    // Undo takes back the switch, then the fast-forward.
    for keys in ["ctrl-z", "ctrl-z"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }
    assert_eq!(current_branch(app.repo()), "scratch");
    assert_eq!(app.repo().rev_parse("fix-login"), stale);
}

#[gpui::test]
fn checking_out_a_pull_request_whose_local_branch_diverged_offers_pull(cx: &mut TestAppContext) {
    let (_origin, alice, repo) = tracked_pull_branch("write notes.txt mine\ncommit My own tweak");
    let mine = repo.rev_parse("fix-login");
    alice.run("write login.txt redirect fixed twice\ncommit Handle the edge case\ngit push -q origin fix-login");
    let (app, _transport, cx) = open_app(Some(repo), &checkout_exchanges(), None, cx);
    sign_in(cx);
    cx.run_until_parked();

    check_out_pull_31(cx);

    assert_eq!(current_branch(app.repo()), "fix-login");
    assert_eq!(app.repo().rev_parse("fix-login"), mine, "my commit is kept");
    let notice = all_notices(cx)
        .into_iter()
        .find(|notice| notice.title.contains("diverged"))
        .expect("the divergence is reported");
    assert_eq!(
        notice.title.as_ref(),
        "fix-login and origin/fix-login have diverged"
    );
    assert_eq!(
        notice.primary_action(),
        Some(&lycoris_state::NoticeAction::Custom("Pull".into()))
    );
}

/// Adds a repository to the app whose checked-out branch is one commit behind its remote, and
/// returns it with its id; the one active before stays active.
fn add_a_repository_behind_its_remote(
    cx: &mut VisualTestContext,
) -> (TestRepo, TestRepo, lycoris_store::RepoId) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write o.txt one\ncommit first\ngit push -q origin HEAD");
    let other = TestRepo::clone_of(&origin);
    seed.run("write o.txt two\ncommit second\ngit push -q origin HEAD");
    let active = |cx: &mut VisualTestContext| {
        let model = crate::support::active_model(cx).unwrap();
        model.read_with(cx, |model, _| model.id)
    };
    let before = active(cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let id = active(cx);
    activate(before, cx);
    cx.run_until_parked();
    (origin, other, id)
}

fn activate(id: lycoris_store::RepoId, cx: &mut VisualTestContext) {
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(id, cx)));
}

/// Checking out the pull request whose branch is checked out already pulls it. That pull stays
/// in its repository when another one is opened during the fetch before it.
#[gpui::test]
fn the_pull_after_checking_out_a_pull_request_stays_in_its_repository(cx: &mut TestAppContext) {
    let (origin, alice, repo) = tracked_pull_branch("");
    repo.run("git checkout -q fix-login");
    alice.run("write login.txt redirect fixed twice\ncommit Handle the edge case\ngit push -q origin fix-login");
    let (app, transport, cx) = open_app(Some(repo), &checkout_exchanges(), None, cx);
    transport
        .allow_unmatched("the title bar also asks about the branch's pull request and its checks");
    sign_in(cx);
    cx.run_until_parked();
    let (_other_origin, other, b) = add_a_repository_behind_its_remote(cx);
    let before = other.rev_parse("HEAD");

    for keys in ["ctrl-b", "ctrl-tab"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }
    cx.simulate_input("redirect");
    cx.run_until_parked();
    let check_out = gpui::Keystroke::parse("ctrl-enter").unwrap();
    cx.update(|window, cx| window.dispatch_keystroke(check_out, cx));
    activate(b, cx);
    cx.run_until_parked();

    assert_eq!(other.rev_parse("HEAD"), before, "B was not pulled");
    assert_eq!(
        app.repo().rev_parse("fix-login"),
        origin.rev_parse("fix-login"),
        "the pull request's branch was"
    );
}

/// The toast that offers Pull stays up when another repository is opened: its button is about
/// the repository it names, never the one on screen.
#[gpui::test]
fn pull_on_a_toast_never_pulls_the_repository_opened_since(cx: &mut TestAppContext) {
    let (_origin, alice, repo) = tracked_pull_branch("write notes.txt mine\ncommit My own tweak");
    alice.run("write login.txt redirect fixed twice\ncommit Handle the edge case\ngit push -q origin fix-login");
    let (_app, transport, cx) = open_app(Some(repo), &checkout_exchanges(), None, cx);
    transport
        .allow_unmatched("the title bar also asks about the branch's pull request and its checks");
    sign_in(cx);
    cx.run_until_parked();
    let (_other_origin, other, b) = add_a_repository_behind_its_remote(cx);
    let before = other.rev_parse("HEAD");
    check_out_pull_31(cx);
    let toast = crate::operations::toasts(cx)
        .into_iter()
        .find(|notice| notice.title.contains("diverged"))
        .expect("the divergence is a toast");

    activate(b, cx);
    cx.run_until_parked();
    let pull = lycoris_state::NoticeAction::Custom("Pull".into());
    crate::operations::press(&toast, &pull, cx);

    assert_eq!(other.rev_parse("HEAD"), before, "B was not pulled");
    let sync = cx.update(|_, cx| lycoris_app::sync::SyncController::global(cx).unwrap());
    assert!(
        sync.read_with(cx, lycoris_app::sync::SyncController::is_asking_how_to_pull),
        "the repository the toast names is on screen, asking to merge or rebase"
    );
}

// ---------------------------------------------------------------------------------------
// The switcher's Pull requests tab while GitHub fails on its side (502 on a busy repository).
// ---------------------------------------------------------------------------------------

/// GitHub answering the switcher's listing of ada/widgets with 502 Bad Gateway.
pub(crate) fn open_pulls_bad_gateway() -> String {
    exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "OpenPulls", "variables": {
                "owner": "ada", "name": "widgets", "first": 25, "after": null
            } }
        }),
        502,
        json!({ "message": "Bad Gateway" }),
    )
}

fn open_pulls_state(cx: &mut VisualTestContext) -> lycoris_state::OpenPullsState {
    app_state(cx, |state, cx| {
        state.sync.read(cx).open_pulls().state.clone()
    })
}

/// Opens the switcher on its Pull requests tab and waits out the three quiet retries (after
/// 2, 8 and 30 s) of a listing GitHub keeps answering with 502. Until the last one the tab
/// says it is retrying and offers nothing to press, and the status bar says "Retrying…";
/// once the list gave up the status bar stops saying so.
fn fail_the_switchers_pull_list(cx: &mut VisualTestContext) {
    for keys in ["ctrl-b", "ctrl-tab"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }
    for wait in [2, 8, 30] {
        assert_eq!(
            open_pulls_state(cx),
            lycoris_state::OpenPullsState::Retrying
        );
        assert!(
            cx.debug_bounds("switcher-pulls-retry").is_none(),
            "no error and no button while GitHub is asked again"
        );
        assert!(
            cx.debug_bounds("github-retrying").is_some(),
            "the status bar says Retrying… while it does"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(wait));
        cx.run_until_parked();
    }
    assert_eq!(
        open_pulls_state(cx),
        lycoris_state::OpenPullsState::Failed("GitHub isn't answering right now.".to_owned())
    );
    assert!(
        cx.debug_bounds("github-retrying").is_none(),
        "the list gave up: the status bar no longer says Retrying…"
    );
}

#[gpui::test]
fn the_switcher_retries_a_failing_pull_request_list_quietly_then_try_again_lists_it(
    cx: &mut TestAppContext,
) {
    // An unpublished branch: nothing but the listing is asked for.
    let (repo, _bare) = fixture(false);
    let mut exchanges = vec![open_pulls_bad_gateway(); 4];
    exchanges.push(graphql(
        "OpenPulls",
        json!({ "owner": "ada", "name": "widgets", "first": 25, "after": null }),
        json!({ "repository": { "pullRequests": {
            "pageInfo": { "endCursor": null, "hasNextPage": false },
            "nodes": [{
                "number": 12, "title": "Add the widget", "isDraft": false,
                "url": PULL_URL, "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": true, "author": { "login": "ada" },
                "baseRefName": "main", "headRefName": "feature", "headRefOid": PR_HEAD,
                "headRepository": { "name": "widgets", "owner": { "login": "ada" } },
                "commits": { "nodes": [] }
            }]
        } } }),
    ));
    let (_app, transport, cx) = signed_in(repo, exchanges, cx);

    fail_the_switchers_pull_list(cx);
    assert_eq!(requests_to(&transport, "/graphql"), 4);
    assert!(cx.debug_bounds("switcher-pulls-web").is_some());
    let retry = cx
        .debug_bounds("switcher-pulls-retry")
        .expect("the failed tab offers Try again");

    cx.simulate_click(retry.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(requests_to(&transport, "/graphql"), 5, "asked at once");
    let listed: Vec<u64> = app_state(cx, |state, cx| {
        let list = state.sync.read(cx).open_pulls();
        list.pulls.iter().map(|pull| pull.number).collect()
    });
    assert_eq!(listed, [12]);
    assert!(
        cx.debug_bounds("branch-switcher").is_some(),
        "the switcher stays open on the list"
    );
    assert!(
        cx.debug_bounds("switcher-pulls-retry").is_none(),
        "the row replaced the note"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn the_switchers_failed_pull_request_list_opens_on_github(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    let mut exchanges = vec![open_pulls_bad_gateway(); 4];
    // The sidebar's Actions count over `feature`: it first reads the runs two minutes after the
    // sign-in, then every two minutes while nothing runs (`screens/actions/badge.rs`), so 30
    // times in the hour and 40 seconds below. No runs.
    let reads = (40 + 3600) / lycoris_state::RUN_LIST_IDLE_POLL.as_secs();
    exchanges.extend((0..reads).map(|_| {
        get(
            "https://api.github.com/repos/ada/widgets/actions/runs?branch=feature&per_page=50&page=1",
            json!({ "total_count": 0, "workflow_runs": [] }),
        )
    }));
    let (_app, transport, cx) = signed_in(repo, exchanges, cx);

    fail_the_switchers_pull_list(cx);
    let web = cx
        .debug_bounds("switcher-pulls-web")
        .expect("the failed tab offers Open on GitHub");
    cx.simulate_click(web.center(), Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/pulls")
    );
    assert!(
        cx.debug_bounds("branch-switcher").is_none(),
        "the switcher closes, as after opening a pull request"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    // The refresh is over: an hour later the listing was not asked for again (the Actions
    // count polls on its own cadence by then, served above).
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3600));
    cx.run_until_parked();
    assert_eq!(requests_to(&transport, "/graphql"), 4);
}

/// A repository bound to the host's second account (hubot) while ada stays github.com's
/// default: the pull request is opened as hubot, with the documented body. The create exchange
/// names hubot's token, so ada's would not match.
#[gpui::test]
fn a_bound_repositorys_pull_request_is_opened_as_the_bound_account(cx: &mut TestAppContext) {
    let (repo, _bare) = fixture(false);
    let bound = format!("Bearer {}", crate::bound_account::BOUND_TOKEN);
    let created = exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/repos/ada/widgets/pulls",
            "headers": { "authorization": bound },
            "body": {
                "title": "Add the widget",
                "head": "feature",
                "base": "main",
                "body": "It spins.",
                "draft": false,
                "maintainer_can_modify": true
            }
        }),
        201,
        pull(12, false),
    );
    let mut exchanges = vec![
        crate::bound_account::bound_viewer(),
        // Only the host's default account (ada) has an Inbox: hubot, the second account,
        // polls nothing. Serving it turns off `open_app`'s own.
        crate::repositories::quiet_inbox(),
        repository(),
        no_templates(),
        no_collaborators(),
        created,
        get(PULLS, json!([pull(12, false)])),
        no_rules("feature"),
    ];
    exchanges.extend(checks(vec![check_run("build", "success", 41)]));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    crate::bound_account::bind_active_to_second_account(cx);

    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    let form = dialog::<CreatePullRequestDialog>(&app, cx).expect("the create dialog opens");
    let body = form.read_with(cx, |form, _| form.body_field().clone());
    cx.update(|window, cx| window.focus(&body.focus_handle(cx), cx));
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();

    assert_eq!(
        crate::bound_account::tokens(&transport, |url| url
            == "https://api.github.com/repos/ada/widgets/pulls"),
        [bound],
        "the pull request is opened as hubot"
    );
    assert!(
        dialog::<CreatePullRequestDialog>(&app, cx).is_none(),
        "closed on success"
    );
    // No write may have gone out unmatched (with another token or body).
    let unmatched_writes: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|request| request.starts_with("POST "))
        .collect();
    assert_eq!(unmatched_writes, Vec::<String>::new());
}
