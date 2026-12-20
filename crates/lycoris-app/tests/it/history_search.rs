//! History search over the real app, with `git log` as the oracle: Ctrl+F and the
//! field, the loaded rows matched at once, the whole history streamed in after the field
//! rests, the latest search winning, Esc, and what a keystroke costs the UI thread.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::history::{HistoryScreen, SEARCH_DEBOUNCE, Show, ShowCommit};
use lycoris_git::Oid;
use lycoris_state::TaskState;
use lycoris_testkit::TestRepo;

use crate::history::large_repository;
use crate::support::{TestApp, active_model, app_state};

/// More commits than one page of the list (500), so some matches are beyond what it loaded.
const COMMITS: usize = 640;

/// A linear history: subjects cycle through five verbs and four areas, every seventh commit's
/// body mentions a zebra, two authors alternate, and each commit rewrites one of three files.
fn fixture() -> TestRepo {
    const VERBS: [&str; 5] = ["Fix", "Add", "Refactor", "Document", "Test"];
    const AREAS: [&str; 4] = ["parser", "lexer", "render", "cache"];
    let repo = TestRepo::new();
    let mut stream = String::new();
    for n in 1..=COMMITS {
        let (name, email) = if n % 3 == 0 {
            ("Bob Stone", "bob@example.invalid")
        } else {
            ("Ann Lee", "ann@example.invalid")
        };
        let mut message = format!("{} the {} ({n})", VERBS[n % 5], AREAS[(n / 2) % 4]);
        if n % 7 == 0 {
            message.push_str("\n\nSeen while chasing the Zebra.");
        }
        let path = ["src/parser.rs", "src/lexer.rs", "docs/guide.md"][n % 3];
        let contents = format!("// {n}\nconst MARK: &str = \"needle_{}\";\n", n % 9);
        let time = 1_700_000_000 + 600 * n;
        writeln!(stream, "commit refs/heads/main\nmark :{n}").unwrap();
        writeln!(stream, "author {name} <{email}> {time} +0000").unwrap();
        writeln!(stream, "committer {name} <{email}> {time} +0000").unwrap();
        writeln!(stream, "data {}\n{message}", message.len()).unwrap();
        if n > 1 {
            writeln!(stream, "from :{}", n - 1).unwrap();
        }
        writeln!(
            stream,
            "M 100644 inline {path}\ndata {}\n{contents}",
            contents.len()
        )
        .unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["commit-graph", "write", "--reachable"]);
    repo
}

fn open(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// `git log --topo-order --format=%H <args>` in the fixture.
fn git_log(app: &TestApp, args: &[&str]) -> Vec<Oid> {
    let mut command = vec!["log", "--topo-order", "--format=%H"];
    command.extend_from_slice(args);
    app.repo()
        .git(&command)
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

fn shown(history: &Entity<HistoryScreen>, cx: &mut VisualTestContext) -> Vec<Oid> {
    history.read_with(cx, HistoryScreen::shown_commits)
}

fn footer(history: &Entity<HistoryScreen>, cx: &mut VisualTestContext) -> Option<String> {
    history.read_with(cx, HistoryScreen::search_footer)
}

/// Lets the field rest: the engine's search starts and runs to its end.
fn rest(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(SEARCH_DEBOUNCE);
    cx.run_until_parked();
}

fn search(history: &Entity<HistoryScreen>, text: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| history.update(cx, |history, cx| history.search(text, cx)));
}

#[gpui::test]
fn ctrl_f_searches_the_loaded_rows_at_once_and_the_whole_history_once_the_field_rests(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with(fixture(), cx);
    let history = open(&app, cx);
    let all = git_log(&app, &["HEAD"]);
    let loaded = history.read_with(cx, HistoryScreen::loaded_commits);
    assert_eq!((all.len(), loaded.len()), (COMMITS, 500));
    let head = all[0];
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [head]
    );
    assert_eq!(footer(&history, cx), None);

    // Ctrl+F in the list moves the keyboard to the field; typing searches.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("fix");
    let everywhere = git_log(&app, &["-i", "-F", "--grep=fix", "HEAD"]);
    let in_memory: Vec<Oid> = everywhere
        .iter()
        .copied()
        .filter(|oid| loaded.contains(oid))
        .collect();
    assert!(in_memory.len() > 50 && in_memory.len() < everywhere.len());
    assert_eq!(
        shown(&history, cx),
        in_memory,
        "the loaded rows that match, at once"
    );
    assert_eq!(footer(&history, cx).as_deref(), Some("Searching…"));
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [in_memory[0]],
        "the first match is selected"
    );

    rest(cx);
    assert_eq!(
        shown(&history, cx),
        everywhere,
        "then every match of the history"
    );
    assert_eq!(
        footer(&history, cx),
        Some(format!("{} commits", everywhere.len()))
    );
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_commit),
        Some(everywhere[0]),
        "the detail follows the first match"
    );

    // Enter gives the keyboard back to the list, over the matches.
    cx.simulate_keystrokes("enter down");
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [everywhere[1]]
    );
    // A match the list never loaded can be selected like any other.
    let last = *everywhere.last().unwrap();
    assert!(!loaded.contains(&last));
    cx.update(|window, cx| {
        history.update(cx, |history, cx| history.select_commit(last, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::detail_commit),
        Some(last)
    );

    // Esc in the field clears the search and selects what was selected before it.
    cx.simulate_keystrokes("ctrl-f escape");
    cx.run_until_parked();
    assert_eq!(footer(&history, cx), None);
    assert_eq!(shown(&history, cx), loaded);
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [head]
    );
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(
        history.read_with(cx, HistoryScreen::selected_commits),
        [all[1]],
        "the keyboard is back in the list"
    );
}

#[gpui::test]
fn terms_memory_cannot_decide_wait_for_the_engine_and_match_git(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(fixture(), cx);
    let history = open(&app, cx);

    // A word that is only in message bodies: no loaded row can say yes.
    search(&history, "zebra", cx);
    cx.run_until_parked();
    assert_eq!(shown(&history, cx), Vec::<Oid>::new());
    assert_eq!(footer(&history, cx).as_deref(), Some("Searching…"));
    rest(cx);
    let zebra = git_log(&app, &["-i", "-F", "--grep=zebra", "HEAD"]);
    assert_eq!(zebra.len(), COMMITS / 7);
    assert_eq!(shown(&history, cx), zebra);

    // Authors are decided from memory, files by git, and both narrow each other.
    let cases: [(&str, &[&str]); 5] = [
        ("author:bob", &["-i", "-F", "--author=bob", "HEAD"]),
        (
            "author:bob refactor",
            &["-i", "-F", "--author=bob", "--grep=refactor", "HEAD"],
        ),
        ("path:docs", &["HEAD", "--", "docs"]),
        (
            "path:src/lexer.rs zebra",
            &["-i", "-F", "--grep=zebra", "HEAD", "--", "src/lexer.rs"],
        ),
        ("content:needle_4", &["-Sneedle_4", "HEAD"]),
    ];
    for (text, oracle) in cases {
        search(&history, text, cx);
        rest(cx);
        let expected = git_log(&app, oracle);
        assert!(!expected.is_empty(), "{text}");
        assert_eq!(shown(&history, cx), expected, "{text}");
        let count = match expected.len() {
            1 => "1 commit".to_owned(),
            n => format!("{n} commits"),
        };
        assert_eq!(footer(&history, cx), Some(count), "{text}");
    }
    // The search through file contents was a task in the task centre.
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    tasks.read_with(cx, |tasks, _| {
        let listed: Vec<(String, TaskState)> = tasks
            .tasks()
            .map(|task| (task.label.to_string(), task.state.clone()))
            .collect();
        assert_eq!(
            listed,
            [(
                "Searching file contents for “needle_4”".to_owned(),
                TaskState::Succeeded
            )]
        );
    });
}

#[gpui::test]
fn a_search_that_cannot_run_says_why_and_nothing_matching_says_so(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(fixture(), cx);
    let history = open(&app, cx);

    search(&history, "sha:nothex", cx);
    rest(cx);
    assert_eq!(history.read_with(cx, HistoryScreen::shown_rows), 0);
    assert_eq!(footer(&history, cx), None);
    assert!(cx.debug_bounds("history-search-footer").is_none());

    search(&history, "nosuchwordanywhere", cx);
    rest(cx);
    assert_eq!(history.read_with(cx, HistoryScreen::shown_rows), 0);
    assert_eq!(footer(&history, cx).as_deref(), Some("0 commits"));
    assert_eq!(history.read_with(cx, HistoryScreen::detail_commit), None);

    // A commit id's start finds that commit.
    let fifth = git_log(&app, &["HEAD"])[5];
    search(&history, &fifth.to_string()[..9], cx);
    rest(cx);
    assert_eq!(shown(&history, cx), [fifth]);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("history-search-footer").is_some());
}

/// The `git log` runs the app started, as the command log has them.
fn git_logs() -> Vec<String> {
    lycoris_git::command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.line.contains(" log --topo-order "))
        .map(|entry| entry.line)
        .collect()
}

#[gpui::test]
fn keystrokes_in_a_row_start_one_search_for_the_last_text(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(fixture(), cx);
    let history = open(&app, cx);
    cx.simulate_keystrokes("ctrl-f");
    // Eight keystrokes, each before the field has rested.
    for typed in [
        "path:s",
        "path:sr",
        "path:src",
        "path:src/",
        "path:src/l",
        "path:src/le",
        "path:src/lex",
        "path:src/lexer.rs",
    ] {
        search(&history, typed, cx);
        cx.executor()
            .advance_clock(SEARCH_DEBOUNCE.saturating_sub(Duration::from_millis(50)));
        cx.run_until_parked();
    }
    assert_eq!(git_logs(), Vec::<String>::new(), "nothing ran while typing");
    rest(cx);
    let runs = git_logs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].ends_with("-- src/lexer.rs"), "{runs:?}");
    assert_eq!(
        shown(&history, cx),
        git_log(&app, &["HEAD", "--", "src/lexer.rs"])
    );
}

#[gpui::test]
fn a_search_runs_again_over_the_history_when_the_refs_move(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(fixture(), cx);
    let history = open(&app, cx);
    search(&history, "\"the cache\" author:ann", cx);
    rest(cx);
    let before = git_log(
        &app,
        &["-i", "-F", "--grep=the cache", "--author=ann", "HEAD"],
    );
    assert_eq!(shown(&history, cx), before);

    app.repo().write("src/cache.rs", "new");
    app.repo().git(&["add", "-A"]);
    app.repo().git(&[
        "commit",
        "-q",
        "-m",
        "Warm the cache",
        "--author",
        "Ann Lee <ann@example.invalid>",
    ]);
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();
    rest(cx);
    let after = git_log(
        &app,
        &["-i", "-F", "--grep=the cache", "--author=ann", "HEAD"],
    );
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(shown(&history, cx), after);
}

/// With 10,000 rows loaded, a keystroke in the search field judges no row on the
/// UI thread (the matches arrive from the background) and costs it less than a frame.
#[gpui::test]
fn a_keystroke_over_ten_thousand_loaded_rows_costs_the_ui_thread_less_than_a_frame(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with(large_repository(10_000), cx);
    let root: Oid = app
        .repo()
        .git(&["rev-list", "--max-parents=0", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    // Showing the root reads every page.
    cx.dispatch_action(ShowCommit { oid: root });
    cx.run_until_parked();
    let history = open(&app, cx);
    assert_eq!(history.read_with(cx, HistoryScreen::shown_rows), 10_000);

    let mut took = Vec::new();
    for text in [
        "c",
        "co",
        "com",
        "comm",
        "commi",
        "commit",
        "commit 1",
        "commit 12",
    ] {
        let begun = Instant::now();
        search(&history, text, cx);
        took.push(begun.elapsed());
        assert_eq!(
            history.read_with(cx, HistoryScreen::shown_rows),
            0,
            "{text}: no row is judged in the keystroke's own turn"
        );
        cx.run_until_parked();
        assert!(
            history.read_with(cx, HistoryScreen::shown_rows) > 0,
            "{text}"
        );
    }
    let expected = app
        .repo()
        .git(&[
            "log",
            "--format=%H",
            "-i",
            "-F",
            "--all-match",
            "--grep=commit",
            "--grep=12",
        ])
        .lines()
        .count();
    assert_eq!(history.read_with(cx, HistoryScreen::shown_rows), expected);
    took.sort();
    let (median, slowest) = (took[took.len() / 2], took[took.len() - 1]);
    eprintln!("search keystrokes over 10k rows: median {median:?}, slowest {slowest:?}");
    assert!(
        median <= Duration::from_micros(8_300),
        "keystrokes: median {median:?}, slowest {slowest:?}"
    );
}
