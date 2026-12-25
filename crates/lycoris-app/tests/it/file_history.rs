//! The file history sheet and the file picker behind "Blame…" and "File history…", driven
//! by their keys. git is the oracle for every list: `git log --follow`, `git log -- path`
//! and `git log -L`.

use std::fmt::Write as _;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::blame::BlameSheet;
use lycoris_app::file_history::picker::FilePicker;
use lycoris_app::file_history::{FileHistorySheet, Open, Scope};
use lycoris_app::history::HistoryScreen;
use lycoris_git::Oid;
use lycoris_testkit::TestRepo;

use crate::blame::{dialog, settle};
use crate::support::TestApp;

/// A file renamed twice, changed between the renames, beside a file that never changes.
const TWICE_RENAMED: &str = r"printf a.txt one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n
printf other.txt other\n
commit first
printf a.txt one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\n
commit second
mv a.txt b.txt
commit rename to b
printf b.txt one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\neight\n
commit third
mkdir dir
mv b.txt dir/c.txt
commit rename to c
printf dir/c.txt one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\neight\nnine\n
commit fourth";

fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

fn open_history(
    app: &TestApp,
    path: &'static str,
    cx: &mut VisualTestContext,
) -> Entity<FileHistorySheet> {
    assert!(cx.update(|_, cx| lycoris_app::file_history::open(path, None, cx)));
    settle(cx);
    let sheet = dialog::<FileHistorySheet>(app, cx).expect("the file history sheet is open");
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()), "{sheet:?}");
    sheet
}

fn listed(sheet: &Entity<FileHistorySheet>, cx: &mut VisualTestContext) -> Vec<String> {
    sheet.read_with(cx, |sheet, _| {
        sheet
            .commits()
            .iter()
            .map(|commit| commit.oid.to_string())
            .collect()
    })
}

fn git_lines(app: &TestApp, args: &[&str]) -> Vec<String> {
    app.repo().git(args).lines().map(str::to_owned).collect()
}

fn selected(sheet: &Entity<FileHistorySheet>, cx: &mut VisualTestContext) -> Option<usize> {
    sheet.read_with(cx, |sheet, _| sheet.selected())
}

#[gpui::test]
fn the_list_follows_the_file_across_its_renames_and_shows_each_commits_diff(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    let sheet = open_history(&app, "dir/c.txt", cx);

    let expected = git_lines(&app, &["log", "--follow", "--format=%H", "--", "dir/c.txt"]);
    assert_eq!(expected.len(), 6);
    assert_eq!(listed(&sheet, cx), expected);
    let paths: Vec<String> = sheet.read_with(cx, |sheet, _| {
        sheet
            .commits()
            .iter()
            .map(|commit| commit.path.to_string())
            .collect()
    });
    assert_eq!(
        paths,
        ["dir/c.txt", "dir/c.txt", "b.txt", "b.txt", "a.txt", "a.txt"],
        "each commit names the file as it was called there"
    );

    // The newest commit is selected and its diff of the file is on the right.
    assert_eq!(selected(&sheet, cx), Some(0));
    let shown = |cx: &mut VisualTestContext| {
        sheet.read_with(cx, |sheet, cx| {
            sheet
                .pane()
                .read(cx)
                .file()
                .map(|file| file.path.to_string())
        })
    };
    assert_eq!(shown(cx).as_deref(), Some("dir/c.txt"));
    assert!(cx.debug_bounds("file-history-row-0").is_some());

    cx.simulate_keystrokes("down down");
    settle(cx);
    assert_eq!(selected(&sheet, cx), Some(2));
    assert_eq!(
        shown(cx).as_deref(),
        Some("b.txt"),
        "the diff follows the selection"
    );
    cx.simulate_keystrokes("end");
    assert_eq!(selected(&sheet, cx), Some(5));
    cx.simulate_keystrokes("down");
    assert_eq!(selected(&sheet, cx), Some(5), "the list ends");
    cx.simulate_keystrokes("home up");
    assert_eq!(selected(&sheet, cx), Some(0));
}

#[gpui::test]
fn without_following_the_list_stops_where_the_file_got_its_name(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    let sheet = open_history(&app, "dir/c.txt", cx);
    cx.dispatch_action(lycoris_app::file_history::ToggleFollow);
    settle(cx);

    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.scope().clone()),
        Scope::File { follow: false }
    );
    let expected = git_lines(&app, &["log", "--format=%H", "--", "dir/c.txt"]);
    assert_eq!(expected.len(), 2);
    assert_eq!(listed(&sheet, cx), expected);
}

#[gpui::test]
fn enter_shows_the_selected_commit_in_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    open_history(&app, "dir/c.txt", cx);
    cx.simulate_keystrokes("down down enter");
    settle(cx);

    assert!(!dialog_open(&app, cx), "the sheet closed");
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen");
    let third: Oid = app.repo().rev_parse("HEAD~2").parse().unwrap();
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [third]
    );
}

#[gpui::test]
fn b_blames_the_file_as_it_was_at_the_selected_commit_and_esc_closes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    open_history(&app, "dir/c.txt", cx);
    cx.simulate_keystrokes("down down b");
    settle(cx);

    let blame = dialog::<BlameSheet>(&app, cx).expect("the blame took the sheet's place");
    let third: Oid = app.repo().rev_parse("HEAD~2").parse().unwrap();
    assert_eq!(
        blame.read_with(cx, |blame, _| (
            blame.target().path.to_string(),
            blame.target().at
        )),
        ("b.txt".to_owned(), third)
    );
    assert!(blame.read_with(cx, |blame, _| blame.is_done()));

    open_history(&app, "dir/c.txt", cx);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!dialog_open(&app, cx));
}

#[gpui::test]
fn a_line_range_lists_the_commits_git_log_l_lists(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    assert!(cx.update(|_, cx| lycoris_app::file_history::open_lines("dir/c.txt", None, 7..=7, cx)));
    settle(cx);
    let sheet = dialog::<FileHistorySheet>(&app, cx).expect("the sheet");
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()));

    let expected = git_lines(&app, &["log", "-L7,7:dir/c.txt", "-s", "--format=%H"]);
    assert_eq!(expected.len(), 2, "line 7 was written, then changed once");
    assert_eq!(listed(&sheet, cx), expected);
    assert!(cx.debug_bounds("file-history-title").is_some());

    // Lines the file does not have: the sheet says so instead of listing nothing.
    assert!(
        cx.update(|_, cx| {
            lycoris_app::file_history::open_lines("dir/c.txt", None, 40..=41, cx)
        })
    );
    settle(cx);
    let sheet = dialog::<FileHistorySheet>(&app, cx).expect("the sheet");
    let short = &app.repo().rev_parse("HEAD")[..7];
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.stopped().map(ToString::to_string)),
        Some(format!("dir/c.txt has only 9 lines in {short}."))
    );
}

/// A file rewritten in each of `count` commits.
fn long_history(count: usize) -> TestRepo {
    let repo = TestRepo::new();
    let mut stream = String::new();
    for n in 1..=count {
        let message = format!("version {n}");
        let text = format!("version {n}\n");
        let _ = write!(
            stream,
            "commit refs/heads/main\nmark :{n}\ncommitter A <a@example.invalid> {} +0000\ndata {}\n{message}\n",
            1_700_000_000 + n,
            message.len()
        );
        if n > 1 {
            let _ = writeln!(stream, "from :{}", n - 1);
        }
        let _ = write!(
            stream,
            "M 100644 inline notes.txt\ndata {}\n{text}\n",
            text.len()
        );
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    repo.git(&["reset", "-q", "--hard"]);
    repo
}

#[gpui::test]
fn a_long_history_arrives_in_a_few_batches_and_draws_only_the_rows_in_view(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with(long_history(3_000), cx);
    let sheet = open_history(&app, "notes.txt", cx);
    let (count, batches, drawn) = sheet.read_with(cx, |sheet, _| {
        (
            sheet.commits().len(),
            sheet.batches_applied(),
            sheet.drawn_rows(),
        )
    });
    assert_eq!(count, 3_000);
    assert!(
        (1..=20).contains(&batches),
        "{count} commits reached the list in {batches} redraws"
    );
    assert!(
        !drawn.is_empty() && drawn.len() < 100,
        "{} rows drawn of {count}",
        drawn.len()
    );

    cx.simulate_keystrokes("end");
    settle(cx);
    let drawn = sheet.read_with(cx, |sheet, _| sheet.drawn_rows());
    assert!(
        drawn.contains(&2_999),
        "End scrolls the last commit into view: {drawn:?}"
    );
    assert!(drawn.len() < 100);
}

#[gpui::test]
fn closing_the_sheet_stops_the_walk(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(long_history(500), cx);
    assert!(cx.update(|_, cx| lycoris_app::file_history::open("notes.txt", None, cx)));
    // One task at a time until the sheet is up; the walk has delivered nothing yet.
    let sheet = loop {
        if let Some(sheet) = dialog::<FileHistorySheet>(&app, cx) {
            break sheet;
        }
        assert!(cx.executor().tick(), "the sheet never opened");
    };
    assert!(sheet.read_with(cx, |sheet, _| sheet.commits().is_empty()));
    let Ok(escape) = gpui::Keystroke::parse("escape") else {
        panic!("not a keystroke");
    };
    cx.update(|window, cx| {
        window.dispatch_keystroke(escape, cx);
    });
    settle(cx);
    assert!(!dialog_open(&app, cx));
    // The test keeps the sheet alive, so only what closing does can have stopped the walk.
    let (count, done) = sheet.read_with(cx, |sheet, _| (sheet.commits().len(), sheet.is_done()));
    assert_eq!(count, 0, "nothing reaches a closed sheet");
    assert!(!done);
}

#[gpui::test]
fn the_palettes_file_history_asks_for_the_file_and_opens_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    cx.dispatch_action(Open);
    settle(cx);
    let picker = dialog::<FilePicker>(&app, cx).expect("the file picker");
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.listed()),
        ["dir/c.txt", "other.txt"],
        "an empty field lists the files"
    );

    cx.simulate_input("oth");
    settle(cx);
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.listed()),
        ["other.txt"]
    );
    cx.simulate_keystrokes("enter");
    settle(cx);
    let sheet = dialog::<FileHistorySheet>(&app, cx).expect("the file's history");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.path().to_string()),
        "other.txt"
    );
    assert_eq!(
        listed(&sheet, cx),
        git_lines(&app, &["log", "--format=%H", "--", "other.txt"])
    );
}

/// Enter right after typing: the rows still listed answer the text before, so the picker
/// waits for those of the text typed and opens the first of them.
#[gpui::test]
fn enter_right_after_typing_opens_the_file_that_was_typed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    cx.dispatch_action(Open);
    settle(cx);
    assert!(dialog::<FilePicker>(&app, cx).is_some());
    // In one update, so the ranking in the background has not run when Enter comes.
    cx.update(|window, cx| {
        for key in ["o", "t", "h"] {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        }
    });
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(lycoris_ui::dialog::Confirm), cx);
    });
    settle(cx);
    let sheet = dialog::<FileHistorySheet>(&app, cx).expect("the file's history");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.path().to_string()),
        "other.txt"
    );
}

/// Enter while the files are read and nothing is typed, as one held a moment too long in the
/// palette: it opens nothing that was never on screen.
#[gpui::test]
fn enter_before_the_files_are_listed_opens_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    // Only the dialog opens; the files are not read yet.
    cx.update(|window, cx| window.dispatch_action(Box::new(Open), cx));
    while dialog::<FilePicker>(&app, cx).is_none() {
        assert!(cx.executor().tick(), "the picker opens");
    }
    let picker = dialog::<FilePicker>(&app, cx).unwrap();
    assert!(picker.read_with(cx, |picker, _| picker.listed().is_empty()));
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(lycoris_ui::dialog::Confirm), cx);
    });
    settle(cx);
    assert!(dialog::<FileHistorySheet>(&app, cx).is_none());
    assert!(picker.read_with(cx, |picker, _| !picker.listed().is_empty()));
}

#[gpui::test]
fn the_palettes_blame_picks_with_the_arrows_and_esc_closes_the_picker(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    cx.dispatch_action(lycoris_app::blame::Open);
    settle(cx);
    let picker = dialog::<FilePicker>(&app, cx).expect("the file picker");
    assert_eq!(picker.read_with(cx, |picker, _| picker.highlighted()), 0);
    cx.simulate_keystrokes("down");
    assert_eq!(picker.read_with(cx, |picker, _| picker.highlighted()), 1);
    cx.simulate_keystrokes("down");
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.highlighted()),
        0,
        "the highlight wraps"
    );
    cx.simulate_keystrokes("up enter");
    settle(cx);
    let blame = dialog::<BlameSheet>(&app, cx).expect("the blame of the picked file");
    assert_eq!(
        blame.read_with(cx, |blame, _| blame.target().path.to_string()),
        "other.txt"
    );

    cx.dispatch_action(lycoris_app::blame::Open);
    settle(cx);
    assert!(dialog::<FilePicker>(&app, cx).is_some());
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!dialog_open(&app, cx));
}

#[gpui::test]
fn a_changed_files_menu_offers_file_history_and_blame(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        r"printf notes.txt one\ntwo\n
commit first
printf notes.txt one\nTWO\n
write new.txt fresh",
        cx,
    );
    let open_menu = |cx: &mut VisualTestContext, selector: &'static str| {
        let row = cx.debug_bounds(selector).expect("the row is drawn");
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
        settle(cx);
    };
    // From the bottom: "Stash staged changes" (disabled: nothing is staged, so End passes
    // it), "Stash file", then "Blame" and "File history" above it.
    open_menu(cx, "changes-row-notes.txt");
    cx.simulate_keystrokes("end up enter");
    settle(cx);
    let blame = dialog::<BlameSheet>(&app, cx).expect("Blame opened the sheet");
    assert_eq!(
        blame.read_with(cx, |blame, _| blame.target().path.to_string()),
        "notes.txt"
    );
    cx.simulate_keystrokes("escape");
    settle(cx);

    open_menu(cx, "changes-row-notes.txt");
    cx.simulate_keystrokes("end up up enter");
    settle(cx);
    let history = dialog::<FileHistorySheet>(&app, cx).expect("File history opened the sheet");
    assert_eq!(
        history.read_with(cx, |history, _| history.path().to_string()),
        "notes.txt"
    );
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!dialog_open(&app, cx));
}

#[gpui::test]
fn a_diffs_menu_blames_the_line_and_opens_its_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        r"printf notes.txt 1\n2\n3\n4\n5\n
commit first
printf notes.txt 1\n2\nthree\n4\n5\n
commit second",
        cx,
    );
    cx.dispatch_action(lycoris_app::history::Show);
    settle(cx);
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen");
    let head: Oid = app.repo().rev_parse("HEAD").parse().unwrap();
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(head, window, cx));
    });
    settle(cx);
    let pane = history.read_with(cx, HistoryScreen::diff_pane);
    let open_menu = |cx: &mut VisualTestContext| {
        pane.update(cx, |pane, cx| pane.go_to_line(3, cx));
        settle(cx);
        let more = cx
            .debug_bounds("diff-more")
            .expect("the diff header is drawn");
        cx.simulate_click(more.center(), gpui::Modifiers::none());
        settle(cx);
    };

    // The menu ends: Blame this line, Line history | Open in editor at this line, Open
    // with default app, and the diff tool's entry ("Choose a diff tool…" while none
    // is set).
    open_menu(cx);
    cx.simulate_keystrokes("end up up up up enter");
    settle(cx);
    let blame = dialog::<BlameSheet>(&app, cx).expect("Blame this line opened the sheet");
    assert_eq!(
        blame.read_with(cx, |blame, cx| (
            blame.target().path.to_string(),
            blame.target().at,
            blame.code().read(cx).cursor_line()
        )),
        ("notes.txt".to_owned(), head, Some(2)),
        "the blame is of the diff's commit, with the cursor on the diff's line"
    );
    cx.simulate_keystrokes("escape");
    settle(cx);

    open_menu(cx);
    cx.simulate_keystrokes("end up up up enter");
    settle(cx);
    let lines = dialog::<FileHistorySheet>(&app, cx).expect("Line history opened the sheet");
    assert_eq!(
        lines.read_with(cx, |lines, _| lines.scope().clone()),
        Scope::Lines(3..=3)
    );
    assert_eq!(
        listed(&lines, cx),
        git_lines(&app, &["log", "-L3,3:notes.txt", "-s", "--format=%H"])
    );
}

/// A right click on a commit selects it and opens its menu: "Copy SHA" copies its id,
/// "Blame at this commit" blames the file as it was there.
#[gpui::test]
fn a_commits_menu_copies_its_sha_and_blames_there(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWICE_RENAMED, cx);
    let sheet = open_history(&app, "dir/c.txt", cx);
    let commits = listed(&sheet, cx);
    let choose = |label: &str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        settle(cx);
        let row = cx
            .debug_bounds("file-history-row-2")
            .expect("the row is drawn");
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
        settle(cx);
        for _ in 0..8 {
            let at = sheet.read_with(cx, FileHistorySheet::row_menu_highlight);
            if at.as_deref() == Some(label) {
                cx.simulate_keystrokes("enter");
                settle(cx);
                return;
            }
            cx.simulate_keystrokes("down");
            settle(cx);
        }
        panic!("the commit's menu has no {label:?}");
    };

    choose("Copy SHA", cx);
    assert_eq!(selected(&sheet, cx), Some(2), "the right click selected it");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(commits[2].clone())
    );
    choose("Blame at this commit", cx);
    let blame = dialog::<BlameSheet>(&app, cx).expect("the blame sheet opens");
    let at: Oid = commits[2].parse().unwrap();
    assert_eq!(blame.read_with(cx, |blame, _| blame.target().at), at);
}
