//! "Split commit…" from the keyboard, checked against git: picking hunks and files, the two
//! messages, one undo, the refusals, and the sheet's layout in small and wide windows.

use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use lycoris_app::Screen;
use lycoris_app::history::{HistoryScreen, Show, SplitCommitSheet};
use lycoris_testkit::TestRepo;

use crate::operations::{dialog, last_toast};
use crate::support::TestApp;

/// The commit under `HEAD` changes two hunks of `a.txt` and adds `b.txt`.
const MIDDLE: &str = "
    printf a.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\\n
    commit base
    printf a.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\ntwelve\\n
    write b.txt b
    commit two things
    write c.txt c
    commit above";

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

fn history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .unwrap()
        .downcast()
        .unwrap()
}

/// Runs "Split commit…" from the palette, which acts on the list it was opened over.
fn run_command(cx: &mut VisualTestContext) {
    keys(cx, "ctrl-k");
    cx.simulate_input("split commit");
    keys(cx, "enter");
}

fn sheet(app: &TestApp, cx: &mut VisualTestContext) -> Entity<SplitCommitSheet> {
    dialog::<SplitCommitSheet>(app, cx).expect("the split sheet is open")
}

fn log(repo: &TestRepo) -> Vec<String> {
    repo.git(&["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

#[gpui::test]
fn a_hunk_and_a_message_make_two_commits_and_one_undo_takes_them_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MIDDLE, cx);
    let repo = app.repo();
    repo.write("c.txt", "staged\n");
    repo.git(&["add", "c.txt"]);
    repo.write("a.txt", "unstaged\n");
    let status = repo.git(&["status", "--porcelain"]);
    let head = repo.rev_parse("HEAD");
    let (tip_tree, split_tree) = (
        repo.rev_parse("HEAD^{tree}"),
        repo.rev_parse("HEAD~1^{tree}"),
    );

    let screen = history(&app, cx);
    keys(cx, "down");
    run_command(cx);
    let open = sheet(&app, cx);
    assert_eq!(
        open.read_with(cx, |sheet, cx| sheet
            .second_message()
            .read(cx)
            .text()
            .to_owned()),
        "two things"
    );

    // Into the diff of `a.txt`: Enter takes its first hunk.
    keys(cx, "enter");
    keys(cx, "enter");
    // Not without a first message: the field takes focus instead.
    keys(cx, "ctrl-enter");
    assert_eq!(repo.rev_parse("HEAD"), head);
    cx.simulate_input("only the first line");
    keys(cx, "ctrl-enter");

    assert!(dialog::<SplitCommitSheet>(&app, cx).is_none());
    assert_eq!(
        log(repo),
        ["above", "two things", "only the first line", "base"]
    );
    assert_eq!(
        repo.git(&["show", "HEAD~2:a.txt"]),
        "one\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n"
    );
    assert!(
        !repo
            .git_output(&["cat-file", "-e", "HEAD~2:b.txt"])
            .status
            .success(),
        "b.txt is the second commit's"
    );
    assert_eq!(repo.rev_parse("HEAD~1^{tree}"), split_tree);
    assert_eq!(repo.rev_parse("HEAD^{tree}"), tip_tree);
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    let toast = last_toast(cx).unwrap().title.to_string();
    assert!(toast.ends_with("into two commits"), "{toast}");
    // History shows the second commit.
    let second = repo.rev_parse("HEAD~1");
    assert_eq!(
        screen
            .read_with(cx, HistoryScreen::detail_commit)
            .map(|oid| oid.to_string()),
        Some(second)
    );

    keys(cx, "ctrl-z");
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        status,
        "what was staged stays staged"
    );
}

#[gpui::test]
fn whole_files_are_checked_with_space_and_an_empty_half_does_not_split(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MIDDLE, cx);
    let repo = app.repo();
    let head = repo.rev_parse("HEAD");
    history(&app, cx);
    keys(cx, "down");
    run_command(cx);
    let open = sheet(&app, cx);
    let first = open.read_with(cx, |sheet, _| sheet.first_message().clone());
    first.update(cx, |field, cx| field.set_text("files", cx));
    // Both files: nothing is left for the second commit.
    keys(cx, "space down space");
    keys(cx, "ctrl-enter");
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert!(dialog::<SplitCommitSheet>(&app, cx).is_some());
    // Without `a.txt` there is.
    keys(cx, "up space");
    keys(cx, "ctrl-enter");
    assert_eq!(log(repo), ["above", "two things", "files", "base"]);
    assert_eq!(
        repo.git(&["diff", "--name-only", "HEAD~3", "HEAD~2"]),
        "b.txt\n"
    );
}

#[gpui::test]
fn a_merge_says_that_it_cannot_be_split(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt a\ncommit base\nswitch -c topic\nwrite t.txt t\ncommit topic\nswitch main
write m.txt m\ncommit main\ngit merge -q --no-ff -m merged topic",
        cx,
    );
    history(&app, cx);
    run_command(cx);
    assert!(dialog::<SplitCommitSheet>(&app, cx).is_none());
    assert_eq!(
        last_toast(cx).unwrap().title,
        "A merge commit can't be split"
    );
}

#[gpui::test]
fn a_pushed_commit_warns_in_the_sheet_and_still_splits(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        &format!("{MIDDLE}\ngit update-ref refs/remotes/origin/main HEAD"),
        cx,
    );
    let repo = app.repo();
    history(&app, cx);
    keys(cx, "down");
    run_command(cx);
    keys(cx, "space");
    let open = sheet(&app, cx);
    let first = open.read_with(cx, |sheet, _| sheet.first_message().clone());
    first.update(cx, |field, cx| field.set_text("a", cx));
    cx.run_until_parked();
    assert_eq!(
        open.read_with(cx, SplitCommitSheet::status_text),
        Some(lycoris_app::operations::PUSHED_HISTORY_WARNING.into())
    );
    keys(cx, "ctrl-enter");
    assert_eq!(log(repo), ["above", "two things", "a", "base"]);
}

#[gpui::test]
fn the_sheet_fits_the_smallest_window_and_fills_a_wide_one(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MIDDLE, cx);
    history(&app, cx);
    keys(cx, "down");
    run_command(cx);
    sheet(&app, cx);
    for (width, height) in [(800., 500.), (2560., 1400.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
        };
        let files = bounds("split-files", cx);
        let diff = bounds("split-diff", cx);
        let messages = bounds("split-messages", cx);
        let status = bounds("split-status", cx);
        assert!(files.right() <= diff.left(), "{files:?} {diff:?}");
        assert!(diff.size.width >= px(400.), "{diff:?}");
        assert!(diff.size.height >= px(120.), "{diff:?}");
        assert!(diff.bottom() <= messages.top(), "{diff:?} {messages:?}");
        assert!(messages.bottom() <= status.top(), "{messages:?} {status:?}");
        assert!(status.bottom() <= px(height), "{status:?}");
        assert!(messages.right() <= px(width), "{messages:?}");
    }
}

/// Esc while the split runs closes the sheet but does not stop the split: it still says that
/// history was rewritten, with the way back.
#[gpui::test]
fn closing_the_sheet_while_it_splits_still_offers_undo(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MIDDLE, cx);
    let repo = app.repo();
    let head = repo.rev_parse("HEAD");
    history(&app, cx);
    keys(cx, "down");
    run_command(cx);
    let open = sheet(&app, cx);
    let first = open.read_with(cx, |sheet, _| sheet.first_message().clone());
    first.update(cx, |field, cx| field.set_text("files", cx));
    drop((open, first));
    keys(cx, "space");

    // Esc as soon as the task list shows the split running.
    let tasks = crate::support::app_state(cx, |state, _| state.tasks.clone());
    let pressed = std::rc::Rc::new(std::cell::Cell::new(false));
    let once = pressed.clone();
    let pressing = cx.update(|window, cx| {
        let window = window.window_handle();
        cx.observe(&tasks, move |tasks, cx| {
            let splits = |task: &lycoris_state::TaskEntry| task.label.starts_with("Splitting");
            if tasks.read(cx).running().any(splits) && !once.replace(true) {
                cx.defer(move |cx| {
                    let escape = gpui::Keystroke::parse("escape").unwrap();
                    window
                        .update(cx, |_, window, cx| window.dispatch_keystroke(escape, cx))
                        .unwrap();
                });
            }
        })
    });
    keys(cx, "ctrl-enter");
    drop(pressing);
    assert!(pressed.get(), "the split was seen running");
    assert!(dialog::<SplitCommitSheet>(&app, cx).is_none());
    assert_eq!(log(repo), ["above", "two things", "files", "base"]);
    let toast = last_toast(cx).expect("the split is announced").title;
    assert!(toast.ends_with("into two commits"), "{toast}");
    keys(cx, "ctrl-z");
    assert_eq!(repo.rev_parse("HEAD"), head);
}
