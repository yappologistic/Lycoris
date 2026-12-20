//! The blame sheet over real repositories, driven by its keys. git is the oracle for the
//! gutter (`git blame --porcelain`) and for where "blame prior" lands (`git rev-parse`).
//!
//! In a partial clone the sheet shows what is downloaded and fetches the rest only from its
//! "Download and blame" button.
//!
//! The speed guards: the file's text is on screen before the blame has said anything; the
//! chunks of a long blame reach the gutter in a few batches, not one redraw each; closing
//! the sheet stops the blame; the gutter builds cells for the rows drawn and no others.

use std::collections::HashMap;
use std::fmt::Write as _;

use gpui::{Entity, Keystroke, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::blame::{BACK_LIMIT, BlameSheet};
use lycoris_app::file_history::{FileHistorySheet, Scope};
use lycoris_app::history::HistoryScreen;
use lycoris_git::Oid;
use lycoris_testkit::TestRepo;

use crate::support::{TestApp, notices};

/// A file changed in three commits and renamed between the second and the third, in a
/// repository with a GitHub remote nothing was pushed to.
const STORY: &str = r"printf code.rs one\ntwo\nthree\nfour\nfive\n
commit first
printf code.rs one\nTWO\nthree\nfour\nfive\n
commit second
mv code.rs renamed.rs
commit rename
printf renamed.rs one\nTWO\nthree\nFOUR\nfive\nsix\n
commit third
git remote add origin https://github.com/octo/demo.git";

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().expect("an object id")
}

/// The dialog open over the main window, when it is a `V`.
pub(crate) fn dialog<V: 'static>(app: &TestApp, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    app.shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

/// How many frames [`settle`] runs at most. A read in these tests ends within two or three
/// (git has printed everything before the first frame); some views ask for frames for as
/// long as they are shown (a caret, a toast), so "until no frame is asked for" never comes.
const SETTLE_FRAMES: usize = 12;

/// Runs the app until nothing is left to do, frame by frame, and returns how many frames
/// it ran. Tests have no frame loop, and a streaming read hands the view one batch per
/// frame: this is the loop.
pub(crate) fn settle(cx: &mut VisualTestContext) -> usize {
    for frame in 0..SETTLE_FRAMES {
        cx.run_until_parked();
        if cx.update(gpui::Window::simulate_next_frame) == 0 {
            return frame;
        }
    }
    cx.run_until_parked();
    SETTLE_FRAMES
}

fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

/// Opens the blame of `path` at `HEAD` and waits for it to finish.
fn open_blame(app: &TestApp, path: &'static str, cx: &mut VisualTestContext) -> Entity<BlameSheet> {
    assert!(cx.update(|_, cx| lycoris_app::blame::open(path, None, None, cx)));
    settle(cx);
    let sheet = dialog::<BlameSheet>(app, cx).expect("the blame sheet is open");
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()), "{sheet:?}");
    sheet
}

/// The commit of every line (0-based) of `path` at `rev`, as `git blame --porcelain` has it.
fn porcelain(app: &TestApp, rev: &str, path: &str) -> Vec<Oid> {
    let out = app.repo().git(&["blame", "--porcelain", rev, "--", path]);
    let mut lines: HashMap<usize, Oid> = HashMap::new();
    for line in out.lines() {
        let mut words = line.split(' ');
        let (Some(first), Some(_), Some(last)) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        if first.len() == 40
            && let (Ok(oid), Ok(number)) = (first.parse::<Oid>(), last.parse::<usize>())
        {
            lines.insert(number - 1, oid);
        }
    }
    (0..lines.len()).map(|line| lines[&line]).collect()
}

fn commits(sheet: &Entity<BlameSheet>, cx: &mut VisualTestContext) -> Vec<Option<Oid>> {
    sheet.read_with(cx, |sheet, cx| {
        (0..sheet.code().read(cx).line_count())
            .map(|line| sheet.commit_at(line))
            .collect()
    })
}

fn cursor(sheet: &Entity<BlameSheet>, cx: &mut VisualTestContext) -> Option<usize> {
    sheet.read_with(cx, |sheet, cx| sheet.code().read(cx).cursor_line())
}

fn target(sheet: &Entity<BlameSheet>, cx: &mut VisualTestContext) -> (String, Oid) {
    sheet.read_with(cx, |sheet, _| {
        (sheet.target().path.to_string(), sheet.target().at)
    })
}

fn last_notice(cx: &mut VisualTestContext) -> Option<String> {
    notices(cx).read_with(cx, |center, _| {
        center
            .notices()
            .last()
            .map(|notice| notice.title.to_string())
    })
}

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

#[gpui::test]
fn the_gutter_names_the_commit_git_blames_for_every_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    let sheet = open_blame(&app, "renamed.rs", cx);
    let expected: Vec<Option<Oid>> = porcelain(&app, "HEAD", "renamed.rs")
        .into_iter()
        .map(Some)
        .collect();
    assert_eq!(expected.len(), 6);
    assert_eq!(commits(&sheet, cx), expected);
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.known_lines()),
        6,
        "every line has its commit"
    );
    // The run starts carry the commit, the author and the age.
    assert!(cx.debug_bounds("blame-cell-0").is_some());
    assert!(cx.debug_bounds("blame-title").is_some());
}

#[gpui::test]
fn enter_shows_the_lines_commit_in_history_and_closes_the_sheet(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    let sheet = open_blame(&app, "renamed.rs", cx);
    // Line 2 ("TWO") is from the second commit; the cursor starts on line 1.
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(&sheet, cx), Some(1));
    cx.simulate_keystrokes("enter");
    settle(cx);

    assert!(!dialog_open(&app, cx), "the sheet closed");
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::History
    );
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen");
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD~2")],
        "History selects the commit that wrote the line"
    );
}

#[gpui::test]
fn a_click_in_the_gutter_shows_that_lines_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    open_blame(&app, "renamed.rs", cx);
    let cell = cx.debug_bounds("blame-cell-3").expect("line 4's cell");
    cx.simulate_click(cell.center(), gpui::Modifiers::none());
    settle(cx);

    assert!(!dialog_open(&app, cx));
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen");
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [oid(&app, "HEAD")],
        "line 4 (FOUR) is from the last commit"
    );
}

#[gpui::test]
fn b_blames_the_version_before_the_commit_across_the_rename_and_alt_left_returns(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    let sheet = open_blame(&app, "renamed.rs", cx);
    let head = oid(&app, "HEAD");
    assert_eq!(target(&sheet, cx), ("renamed.rs".to_owned(), head));

    // Line 4 ("FOUR") is from the last commit: its prior version is the rename commit's.
    cx.simulate_keystrokes("down down down b");
    settle(cx);
    assert_eq!(
        target(&sheet, cx),
        ("renamed.rs".to_owned(), oid(&app, "HEAD~1"))
    );
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()));
    assert_eq!(
        commits(&sheet, cx),
        porcelain(&app, "HEAD~1", "renamed.rs")
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        cursor(&sheet, cx),
        Some(3),
        "the cursor lands on the same line"
    );

    // Line 2 ("TWO") is from the second commit, made when the file was still code.rs.
    cx.simulate_keystrokes("up up b");
    settle(cx);
    assert_eq!(
        target(&sheet, cx),
        ("code.rs".to_owned(), oid(&app, "HEAD~3")),
        "blame prior follows the file to its old name"
    );
    assert_eq!(
        commits(&sheet, cx),
        vec![Some(oid(&app, "HEAD~3")); 5],
        "the first version is all the first commit's"
    );

    // Nothing is before the first commit: the sheet says so and stays.
    cx.simulate_keystrokes("b");
    settle(cx);
    assert_eq!(target(&sheet, cx).1, oid(&app, "HEAD~3"));
    assert!(sheet.read_with(cx, |sheet, _| sheet.notice().is_some()));
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.back_depth()), 2);

    cx.simulate_keystrokes("alt-left");
    settle(cx);
    assert_eq!(
        target(&sheet, cx),
        ("renamed.rs".to_owned(), oid(&app, "HEAD~1"))
    );
    assert_eq!(
        cursor(&sheet, cx),
        Some(1),
        "back on the line it was left at"
    );
    cx.simulate_keystrokes("alt-left");
    settle(cx);
    assert_eq!(target(&sheet, cx), ("renamed.rs".to_owned(), head));
    assert_eq!(cursor(&sheet, cx), Some(3));
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.back_depth()), 0);
    // With nothing to return to, Alt+Left does nothing (it does not leave the sheet).
    cx.simulate_keystrokes("alt-left");
    settle(cx);
    assert!(dialog::<BlameSheet>(&app, cx).is_some());
}

/// A file whose only line was rewritten in each of `count` commits.
fn rewritten(count: usize) -> TestRepo {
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
fn the_back_stack_keeps_the_last_twenty_steps(cx: &mut TestAppContext) {
    let steps = BACK_LIMIT + 3;
    let (app, cx) = TestApp::with(rewritten(steps + 1), cx);
    let sheet = open_blame(&app, "notes.txt", cx);
    for _ in 0..steps {
        cx.simulate_keystrokes("b");
        settle(cx);
    }
    assert_eq!(target(&sheet, cx).1, oid(&app, &format!("HEAD~{steps}")));
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.back_depth()),
        BACK_LIMIT
    );
    for _ in 0..steps {
        cx.simulate_keystrokes("alt-left");
        settle(cx);
    }
    assert_eq!(
        target(&sheet, cx).1,
        oid(&app, "HEAD~3"),
        "the three oldest steps were let go"
    );
}

#[gpui::test]
fn l_opens_the_history_of_the_selected_lines(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    open_blame(&app, "renamed.rs", cx);
    cx.simulate_keystrokes("down shift-down shift-down l");
    settle(cx);

    let history =
        dialog::<FileHistorySheet>(&app, cx).expect("the line history took the sheet's place");
    assert_eq!(
        history.read_with(cx, |history, _| history.scope().clone()),
        Scope::Lines(2..=4)
    );
    let expected = app
        .repo()
        .git(&["log", "-L2,4:renamed.rs", "-s", "--format=%H"]);
    let listed: Vec<String> = history.read_with(cx, |history, _| {
        history
            .commits()
            .iter()
            .map(|commit| commit.oid.to_string())
            .collect()
    });
    assert_eq!(listed, expected.lines().collect::<Vec<_>>());
    assert!(listed.len() >= 3);
}

#[gpui::test]
fn ctrl_alt_c_copies_the_permalink_and_says_when_the_commit_is_not_pushed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    open_blame(&app, "renamed.rs", cx);
    let head = app.repo().rev_parse("HEAD");

    cx.simulate_keystrokes("down down shift-down ctrl-alt-c");
    settle(cx);
    assert_eq!(
        clipboard(cx),
        Some(format!(
            "https://github.com/octo/demo/blob/{head}/renamed.rs#L3-L4"
        ))
    );
    assert_eq!(
        last_notice(cx).as_deref(),
        Some("Copied the link. Not on GitHub yet; the link works after you push"),
        "nothing was pushed"
    );

    // Once a remote branch has the commit, the note is gone.
    app.repo()
        .git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    cx.simulate_keystrokes("up up up ctrl-alt-c");
    settle(cx);
    assert_eq!(
        clipboard(cx),
        Some(format!(
            "https://github.com/octo/demo/blob/{head}/renamed.rs#L1"
        ))
    );
    assert_eq!(
        last_notice(cx).as_deref(),
        Some("Copied the link to these lines")
    );
}

#[gpui::test]
fn find_and_go_to_line_take_typing_and_esc_closes_the_field_then_the_sheet(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    let sheet = open_blame(&app, "renamed.rs", cx);

    // Letters typed into the find field are text, never the sheet's single-letter keys.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("five");
    settle(cx);
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.back_depth()), 0);
    assert!(dialog::<BlameSheet>(&app, cx).is_some());
    assert_eq!(
        sheet.read_with(cx, |sheet, cx| sheet.code().read(cx).find_status()),
        Some((1, 1))
    );
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(dialog_open(&app, cx), "the first Esc closed only the field");
    assert_eq!(
        sheet.read_with(cx, |sheet, cx| sheet.code().read(cx).find_status()),
        None
    );

    cx.simulate_keystrokes("ctrl-g");
    cx.simulate_input("5");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(cursor(&sheet, cx), Some(4));
    assert!(
        dialog_open(&app, cx),
        "Enter in the field went to the line, not to History"
    );

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!dialog_open(&app, cx), "Esc closes the sheet");
}

/// A blobless clone of a repository with [`STORY`]'s history, with only the newest version
/// of each file downloaded. Every later fetch from its remote leaves the returned marker
/// file behind.
fn partial_clone() -> (TestRepo, TestRepo, std::path::PathBuf) {
    let origin = TestRepo::script(STORY);
    origin.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["remote", "add", "origin", &url]);
    clone.git(&["config", "remote.origin.promisor", "true"]);
    clone.git(&["config", "remote.origin.partialclonefilter", "blob:none"]);
    clone.git(&["fetch", "-q", "--filter=blob:none", "origin"]);
    clone.git(&["checkout", "-q", "-B", "main", "origin/main"]);
    let marker = clone.home().join("fetched");
    let upload_pack = format!("touch '{}'; git-upload-pack", marker.display());
    clone.git(&["config", "remote.origin.uploadpack", &upload_pack]);
    (origin, clone, marker)
}

#[gpui::test]
fn a_partial_clone_shows_the_text_and_downloads_the_rest_only_when_asked(cx: &mut TestAppContext) {
    let (_origin, clone, marker) = partial_clone();
    let (app, cx) = TestApp::with(clone, cx);
    assert!(cx.update(|_, cx| lycoris_app::blame::open("renamed.rs", None, None, cx)));
    settle(cx);
    let sheet = dialog::<BlameSheet>(&app, cx).expect("the blame sheet is open");
    sheet.read_with(cx, |sheet, cx| {
        assert!(sheet.has_text(), "the version that is downloaded is shown");
        assert_eq!(sheet.code().read(cx).line_count(), 6);
        assert!(sheet.needs_download(), "{sheet:?}");
        assert!(!sheet.is_done());
    });
    assert!(!marker.exists(), "opening the blame fetched nothing");

    // The button downloads what the blame lacks, then the blame runs to its end.
    let button = cx
        .debug_bounds("blame-download")
        .expect("the download button");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    settle(cx);
    assert!(marker.exists(), "the download went to the remote");
    sheet.read_with(cx, |sheet, _| {
        assert!(sheet.is_done(), "{sheet:?}");
        assert_eq!(sheet.known_lines(), 6);
    });
    let expected = porcelain(&app, "HEAD", "renamed.rs");
    for (line, commit) in expected.iter().enumerate() {
        assert_eq!(
            sheet.read_with(cx, |sheet, _| sheet.commit_at(line)),
            Some(*commit),
            "line {}",
            line + 1
        );
    }
}

#[gpui::test]
fn what_cannot_be_blamed_says_why(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        r"printf notes.txt one\n
write blob.bin a\x00b
commit first",
        cx,
    );
    assert!(cx.update(|_, cx| lycoris_app::blame::open("blob.bin", None, None, cx)));
    settle(cx);
    let sheet = dialog::<BlameSheet>(&app, cx).expect("the sheet");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.unavailable().map(ToString::to_string)),
        Some("Binary files have no lines to blame.".to_owned())
    );

    assert!(cx.update(|_, cx| lycoris_app::blame::open("gone.txt", None, None, cx)));
    settle(cx);
    let sheet = dialog::<BlameSheet>(&app, cx).expect("the sheet");
    let short = &app.repo().rev_parse("HEAD")[..7];
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.unavailable().map(ToString::to_string)),
        Some(format!("gone.txt doesn't exist in {short}."))
    );
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!dialog_open(&app, cx));
}

/// A file of `lines` lines written in one commit, then every other line rewritten in a
/// second: `lines` chunks for git to report.
fn striped(lines: usize) -> TestRepo {
    let repo = TestRepo::new();
    let mut first = String::new();
    let mut second = String::new();
    for n in 0..lines {
        let _ = writeln!(first, "let line_{n} = {n};");
        if n % 2 == 0 {
            let _ = writeln!(second, "let line_{n} = {n};");
        } else {
            let _ = writeln!(second, "let changed_{n} = {n} + 1;");
        }
    }
    repo.write("stripes.rs", first);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "first"]);
    repo.write("stripes.rs", second);
    repo.git(&["commit", "-q", "-am", "second"]);
    repo
}

/// Presses nothing and waits for nothing: opens the blame in one update.
fn open_without_waiting(path: &'static str, cx: &mut VisualTestContext) {
    assert!(cx.update(|_, cx| lycoris_app::blame::open(path, None, None, cx)));
}

#[gpui::test]
fn the_files_text_is_drawn_before_the_blame_says_anything(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(striped(5_000), cx);
    open_without_waiting("stripes.rs", cx);
    // Not `run_until_parked`, which would run the blame too: one task at a time until the
    // text is there.
    let sheet = loop {
        if let Some(sheet) = dialog::<BlameSheet>(&app, cx)
            && sheet.read_with(cx, |sheet, _| sheet.has_text())
        {
            break sheet;
        }
        assert!(cx.executor().tick(), "the text never arrived");
    };
    let (chunks, lines, drawn) = sheet.read_with(cx, |sheet, cx| {
        let code = sheet.code().read(cx);
        (sheet.chunk_count(), code.line_count(), code.drawn_rows())
    });
    assert_eq!(lines, 5_000);
    assert_eq!(
        chunks, 0,
        "the text does not wait for the blame's first chunk"
    );
    assert!(
        !drawn.is_empty(),
        "the text was drawn in the frame it arrived"
    );
    assert!(!sheet.read_with(cx, |sheet, _| sheet.is_done()));

    settle(cx);
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()));
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.known_lines()), 5_000);
}

#[gpui::test]
fn the_chunks_of_a_long_blame_reach_the_gutter_in_a_few_batches(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(striped(2_000), cx);
    assert!(cx.update(|_, cx| lycoris_app::blame::open("stripes.rs", None, None, cx)));
    let frames = settle(cx);
    let sheet = dialog::<BlameSheet>(&app, cx).expect("the blame sheet is open");
    assert!(sheet.read_with(cx, |sheet, _| sheet.is_done()));
    let (chunks, batches) = sheet.read_with(cx, |sheet, _| {
        (sheet.chunk_count(), sheet.batches_applied())
    });
    assert!(chunks >= 2_000, "{chunks} chunks");
    assert!(
        (1..=20).contains(&batches),
        "{chunks} chunks reached the gutter in {batches} redraws"
    );
    assert!(
        batches <= frames + 1,
        "{batches} batches in {frames} frames: at most one redraw per frame"
    );
}

#[gpui::test]
fn closing_the_sheet_stops_the_blame(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(striped(2_000), cx);
    open_without_waiting("stripes.rs", cx);
    let sheet = loop {
        if let Some(sheet) = dialog::<BlameSheet>(&app, cx)
            && sheet.read_with(cx, |sheet, _| sheet.has_text())
        {
            break sheet;
        }
        assert!(cx.executor().tick(), "the text never arrived");
    };
    // The blame has been started and has delivered nothing yet. The test keeps the sheet
    // alive, so only what closing does can stop it.
    let Ok(escape) = Keystroke::parse("escape") else {
        panic!("not a keystroke");
    };
    cx.update(|window, cx| {
        window.dispatch_keystroke(escape, cx);
    });
    settle(cx);
    assert!(!dialog_open(&app, cx));
    let (chunks, done) = sheet.read_with(cx, |sheet, _| (sheet.chunk_count(), sheet.is_done()));
    assert_eq!(chunks, 0, "nothing reaches a closed sheet");
    assert!(!done, "the blame was interrupted, not finished");
}

#[gpui::test]
fn the_gutter_builds_cells_only_for_the_rows_drawn(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let mut text = String::new();
    for n in 0..50_000 {
        let _ = writeln!(text, "line {n}");
    }
    repo.write("long.txt", text);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "long"]);
    let (app, cx) = TestApp::with(repo, cx);
    let sheet = open_blame(&app, "long.txt", cx);

    let frame = |cx: &mut VisualTestContext| {
        sheet.read_with(cx, |sheet, cx| {
            (
                sheet.gutter_cells_built(),
                sheet.code().read(cx).drawn_rows().len(),
            )
        })
    };
    let (built, drawn) = frame(cx);
    assert!(drawn > 0 && drawn < 200, "{drawn} rows drawn of 50,000");
    assert!(
        built > 0 && built <= drawn * 2,
        "{built} gutter cells built for {drawn} drawn rows"
    );

    // Far down the file it is the same handful.
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(cursor(&sheet, cx), Some(49_999));
    let (built, drawn) = frame(cx);
    assert!(drawn > 0 && drawn < 200, "{drawn} rows drawn of 50,000");
    assert!(
        built > 0 && built <= drawn * 2,
        "{built} gutter cells built for {drawn} drawn rows"
    );
}

/// A right-click in the gutter opens the line's commit menu, which copies the commit's
/// id (a click there already shows it in History) and leaves the sheet open.
#[gpui::test]
fn the_gutters_menu_copies_the_lines_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STORY, cx);
    let sheet = open_blame(&app, "renamed.rs", cx);
    let line_commit = commits(&sheet, cx)[3].expect("line 4 is blamed");
    cx.update(|window, _| window.refresh());
    settle(cx);
    let cell = cx.debug_bounds("blame-cell-3").expect("line 4's cell");
    cx.simulate_mouse_down(
        cell.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        cell.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.update(|window, _| window.refresh());
    settle(cx);
    for _ in 0..3 {
        if sheet
            .read_with(cx, BlameSheet::gutter_menu_highlight)
            .as_deref()
            == Some("Copy SHA")
        {
            break;
        }
        cx.simulate_keystrokes("down");
        settle(cx);
    }
    assert_eq!(
        sheet
            .read_with(cx, BlameSheet::gutter_menu_highlight)
            .as_deref(),
        Some("Copy SHA")
    );
    cx.simulate_keystrokes("enter");
    settle(cx);

    assert_eq!(clipboard(cx), Some(line_commit.to_string()));
    assert!(dialog_open(&app, cx), "copying keeps the sheet open");
}
