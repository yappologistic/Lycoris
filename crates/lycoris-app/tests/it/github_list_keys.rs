//! The keys github.com taught, on the screens that had none for them.
//!
//! - `Ctrl+Shift+G` opens what is in view on GitHub (the pull request shown, the issue under
//!   the cursor), not always the repository's home. The Code and Releases screens' share of
//!   the key is in `code.rs`.
//! - `J` and `K` move a list's cursor like Down and Up.
//! - `G` then a letter shows a screen, and a `g` typed into a field is a letter.
//! - `R` opens the review panel of an open pull request, and an `r` typed into a field is
//!   a letter.
//!
//! Every assertion follows a key press; the page a key opens is read from the test
//! platform (`opened_url`), so nothing leaves the process.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Focusable as _, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::code::CodeScreen;
use lycoris_app::history::HistoryScreen;
use lycoris_app::inbox::InboxScreen;
use lycoris_app::issues::IssuesScreen;
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_git::Oid;
use serde_json::json;

use crate::issues::{open_page, probe, row, widgets};
use crate::pull_requests::get;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::TestApp;

/// Three commits and a few files: enough rows for a cursor to move in History and in the
/// Code screen's tree.
const THREE_COMMITS: &str = "write a.txt one\ncommit first\nwrite b.txt two\ncommit second\n\
     write c.txt three\ncommit third";

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn shown(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

/// The commit under History's cursor.
fn history_cursor(app: &TestApp, cx: &mut VisualTestContext) -> Option<Oid> {
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen was built");
    history.read_with(cx, |history, cx| {
        history.selected_commits(cx).first().copied()
    })
}

/// The path under the Code tree's cursor.
fn tree_cursor(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    let code = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Code))
        .and_then(|view| view.downcast::<CodeScreen>().ok())
        .expect("the Code screen was built");
    code.read_with(cx, |code, _| code.selected().map(ToString::to_string))
}

/// `J` and `K` are Down and Up in History's commit list and in the Code screen's tree.
#[gpui::test]
fn j_and_k_move_the_cursor_in_history_and_in_the_code_tree(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_COMMITS, cx);
    let oid = |rev: &str| -> Oid { app.repo().rev_parse(rev).parse().expect("an object id") };

    press("ctrl-2", cx);
    assert_eq!(shown(&app, cx), Screen::History);
    press("down", cx);
    let start = history_cursor(&app, cx);
    assert!(start.is_some(), "Down put the cursor on a commit");
    press("up", cx);
    press("up", cx);
    assert_eq!(history_cursor(&app, cx), Some(oid("HEAD")), "at the top");
    press("j", cx);
    assert_eq!(history_cursor(&app, cx), Some(oid("HEAD~1")), "J is Down");
    press("j", cx);
    assert_eq!(history_cursor(&app, cx), Some(oid("HEAD~2")));
    press("k", cx);
    assert_eq!(history_cursor(&app, cx), Some(oid("HEAD~1")), "K is Up");

    press("ctrl-7", cx);
    assert_eq!(shown(&app, cx), Screen::Code);
    press("j", cx);
    assert_eq!(tree_cursor(&app, cx).as_deref(), Some("a.txt"));
    press("j", cx);
    assert_eq!(tree_cursor(&app, cx).as_deref(), Some("b.txt"), "J is Down");
    press("k", cx);
    assert_eq!(tree_cursor(&app, cx).as_deref(), Some("a.txt"), "K is Up");
}

/// `G` then `C` shows the Code screen from anywhere outside a field; in a field both keys
/// are letters and the screen stays.
#[gpui::test]
fn g_then_c_shows_the_code_screen_and_typing_g_in_a_field_types_g(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_COMMITS, cx);
    press("ctrl-2", cx);
    assert_eq!(shown(&app, cx), Screen::History);
    press("g c", cx);
    assert_eq!(shown(&app, cx), Screen::Code, "G then C");

    // In the code search's field the same keys are text.
    press("ctrl-2", cx);
    press("ctrl-7", cx);
    press("/", cx);
    press("g c", cx);
    let code = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Code))
        .and_then(|view| view.downcast::<CodeScreen>().ok())
        .expect("the Code screen was built");
    let typed = code.read_with(cx, |code, cx| {
        code.search().read(cx).field().read(cx).text().to_owned()
    });
    assert_eq!(typed, "gc", "typed into the search field");

    // And in the palette's field: nothing navigates.
    press("escape", cx);
    press("ctrl-1", cx);
    assert_eq!(shown(&app, cx), Screen::Changes);
    press("ctrl-k", cx);
    press("g c", cx);
    assert_eq!(shown(&app, cx), Screen::Changes, "typed into the palette");
}

/// The Issues list: `J` moves the cursor, `Ctrl+Shift+G` opens the issue under it (not the
/// repository's home), and `G` then `C` leaves for the Code screen even though the list
/// sits in a `Menu` key context for its arrows.
#[gpui::test]
fn the_issue_list_takes_j_and_k_and_ctrl_shift_g_opens_the_issue_under_the_cursor(
    cx: &mut TestAppContext,
) {
    let notifications = get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    );
    let rows = [
        row(12, "The widget stops spinning"),
        row(11, "Document the spin rate"),
    ];
    let repo = widgets();
    // `G` then `C` ends on the Code screen, which reads the repository's About and
    // contributors, and its README from GitHub (the clone has none): GitHub has none either.
    let no_readme = crate::pull_requests::exchange(
        json!({
            "method": "GET",
            "url": format!(
                "https://api.github.com/repos/ada/widgets/readme?ref={}",
                repo.rev_parse("HEAD")
            )
        }),
        404,
        json!({ "message": "Not Found", "status": "404" }),
    );
    let exchanges = vec![
        viewer(),
        notifications,
        probe(),
        open_page(&rows, true),
        crate::code::about(),
        crate::code::contributors(),
        no_readme,
    ];
    let (app, _transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();

    press("ctrl-4", cx);
    assert_eq!(shown(&app, cx), Screen::Issues);
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Issues))
        .and_then(|view| view.downcast::<IssuesScreen>().ok())
        .expect("the Issues screen was built");
    let cursor = |cx: &mut VisualTestContext| {
        screen.read_with(cx, |screen, cx| {
            screen.list().and_then(|list| list.read(cx).selected())
        })
    };
    press("down", cx);
    press("up", cx);
    assert_eq!(cursor(cx), Some(12), "the cursor is on the newest issue");
    press("j", cx);
    assert_eq!(cursor(cx), Some(11), "J is Down");
    press("k", cx);
    assert_eq!(cursor(cx), Some(12), "K is Up");
    press("j", cx);

    press("ctrl-shift-g", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/issues/11"),
        "the issue under the cursor, not the repository"
    );

    press("g c", cx);
    assert_eq!(shown(&app, cx), Screen::Code, "G then C from the list");
}

/// The issue list's row menu shows Ctrl+Shift+G beside "Open on GitHub", as the
/// pull request list's does.
#[gpui::test]
fn the_issue_menu_shows_the_key_of_open_on_github(cx: &mut TestAppContext) {
    let notifications = get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    );
    let rows = [row(12, "The widget stops spinning")];
    let exchanges = vec![viewer(), notifications, probe(), open_page(&rows, true)];
    let (app, _transport, cx) = open_app(Some(widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    press("ctrl-4", cx);
    press("down", cx);
    press("shift-f10", cx);
    let menu = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Issues))
        .and_then(|view| view.downcast::<IssuesScreen>().ok())
        .and_then(|screen| {
            screen.read_with(cx, |screen, cx| {
                screen
                    .list()
                    .and_then(|list| list.read(cx).row_menu().cloned())
            })
        })
        .expect("the issue's menu is open");
    assert_eq!(
        crate::pull_request_list::menu_shortcut(&menu, "Open on GitHub", cx).as_deref(),
        Some("Ctrl+Shift+G")
    );
    assert_eq!(
        crate::pull_request_list::menu_shortcut(&menu, "Open", cx).as_deref(),
        Some("Enter")
    );
}

fn pull_detail(
    app: &TestApp,
    cx: &mut VisualTestContext,
) -> gpui::Entity<lycoris_app::pull_request_list::PullRequestDetail> {
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::PullRequests))
        .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
        .expect("the Pull requests screen was built");
    screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("a pull request is open")
}

/// On a pull request `Ctrl+Shift+G` opens that pull request: the clone here is ada/widgets
/// and the pull request shown is octocat/Hello-World#1347, so the repository's home or the
/// checked-out branch's pull request would be another page.
#[gpui::test]
fn ctrl_shift_g_on_a_pull_request_opens_that_pull_request(cx: &mut TestAppContext) {
    let (app, _transport, cx) =
        crate::pull_request_detail::signed_in(crate::pull_request_detail::conversation(), cx);
    crate::pull_request_detail::open(cx);
    cx.run_until_parked();
    assert_eq!(shown(&app, cx), Screen::PullRequests);
    pull_detail(&app, cx);

    press("ctrl-shift-g", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octocat/Hello-World/pull/1347")
    );
}

/// `R` opens the review panel of the open pull request (what the header's "Review changes"
/// button opens) with the keyboard in its summary; there, as in any field, `r` is a letter.
#[gpui::test]
fn r_opens_the_review_panel_and_is_a_letter_in_its_summary(cx: &mut TestAppContext) {
    let mut exchanges = crate::pull_request_detail::conversation();
    // The panel asks once whether a review of the viewer's is pending: none.
    exchanges.push(crate::line_comments::pending_read(None));
    let (app, _transport, cx) = crate::pull_request_detail::signed_in(exchanges, cx);
    crate::pull_request_detail::open(cx);
    cx.run_until_parked();
    let detail = pull_detail(&app, cx);
    assert!(!detail.read_with(cx, |detail, _| detail.review_panel_open()));
    press("r", cx);
    let summary = detail
        .read_with(cx, |detail, cx| {
            detail
                .review_panel()
                .map(|panel| panel.read(cx).summary_field().clone())
        })
        .expect("R opens the panel");
    assert!(
        cx.update(|window, cx| summary.focus_handle(cx).contains_focused(window, cx)),
        "the keyboard is in the summary"
    );

    press("r", cx);
    press("c", cx);
    assert_eq!(
        summary.read_with(cx, |summary, _| summary.text().to_owned()),
        "rc",
        "typed, not taken as keys"
    );
    assert!(detail.read_with(cx, |detail, _| detail.review_panel_open()));
}

/// `J` and `K` are Down and Up in the Inbox.
#[gpui::test]
fn the_inbox_takes_j_and_k(cx: &mut TestAppContext) {
    use crate::inbox::{listing, open_issue, subjects, thread};

    let newer = thread("41", "Issue", 77, "mention", true, 20);
    let older = thread("42", "Issue", 78, "mention", true, 10);
    let exchanges = vec![
        viewer(),
        // No repository: the first-run screen lists the account's repositories.
        get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
        listing(None, "W/\"e1\"", &[newer, older]),
        subjects(&[(77, open_issue()), (78, open_issue())]),
    ];
    let (app, _transport, cx) = open_app(None, &exchanges, None, cx);
    // The test platform opens windows inactive, and an inactive window sends no focus events.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    press("ctrl-6", cx);
    assert_eq!(shown(&app, cx), Screen::Inbox);
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Inbox))
        .and_then(|view| view.downcast::<InboxScreen>().ok())
        .expect("the Inbox was built");
    let cursor =
        |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.cursor().cloned());

    press("down", cx);
    press("up", cx);
    let top = cursor(cx);
    assert!(top.is_some(), "the cursor is on the first thread");
    press("j", cx);
    let below = cursor(cx);
    assert!(below.is_some() && below != top, "J is Down: {below:?}");
    press("k", cx);
    assert_eq!(cursor(cx), top, "K is Up");
}

/// `J` and `K` are Down and Up in the list of pull requests.
#[gpui::test]
fn the_pull_request_list_takes_j_and_k(cx: &mut TestAppContext) {
    use crate::pull_request_list::{REVIEW_SEARCH, draft, labelled, search};

    let rows = vec![
        labelled(12, "Add the widget"),
        draft(11, "Spin the widget faster"),
    ];
    let exchanges = vec![
        viewer(),
        crate::pull_requests::repository(),
        crate::pull_request_list::probe(),
        crate::pull_request_list::open_page(rows, 2, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    let (app, _transport, cx) = open_app(
        Some(crate::pull_request_list::widgets()),
        &exchanges,
        None,
        cx,
    );
    sign_in(cx);
    cx.run_until_parked();
    // Every pull request Enter opens, recorded in place of the detail opening.
    let opened = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.on_action(move |action: &OpenPullRequest, _| sink.borrow_mut().push(action.number));
    });

    press("ctrl-3", cx);
    assert_eq!(shown(&app, cx), Screen::PullRequests);
    // As with Down, the first key puts the cursor on the first row (#12).
    press("j", cx);
    press("j", cx);
    press("enter", cx);
    assert_eq!(opened.borrow().last().copied(), Some(11), "J is Down");
    press("k", cx);
    press("enter", cx);
    assert_eq!(opened.borrow().last().copied(), Some(12), "K is Up");
}

/// What showing the run list over `runs` (the newest first, run 31, a finished failure)
/// asks: the runs on `main` and the workflows once, what the account may do in the
/// repository (the run controls), and the detail of the run shown first, which GitHub lists
/// no jobs for.
fn run_list_reads(runs: &[serde_json::Value]) -> Vec<String> {
    use crate::actions::{finished_run_without_jobs, repository_access, runs_on_main, workflows};
    let mut exchanges = vec![runs_on_main(runs), workflows(), repository_access(true)];
    exchanges.extend(finished_run_without_jobs(31, 5, "failure"));
    exchanges
}

/// `J` and `K` are Down and Up in the list of workflow runs.
#[gpui::test]
fn the_run_list_takes_j_and_k(cx: &mut TestAppContext) {
    use crate::actions::run;

    // The newest run of two workflows: two rows.
    let runs = [
        run(31, 5, "completed", Some("failure")),
        run(29, 6, "completed", Some("success")),
    ];
    let (app, _transport, cx) = crate::actions::signed_in(run_list_reads(&runs), cx);
    press("ctrl-5", cx);
    assert_eq!(shown(&app, cx), Screen::Actions);
    let list = crate::actions::screen(&app, cx)
        .read_with(cx, |screen, _| screen.list().cloned())
        .expect("the runs are listed");
    let cursor = |cx: &mut VisualTestContext| list.read_with(cx, |list, _| list.selected());

    press("down", cx);
    press("up", cx);
    assert_eq!(cursor(cx), Some(31), "the cursor is on the newest run");
    press("j", cx);
    assert_eq!(cursor(cx), Some(29), "J is Down");
    press("k", cx);
    assert_eq!(cursor(cx), Some(31), "K is Up");
}

/// `J` and `K` are Down and Up in the list of changed files: Space stages the file they
/// moved the cursor to.
#[gpui::test]
fn the_changes_list_takes_j_and_k(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\nwrite b.txt one\nwrite c.txt one\ncommit initial\n\
         write a.txt two\nwrite b.txt two\nwrite c.txt two",
        cx,
    );
    cx.run_until_parked();
    assert_eq!(shown(&app, cx), Screen::Changes);
    let click = |selector: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    let staged = || app.repo().git(&["diff", "--cached", "--name-only"]);

    click("changes-row-a.txt", cx);
    press("j", cx);
    press("space", cx);
    assert_eq!(staged().trim(), "b.txt", "J is Down: the file below a.txt");

    click("changes-row-c.txt", cx);
    press("k", cx);
    press("space", cx);
    assert_eq!(
        staged().trim(),
        "",
        "K is Up: b.txt again, unstaged by Space"
    );
}

/// Ctrl+Shift+G on the run list opens the run under the cursor on GitHub; the run shown
/// (the first, until another is opened) stays.
#[gpui::test]
fn ctrl_shift_g_on_the_run_list_opens_the_run_under_the_cursor(cx: &mut TestAppContext) {
    use crate::actions::{rows, run, shown_run};

    let runs = [
        run(31, 5, "completed", Some("failure")),
        run(29, 6, "completed", Some("success")),
    ];
    let (app, _transport, cx) = crate::actions::signed_in(run_list_reads(&runs), cx);
    press("ctrl-5", cx);
    assert_eq!(rows(&app, cx), [31, 29]);
    assert_eq!(shown_run(&app, cx).map(|(id, _)| id), Some(31));
    press("down", cx);
    press("ctrl-shift-g", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/actions/runs/29")
    );
    assert_eq!(
        shown_run(&app, cx).map(|(id, _)| id),
        Some(31),
        "the run shown stays"
    );
}

/// The run list's row menu shows Ctrl+Shift+G beside "Open on GitHub".
#[gpui::test]
fn the_run_menu_shows_the_key_of_open_on_github(cx: &mut TestAppContext) {
    use crate::actions::{run, screen};

    let runs = [run(31, 5, "completed", Some("failure"))];
    let (app, _transport, cx) = crate::actions::signed_in(run_list_reads(&runs), cx);
    press("ctrl-5", cx);
    press("shift-f10", cx);
    let menu = screen(&app, cx)
        .read_with(cx, |screen, cx| {
            screen
                .list()
                .and_then(|list| list.read(cx).row_menu().cloned())
        })
        .expect("the run's menu is open");
    assert_eq!(
        crate::pull_request_list::menu_shortcut(&menu, "Open on GitHub", cx).as_deref(),
        Some("Ctrl+Shift+G")
    );
}
