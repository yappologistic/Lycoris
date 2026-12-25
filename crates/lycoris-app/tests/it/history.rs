//! The History screen over real repositories, with git as the oracle: the list and its
//! marks, paging a 100k-commit history, the detail, every commit command (checkout, revert,
//! cherry-pick, reset, create here, copy, GitHub), the quick history edits and their undo,
//! and the refusals.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::history::{
    CheckoutCommit, CherryPick, EditHistoryFromHere, HistoryScreen, ResetToHere, RevertCommit,
    Scope, Show, ShowCommit, ViewOnGitHub,
};
use lycoris_app::rebase_editor::RebaseEditor;
use lycoris_git::{Interrupt, Oid, ToolCommand};
use lycoris_state::RemoteOnlyBranches;
use lycoris_testkit::{EMAIL, TestRepo};

use crate::operations::{dialog, last_toast};
use crate::support::{TestApp, active_model};

/// Four commits on `main`, each adding a file: `c0` to `c3`.
const FOUR: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2
write d.txt three
commit c3";

/// Shows the History screen and returns its view.
fn open(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// `git log` subjects from HEAD down.
fn subjects(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().unwrap()
}

/// Selects the commit `rev` in the list.
fn select(app: &TestApp, history: &Entity<HistoryScreen>, rev: &str, cx: &mut VisualTestContext) {
    let target = oid(app, rev);
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(target, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [target]
    );
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn undo(cx: &mut VisualTestContext) {
    press("ctrl-z", cx);
}

#[gpui::test]
fn lists_the_branch_newest_first_and_marks_unpushed_commits(cx: &mut TestAppContext) {
    let origin = TestRepo::script(
        "write a.txt zero
         commit c0
         write b.txt one
         commit c1",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "write c.txt two
         commit c2
         write d.txt three
         commit c3",
    );
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);

    let listed = history.read_with(cx, HistoryScreen::loaded_commits);
    let expected: Vec<Oid> = app
        .repo()
        .git(&["rev-list", "--topo-order", "HEAD"])
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    assert_eq!(listed, expected);
    assert!(history.read_with(cx, HistoryScreen::fully_loaded));

    let unpushed = |rev: &str, cx: &mut VisualTestContext| {
        let target = oid(&app, rev);
        history.read_with(cx, |history, cx| history.is_unpushed(target, cx))
    };
    assert_eq!(unpushed("HEAD", cx), Some(true));
    assert_eq!(unpushed("HEAD~1", cx), Some(true));
    assert_eq!(unpushed("HEAD~2", cx), Some(false), "on origin/main");
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")],
        "the list opens on HEAD"
    );
}

/// A linear history of `count` commits on `main`, written with fast-import, with a
/// commit-graph as `git gc` would leave it.
pub(crate) fn large_repository(count: usize) -> TestRepo {
    let repo = TestRepo::new();
    import_history(&repo, count, "commit");
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    repo.git(&["commit-graph", "write", "--reachable"]);
    repo
}

/// Makes `main` a history of `count` empty commits named after `word`, whatever it was before.
fn import_history(repo: &TestRepo, count: usize, word: &str) {
    let mut stream = String::with_capacity(count * 96);
    for n in 1..=count {
        let message = format!("{word} {n}");
        let _ = write!(
            stream,
            "commit refs/heads/main\nmark :{n}\ncommitter A <a@example.invalid> {} +0000\ndata {}\n{message}\n",
            1_700_000_000 + n,
            message.len()
        );
        if n > 1 {
            let _ = writeln!(stream, "from :{}", n - 1);
        }
        stream.push('\n');
    }
    repo.git_with_stdin(&["fast-import", "--quiet", "--force"], stream.as_bytes());
}

#[gpui::test]
fn a_large_history_shows_its_first_page_quickly_and_pages_on(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(100_000), cx);

    let started = Instant::now();
    let history = open(&app, cx);
    let elapsed = started.elapsed();
    let first = history.read_with(cx, HistoryScreen::shown_rows);
    assert!(first > 0, "the first page is shown");
    assert!(first < 100_000, "only a page is read");
    // The budget is 150 ms; on a machine busy with other work everything slows down, so the
    // bound is never below what git itself takes to read every commit of this history now,
    // under the same load. A first page that read the whole history would take longer
    // than that.
    let reading_everything = {
        let started = Instant::now();
        app.repo().git(&["log", "--format=%H %ct %an %s", "HEAD"]);
        started.elapsed()
    };
    let budget = Duration::from_millis(150).max(reading_everything);
    assert!(
        elapsed < budget,
        "the first page took {elapsed:?}; git read the whole history in {reading_everything:?}"
    );
    assert!(!history.read_with(cx, HistoryScreen::fully_loaded));

    // Walking down the list reads the next page before the end is reached.
    for _ in 0..first - 1 {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    let more = history.read_with(cx, HistoryScreen::shown_rows);
    assert!(more > first, "another page arrived: {first} -> {more}");
    let tip = app
        .repo()
        .git(&["rev-list", "-n", "1", &format!("HEAD~{}", first - 1)]);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [tip.trim().parse::<Oid>().unwrap()]
    );
}

/// Clicks the element `selector` after a fresh frame.
fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is shown"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Whether the commit-graph offer is drawn.
fn offer_shown(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("history-commit-graph-offer").is_some()
}

/// [`large_repository`] without its commit-graph, as git leaves a fresh clone, just over the
/// size where History offers to write one.
fn large_repository_without_graph() -> TestRepo {
    let repo = large_repository(lycoris_git::LARGE_HISTORY_COMMITS + 50);
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    repo
}

#[gpui::test]
fn a_large_history_without_a_commit_graph_offers_to_speed_it_up(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository_without_graph(), cx);
    let graph_file = app.repo().path().join(".git/objects/info/commit-graph");
    open(&app, cx);
    assert!(offer_shown(cx), "the banner offers a commit-graph");

    click("banner-action:Speed up", cx);

    assert!(graph_file.exists(), "git wrote the commit-graph");
    assert!(!offer_shown(cx), "the banner is gone once written");
}

#[gpui::test]
fn the_commit_graph_offer_can_be_dismissed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository_without_graph(), cx);
    let graph_file = app.repo().path().join(".git/objects/info/commit-graph");
    open(&app, cx);
    assert!(offer_shown(cx));

    click("history-commit-graph-offer-dismiss", cx);

    assert!(!offer_shown(cx));
    assert!(!graph_file.exists(), "nothing is written without asking");
}

#[gpui::test]
fn a_large_history_with_a_commit_graph_makes_no_offer(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(
        large_repository(lycoris_git::LARGE_HISTORY_COMMITS + 50),
        cx,
    );
    open(&app, cx);
    assert!(!offer_shown(cx));
}

#[gpui::test]
fn the_detail_follows_the_cursor_with_its_files(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         write b.txt one
         write src/c.txt two
         rm a.txt
         commit c1",
        cx,
    );
    let history = open(&app, cx);
    let detail = |cx: &mut VisualTestContext| {
        history.read_with(cx, |history, cx| {
            (history.detail_commit(cx), history.detail_files(cx))
        })
    };
    let files: Vec<String> = app
        .repo()
        .git(&["show", "--format=", "--name-only", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(detail(cx), (Some(oid(&app, "HEAD")), Some(files.clone())));
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        files.first().cloned(),
        "the first file's diff is shown"
    );

    press("down", cx);
    assert_eq!(
        detail(cx),
        (Some(oid(&app, "HEAD~1")), Some(vec!["a.txt".to_owned()]))
    );
}

#[gpui::test]
fn copy_sha_and_view_on_github(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        &format!("{FOUR}\ngit remote add origin https://github.com/octo/repo.git"),
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    press("ctrl-c", cx);
    let sha = app.repo().rev_parse("HEAD~1");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(sha.clone())
    );
    cx.dispatch_action(ViewOnGitHub);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url(),
        Some(format!("https://github.com/octo/repo/commit/{sha}"))
    );
}

#[gpui::test]
fn checkout_detaches_at_the_commit_and_undo_switches_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~2", cx);
    let target = app.repo().rev_parse("HEAD~2");
    cx.dispatch_action(CheckoutCommit);
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), target);
    assert!(
        !app.repo()
            .git_output(&["symbolic-ref", "-q", "HEAD"])
            .status
            .success(),
        "HEAD is detached"
    );
    undo(cx);
    assert_eq!(
        app.repo().git(&["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
}

#[gpui::test]
fn revert_adds_a_commit_that_undoes_the_selected_one(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    cx.dispatch_action(RevertCommit);
    cx.run_until_parked();
    assert_eq!(subjects(&app)[0], "Revert \"c2\"");
    assert!(
        !app.repo().path().join("c.txt").exists(),
        "c2's file is gone"
    );
    assert!(last_toast(cx).is_some_and(|toast| toast.title.contains("Reverted")));

    undo(cx);
    assert_eq!(subjects(&app), ["c3", "c2", "c1", "c0"]);
}

#[gpui::test]
fn reverting_a_merge_asks_which_side_to_keep(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         branch topic
         switch topic
         write t.txt topic
         commit on topic
         switch main
         write m.txt main
         commit on main
         merge --no-ff topic",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD", cx);
    cx.dispatch_action(RevertCommit);
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the side dialog opens"
    );
    press("enter", cx);
    assert!(subjects(&app)[0].starts_with("Revert \"Merge branch 'topic'"));
    assert!(
        !app.repo().path().join("t.txt").exists(),
        "topic's side is undone"
    );
    assert!(
        app.repo().path().join("m.txt").exists(),
        "main's side stays"
    );
}

#[gpui::test]
fn cherry_pick_applies_commits_from_another_branch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         branch topic
         switch topic
         write t.txt one
         commit t1
         write u.txt two
         commit t2
         switch main
         write m.txt main
         commit m1",
        cx,
    );
    let history = open(&app, cx);
    history.update(cx, |history, cx| history.set_scope(Scope::All, cx));
    cx.run_until_parked();
    select(&app, &history, "topic", cx);
    press("shift-down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "topic"), oid(&app, "topic~1")]
    );
    cx.dispatch_action(CherryPick);
    cx.run_until_parked();
    assert_eq!(
        subjects(&app),
        ["t2", "t1", "m1", "c0"],
        "applied oldest first"
    );

    undo(cx);
    assert_eq!(subjects(&app), ["m1", "c0"]);
}

#[gpui::test]
fn reset_moves_the_branch_keeping_changes_and_undo_restores_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    let target = app.repo().rev_parse("HEAD~2");
    select(&app, &history, "HEAD~2", cx);
    cx.dispatch_action(ResetToHere);
    cx.run_until_parked();
    press("enter", cx);
    assert_eq!(app.repo().rev_parse("HEAD"), target);
    assert!(
        app.repo().path().join("d.txt").exists(),
        "a mixed reset keeps the files"
    );
    assert!(app.repo().git(&["status", "--porcelain"]).contains("d.txt"));

    undo(cx);
    assert_eq!(app.repo().rev_parse("HEAD"), before);
}

/// The dialog names the branch it resets; one checked out in a terminal since is left alone.
#[gpui::test]
fn a_reset_never_moves_a_branch_checked_out_since_the_dialog_opened(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    select(&app, &history, "HEAD~2", cx);
    cx.dispatch_action(ResetToHere);
    cx.run_until_parked();
    app.repo().git(&["checkout", "-q", "-b", "elsewhere"]);
    press("enter", cx);

    assert_eq!(app.repo().rev_parse("elsewhere"), before);
    assert_eq!(app.repo().rev_parse("main"), before);
    let toast = last_toast(cx).expect("the refusal is said");
    let said = format!("{} {}", toast.title, toast.detail.unwrap_or_default());
    assert!(said.contains("elsewhere"), "{said}");
}

#[gpui::test]
fn create_branch_and_tag_here_open_their_dialogs(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    press("b", cx);
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_some()));
    press("escape", cx);
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    select(&app, &history, "HEAD~1", cx);
    press("t", cx);
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_some()));
}

#[gpui::test]
fn squash_into_parent_combines_messages_and_undo_restores(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    press("s", cx);
    assert!(history.read_with(cx, HistoryScreen::is_editing_message));
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c2", "c1", "c0"]);
    let message = app.repo().git(&["log", "-1", "--format=%B"]);
    assert!(
        message.contains("c3"),
        "the messages are combined: {message:?}"
    );
    assert!(app.repo().path().join("d.txt").exists());
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")],
        "the squashed commit is selected"
    );

    undo(cx);
    assert_eq!(subjects(&app), ["c3", "c2", "c1", "c0"]);
}

#[gpui::test]
fn fixup_melds_a_run_into_its_oldest_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let _history = open(&app, cx);
    press("shift-down", cx);
    press("f", cx);
    assert_eq!(subjects(&app), ["c2", "c1", "c0"]);
    assert_eq!(app.repo().git(&["log", "-1", "--format=%B"]).trim(), "c2");
    assert!(app.repo().path().join("d.txt").exists());
}

#[gpui::test]
fn drop_leaves_the_commit_out(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    press("delete", cx);
    assert_eq!(subjects(&app), ["c3", "c1", "c0"]);
    assert!(!app.repo().path().join("c.txt").exists());
}

#[gpui::test]
fn move_up_and_down_reorder_and_keep_the_moved_commit_selected(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    press("alt-up", cx);
    assert_eq!(subjects(&app), ["c2", "c3", "c1", "c0"]);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")],
        "c2 moved to the top and stays selected"
    );
    press("alt-down", cx);
    assert_eq!(subjects(&app), ["c3", "c2", "c1", "c0"]);
}

#[gpui::test]
fn reword_gives_the_commit_a_new_message(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    press("f2", cx);
    assert!(history.read_with(cx, HistoryScreen::is_editing_message));
    press("ctrl-a", cx);
    cx.simulate_input("Add the c file");
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c3", "Add the c file", "c1", "c0"]);
}

#[gpui::test]
fn keys_typed_right_after_f2_go_to_the_message_editor(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    // One batch: Ctrl+A and the text arrive before the message has been read.
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("Add the c file");
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c3", "Add the c file", "c1", "c0"]);
}

#[gpui::test]
fn text_typed_before_the_message_is_read_replaces_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    // The letters arrive in the same batch as F2, before the old message is read.
    cx.simulate_keystrokes("f2 n e w");
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c3", "new", "c1", "c0"]);
}

#[gpui::test]
fn keys_typed_right_after_s_go_to_the_message_editor(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD", cx);
    cx.simulate_keystrokes("s ctrl-a");
    cx.simulate_input("c2 and c3");
    press("ctrl-enter", cx);
    assert_eq!(subjects(&app), ["c2 and c3", "c1", "c0"]);
}

#[gpui::test]
fn a_range_with_a_merge_is_refused_without_changes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         write b.txt one
         commit c1
         branch topic
         switch topic
         write t.txt topic
         commit on topic
         switch main
         write m.txt main
         commit on main
         merge --no-ff topic
         write z.txt last
         commit after",
        cx,
    );
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    select(&app, &history, "HEAD~1^1", cx);
    press("delete", cx);
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing changed");
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Can't edit history that contains merge commits")
    );
}

#[gpui::test]
fn rewriting_pushed_commits_asks_first(cx: &mut TestAppContext) {
    let origin = TestRepo::script(FOUR);
    let (app, cx) = TestApp::with(TestRepo::clone_of(&origin), cx);
    let history = open(&app, cx);
    let before = app.repo().rev_parse("HEAD");
    select(&app, &history, "HEAD~1", cx);
    press("delete", cx);
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed-history confirmation opens"
    );
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing changed yet");
}

#[gpui::test]
fn edit_history_from_here_opens_the_rebase_editor_at_the_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    cx.dispatch_action(EditHistoryFromHere);
    cx.run_until_parked();
    let editor = dialog::<RebaseEditor>(&app, cx).expect("the rebase editor opens");
    let rows: Vec<String> = editor.read_with(cx, |editor, _| {
        editor
            .plan()
            .items
            .iter()
            .map(|item| item.summary.to_string())
            .collect()
    });
    assert_eq!(
        rows,
        ["c2", "c3"],
        "the selected commit and everything above it"
    );
}

#[gpui::test]
fn enter_on_a_commit_without_file_changes_still_leaves_the_keyboard_working(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(&format!("{FOUR}\ngit commit --allow-empty -m empty"), cx);
    let history = open(&app, cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")]
    );
    // Enter moves into the (empty) files; Esc comes back to the list, where ↓ works.
    press("enter", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_files),
        Some(Vec::new())
    );
    press("escape down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD~1")]
    );
}

#[gpui::test]
fn a_missing_repository_shows_the_gate_and_keeps_keys_working(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    open(&app, cx);
    assert!(cx.debug_bounds("repository-gate").is_none());
    std::fs::rename(app.repo().path(), app.dirs.home().join("moved")).unwrap();
    press("f5", cx);
    assert!(
        cx.debug_bounds("repository-gate").is_some(),
        "History explains why there is no history"
    );
    // The focus the shell gave the screen is drawn around the gate, so keys still dispatch.
    press("ctrl-1", cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes
    );
}

/// Sends `ShowCommit` from wherever the app is (go to anything does) and returns the
/// History screen it shows.
fn show_commit(app: &TestApp, target: Oid, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    // Code-only (it carries a commit): no key to press.
    cx.dispatch_action(ShowCommit { oid: target });
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::History
    );
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("a history screen")
}

#[gpui::test]
fn show_commit_pages_until_a_deep_commit_is_loaded_and_selects_it(cx: &mut TestAppContext) {
    // Pages hold 500 commits: the target is on the sixth of ten.
    let (app, cx) = TestApp::with(large_repository(5_000), cx);
    let target = oid(&app, "HEAD~2700");
    let history = show_commit(&app, target, cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [target]
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_commit),
        Some(target),
        "the detail shows it"
    );
    assert!(
        !history.read_with(cx, HistoryScreen::fully_loaded),
        "paging stopped once the commit was loaded"
    );
}

#[gpui::test]
fn show_commit_widens_the_list_to_every_branch_for_a_commit_off_head(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        &format!("{FOUR}\nbranch topic\nswitch topic\nwrite e.txt side\ncommit side\nswitch main"),
        cx,
    );
    let history = open(&app, cx);
    let side = oid(&app, "topic");
    assert!(
        !history.read_with(cx, |history, cx| history.loaded_commits(cx).contains(&side)),
        "the current branch's history does not hold it"
    );
    let history = show_commit(&app, side, cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [side]
    );

    // A commit HEAD reaches keeps the scope as it is.
    let main_tip = oid(&app, "main");
    history.read_with(cx, |history, cx| {
        assert!(history.loaded_commits(cx).contains(&main_tip));
    });
    let history = show_commit(&app, oid(&app, "main~2"), cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "main~2")]
    );
}

#[gpui::test]
fn the_diff_menu_opens_the_file_on_github_at_the_cursor_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write \"notes/read me.txt\" 1\\n2\\n3\\n4\\n5
         commit first
         write \"notes/read me.txt\" 1\\n2\\nthree\\n4\\n5
         commit second
         git remote add origin https://github.com/octo/repo.git",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD", cx);
    let pane = history.read_with(cx, HistoryScreen::diff_pane);
    pane.update(cx, |pane, cx| pane.go_to_line(3, cx));
    cx.run_until_parked();

    let more = cx
        .debug_bounds("diff-more")
        .expect("the diff header is drawn");
    cx.simulate_click(more.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    // "Open on GitHub at this line" is the menu's last entry.
    press("end enter", cx);
    let sha = app.repo().rev_parse("HEAD");
    assert_eq!(
        cx.opened_url(),
        Some(format!(
            "https://github.com/octo/repo/blob/{sha}/notes/read%20me.txt#L3"
        ))
    );
}

#[gpui::test]
fn the_palettes_go_to_line_moves_the_focused_diffs_cursor(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write notes.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10
         commit first
         write notes.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\nnine\\n10
         commit second",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD", cx);
    let pane = history.read_with(cx, HistoryScreen::diff_pane);
    pane.update_in(cx, |pane, window, cx| {
        window.focus(&gpui::Focusable::focus_handle(pane, cx), cx);
    });
    cx.run_until_parked();

    // What the palette's `:7` dispatches from the focus it had before it opened.
    cx.dispatch_action(lycoris_app::palette::GoToLine { line: 7 });
    cx.run_until_parked();

    let cursor_line = pane.read_with(cx, |pane, cx| {
        let view = pane.view().read(cx);
        let id = view.cursor_line()?;
        view.file()?
            .hunks()
            .get(id.hunk)?
            .lines
            .get(id.line)?
            .new_line
    });
    assert_eq!(cursor_line, Some(7), "the context line 7 the hunk shows");
}

#[gpui::test]
fn the_working_copy_row_shows_while_the_tree_has_changes_and_opens_changes(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let history = open(&app, cx);
    assert!(
        cx.debug_bounds("history-working-copy").is_none(),
        "a clean tree has no working-copy row"
    );

    app.repo().write("a.txt", "changed");
    app.repo().write("new.txt", "new");
    let model = active_model(cx).expect("a repository is open");
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::STATUS, cx);
    });
    cx.run_until_parked();
    let row = cx
        .debug_bounds("history-working-copy")
        .expect("the row shows once the tree has changes");
    let before = history.read_with(cx, HistoryScreen::selected_commits);

    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        before,
        "the row is not a commit: the selection stays"
    );
}

/// A short commit over an older one whose body is `lines` numbered lines, over a first
/// commit with a two-line body. The long message goes in through `git commit -F` from a
/// file in `.git`, outside the tree.
fn long_message_repo(lines: usize) -> TestRepo {
    let body = (1..=lines).fold(String::new(), |mut body, line| {
        // Writing into a `String` cannot fail.
        let _ = write!(
            body,
            "\\nBody line {line} explains a little more of the change."
        );
        body
    });
    TestRepo::script(&format!(
        "write a.txt zero
         git add -A
         git commit -q -m \"Short body\" -m \"One line of body.\"
         write src/b.rs pub fn b() {{}}\\n
         write .git/LONG_MESSAGE Rework the fetch scheduler\\n{body}
         git add -A
         git commit -q -F .git/LONG_MESSAGE
         write c.txt two
         commit Newest"
    ))
}

/// Draws one more frame, as the platform does when a view asks for the next frame (the
/// detail does once it has measured a body against its clamp); the test platform delivers
/// none by itself.
fn next_frame(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// The bounds of the element with debug selector `selector`, which must be drawn.
fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// Asserts the files and diff under the message keep at least their minimum height and lie
/// wholly inside the detail, so the diff stays usable.
fn assert_files_usable(cx: &mut VisualTestContext, when: &str) {
    let detail = drawn(cx, "commit-detail");
    let files = drawn(cx, "commit-files-area");
    assert!(
        files.size.height >= lycoris_theme::metrics::DETAIL_FILES_MIN_HEIGHT,
        "{when}: the files are {:?} tall",
        files.size.height
    );
    assert!(
        files.bottom() <= detail.bottom() + gpui::px(0.5),
        "{when}: the files end at {:?}, below the detail's {:?}",
        files.bottom(),
        detail.bottom()
    );
    drawn(cx, "files-summary");
}

#[gpui::test]
fn a_long_commit_message_is_clamped_so_the_diff_stays_in_view(cx: &mut TestAppContext) {
    const LINES: u16 = 200;
    let (app, cx) = TestApp::with(long_message_repo(usize::from(LINES)), cx);
    let history = open(&app, cx);
    let line_height = cx.update(|_, cx| {
        use lycoris_theme::ActiveTheme as _;
        cx.theme().typography.md().line_height
    });
    let expanded =
        |cx: &mut VisualTestContext| history.read_with(cx, HistoryScreen::is_body_expanded);

    // A body that fits its clamp offers nothing to expand.
    select(&app, &history, "HEAD~2", cx);
    next_frame(cx);
    drawn(cx, "commit-body");
    assert!(
        cx.debug_bounds("commit-body-toggle").is_none(),
        "a one-line body has no Show more"
    );

    // The long body shows six lines and "Show more"; the files keep their room.
    select(&app, &history, "HEAD~1", cx);
    next_frame(cx);
    let body = drawn(cx, "commit-body");
    assert_eq!(body.size.height, line_height * 6., "the body is clamped");
    assert_files_usable(cx, "collapsed");

    // Expanded, the body is whole, but the message is capped and scrolls on its own.
    let toggle = drawn(cx, "commit-body-toggle");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(expanded(cx));
    let detail = drawn(cx, "commit-detail");
    let message = drawn(cx, "commit-message");
    let body = drawn(cx, "commit-body");
    assert!(
        body.size.height >= line_height * f32::from(LINES),
        "the whole body is laid out: {:?}",
        body.size.height
    );
    assert!(
        message.size.height <= detail.size.height * 0.4 + gpui::px(0.5),
        "the message ({:?}) takes at most 40% of the detail ({:?})",
        message.size.height,
        detail.size.height
    );
    assert_files_usable(cx, "expanded");
    cx.simulate_event(gpui::ScrollEvent {
        position: message.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-400.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(
        drawn(cx, "commit-body").top() < body.top() - gpui::px(300.),
        "the wheel scrolls the message"
    );
    assert_eq!(
        drawn(cx, "commit-message"),
        message,
        "the message box stays put"
    );
    assert_files_usable(cx, "scrolled");

    // "Show less" clamps the body again and returns to the top.
    let toggle = drawn(cx, "commit-body-toggle");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(!expanded(cx));
    let collapsed = drawn(cx, "commit-body");
    assert_eq!(collapsed.size.height, line_height * 6.);
    assert_eq!(collapsed.top(), body.top(), "scrolled back to the top");
    assert_files_usable(cx, "collapsed again");

    // The expansion belongs to the commit on show: another selection starts collapsed.
    let toggle = drawn(cx, "commit-body-toggle");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(expanded(cx));
    select(&app, &history, "HEAD", cx);
    select(&app, &history, "HEAD~1", cx);
    next_frame(cx);
    assert!(!expanded(cx), "selecting another commit collapses the body");
    drawn(cx, "commit-body-toggle");
    assert_eq!(drawn(cx, "commit-body").size.height, line_height * 6.);

    // In a short window the message gives way first: the files keep their minimum height.
    let toggle = drawn(cx, "commit-body-toggle");
    cx.simulate_click(toggle.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(520.)));
    cx.run_until_parked();
    assert_files_usable(cx, "expanded in a short window");
    drawn(cx, "commit-body-toggle");
}

/// A repository with `count` remote-only branches, all on one side commit `s1` that no
/// local branch reaches; `main` has `c0` and `c1`.
fn remote_only_branches(count: usize) -> String {
    let mut script = String::from(
        "write a.txt zero
         commit c0
         branch side
         switch side
         write s.txt side
         commit s1
         switch main
         write b.txt one
         commit c1
",
    );
    for n in 0..count {
        writeln!(
            script,
            "git update-ref refs/remotes/origin/stale-{n:02} side"
        )
        .unwrap();
    }
    script.push_str("git branch -D side\n");
    script
}

/// "All branches" leaves out the remote-only branches once there are more than fifty, and
/// shows them, and hides them again, from the scope menu's toggle.
#[gpui::test]
fn all_branches_leave_out_remote_only_branches_when_there_are_many(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&remote_only_branches(51), cx);
    let side = oid(&app, "origin/stale-00");
    let history = open(&app, cx);
    let shown = |history: &Entity<HistoryScreen>, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&side)
    };
    history.update(cx, |history, cx| history.set_scope(Scope::All, cx));
    assert!(!shown(&history, cx), "51 remote-only branches are left out");
    assert_eq!(
        history.read_with(cx, HistoryScreen::loaded_commits),
        [oid(&app, "main"), oid(&app, "main~1")]
    );
    history.update(cx, |history, cx| history.set_remote_only(true, cx));
    assert!(shown(&history, cx), "shown on request");
    history.update(cx, |history, cx| history.set_remote_only(false, cx));
    assert!(!shown(&history, cx), "hidden again");
}

/// A repository whose `HEAD~1` is SSH-signed, between two unsigned commits; `None` when
/// ssh-keygen is not installed. With `allowed_signer`, the signer is in the allowed-signers file;
/// without, git has no file to check SSH signatures against and cannot check it.
fn signed_repository(allowed_signer: bool) -> Option<TestRepo> {
    let repo = TestRepo::script("write a.txt one\ncommit plain");
    if !ssh_signing(&repo, allowed_signer) {
        return None;
    }
    repo.git(&["commit", "-q", "-S", "--allow-empty", "-m", "signed"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "plain on top"]);
    Some(repo)
}

/// Configures `repo` to sign commits with a new SSH key (`git commit -S`); false when
/// ssh-keygen is not installed. With `allowed_signer`, the signer is in the allowed-signers
/// file, so git verifies its signatures.
fn ssh_signing(repo: &TestRepo, allowed_signer: bool) -> bool {
    let key = repo.home().join("signer");
    let made = ToolCommand::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .run(&Interrupt::new());
    if made.is_err() {
        println!("SKIPPED: ssh-keygen is not installed");
        return false;
    }
    let public = key.with_extension("pub");
    let allowed = repo.home().join("allowed_signers");
    let line = format!("{EMAIL} {}", std::fs::read_to_string(&public).unwrap());
    std::fs::write(&allowed, line).unwrap();
    repo.git(&["config", "gpg.format", "ssh"]);
    repo.git(&["config", "user.signingKey", public.to_str().unwrap()]);
    if allowed_signer {
        repo.git(&[
            "config",
            "gpg.ssh.allowedSignersFile",
            allowed.to_str().unwrap(),
        ]);
    }
    true
}

/// How many signed commits [`the_default_scope_verifies_the_rows_on_screen_then_around_them`]
/// puts on `main` ahead of `HEAD`: more than the rows on screen and their margin.
const SIGNED_ON_MAIN: usize = 90;

/// The default "All branches" (remote-only branches hidden, there being more than fifty) with
/// `main` ahead of `HEAD` by a run of signed commits, as a default branch merged through
/// GitHub is after a fetch: the rows are git's own topological walk of the
/// kept tips, and the verdicts of the signed rows arrive in two requests, the rows on screen
/// and then the margin around them, which together cover the rows on screen and a few more
/// either side, and nothing past them.
#[gpui::test]
fn the_default_scope_verifies_the_rows_on_screen_then_around_them(cx: &mut TestAppContext) {
    let repo = TestRepo::script(&remote_only_branches(51));
    if !ssh_signing(&repo, true) {
        return;
    }
    for n in 0..SIGNED_ON_MAIN {
        repo.git(&[
            "commit",
            "-q",
            "-S",
            "--allow-empty",
            "-m",
            &format!("signed {n}"),
        ]);
    }
    repo.git(&[
        "switch",
        "-q",
        "-c",
        "topic",
        &format!("HEAD~{SIGNED_ON_MAIN}"),
    ]);
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    history.update(cx, |history, cx| history.set_scope(Scope::All, cx));
    // Whether each of the signed rows (the newest: `main`'s run) has its verdict.
    let status_known = |cx: &mut VisualTestContext| -> Vec<bool> {
        let commits = history.read_with(cx, HistoryScreen::loaded_commits);
        let model = active_model(cx).expect("a repository is open");
        model.read_with(cx, |model, _| {
            commits
                .iter()
                .take(SIGNED_ON_MAIN)
                .map(|oid| model.signature_status(*oid).is_some())
                .collect()
        })
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while history.read_with(cx, HistoryScreen::is_loading) {
        assert!(Instant::now() < deadline, "the page arrives");
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    let before = status_known(cx).iter().filter(|known| **known).count();
    assert_eq!(
        before, 0,
        "the current branch's rows are not main's: {before}"
    );
    let first = loop {
        let known = status_known(cx).iter().filter(|known| **known).count();
        if known > 0 {
            break known;
        }
        assert!(Instant::now() < deadline, "the first verdicts arrive");
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
    };
    cx.run_until_parked();

    let walk = app
        .repo()
        .git(&["rev-list", "--topo-order", "HEAD", "main"]);
    let expected: Vec<Oid> = walk.lines().map(|line| line.parse().unwrap()).collect();
    assert_eq!(expected.len(), SIGNED_ON_MAIN + 2);
    assert_eq!(
        history.read_with(cx, HistoryScreen::loaded_commits),
        expected,
        "the kept tips are HEAD and main: the stale remote-only branches are left out"
    );
    let known = status_known(cx);
    assert_eq!(known.len(), SIGNED_ON_MAIN);
    // The list keeps HEAD (the oldest rows) selected and scrolled into view, so the rows
    // asked for are one run around them: the rows on screen and the margin either side.
    assert!(
        known[SIGNED_ON_MAIN - 1],
        "the signed row just above the selected HEAD, on screen, has its verdict: {known:?}"
    );
    let rows: Vec<usize> = (0..known.len()).filter(|&row| known[row]).collect();
    let asked = rows.len();
    assert!(
        rows.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "the verdicts are one run of rows: {known:?}"
    );
    assert!(
        !known[0],
        "the newest row, more than a screen and a margin above HEAD, is not read: {known:?}"
    );
    assert!(
        first < asked,
        "the verdicts arrive in two requests (the rows on screen, then the margin), \
         not one: {first} then {asked}"
    );
}

/// A signed commit's row has a lock whose tooltip gives the verdict, and its detail says it
/// in words; an unsigned commit has neither. The list asks for the verdicts of the
/// rows it draws (the signed commit is never opened before its lock is checked), read off
/// the UI thread.
#[gpui::test]
fn a_signed_commit_shows_its_verdict_in_its_row_and_its_detail(cx: &mut TestAppContext) {
    let Some(repo) = signed_repository(true) else {
        return;
    };
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    cx.run_until_parked();
    let verified: &'static str =
        Box::leak(format!("signature Signed · verified · {EMAIL}").into_boxed_str());
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")]
    );
    drawn(cx, verified);
    assert!(
        cx.debug_bounds("commit-signature").is_none(),
        "the unsigned HEAD has no signature line"
    );

    select(&app, &history, "HEAD~1", cx);
    drawn(cx, "commit-signature");
}

/// The files sub-header sums up the commit: how many files, lines added and removed.
#[gpui::test]
fn the_files_summary_counts_the_commits_files_and_lines(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         commit c0
         write a.txt two
         write b.txt new
         commit c1",
        cx,
    );
    open(&app, cx);
    cx.run_until_parked();
    drawn(cx, "files-summary 2 +2 −1");
}

/// The line counts wait for the first file's diff: when the file list arrives the counts
/// are not asked yet, and once everything settles they are in the summary.
#[gpui::test]
fn the_line_counts_start_after_the_first_diff(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         commit c0
         write a.txt two
         write b.txt new
         commit c1",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    let head = oid(&app, "HEAD");
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(head, window, cx));
    });
    while history.read_with(cx, |history, cx| history.detail_commit(cx) != Some(head)) {
        assert!(cx.executor().tick(), "the file list arrives");
    }
    assert!(
        !history.read_with(cx, HistoryScreen::detail_counting_lines),
        "the counts wait for the diff"
    );
    cx.run_until_parked();
    drawn(cx, "files-summary 2 +2 −1");
}

/// Picks `keys` (type-ahead) from the History scope menu.
fn pick_scope(keys: &str, cx: &mut VisualTestContext) {
    let button = cx
        .debug_bounds("history-scope")
        .expect("the scope menu button is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Hiding the remote-only branches from the scope menu is remembered for the repository:
/// it still holds after switching to another repository and back.
#[gpui::test]
fn the_remote_only_choice_is_remembered_across_a_switch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&remote_only_branches(3), cx);
    let side = oid(&app, "origin/stale-00");
    let history = open(&app, cx);
    let shown = |history: &Entity<HistoryScreen>, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&side)
    };
    pick_scope("a enter", cx);
    assert!(shown(&history, cx), "three are shown by themselves");
    pick_scope("s enter", cx);
    assert!(!shown(&history, cx), "the toggle hides them");
    assert_eq!(
        active_model(cx).map(|model| model.read_with(cx, |model, _| model.remote_only_branches())),
        Some(Some(RemoteOnlyBranches::Hidden)),
        "and the model remembers it"
    );

    let other = TestRepo::script("write b.txt two\ncommit second");
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    cx.update(|_, cx| lycoris_app::repositories::add_folder(app.repo().path().to_owned(), cx));
    cx.run_until_parked();
    pick_scope("a enter", cx);
    assert!(!shown(&history, cx), "still hidden after the switch back");
}

/// A remembered choice that lands after the list was drawn (it is read from the app
/// database once the repository opens) is applied then.
#[gpui::test]
fn a_remembered_choice_arriving_late_is_applied(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&remote_only_branches(51), cx);
    let side = oid(&app, "origin/stale-00");
    let history = open(&app, cx);
    pick_scope("a enter", cx);
    cx.run_until_parked();
    assert!(
        !history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&side)
    );

    let model = active_model(cx).expect("a repository is open");
    model.update(cx, |model, cx| {
        model.set_remote_only_branches(RemoteOnlyBranches::Shown, cx);
    });
    cx.run_until_parked();
    assert!(
        history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&side),
        "the stored choice shows them"
    );
}

/// With a few remote-only branches, "All branches" shows them by itself.
#[gpui::test]
fn all_branches_show_a_few_remote_only_branches(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&remote_only_branches(3), cx);
    let history = open(&app, cx);
    history.update(cx, |history, cx| history.set_scope(Scope::All, cx));
    cx.run_until_parked();
    assert!(
        history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&oid(&app, "origin/stale-00"))
    );
}

/// A signature git cannot check (no allowed-signers file for SSH) marks no row: rows carry
/// a mark only for a verified or a failing signature, so a repository whose commits are all
/// unchecked has no lock on every row. The detail still says how the commit was signed.
#[gpui::test]
fn an_unchecked_signature_marks_no_row_but_shows_in_the_detail(cx: &mut TestAppContext) {
    let Some(repo) = signed_repository(false) else {
        return;
    };
    let (app, cx) = TestApp::with(repo, cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    cx.run_until_parked();
    drawn(cx, "commit-signature");
    assert!(
        cx.debug_bounds("signature-mark").is_none(),
        "no row is marked for an unchecked signature"
    );
}

/// A rename is listed once, under its new path, and its diff pairs both sides: the pane
/// asks for that one file with its old path rather than reading the commit's whole diff
/// (T3 bench F1).
#[gpui::test]
fn a_renamed_file_shows_one_diff_pairing_its_paths(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write src/old.rs fn a() {}\\nfn b() {}\\nfn c() {}\\nfn d() {}\\n
         write keep.txt one
         commit c0
         git mv src/old.rs src/new.rs
         write keep.txt two
         git add -A
         commit c1",
        cx,
    );
    let history = open(&app, cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_files),
        Some(vec!["keep.txt".to_owned(), "src/new.rs".to_owned()])
    );
    press("enter down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("src/new.rs".to_owned())
    );
    let diff = history
        .read_with(cx, |history, cx| history.diff_pane(cx).read(cx).diff(cx))
        .expect("the rename's diff is shown");
    assert_eq!(diff.status, lycoris_diff::FileStatus::Renamed);
    assert_eq!(
        diff.old_path.as_ref().map(ToString::to_string),
        Some("src/old.rs".to_owned())
    );
    assert_eq!(
        diff.new_path.as_ref().map(ToString::to_string),
        Some("src/new.rs".to_owned())
    );
}

/// A commit touching hundreds of files lists them in a virtual list, drawing only the rows
/// in view; moving down the files with the keyboard scrolls the selected one into view.
#[gpui::test]
fn moving_through_many_files_keeps_the_selected_one_in_view(cx: &mut TestAppContext) {
    let mut script = String::from("write base.txt base\ncommit c0\n");
    for index in 0..300 {
        writeln!(script, "write files/{index:03}.txt {index}").unwrap();
    }
    script.push_str("commit many");
    let (app, cx) = TestApp::with_repo(&script, cx);
    let history = open(&app, cx);
    assert_eq!(
        history.read_with(cx, |history, cx| history
            .detail_files(cx)
            .map(|files| files.len())),
        Some(300)
    );
    press("enter", cx);
    for _ in 0..120 {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("files/120.txt".to_owned())
    );
    let row = drawn(cx, "commit-file-selected");
    let area = drawn(cx, "commit-files-area");
    assert!(
        row.top() >= area.top() && row.bottom() <= area.bottom() + gpui::px(0.5),
        "the selected row {row:?} is inside the files {area:?}"
    );
}

/// The body leaves out the `Co-authored-by` trailers the metadata already lists: a message
/// of a summary and those trailers alone has no body under its summary.
#[gpui::test]
fn co_author_trailers_show_once_in_the_metadata(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         git add -A
         git commit -q -m \"Pair on the parser\" -m \"Co-authored-by: Ada Lovelace <ada@example.invalid>\"",
        cx,
    );
    open(&app, cx);
    next_frame(cx);
    drawn(cx, "commit-summary");
    drawn(cx, "co-authors");
    assert!(
        cx.debug_bounds("commit-body").is_none(),
        "the trailer is not repeated as a body"
    );
}

/// At the window's minimum size the detail keeps the commit's title and the diff's
/// toolbar inside it (T3 bench F6).
#[gpui::test]
fn the_smallest_window_keeps_the_commit_title_and_the_diff_toolbar(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(long_message_repo(40), cx);
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    cx.run_until_parked();
    // The diff pane learns its new width as it is laid out and draws its compact header on
    // the frame after.
    next_frame(cx);
    next_frame(cx);
    let detail = drawn(cx, "commit-detail");
    for selector in ["commit-summary", "diff-more"] {
        let bounds = drawn(cx, selector);
        assert!(
            bounds.left() >= detail.left()
                && bounds.right() <= detail.right() + gpui::px(0.5)
                && bounds.top() >= detail.top()
                && bounds.bottom() <= detail.bottom() + gpui::px(0.5)
                && bounds.size.height > gpui::px(0.),
            "{selector} {bounds:?} lies inside the detail {detail:?}"
        );
    }

    // The Unified/Split control gave way; the more menu offers it, first.
    let more = drawn(cx, "diff-more");
    cx.simulate_click(more.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    press("home enter", cx);
    let layout = cx.update(|_, cx| {
        lycoris_app::AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .diff
            .view
    });
    assert_eq!(layout, lycoris_store::DiffView::Split);
}

/// At the window's minimum size the commit's file list keeps room for a whole file name, so
/// `src/scheduler.rs` and `tests/scheduler.rs` don't both read "schedu…".
#[gpui::test]
fn the_smallest_window_keeps_room_for_a_file_name_in_the_commit_files(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write README.md base
         commit c0
         write src/scheduler.rs fn next() {}
         write tests/scheduler.rs fn backs_off() {}
         commit Fold the poll module into the scheduler",
        cx,
    );
    open(&app, cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    cx.run_until_parked();
    next_frame(cx);
    let row = drawn(cx, "commit-file-selected");
    assert!(
        row.size.width >= gpui::px(140.),
        "the selected file's row is {:?} wide",
        row.size.width
    );
    // The diff keeps its toolbar beside it.
    let (detail, more) = (drawn(cx, "commit-detail"), drawn(cx, "diff-more"));
    assert!(more.right() <= detail.right() + gpui::px(0.5));
    // Its header shows the file name alone, without the counts (they squeezed `backoff.rs`
    // to `ba…s`); a wider window shows them again.
    assert!(
        cx.debug_bounds("diff-header-counts").is_none(),
        "no counts in a header this narrow"
    );
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    cx.run_until_parked();
    next_frame(cx);
    drawn(cx, "diff-header-counts");
}

/// Ref chips never crowd out the subject: on a commit with more refs than fit, the chips
/// that do not fit collapse to "+N" (T3 bench F4).
#[gpui::test]
fn refs_that_do_not_fit_collapse_to_a_count(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         commit c0
         branch feature/one-with-a-long-name
         branch feature/two-with-a-long-name
         branch feature/three-with-a-long-name
         branch feature/four-with-a-long-name",
        cx,
    );
    open(&app, cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    cx.run_until_parked();
    let collapsed = (1..=4).find(|hidden| {
        let selector: &'static str = Box::leak(format!("more-refs +{hidden}").into_boxed_str());
        cx.debug_bounds(selector).is_some()
    });
    assert!(collapsed.is_some(), "the refs past the room are summed up");
}

/// A repository on github.com shows the author's picture, asked by email at the display's
/// scale; one elsewhere sends no email anywhere and shows initials.
#[gpui::test]
fn authors_pictures_come_from_github_only_for_github_repositories(cx: &mut TestAppContext) {
    let script = |remote: &str| {
        format!(
            "write a.txt one
             git add -A
             git commit -q -m c0 --author=\"Octo Cat <583231+octocat@users.noreply.github.com>\"
             git remote add origin {remote}"
        )
    };
    let (app, cx) = TestApp::with_repo(&script("https://github.com/octo/repo.git"), cx);
    open(&app, cx);
    let scale = cx.update(|window, _| window.scale_factor());
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "an avatar is a few dozen positive pixels"
    )]
    let px = (f32::from(lycoris_theme::metrics::AVATAR_XS) * scale).ceil() as u32;
    let selector: &'static str = Box::leak(
        format!("author-picture https://avatars.githubusercontent.com/u/583231?s={px}")
            .into_boxed_str(),
    );
    drawn(cx, selector);
    assert!(cx.debug_bounds("author-initials").is_none());
}

/// The app over a repository built by `script`, serving avatar images from a replay
/// transport with no exchanges, returned so a test can assert what was asked.
fn with_repo_counting_pictures<'a>(
    script: &str,
    cx: &'a mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<lycoris_github::ReplayTransport>,
    &'a mut VisualTestContext,
) {
    let repo = TestRepo::script(script);
    let dirs = crate::support::Dirs::new();
    let images = std::sync::Arc::new(lycoris_github::ReplayTransport::new(Vec::new()));
    let served = std::sync::Arc::clone(&images);
    cx.update(|cx| {
        let mut services =
            crate::support::test_services(Some(dirs.paths.clone()), Some(repo.home()), cx);
        services.images = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(lycoris_app::Shell::new);
    cx.run_until_parked();
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    (app, images, cx)
}

/// The author, a different committer and a co-author: every picture History can ask for.
const PEOPLE: &str = "write a.txt one
     git add -A
     git -c user.name=Com -c user.email=committer@example.com commit -q -m c0 -m \"Co-authored-by: Bo <bo@example.com>\" --author=\"Octo Cat <octo@example.com>\"";

/// A repository elsewhere shows initials and sends no email anywhere: no picture is asked
/// for, the detail's committer and co-author included.
#[gpui::test]
fn a_repository_elsewhere_shows_initials_and_sends_no_email(cx: &mut TestAppContext) {
    let script = format!("{PEOPLE}\ngit remote add origin https://gitlab.com/octo/repo.git");
    let (app, images, cx) = with_repo_counting_pictures(&script, cx);
    open(&app, cx);
    drawn(cx, "author-initials");
    drawn(cx, "commit-detail");
    assert_eq!(
        images.unmatched(),
        Vec::<String>::new(),
        "no picture was asked for"
    );
}

/// A branch tracking a mirror decides, though `origin` is on github.com: no email leaves.
/// The control on the same repository tracking `origin` asks.
#[gpui::test]
fn a_branch_tracking_a_mirror_sends_no_email_though_origin_is_on_github(cx: &mut TestAppContext) {
    let script = format!(
        "{PEOPLE}
         git remote add origin https://github.com/octo/repo.git
         git remote add mirror file:///srv/mirror.git
         git update-ref refs/remotes/mirror/main HEAD
         git update-ref refs/remotes/origin/main HEAD
         git config branch.main.remote mirror
         git config branch.main.merge refs/heads/main"
    );
    let (app, images, cx) = with_repo_counting_pictures(&script, cx);
    open(&app, cx);
    drawn(cx, "author-initials");
    drawn(cx, "commit-detail");
    assert_eq!(
        images.unmatched(),
        Vec::<String>::new(),
        "no picture was asked for"
    );

    // Tracking origin instead: the pictures are asked for, the author's, the committer's and
    // the co-author's, once each.
    app.repo().git(&["config", "branch.main.remote", "origin"]);
    crate::operations::refresh(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let mut asked = images.unmatched();
    asked.sort();
    assert_eq!(
        asked,
        [
            "GET https://avatars.githubusercontent.com/u/e?email=bo%40example.com&s=32",
            "GET https://avatars.githubusercontent.com/u/e?email=octo%40example.com&s=32",
            "GET https://avatars.githubusercontent.com/u/e?email=test%40lycoris.invalid&s=32",
        ]
    );
    images.allow_unmatched(
        "the picture transport serves nothing on purpose: its unmatched requests are what \
         this test counts, asserted exactly above",
    );
}

// Ranks 2 and 8: paths and file menus in History.

fn clipboard(cx: &mut VisualTestContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .expect("something was copied")
}

const TWO_FILES_CHANGED: &str = "write a.txt zero
commit c0
write b.txt one
write src/c.txt two
commit c1";

/// The diff's more menu copies the path of the file shown, absolute and relative, for any
/// diff (here a commit's). Shift+F10 opens the menu from the focused diff.
#[gpui::test]
fn the_diff_menu_copies_the_files_path(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_FILES_CHANGED, cx);
    let history = open(&app, cx);
    click("commit-file-selected", cx);
    press("down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("src/c.txt".to_owned())
    );
    let pane = history.read_with(cx, HistoryScreen::diff_pane);
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
        focus.focus(window, cx);
    });
    cx.run_until_parked();

    // Walks down the open menu to the entry called `label` and runs it.
    let choose = |label: &str, cx: &mut VisualTestContext| {
        press("shift-f10", cx);
        for _ in 0..24 {
            let at = pane.read_with(cx, lycoris_app::DiffPane::menu_highlight);
            assert!(at.is_some(), "Shift+F10 opens the diff's menu");
            if at.as_deref() == Some(label) {
                press("enter", cx);
                return;
            }
            press("down", cx);
        }
        panic!("the diff menu has no entry {label:?}");
    };
    let root = std::fs::canonicalize(app.repo().path()).unwrap();
    choose("Copy path", cx);
    assert_eq!(clipboard(cx), root.join("src/c.txt").to_string_lossy());
    choose("Copy relative path", cx);
    assert_eq!(clipboard(cx), "src/c.txt");
}

/// A commit's file rows have a menu: Shift+F10 on the selected file and a right click on a
/// row open the same one. It copies the file's path and opens its history as of the commit.
#[gpui::test]
fn a_commit_files_menu_copies_its_path_and_opens_its_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_FILES_CHANGED, cx);
    let history = open(&app, cx);
    click("commit-file-selected", cx);
    press("down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("src/c.txt".to_owned())
    );
    let root = std::fs::canonicalize(app.repo().path()).unwrap();

    // From the keyboard the first entry is highlighted: Copy path.
    press("shift-f10", cx);
    press("enter", cx);
    assert_eq!(clipboard(cx), root.join("src/c.txt").to_string_lossy());

    // A right click opens the same menu with nothing highlighted: Copy path, then Copy
    // relative path.
    let row = cx
        .debug_bounds("commit-file-selected")
        .expect("the selected file's row");
    cx.simulate_mouse_down(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        row.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    press("down down enter", cx);
    assert_eq!(clipboard(cx), "src/c.txt");
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("src/c.txt".to_owned()),
        "the menu leaves the selection alone"
    );

    // Copy path, Copy relative path, Open in editor, Reveal in file manager, File history.
    press("shift-f10", cx);
    press("down down down down enter", cx);
    let sheet = dialog::<lycoris_app::file_history::FileHistorySheet>(&app, cx);
    assert!(sheet.is_some(), "the file's history opens");
}

/// A file a later commit removed is not in the working tree: its menu in the commit that
/// added it offers neither "Open in editor" nor "Reveal in file manager", while the menu of
/// a file still there offers both.
#[gpui::test]
fn a_commit_files_menu_opens_only_a_file_still_in_the_working_tree(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt zero
         commit c0
         write gone.txt one
         write kept.txt two
         commit c1
         rm gone.txt
         commit c2",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    click("commit-file-selected", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("gone.txt".to_owned())
    );
    // The entries after the two path entries, walked with the keyboard.
    let after_paths = |cx: &mut VisualTestContext| {
        press("shift-f10", cx);
        let first = history.read_with(cx, HistoryScreen::detail_file_menu_highlight);
        assert_eq!(first.as_deref(), Some("Copy path"), "the menu is open");
        press("down down", cx);
        let third = history.read_with(cx, HistoryScreen::detail_file_menu_highlight);
        press("escape", cx);
        third.map(|label| label.to_string())
    };
    assert_eq!(after_paths(cx).as_deref(), Some("File history"), "gone.txt");

    press("down", cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_selected_file),
        Some("kept.txt".to_owned())
    );
    assert_eq!(
        after_paths(cx).as_deref(),
        Some("Open in editor"),
        "kept.txt"
    );
}

// A tagged commit's menu copies and deletes its tag.

/// Opens the commit menu of the selection and runs its entry `label`.
fn choose_in_commit_menu(history: &Entity<HistoryScreen>, label: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.open_context_menu(gpui::point(gpui::px(120.), gpui::px(120.)), window, cx);
        });
    });
    cx.run_until_parked();
    for _ in 0..48 {
        let at = history.read_with(cx, HistoryScreen::commit_menu_highlight);
        if at.as_deref() == Some(label) {
            press("enter", cx);
            return;
        }
        press("down", cx);
    }
    panic!("the commit menu has no entry {label:?}");
}

/// A tagged commit's menu has "Copy tag name" and "Delete tag" (undoable); an untagged one
/// has neither.
#[gpui::test]
fn a_tagged_commits_menu_copies_and_deletes_its_tag(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\ntag v1.0\nwrite a.txt two\ncommit second",
        cx,
    );
    let history = open(&app, cx);
    select(&app, &history, "HEAD~1", cx);
    choose_in_commit_menu(&history, "Copy tag name", cx);
    assert_eq!(clipboard(cx), "v1.0");

    choose_in_commit_menu(&history, "Delete tag", cx);
    assert_eq!(app.repo().git(&["tag"]), "", "the tag is gone");
    let toast = last_toast(cx).expect("the delete says so");
    assert_eq!(toast.title, "Deleted tag v1.0");
    assert!(toast.undo.is_some(), "the delete can be undone");

    select(&app, &history, "HEAD", cx);
    cx.update(|window, cx| {
        history.update(cx, |history, cx| {
            history.open_context_menu(gpui::point(gpui::px(120.), gpui::px(120.)), window, cx);
        });
    });
    cx.run_until_parked();
    let mut labels = Vec::new();
    for _ in 0..48 {
        labels.extend(history.read_with(cx, HistoryScreen::commit_menu_highlight));
        press("down", cx);
    }
    assert!(
        !labels
            .iter()
            .any(|label| label.contains("tag name") || label.starts_with("Delete tag")),
        "{labels:?}"
    );
}

/// A refresh that finds new commits leaves the rows on the screen where they are: a list
/// scrolled away from its selection does not go back to it, and the commits added above do not
/// push down what is being read. At its top the list stays at its top and shows them.
#[gpui::test]
fn a_refresh_with_new_commits_keeps_the_rows_on_the_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(900), cx);
    let history = open(&app, cx);
    let row_height = cx.update(|_, cx| {
        use lycoris_theme::ActiveTheme as _;
        cx.theme().commit_row_height()
    });
    let selected = history.read_with(cx, HistoryScreen::selected_commits);
    let top = |cx: &mut VisualTestContext| {
        next_frame(cx);
        history.read_with(cx, HistoryScreen::list_scroll_top)
    };
    let commit = |cx: &mut VisualTestContext| {
        app.repo()
            .git(&["commit", "--allow-empty", "--quiet", "-m", "new"]);
        cx.dispatch_action(lycoris_app::Refresh);
        cx.run_until_parked();
        assert_eq!(
            history.read_with(cx, HistoryScreen::selected_commits),
            selected,
            "the same commit stays selected"
        );
    };
    commit(cx);
    assert_eq!(top(cx), gpui::px(0.), "at the top the new commit shows");

    let list = drawn(cx, "history-rows-area").center();
    let wheel = |by: f32, cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::ScrollEvent {
            position: list,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(by))),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    wheel(-3_010., cx);
    let read = top(cx);
    assert_eq!(read, gpui::px(3_010.));
    commit(cx);
    assert_eq!(top(cx), read + row_height, "one commit was added above");

    // Past the first page: the rows are read again as far as that.
    wheel(-100_000., cx);
    wheel(-100_000., cx);
    let read = top(cx);
    assert!(read > row_height * 510., "on the second page: {read:?}");
    commit(cx);
    assert_eq!(top(cx), read + row_height);
}

/// Going to another commit leaves the one shown, files and diff with it, until the next is
/// read: no frame between them is empty.
#[gpui::test]
fn stepping_to_another_commit_draws_no_empty_page_between_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one
         commit c0
         write a.txt two
         write b.txt new
         commit c1",
        cx,
    );
    let history = open(&app, cx);
    let next = oid(&app, "HEAD~1");
    let diff = history.read_with(cx, HistoryScreen::diff_pane);
    let lines = |cx: &mut VisualTestContext| {
        diff.read_with(cx, |pane, cx| pane.view().read(cx).file().is_some())
    };
    assert!(lines(cx));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(next, window, cx));
    });
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [next]
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::chosen),
        (Some(next), None),
        "a command acts on the commit chosen, not on the one still shown"
    );
    let mut steps = 0;
    loop {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("files-summary").is_some() && lines(cx),
            "after {steps} steps the page is whole"
        );
        if !cx.executor().tick() {
            break;
        }
        steps += 1;
    }
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_commit),
        Some(next)
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_files),
        Some(vec!["a.txt".to_owned()])
    );
}

/// Back on the commit shown before the next one arrived: that one stays.
#[gpui::test]
fn stepping_back_before_the_next_commit_is_read_keeps_the_page(cx: &mut TestAppContext) {
    let (app, cx) =
        TestApp::with_repo("write a.txt one\ncommit c0\nwrite a.txt two\ncommit c1", cx);
    let history = open(&app, cx);
    let head = oid(&app, "HEAD");
    for target in [oid(&app, "HEAD~1"), head] {
        cx.update(|window, cx| {
            history.update(cx, |history, cx| history.select_commit(target, window, cx));
        });
    }
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_commit),
        Some(head)
    );
}

/// The next commit's diff opens at its top, also when it is of the same file or even the same
/// change as the one before it.
#[gpui::test]
fn another_commits_diff_opens_at_its_top(cx: &mut TestAppContext) {
    let lines = |word: &str| {
        let lines: Vec<_> = (0..300).map(|n| format!("{word} {n}\\n")).collect();
        lines.concat()
    };
    let (one, two) = (lines("one"), lines("two"));
    let (app, cx) = TestApp::with_repo(
        &format!(
            "write a.txt {one}
             commit c0
             write a.txt {two}
             commit c1
             write a.txt {one}
             commit c2
             write a.txt {two}
             commit c3"
        ),
        cx,
    );
    let history = open(&app, cx);
    let diff = history.read_with(cx, HistoryScreen::diff_pane);
    let first_row = |cx: &mut VisualTestContext| {
        next_frame(cx);
        diff.read_with(cx, |pane, cx| pane.view().read(cx).drawn_rows().start)
    };
    for (next, what) in [("HEAD~1", "the same file"), ("HEAD~2", "the same change")] {
        select(&app, &history, "HEAD", cx);
        diff.update(cx, |pane, cx| pane.go_to_line(250, cx));
        assert!(first_row(cx) > 0, "scrolled down");
        select(&app, &history, next, cx);
        assert_eq!(first_row(cx), 0, "{what}");
        diff.read_with(cx, |pane, cx| {
            assert_eq!(pane.view().read(cx).cursor_line(), None, "{what}");
        });
    }
}

/// A diff that cannot be read says so on its own, not over the last commit's diff.
#[gpui::test]
fn a_diff_that_cannot_be_read_takes_the_last_commits_diff_away(cx: &mut TestAppContext) {
    let (app, cx) =
        TestApp::with_repo("write a.txt one\ncommit c0\nwrite b.txt two\ncommit c1", cx);
    let blob = app.repo().rev_parse("HEAD:a.txt");
    let (folder, name) = blob.split_at(2);
    let object = app.repo().path().join(".git/objects").join(folder);
    std::fs::remove_file(object.join(name)).unwrap();
    let history = open(&app, cx);
    let diff = history.read_with(cx, HistoryScreen::diff_pane);
    let shows = |cx: &mut VisualTestContext| {
        diff.read_with(cx, |pane, cx| pane.view().read(cx).file().is_some())
    };
    assert!(shows(cx));
    select(&app, &history, "HEAD~1", cx);
    assert!(diff.read_with(cx, |pane, cx| {
        !pane.is_loading() && pane.current_diff(cx).is_none()
    }));
    assert!(!shows(cx), "the last commit's diff is under the error");
}

/// With an arrow key held down and reads slower than it repeats, the first commit does not stay
/// on the screen for as long as the key is held: the wait is one for all the commits passed over.
#[gpui::test]
fn the_page_does_not_stay_while_many_commits_are_passed_over(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(20), cx);
    let history = open(&app, cx);
    let clock = cx.cx.dispatcher.scheduler().clock();
    let mut gave_way = false;
    let mut step = |cx: &mut VisualTestContext| {
        let more = cx.executor().tick();
        gave_way |= history.read_with(cx, HistoryScreen::detail_files).is_none();
        more
    };
    // Each commit comes before the wait of the one before it would end, and before it is read.
    for next in ["HEAD~1", "HEAD~2", "HEAD~3"] {
        let next = oid(&app, next);
        cx.update(|window, cx| {
            history.update(cx, |history, cx| history.select_commit(next, window, cx));
        });
        for _ in 0..3 {
            step(cx);
        }
        clock.advance(lycoris_theme::motion::LOADING_DELAY * 2 / 3);
    }
    while step(cx) {}
    assert!(gave_way, "two waits long, the first commit was still shown");
}

/// A file's menu asked for on one commit never opens over the next: it can restore the file,
/// which writes to the working tree.
#[gpui::test]
fn a_file_menu_asked_for_never_opens_over_the_next_commit(cx: &mut TestAppContext) {
    let (app, cx) =
        TestApp::with_repo("write a.txt one\ncommit c0\nwrite a.txt two\ncommit c1", cx);
    let history = open(&app, cx);
    let (head, next) = (oid(&app, "HEAD"), oid(&app, "HEAD~1"));
    // Asked for later and later while the next commit is read.
    for steps in 0.. {
        select(&app, &history, "HEAD", cx);
        next_frame(cx);
        let file = drawn(cx, "commit-file-selected").center();
        cx.update(|window, cx| {
            history.update(cx, |history, cx| history.select_commit(next, window, cx));
        });
        for _ in 0..steps {
            cx.executor().tick();
        }
        if history.read_with(cx, HistoryScreen::detail_commit) != Some(head) {
            assert!(steps > 0);
            return;
        }
        cx.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: gpui::MouseButton::Right,
                    position: file,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button: gpui::MouseButton::Right,
                    position: file,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            history.read_with(cx, HistoryScreen::detail_commit),
            Some(next)
        );
        press("down", cx);
        assert_eq!(
            history.read_with(cx, HistoryScreen::detail_file_menu_highlight),
            None,
            "asked for after {steps} steps, it opened over the next commit"
        );
    }
}

/// Scrolling or going to another commit while a refresh reads the history counts: the list is
/// kept where the user took it, not where it was when the read began.
#[gpui::test]
fn a_refresh_does_not_undo_scrolling_or_a_jump_made_while_it_reads(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(450), cx);
    let history = open(&app, cx);
    let row_height = cx.update(|_, cx| {
        use lycoris_theme::ActiveTheme as _;
        cx.theme().commit_row_height()
    });
    let list = drawn(cx, "history-rows-area");
    let top = |cx: &mut VisualTestContext| {
        next_frame(cx);
        history.read_with(cx, HistoryScreen::list_scroll_top)
    };
    let wheel = |by: f32, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let event = gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: list.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(by))),
                ..Default::default()
            });
            window.dispatch_event(event, cx);
        });
    };
    wheel(-3_010., cx);
    assert_eq!(top(cx), gpui::px(3_010.));

    // Scrolled a little between any two steps of the refresh, for longer than one takes: each
    // scroll can add a step of its own, and the list has an end.
    let commit = |cx: &mut VisualTestContext| {
        app.repo()
            .git(&["commit", "--allow-empty", "--quiet", "-m", "new"]);
        cx.update(|window, cx| window.dispatch_action(Box::new(lycoris_app::Refresh), cx));
    };
    commit(cx);
    let mut scrolled = gpui::px(3_010.);
    let mut steps = 0;
    while cx.executor().tick() {
        if steps < 200 {
            wheel(-2., cx);
            scrolled += gpui::px(2.);
        }
        steps += 1;
    }
    assert_eq!(top(cx), scrolled + row_height, "one commit was added above");

    // Gone to another commit at the same time.
    let target = oid(&app, "HEAD~300");
    commit(cx);
    while cx.executor().tick() {
        cx.update(|window, cx| {
            history.update(cx, |history, cx| history.select_commit(target, window, cx));
            window.draw(cx).clear(cx);
        });
    }
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [target]
    );
    let row = row_height * 301.;
    let top = top(cx);
    assert!(
        top <= row && row < top + list.size.height,
        "row 301 is on the screen: {top:?}"
    );
}

/// Selects a commit below the first page of a history of 900 and scrolls away from it, to
/// [`AWAY`].
fn leave_a_selection_far_down(
    app: &TestApp,
    history: &Entity<HistoryScreen>,
    cx: &mut VisualTestContext,
) {
    select(app, history, "HEAD~700", cx);
    let list = drawn(cx, "history-rows-area").center();
    for by in [gpui::px(1_000_000.), -AWAY] {
        cx.simulate_event(gpui::ScrollEvent {
            position: list,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), by)),
            ..Default::default()
        });
        cx.run_until_parked();
    }
}

/// How far [`leave_a_selection_far_down`] ends below the top of the list.
const AWAY: gpui::Pixels = gpui::px(3_010.);

/// A commit selected below the first page of the history and scrolled away from stays selected,
/// and stays away.
#[gpui::test]
fn a_refresh_does_not_go_back_to_a_selection_far_down(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(900), cx);
    let history = open(&app, cx);
    leave_a_selection_far_down(&app, &history, cx);
    let selected = history.read_with(cx, HistoryScreen::selected_commits);
    app.repo()
        .git(&["commit", "--allow-empty", "--quiet", "-m", "new"]);
    cx.dispatch_action(lycoris_app::Refresh);
    cx.run_until_parked();
    next_frame(cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        selected
    );
    let row_height = cx.update(|_, cx| {
        use lycoris_theme::ActiveTheme as _;
        cx.theme().commit_row_height()
    });
    assert_eq!(
        history.read_with(cx, HistoryScreen::list_scroll_top),
        AWAY + row_height
    );
}

/// Nor when that commit is gone, as after a rebase: its old row is selected again, off the
/// screen as before.
#[gpui::test]
fn a_refresh_does_not_go_back_to_a_selection_that_is_gone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(900), cx);
    let history = open(&app, cx);
    leave_a_selection_far_down(&app, &history, cx);
    import_history(app.repo(), 900, "rewritten");
    cx.dispatch_action(lycoris_app::Refresh);
    cx.run_until_parked();
    next_frame(cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD~700")]
    );
    assert_eq!(history.read_with(cx, HistoryScreen::list_scroll_top), AWAY);
}

/// ↓ pressed while a refresh still looks for the selected commit goes on from that commit, and
/// the row it goes to comes into view although the selection had been left.
#[gpui::test]
fn a_key_pressed_while_a_refresh_finds_the_selection_moves_on_from_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(large_repository(900), cx);
    let history = open(&app, cx);
    leave_a_selection_far_down(&app, &history, cx);
    let next = oid(&app, "HEAD~701");
    app.repo()
        .git(&["commit", "--allow-empty", "--quiet", "-m", "new"]);
    cx.update(|window, cx| window.dispatch_action(Box::new(lycoris_app::Refresh), cx));
    while !history
        .read_with(cx, HistoryScreen::selected_commits)
        .is_empty()
    {
        assert!(cx.executor().tick(), "the selection is looked for");
    }
    cx.update(|window, cx| {
        window.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx);
    });
    cx.run_until_parked();
    next_frame(cx);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [next]
    );
    let row_height = cx.update(|_, cx| {
        use lycoris_theme::ActiveTheme as _;
        cx.theme().commit_row_height()
    });
    let row = row_height * 702.;
    let top = history.read_with(cx, HistoryScreen::list_scroll_top);
    let height = drawn(cx, "history-rows-area").size.height;
    assert!(
        top <= row && row < top + height,
        "row 702 is on the screen: {top:?}"
    );
}
