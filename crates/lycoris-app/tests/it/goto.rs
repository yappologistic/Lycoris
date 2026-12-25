//! Go to anything (Ctrl+P): grouped results, revisions git resolves, pasted GitHub links,
//! Enter and Tab on each kind of row, and the speed of matching on a 100k-file index.
//! Keys are pressed, never dispatched; git is the oracle for what a row did.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::{Entity, SharedString, TestAppContext, VisualTestContext};
use lycoris_app::palette::Mode;
use lycoris_app::{Palette, Screen, Shell};

use crate::support::TestApp;

/// A repository with a GitHub remote, two branches, a tag and a few files.
const SCRIPT: &str = "write README.md hello
     write src/feature_flags.rs flags
     commit First commit
     tag v1.0
     branch feature-login
     write docs/guide.md guide
     commit Second commit
     write src/main.rs main
     commit Third commit
     git remote add origin https://github.com/octo/demo.git";

fn palette(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Entity<Palette> {
    shell.read_with(cx, |shell, _| {
        shell.palette().cloned().expect("the palette is open")
    })
}

fn titles(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<SharedString> {
    let palette = palette(shell, cx);
    palette.read_with(cx, Palette::titles)
}

fn groups(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<&'static str> {
    let palette = palette(shell, cx);
    palette.read_with(cx, |palette, _| palette.groups())
}

/// Opens go to anything and waits for the index paths.
fn open_goto(shell: &Entity<Shell>, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-p");
    cx.run_until_parked();
    let palette = palette(shell, cx);
    assert_eq!(
        palette.read_with(cx, |palette, _| palette.mode()),
        Mode::GoTo
    );
    assert!(palette.read_with(cx, |palette, _| palette.files_loaded()));
}

/// The files of a large repository arrive a moment after the palette opened. They must not
/// take the highlight back to the first row from the one the user went to.
#[gpui::test]
fn the_highlight_stays_on_its_row_when_the_files_arrive(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    // Pressed inside updates, so nothing in the background runs in between.
    for key in ["ctrl-p", "down", "down"] {
        let key = gpui::Keystroke::parse(key).unwrap();
        cx.update(|window, cx| window.dispatch_keystroke(key, cx));
    }
    let palette = palette(&app.shell, cx);
    let highlighted = |cx: &mut VisualTestContext| {
        palette.read_with(cx, |palette, cx| {
            palette.titles(cx).get(palette.selected()).cloned()
        })
    };
    assert!(!palette.read_with(cx, |palette, _| palette.files_loaded()));
    assert_eq!(palette.read_with(cx, |palette, _| palette.selected()), 2);
    let chosen = highlighted(cx);
    cx.run_until_parked();
    assert!(palette.read_with(cx, |palette, _| palette.files_loaded()));
    assert_eq!(highlighted(cx), chosen);
}

#[gpui::test]
fn results_are_grouped_by_kind(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);

    cx.simulate_input("feat");
    assert_eq!(groups(&app.shell, cx), ["Branches", "Files"]);
    assert_eq!(
        titles(&app.shell, cx),
        ["feature-login", "src/feature_flags.rs"]
    );

    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input("v1");
    assert_eq!(groups(&app.shell, cx), ["Tags"]);
    assert_eq!(titles(&app.shell, cx), ["v1.0"]);
}

/// A repository with an alias is listed under the alias, and typing the alias or
/// the folder name finds it.
#[gpui::test]
fn a_repository_is_listed_by_its_alias_and_found_by_either_name(cx: &mut TestAppContext) {
    const ALIAS: &str = "Paperwork";
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    let model = crate::support::active_model(cx).expect("the repository is open");
    let (id, folder) = model.read_with(cx, |model, _| (model.id, model.name().clone()));
    assert_ne!(folder.as_ref(), ALIAS);
    cx.update(|_, cx| {
        let workspace = lycoris_app::AppState::global(cx).workspace.clone();
        workspace
            .update(cx, |workspace, cx| workspace.set_alias(id, ALIAS, cx))
            .detach();
    });
    cx.run_until_parked();
    open_goto(&app.shell, cx);

    // Repositories lead the mixed results, so the first row is the repository's.
    let first = |cx: &mut VisualTestContext| {
        (
            groups(&app.shell, cx).first().copied(),
            titles(&app.shell, cx).first().cloned(),
        )
    };
    cx.simulate_input("paperw");
    assert_eq!(
        first(cx),
        (Some("Repositories"), Some(ALIAS.into())),
        "found by its alias"
    );

    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input(&folder);
    assert_eq!(
        first(cx),
        (Some("Repositories"), Some(ALIAS.into())),
        "found by its folder name `{folder}`, and still listed under the alias"
    );
}

#[gpui::test]
fn revisions_resolve_through_git(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);

    cx.simulate_input("HEAD~2");
    assert_eq!(groups(&app.shell, cx).first(), Some(&"Commits"));
    assert_eq!(
        titles(&app.shell, cx).first().map(SharedString::as_ref),
        Some("First commit")
    );

    // An id prefix, as git abbreviates it.
    let second = app.repo().rev_parse("HEAD~1");
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input(&second[..8]);
    assert_eq!(
        titles(&app.shell, cx).first().map(SharedString::as_ref),
        Some("Second commit")
    );
}

#[gpui::test]
fn pasted_github_links_resolve_to_their_item(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    let first = app.repo().rev_parse("v1.0");
    let cases = [
        (
            "https://github.com/octo/demo/tree/feature-login".to_owned(),
            "Branches",
            "feature-login",
        ),
        (
            format!("https://github.com/octo/demo/commit/{first}"),
            "Commits",
            "First commit",
        ),
        (
            "https://github.com/octo/demo/blob/main/docs/guide.md#L3".to_owned(),
            "Files",
            "docs/guide.md",
        ),
        (
            "https://github.com/octo/demo/pull/7".to_owned(),
            "Pull requests",
            "Pull request #7",
        ),
    ];
    open_goto(&app.shell, cx);
    for (link, group, title) in cases {
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input(&link);
        assert_eq!(groups(&app.shell, cx), [group], "{link}");
        assert_eq!(titles(&app.shell, cx), [title], "{link}");
    }

    // Another repository's link finds nothing.
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input("https://github.com/someone/else/pull/7");
    assert_eq!(titles(&app.shell, cx), Vec::<SharedString>::new());
}

#[gpui::test]
fn enter_on_a_branch_switches_to_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);
    cx.simulate_input("login");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.palette().is_none())
    );
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "feature-login"
    );
}

#[gpui::test]
fn enter_on_a_commit_shows_it_in_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);
    cx.simulate_input("HEAD~1");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::History
    );
}

#[gpui::test]
fn enter_on_a_pull_request_link_opens_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);
    cx.simulate_input("https://github.com/octo/demo/pull/7");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octo/demo/pull/7")
    );
}

#[gpui::test]
fn tab_lists_the_other_actions_of_each_kind(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);
    let cases: [(&str, &[&str]); 3] = [
        (
            "guide",
            &[
                "Open in editor",
                "Open with default app",
                "Show in file manager",
                "Copy path",
            ],
        ),
        ("v1.0", &["Check out tag", "Show commit", "Copy tag name"]),
        (
            "HEAD~1",
            &[
                "Show in History",
                "Check out commit",
                "Create branch here…",
                "Copy SHA",
            ],
        ),
    ];
    for (query, actions) in cases {
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input(query);
        cx.simulate_keystrokes("tab");
        assert_eq!(titles(&app.shell, cx), actions, "{query}");
        // Escape goes back to the results before it closes.
        cx.simulate_keystrokes("escape");
        let shows = palette(&app.shell, cx).read_with(cx, |palette, _| palette.shows_secondary());
        assert!(!shows);
    }
    cx.simulate_keystrokes("escape");
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.palette().is_none())
    );
}

#[gpui::test]
fn ctrl_p_and_ctrl_k_switch_the_open_palette(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    open_goto(&app.shell, cx);
    cx.simulate_keystrokes("ctrl-k");
    assert_eq!(
        palette(&app.shell, cx).read_with(cx, |palette, _| palette.mode()),
        Mode::Commands
    );
    cx.simulate_keystrokes("ctrl-k");
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.palette().is_none())
    );
}

/// How many paths the speed fixture's index holds.
const FILES: usize = 100_000;
/// The longest one keystroke may take to show its results.
const KEYSTROKE_BUDGET: Duration = Duration::from_millis(50);
/// How many times the speed test types its query. Each keystroke is judged by its median
/// time, so a moment of load on a busy machine doesn't fail the test, while a matcher that
/// is slow every time still does.
const ROUNDS: usize = 5;

/// A repository whose index lists [`FILES`] empty files, marked skip-worktree so no file
/// exists on disk and status stays quick.
fn hundred_thousand_files() -> lycoris_testkit::TestRepo {
    let repo = lycoris_testkit::TestRepo::script("write README.md hello\ncommit First commit");
    let blob = repo.git_with_stdin(&["hash-object", "-w", "--stdin"], b"");
    let blob = blob.trim();
    let paths: Vec<String> = (0..FILES)
        .map(|i| format!("src/module_{:03}/component_{i:06}.rs", i / 1000))
        .collect();
    let info: String = paths.iter().fold(String::new(), |mut info, path| {
        let _ = writeln!(info, "100644 {blob}\t{path}");
        info
    });
    repo.git_with_stdin(&["update-index", "--index-info"], info.as_bytes());
    let mut list = paths.join("\n");
    list.push('\n');
    repo.git_with_stdin(
        &["update-index", "--skip-worktree", "--stdin"],
        list.as_bytes(),
    );
    repo.git(&["commit", "-qm", "Many files"]);
    repo
}

#[gpui::test]
fn each_keystroke_matches_100k_files_within_50_ms(cx: &mut TestAppContext) {
    const QUERY: [&str; 8] = ["c", "o", "m", "p", "0", "4", "2", "1"];
    let (app, cx) = TestApp::with(hundred_thousand_files(), cx);

    // times[k]: how long keystroke k took in each round.
    let mut times = vec![Vec::with_capacity(ROUNDS); QUERY.len()];
    for round in 0..ROUNDS {
        open_goto(&app.shell, cx);
        for (key, samples) in QUERY.iter().zip(&mut times) {
            let start = Instant::now();
            cx.simulate_input(key);
            let palette = palette(&app.shell, cx);
            assert!(!palette.read_with(cx, |palette, _| palette.is_searching()));
            samples.push(start.elapsed());
        }
        if round + 1 < ROUNDS {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }
    let medians: Vec<Duration> = times
        .iter_mut()
        .map(|samples| {
            samples.sort();
            samples[samples.len() / 2]
        })
        .collect();
    assert!(
        medians.iter().all(|median| *median <= KEYSTROKE_BUDGET),
        "median per keystroke {medians:?} (every round: {times:?})"
    );
    let shown = titles(&app.shell, cx);
    assert_eq!(shown.len(), 8, "the file rows are capped: {shown:?}");
    assert!(
        shown
            .iter()
            .all(|path| path.contains("component_") && path.contains('4')),
        "{shown:?}"
    );
}

#[gpui::test]
fn a_newer_query_replaces_the_older(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(hundred_thousand_files(), cx);
    open_goto(&app.shell, cx);
    let palette = palette(&app.shell, cx);

    // Two queries without letting the first finish: only the second's results arrive.
    cx.update(|window, cx| {
        palette.update(cx, |palette, cx| {
            palette.set_query("component_000001", window, cx);
            assert!(palette.is_searching());
            palette.set_query("component_099999", window, cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        titles(&app.shell, cx),
        ["src/module_099/component_099999.rs"]
    );
}

/// Go to anything lists the active repository's branches. When another repository becomes
/// active while it is open (an `open` from the command line), the list closes: Enter must not
/// run the first repository's row in the second one.
#[gpui::test]
fn a_row_listed_for_one_repository_never_runs_in_another(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    let active = |cx: &mut VisualTestContext| {
        crate::support::active_model(cx)
            .expect("a repository is open")
            .read_with(cx, |model, _| model.id)
    };
    let first = active(cx);
    let other =
        lycoris_testkit::TestRepo::script("write c.txt three\ncommit first\nbranch feature-login");
    let workspace = crate::support::app_state(cx, |state, _| state.workspace.clone());
    workspace
        .update(cx, |workspace, cx| {
            workspace.add(other.path().to_owned(), cx)
        })
        .detach();
    cx.run_until_parked();
    let second = active(cx);
    assert_ne!(first, second);
    workspace.update(cx, |workspace, cx| workspace.activate(first, cx));
    cx.run_until_parked();

    open_goto(&app.shell, cx);
    cx.simulate_input("login");
    cx.run_until_parked();
    assert!(
        titles(&app.shell, cx)
            .iter()
            .any(|title| title.as_ref() == "feature-login")
    );
    workspace.update(cx, |workspace, cx| workspace.activate(second, cx));
    cx.run_until_parked();
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.palette().is_none())
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    for repo in [&other, app.repo()] {
        assert_ne!(
            repo.git(&["branch", "--show-current"]).trim(),
            "feature-login"
        );
    }
}
