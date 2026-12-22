//! Drafts in the app (crash-surviving commit drafts): each test runs two apps one after
//! the other over the same data directory, as quitting (or crashing) and starting Lycoris
//! again does, and checks the text typed in the first is back in the second, in every
//! composer kind (a comment, a thread reply, the review summary, a new issue, a new pull
//! request, a commit), and that sending it (or discarding the review) clears it for good.
//!
//! GitHub answers come from lycoris-github's `reviews_pending.json` and `reviews_writes.json`
//! (each with its docs `source`) and the issues and pull requests tests' fixtures.

use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use lycoris_app::conversation::Composer;
use lycoris_app::pull_requests::CreatePullRequestDialog;
use lycoris_app::review::SubmitReviewPanel;
use lycoris_app::{AppState, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{ReplayTransport, ReviewEvent};
use lycoris_state::{
    DRAFT_SAVE_DELAY, Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, PendingReview,
};
use lycoris_store::AccountKey;
use lycoris_testkit::TestRepo;

use crate::repositories::{quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, active_model, app_state, test_services};

/// Starts an app over `dirs` (and `repo`, already listed when `list` is false), signed in to
/// github.com as `ada` when `signed_in`.
pub(crate) fn launch<'a>(
    dirs: &Dirs,
    repo: Option<&TestRepo>,
    signed_in: bool,
    cx: &'a mut TestAppContext,
) -> &'a mut VisualTestContext {
    launch_serving(dirs, repo, signed_in, &[], cx).2
}

/// [`launch`], GitHub also answering `exchanges`; with the app's shell and transport.
pub(crate) fn launch_serving<'a>(
    dirs: &Dirs,
    repo: Option<&TestRepo>,
    signed_in: bool,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (
    Entity<Shell>,
    Arc<ReplayTransport>,
    &'a mut VisualTestContext,
) {
    let home = repo.map_or_else(|| dirs.home(), |repo| repo.home().to_owned());
    let mut all = if signed_in {
        vec![viewer(), quiet_inbox()]
    } else {
        Vec::new()
    };
    all.extend(exchanges.iter().cloned());
    let exchanges = all.join(",");
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{exchanges}] }}"#)).unwrap(),
    );
    let paths = dirs.paths.clone();
    let served = transport.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        if let Some(repo) = repo
            && services.data.repos().unwrap().is_empty()
        {
            let id = services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    if signed_in {
        sign_in(cx);
        cx.run_until_parked();
    }
    (shell, transport, cx)
}

/// The draft kept under `key`, as the store has it.
pub(crate) fn kept(key: &DraftKey, cx: &mut VisualTestContext) -> Option<Draft> {
    app_state(cx, |state, cx| state.drafts.read(cx).get(key).cloned())
}

fn ada() -> AccountKey {
    AccountKey {
        host: "github.com".into(),
        login: "ada".into(),
    }
}

/// The draft rows on disk, read directly.
pub(crate) fn stored_drafts(dirs: &Dirs) -> usize {
    lycoris_store::DataDb::open(&dirs.paths)
        .unwrap()
        .drafts()
        .unwrap()
        .len()
}

/// Lets the draft store's save delay pass, as a user who stopped typing does.
pub(crate) fn stop_typing(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(DRAFT_SAVE_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
}

fn keys(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn widgets() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".into(),
        owner: "ada".into(),
        name: "widgets".into(),
    }
}

/// A composer of pull request 12's conversation that keeps its drafts, in a window of its
/// own, focused. Its text is read before anything else runs.
pub(crate) fn open_composer(
    cx: &mut TestAppContext,
) -> (Entity<Composer>, String, &mut VisualTestContext) {
    let (composer, cx) = cx.add_window_view(|window, cx| {
        let mut composer = Composer::new(widgets(), window, cx);
        composer.keep_drafts(DraftItem::Pull(12), DraftSlot::Comment, window, cx);
        composer
    });
    let first_frame = composer.read_with(cx, |composer, cx| composer.text(cx).to_owned());
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    (composer, first_frame, cx)
}

pub(crate) fn comment_key() -> DraftKey {
    DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "ada".into(),
        },
        repo: widgets(),
        item: DraftItem::Pull(12),
        slot: DraftSlot::Comment,
    })
}

/// A comment typed and left unsent is back in the composer after a restart, in the frame the
/// composer first shows (no wait), and sending it clears it for good.
#[gpui::test]
fn a_comment_draft_survives_a_restart_and_shows_in_the_first_frame(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    // Each run's composer, never focused in the inactive test window, asks nothing.
    launch_serving(&dirs, None, true, &[], first);
    let (_, empty, cx) = open_composer(first);
    assert_eq!(empty, "");
    cx.simulate_input("Should this back off longer?");
    cx.run_until_parked();
    stop_typing(cx);

    launch_serving(&dirs, None, true, &[], second);
    let (_composer, first_frame, cx) = open_composer(second);
    assert_eq!(first_frame, "Should this back off longer?");

    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let comment = cx
        .debug_bounds("composer-comment")
        .expect("the button is drawn");
    cx.simulate_click(comment.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        app_state(cx, |state, cx| state
            .drafts
            .read(cx)
            .get(&comment_key())
            .cloned()),
        None,
        "sending clears the draft"
    );
    let stored = stored_drafts(&dirs);
    assert_eq!(stored, 0, "and its row, at once");
}

/// The commit message typed in the Changes composer survives a crash: the first app is gone
/// without quitting, the second shows the message again and commits it byte-exact; the
/// commit clears the draft.
#[gpui::test]
fn a_commit_draft_survives_a_crash(first: &mut TestAppContext, second: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");

    let cx = launch(&dirs, Some(&repo), false, first);
    keys(cx, "ctrl-g");
    cx.simulate_input("Fix the parser");
    keys(cx, "enter");
    cx.simulate_input("It skipped tabs.");
    stop_typing(cx);
    // No quit: the first app simply stops here, as a crash or a kill leaves it.

    let cx = launch(&dirs, Some(&repo), false, second);
    keys(cx, "space");
    keys(cx, "ctrl-enter");

    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]),
        "Fix the parser\n\nIt skipped tabs.\n\n"
    );
    let id = active_model(cx)
        .expect("the repository is open")
        .read_with(cx, |model, _| model.id);
    assert_eq!(
        app_state(cx, |state, cx| state
            .drafts
            .read(cx)
            .get(&DraftKey::Commit(id))
            .cloned()),
        None::<Draft>,
        "the commit cleared the draft"
    );
    let stored = stored_drafts(&dirs);
    assert_eq!(stored, 0, "and its row");
}

/// The draft store is loaded before the first composer of a started app is drawn; it never
/// keeps a timer while nothing is unsaved.
#[gpui::test]
fn the_draft_store_is_ready_and_idle_once_the_app_has_started(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let cx = launch(&dirs, None, false, cx);
    let (loaded, scheduled) = app_state(cx, |state: &AppState, cx| {
        let drafts = state.drafts.read(cx);
        (drafts.is_loaded(), drafts.is_save_scheduled())
    });
    assert!(loaded);
    assert!(!scheduled, "no timer while idle");
}

// ---------------------------------------------------------------------------------------
// A thread reply, the review summary, a new issue and a new pull request

fn hello_world() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".into(),
        owner: "octocat".into(),
        name: "Hello-World".into(),
    }
}

fn github_key(repo: RemoteRepo, item: DraftItem, slot: DraftSlot) -> DraftKey {
    DraftKey::GitHub(GitHubDraftKey {
        account: ada(),
        repo,
        item,
        slot,
    })
}

/// Draws one reply composer.
struct ReplyHost(gpui::AnyView);

impl gpui::Render for ReplyHost {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement as _, Styled as _};
        gpui::div().size_full().child(self.0.clone())
    }
}

/// The reply composer of thread `PRRT_1` on pull request 12, as the threads make it, in a
/// window of its own, focused; with its text before anything else runs.
fn open_reply(cx: &mut TestAppContext) -> (Entity<Composer>, String, &mut VisualTestContext) {
    let field = lycoris_app::review::reply_composers(
        widgets(),
        12,
        std::rc::Rc::new(|_: &str, _: String, _: &mut gpui::Window, _: &mut gpui::App| {}),
    );
    let (host, cx) = cx.add_window_view(|window, cx| ReplyHost(field("PRRT_1", window, cx)));
    let composer = host
        .read_with(cx, |host, _| host.0.clone().downcast::<Composer>().ok())
        .expect("a reply field is a composer");
    let first_frame = composer.read_with(cx, |composer, cx| composer.text(cx).to_owned());
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    (composer, first_frame, cx)
}

/// A reply left unsent in a review thread is back after a restart, from the first frame,
/// and sending it clears it.
#[gpui::test]
fn a_thread_reply_draft_survives_a_restart_and_sending_clears_it(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let key = github_key(
        widgets(),
        DraftItem::Pull(12),
        DraftSlot::Reply("PRRT_1".to_owned()),
    );
    let dirs = Dirs::new();
    // Each run's composer, never focused in the inactive test window, asks nothing.
    launch_serving(&dirs, None, true, &[], first);
    let (_, empty, cx) = open_reply(first);
    assert_eq!(empty, "");
    cx.simulate_input("Agreed with the above.");
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);

    launch_serving(&dirs, None, true, &[], second);
    let (_composer, first_frame, cx) = open_reply(second);
    assert_eq!(first_frame, "Agreed with the above.");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let send = cx
        .debug_bounds("composer-comment")
        .expect("the button is drawn");
    cx.simulate_click(send.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(kept(&key, cx), None, "sending clears the draft");
    assert_eq!(stored_drafts(&dirs), 0, "and its row, at once");
}

/// The exchanges of the lycoris-github fixture `file`.
fn exchanges_of(file: &str) -> Vec<serde_json::Value> {
    let fixture: serde_json::Value = serde_json::from_str(file).unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

fn pending_reviews() -> Vec<serde_json::Value> {
    exchanges_of(include_str!(
        "../../../lycoris-github/tests/fixtures/reviews_pending.json"
    ))
}

fn review_writes() -> Vec<serde_json::Value> {
    exchanges_of(include_str!(
        "../../../lycoris-github/tests/fixtures/reviews_writes.json"
    ))
}

/// The review panel of octocat/Hello-World#1347 in a window of its own, over its pending
/// review (read now), the summary field focused; with the summary it first drew.
fn open_review(
    cx: &mut TestAppContext,
) -> (Entity<SubmitReviewPanel>, String, &mut VisualTestContext) {
    let (panel, cx) = cx.add_window_view(|_, cx| {
        let context = AppState::global(cx).github.clone();
        let pending = cx.new(|cx| {
            let mut pending = PendingReview::new(hello_world(), 1347, context, cx);
            pending.set_shown(true, cx);
            pending
        });
        SubmitReviewPanel::new(&hello_world(), 1347, pending, cx)
    });
    let first_frame = summary(&panel, cx);
    cx.run_until_parked();
    let field = panel.read_with(cx, |panel, _| panel.summary_field().clone());
    cx.update(|window, cx| field.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    (panel, first_frame, cx)
}

fn summary(panel: &Entity<SubmitReviewPanel>, cx: &mut VisualTestContext) -> String {
    panel.read_with(cx, |panel, cx| {
        panel.summary_field().read(cx).text().to_owned()
    })
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// The review's summary is kept across a restart (shown in the first frame) and cleared, in
/// the field and on disk, once the review is submitted.
#[gpui::test]
fn a_review_summary_survives_a_restart_and_submitting_clears_it(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let key = github_key(
        hello_world(),
        DraftItem::Pull(1347),
        DraftSlot::ReviewSummary,
    );
    let pending = pending_reviews();
    let dirs = Dirs::new();
    launch_serving(&dirs, None, true, &[pending[0].to_string()], first);
    let (_, empty, cx) = open_review(first);
    assert_eq!(empty, "");
    cx.simulate_input("Two things before this goes in.");
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);

    // GitHub takes the review, then has no pending review left.
    let writes = review_writes();
    let served = [
        pending[0].to_string(),
        writes[3].to_string(),
        pending[1].to_string(),
    ];
    let (_, transport, _) = launch_serving(&dirs, None, true, &served, second);
    let (panel, first_frame, cx) = open_review(second);
    assert_eq!(first_frame, "Two things before this goes in.");
    panel.update(cx, |panel, cx| {
        panel.set_verdict(ReviewEvent::RequestChanges, cx);
    });
    click("review-submit-button", cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(summary(&panel, cx), "", "the field is empty");
    assert_eq!(kept(&key, cx), None, "submitting clears the draft");
    assert_eq!(stored_drafts(&dirs), 0, "and its row, at once");
}

/// Discarding the review discards its summary too (drafts are cleared on send and on
/// discard).
#[gpui::test]
fn discarding_the_review_clears_its_summary(cx: &mut TestAppContext) {
    let key = github_key(
        hello_world(),
        DraftItem::Pull(1347),
        DraftSlot::ReviewSummary,
    );
    let pending = pending_reviews();
    let mut discard = review_writes()[5].clone();
    discard["request"]["body"]["variables"]["reviewId"] = "PRR_kwDOAAABmc000009".into();
    discard["response"]["body"]["data"]["deletePullRequestReview"]["pullRequestReview"]["id"] =
        "PRR_kwDOAAABmc000009".into();
    let dirs = Dirs::new();
    let served = [
        pending[0].to_string(),
        discard.to_string(),
        pending[1].to_string(),
    ];
    let (_, transport, _) = launch_serving(&dirs, None, true, &served, cx);
    let (panel, _, cx) = open_review(cx);
    cx.simulate_input("Not this time.");
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);

    click("review-discard", cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(summary(&panel, cx), "", "the field is empty");
    assert_eq!(kept(&key, cx), None, "discarding clears the draft");
    assert_eq!(stored_drafts(&dirs), 0, "and its row");
}

/// What the Issues screen of ada/widgets asks: its list, and no issue templates.
fn issues_screen() -> Vec<String> {
    vec![
        crate::issues::probe(),
        crate::issues::open_page(&[crate::issues::row(12, "The widget squeaks")], true),
        no_issue_templates(),
    ]
}

/// What the new-issue sheet asks each time it opens.
fn no_issue_templates() -> String {
    crate::pull_requests::exchange(
        serde_json::json!({ "method": "GET",
            "url": "https://api.github.com/repos/ada/widgets/contents/.github/ISSUE_TEMPLATE" }),
        404,
        serde_json::json!({ "message": "Not Found" }),
    )
}

/// Opens the new-issue sheet with Ctrl+4, Ctrl+I; with the title it first drew.
fn open_new_issue(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> String {
    keys(cx, "ctrl-4");
    keys(cx, "ctrl-i");
    let screen = shell
        .read_with(cx, |shell, _| {
            shell
                .screen_view(lycoris_app::Screen::Issues)
                .and_then(|view| view.downcast::<lycoris_app::issues::IssuesScreen>().ok())
        })
        .expect("the Issues screen was built");
    let sheet = screen
        .read_with(cx, |screen, _| screen.create_sheet().cloned())
        .expect("Ctrl+I opened the new-issue sheet");
    sheet.read_with(cx, |sheet, cx| {
        sheet.title_field().read(cx).text().to_owned()
    })
}

/// A new issue's title typed and left is back in the sheet after a restart, and creating
/// the issue clears it.
#[gpui::test]
fn a_new_issue_draft_survives_a_restart_and_creating_clears_it(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let key = github_key(widgets(), DraftItem::NewIssue, DraftSlot::Comment);
    let dirs = Dirs::new();
    let repo = crate::issues::widgets();
    let (shell, _, cx) = launch_serving(&dirs, Some(&repo), true, &issues_screen(), first);
    assert_eq!(open_new_issue(&shell, cx), "");
    cx.simulate_input("Crash on start");
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);

    let mut served = issues_screen();
    served.push(crate::pull_requests::exchange(
        serde_json::json!({ "method": "POST", "url": "https://api.github.com/repos/ada/widgets/issues",
            "body": { "title": "Crash on start" } }),
        201,
        serde_json::json!({
            "id": 3_500_000_013_u64, "node_id": "I_widgets13", "number": 13,
            "title": "Crash on start", "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/13",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "ada", "id": 1 },
            "labels": [], "assignees": []
        }),
    ));
    // Creating refreshes the list, which now has #13 on top.
    served.extend(crate::issues::list_after_creating_13());
    served.push(crate::issues::detail_probe(13));
    served.push(crate::issues::detail(13, "Crash on start", "OPEN", None));
    let (shell, transport, cx) = launch_serving(&dirs, Some(&repo), true, &served, second);
    assert_eq!(open_new_issue(&shell, cx), "Crash on start");
    keys(cx, "enter");
    keys(cx, "ctrl-enter");
    assert!(
        !transport
            .unused()
            .contains(&"POST https://api.github.com/repos/ada/widgets/issues".to_owned()),
        "the issue was created"
    );
    assert_eq!(kept(&key, cx), None, "creating clears the draft");
    assert_eq!(stored_drafts(&dirs), 0, "and its row");
}

/// Opens the create-pull-request dialog with Ctrl+R; with the title it first drew.
fn open_new_pull(
    shell: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> (Entity<CreatePullRequestDialog>, String) {
    keys(cx, "ctrl-r");
    let dialog = shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<CreatePullRequestDialog>().ok())
        .expect("Ctrl+R opened the create dialog");
    let title = dialog.read_with(cx, |dialog, cx| {
        dialog.title_field().read(cx).text().to_owned()
    });
    (dialog, title)
}

/// A new pull request's title typed over the proposed one is back after a restart, and
/// creating the pull request clears it.
#[gpui::test]
fn a_new_pull_request_draft_survives_a_restart_and_creating_clears_it(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    use crate::pull_requests::{
        PULLS, check_run, checks, exchange, get, no_collaborators, no_rules, no_templates, pull,
        repository,
    };
    let key = github_key(
        widgets(),
        DraftItem::NewPull {
            head: "feature".to_owned(),
        },
        DraftSlot::Comment,
    );
    let dirs = Dirs::new();
    let (repo, _bare) = crate::pull_requests::fixture(false);
    let dialog_reads = [repository(), no_templates(), no_collaborators()];
    let (shell, _, cx) = launch_serving(&dirs, Some(&repo), true, &dialog_reads, first);
    let (dialog, proposed) = open_new_pull(&shell, cx);
    assert_eq!(proposed, "Add the widget", "the commit's subject");
    let title = dialog.read_with(cx, |dialog, _| dialog.title_field().clone());
    cx.update(|window, cx| window.focus(&title.focus_handle(cx), cx));
    keys(cx, "ctrl-a");
    cx.simulate_input("Spin the widget");
    cx.run_until_parked();
    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);

    let mut served = dialog_reads.to_vec();
    served.push(exchange(
        serde_json::json!({ "method": "POST", "url": "https://api.github.com/repos/ada/widgets/pulls",
            "body": { "title": "Spin the widget", "head": "feature", "base": "main" } }),
        201,
        pull(12, false),
    ));
    // Created, the branch is published and followed: its pull request, its checks and its
    // rules (none).
    served.push(get(PULLS, serde_json::json!([pull(12, false)])));
    served.extend(checks(vec![check_run("build", "success", 41)]));
    served.push(no_rules("feature"));
    let (shell, transport, cx) = launch_serving(&dirs, Some(&repo), true, &served, second);
    let (dialog, kept_title) = open_new_pull(&shell, cx);
    assert_eq!(kept_title, "Spin the widget");
    let body = dialog.read_with(cx, |dialog, _| dialog.body_field().clone());
    cx.update(|window, cx| window.focus(&body.focus_handle(cx), cx));
    keys(cx, "ctrl-enter");
    assert!(
        !transport
            .unused()
            .contains(&"POST https://api.github.com/repos/ada/widgets/pulls".to_owned()),
        "the pull request was created"
    );
    assert_eq!(kept(&key, cx), None, "creating clears the draft");
    assert_eq!(stored_drafts(&dirs), 0, "and its row");
}

/// Serves `replay`, except that a `POST` to a repository's `issues` waits until
/// [`HeldCreate::release`]: the time between "Create issue" and GitHub's answer.
struct HeldCreate {
    replay: Arc<ReplayTransport>,
    held: parking_lot::Mutex<Vec<HeldRequest>>,
}

/// A request [`HeldCreate`] holds, with where its answer goes.
type HeldRequest = (
    lycoris_github::Request,
    futures::channel::oneshot::Sender<
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    >,
);

impl HeldCreate {
    /// Lets GitHub answer what was held.
    fn release(&self) {
        use futures::FutureExt as _;
        use lycoris_github::Transport as _;
        for (request, answer) in std::mem::take(&mut *self.held.lock()) {
            let response =
                self.replay.send(request).now_or_never().unwrap_or_else(|| {
                    Err(lycoris_github::TransportError::Other("not ready".into()))
                });
            let _ = answer.send(response);
        }
    }
}

impl lycoris_github::Transport for HeldCreate {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        use futures::FutureExt as _;
        let creates =
            request.method().as_str() == "POST" && request.url().path().ends_with("/issues");
        if !creates {
            return self.replay.send(request);
        }
        let (sender, receiver) = futures::channel::oneshot::channel();
        self.held.lock().push((request, sender));
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(lycoris_github::TransportError::Other("dropped".into())))
        }
        .boxed()
    }
}

/// [`launch_serving`] over `repo`, signed in, with creating an issue held ([`HeldCreate`]).
fn launch_holding_creates<'a>(
    dirs: &Dirs,
    repo: &TestRepo,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (Entity<Shell>, Arc<HeldCreate>, &'a mut VisualTestContext) {
    let mut all = vec![viewer(), quiet_inbox()];
    all.extend(exchanges.iter().cloned());
    let exchanges = all.join(",");
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{exchanges}] }}"#)).unwrap(),
    );
    let held = Arc::new(HeldCreate {
        replay,
        held: parking_lot::Mutex::new(Vec::new()),
    });
    let paths = dirs.paths.clone();
    let home = repo.home().to_owned();
    let served: Arc<dyn lycoris_github::Transport> = held.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    (shell, held, cx)
}

/// Cancelling the new-issue sheet while its request is on its way does not stop the request:
/// GitHub still makes the issue. Its draft goes then, sheet or no sheet; left behind, the
/// next "New issue" would show it again and offer a second copy of the issue.
#[gpui::test]
fn an_issue_created_after_its_sheet_was_cancelled_leaves_no_draft(cx: &mut TestAppContext) {
    let key = github_key(widgets(), DraftItem::NewIssue, DraftSlot::Comment);
    let dirs = Dirs::new();
    let repo = crate::issues::widgets();
    let create = "https://api.github.com/repos/ada/widgets/issues";
    let mut served = issues_screen();
    served.push(crate::pull_requests::exchange(
        serde_json::json!({ "method": "POST", "url": create,
            "body": { "title": "Crash on start" } }),
        201,
        serde_json::json!({
            "id": 3_500_000_013_u64, "node_id": "I_widgets13", "number": 13,
            "title": "Crash on start", "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/13",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "ada", "id": 1 },
            "labels": [], "assignees": []
        }),
    ));
    // The list hears of the write, sheet or no sheet, and reads its first page again.
    served.extend(crate::issues::list_after_creating_13());
    let (shell, held, cx) = launch_holding_creates(&dirs, &repo, &served, cx);
    assert_eq!(open_new_issue(&shell, cx), "");
    cx.simulate_input("Crash on start");
    cx.run_until_parked();
    keys(cx, "enter");
    keys(cx, "ctrl-enter");
    assert_eq!(held.held.lock().len(), 1, "the request is on its way");
    let waiting = kept(&key, cx);
    assert!(
        matches!(&waiting, Some(Draft::Titled { title, .. }) if title.trim() == "Crash on start"),
        "the draft stays while GitHub has not answered: {waiting:?}"
    );

    click("issue-create-cancel", cx);
    let screen = shell
        .read_with(cx, |shell, _| {
            shell
                .screen_view(lycoris_app::Screen::Issues)
                .and_then(|view| view.downcast::<lycoris_app::issues::IssuesScreen>().ok())
        })
        .expect("the Issues screen was built");
    assert!(
        screen.read_with(cx, |screen, _| screen.create_sheet().is_none()),
        "Cancel closes the sheet"
    );
    held.release();
    cx.run_until_parked();
    assert!(
        !held.replay.unused().contains(&format!("POST {create}")),
        "GitHub made the issue"
    );
    assert_eq!(
        kept(&key, cx),
        None,
        "an issue that exists has no draft left"
    );
}

/// The sheet is cancelled while its issue is on its way, opened again, and the user writes a
/// different issue. GitHub's answer to the first one leaves that text alone.
#[gpui::test]
fn an_issue_written_while_the_last_one_is_sent_keeps_its_draft(cx: &mut TestAppContext) {
    let key = github_key(widgets(), DraftItem::NewIssue, DraftSlot::Comment);
    let dirs = Dirs::new();
    let repo = crate::issues::widgets();
    let mut served = issues_screen();
    // The sheet opens twice.
    served.push(no_issue_templates());
    served.push(crate::pull_requests::exchange(
        serde_json::json!({ "method": "POST",
            "url": "https://api.github.com/repos/ada/widgets/issues",
            "body": { "title": "Crash on start" } }),
        201,
        serde_json::json!({
            "id": 3_500_000_013_u64, "node_id": "I_widgets13", "number": 13,
            "title": "Crash on start", "state": "open", "state_reason": null,
            "html_url": "https://github.com/ada/widgets/issues/13",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "ada", "id": 1 },
            "labels": [], "assignees": []
        }),
    ));
    served.extend(crate::issues::list_after_creating_13());
    let (shell, held, cx) = launch_holding_creates(&dirs, &repo, &served, cx);
    assert_eq!(open_new_issue(&shell, cx), "");
    cx.simulate_input("Crash on start");
    cx.run_until_parked();
    keys(cx, "enter");
    keys(cx, "ctrl-enter");
    assert_eq!(held.held.lock().len(), 1, "the request is on its way");
    click("issue-create-cancel", cx);

    assert_eq!(open_new_issue(&shell, cx).trim(), "Crash on start");
    keys(cx, "ctrl-a");
    cx.simulate_input("Typo in the guide");
    cx.run_until_parked();
    held.release();
    cx.run_until_parked();

    let left = kept(&key, cx);
    assert!(
        matches!(&left, Some(Draft::Titled { title, .. }) if title == "Typo in the guide"),
        "{left:?}"
    );
}

/// The new-issue sheet, while it is open.
fn issue_sheet(
    shell: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> Entity<lycoris_app::issues::IssueCreateView> {
    shell
        .read_with(cx, |shell, _| {
            shell
                .screen_view(lycoris_app::Screen::Issues)
                .and_then(|view| view.downcast::<lycoris_app::issues::IssuesScreen>().ok())
        })
        .and_then(|screen| screen.read_with(cx, |screen, _| screen.create_sheet().cloned()))
        .expect("the new-issue sheet is open")
}

/// The new-issue sheet's body as it stands.
fn issue_body(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> String {
    issue_sheet(shell, cx).read_with(cx, |sheet, cx| {
        sheet.body_field().read(cx).text().to_owned()
    })
}

/// The text of a blank issue comes back with its sheet where the repository's first template
/// is a form, and survives a look at that template: nothing the sheet does by itself
/// replaces typed text, nor the kept draft with it.
#[gpui::test]
fn a_blank_issues_text_survives_a_repository_with_an_issue_form(cx: &mut TestAppContext) {
    let key = github_key(widgets(), DraftItem::NewIssue, DraftSlot::Comment);
    let dirs = Dirs::new();
    let repo = crate::issues::widgets();
    // The list is read again when the sheet closes.
    let mut served = vec![
        crate::issues::probe(),
        crate::issues::open_page(&[crate::issues::row(12, "The widget squeaks")], true),
        crate::issues::probe(),
        crate::issues::open_page(&[crate::issues::row(12, "The widget squeaks")], true),
    ];
    // The sheet opens twice.
    served.extend(crate::issues::templates());
    served.extend(crate::issues::templates());
    let (shell, _, cx) = launch_serving(&dirs, Some(&repo), true, &served, cx);
    assert_eq!(open_new_issue(&shell, cx), "");
    cx.simulate_input("Spin");
    // The form comes first; "Blank issue" is the entry after it.
    click("issue-template", cx);
    keys(cx, "down enter");
    let body = issue_sheet(&shell, cx).read_with(cx, |sheet, _| sheet.body_field().clone());
    cx.update(|window, cx| window.focus(&body.focus_handle(cx), cx));
    cx.run_until_parked();
    cx.simulate_input("It stops after an hour.");
    cx.run_until_parked();
    assert_eq!(issue_body(&shell, cx), "It stops after an hour.");
    click("issue-create-cancel", cx);

    // Opened again, a word more in the title leaves the text alone.
    assert_eq!(open_new_issue(&shell, cx), "Spin");
    assert_eq!(issue_body(&shell, cx), "It stops after an hour.");
    keys(cx, "end");
    cx.simulate_input("ning");
    cx.run_until_parked();
    let left = kept(&key, cx);
    assert!(
        matches!(&left, Some(Draft::Titled { title, body })
            if title == "Spinning" && body == "It stops after an hour."),
        "{left:?}"
    );

    // A look at the form and back.
    click("issue-template", cx);
    keys(cx, "up enter");
    click("issue-template", cx);
    keys(cx, "down enter");
    assert_eq!(issue_body(&shell, cx), "It stops after an hour.");
}
