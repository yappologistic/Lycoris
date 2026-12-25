//! The Code screen over real repositories (and the `browse::OpenCode`
//! action other parts of the app open files with). git is the oracle: the tree's rows are
//! `git ls-tree` of the shown commit, a file's size and line count are `git cat-file`'s and
//! `git show`'s, a named revision is `git rev-parse`'s commit.
//!
//! "Go to file" and the revision picker are driven by their keys; the code search equals
//! `git grep` at the commit; the README is the clone's; the About column and the Releases
//! screen read replayed GitHub answers in the shapes of lycoris-github's
//! `about_repository.json`, `about_contributors.json`, `contents_readme.json` and
//! `releases_list.json`, which carry their docs sources.
//!
//! The speed guards:
//! - the tree reads one directory level per folder opened, never the whole tree;
//! - a commit's files are listed once for "Go to file", however often it opens;
//! - typing starts one search, after the text rests, and a changed query stops the running
//!   search at once;
//! - the README is drawn from the clone with no request, and does not wait for GitHub;
//! - About and contributors are asked once per repository per run; the Releases screen
//!   asks nothing while hidden.

use std::fmt::Write as _;

use bstr::{BString, ByteSlice as _};
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use lycoris_app::Screen;
use lycoris_app::browse::actions::{
    BrowseCommit, Collapse, Expand, GoToFile, Open, PickRevision, SearchCode, SelectNext,
    SelectPrevious, ShowOverview, TogglePreview, ToggleRegex,
};
use lycoris_app::browse::pick::SHOWN;
use lycoris_app::browse::search::{DEBOUNCE, RESULT_LIMIT};
use lycoris_app::browse::{
    Bar, CodePicker, FileContent, OpenCode, PickKind, ReadmeState, SearchState,
};
use lycoris_app::code::{CodeScreen, Revision};
use lycoris_app::history::HistoryScreen;
use lycoris_app::media_loads;
use lycoris_app::releases::ReleasesScreen;
use lycoris_git::Oid;
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::actions::runs_on_main;
use crate::blame::{dialog, settle};
use crate::pull_requests::{ORIGIN, exchange, get, graphql};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, notices};

/// Two releases of a small project: folders three levels deep, a file changed between the
/// tags, a file only the first tag has, and a GitHub remote nothing was pushed to.
const PROJECT: &str = r"printf README.md #\x20Demo\n\nHello.\n
printf Cargo.toml [package]\nname\x20=\x20\x22demo\x22\n
printf src/lib.rs pub\x20mod\x20a;\n//\x20two\n//\x20three\n//\x20four\n
printf src/a/mod.rs pub\x20mod\x20deep;\n
printf src/a/deep/leaf.rs //\x20leaf\n
printf docs/guide.md guide\n
printf old.txt gone\x20later\n
commit first
git tag v1
rm old.txt
printf src/lib.rs pub\x20mod\x20a;\n//\x20two\n//\x20three\n//\x20four\n//\x20five\n//\x20six\n
printf zeta.txt last\n
commit second
git tag v2
printf src/new.rs //\x20new\n
commit third
git remote add origin https://github.com/octo/demo.git";

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().expect("an object id")
}

fn code(app: &TestApp, cx: &mut VisualTestContext) -> Entity<CodeScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Code))
        .and_then(|view| view.downcast::<CodeScreen>().ok())
        .expect("the Code screen was built")
}

fn screen_shown(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

/// Dispatches [`OpenCode`] for the fixture repository and waits for the screen to settle.
fn open(
    app: &TestApp,
    rev: Option<&str>,
    path: &str,
    line: Option<u32>,
    cx: &mut VisualTestContext,
) -> Entity<CodeScreen> {
    cx.dispatch_action(OpenCode {
        repo_path: app.repo().path().to_owned(),
        rev: rev.map(str::to_owned),
        path: BString::from(path),
        line,
    });
    settle(cx);
    code(app, cx)
}

/// What `git ls-tree <rev> <dir>/` lists, as the tree orders a level: folders first, each
/// group in git's order.
fn ls_tree(app: &TestApp, rev: &str, dir: &str) -> Vec<String> {
    let spec = if dir.is_empty() {
        rev.to_owned()
    } else {
        format!("{rev}:{dir}")
    };
    let out = app.repo().git(&["ls-tree", &spec]);
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for line in out.lines() {
        let (facts, name) = line.split_once('\t').expect("ls-tree prints a tab");
        let path = if dir.is_empty() {
            name.to_owned()
        } else {
            format!("{dir}/{name}")
        };
        if facts.contains(" tree ") {
            folders.push(path);
        } else {
            files.push(path);
        }
    }
    folders.extend(files);
    folders
}

fn rows(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Vec<(String, usize)> {
    screen.read_with(cx, |screen, _| {
        screen
            .tree_rows()
            .into_iter()
            .map(|(path, depth)| (path.to_str_lossy().into_owned(), depth))
            .collect()
    })
}

fn open_file(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Option<String> {
    screen.read_with(cx, |screen, _| {
        screen
            .open_file()
            .map(|path| path.to_str_lossy().into_owned())
    })
}

fn content(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> FileContent {
    screen.read_with(cx, |screen, cx| screen.viewer().read(cx).content().clone())
}

fn cursor(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Option<usize> {
    screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).code().read(cx).cursor_line()
    })
}

fn line_count(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> usize {
    screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).code().read(cx).line_count()
    })
}

fn warnings(cx: &mut VisualTestContext) -> Vec<String> {
    let center = notices(cx);
    center.read_with(cx, |center, _| {
        center
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect()
    })
}

#[gpui::test]
fn open_code_shows_the_file_at_the_named_revision_and_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, Some("v1"), "src/lib.rs", Some(3), cx);

    assert_eq!(screen_shown(&app, cx), Screen::Code);
    screen.read_with(cx, |screen, cx| {
        assert_eq!(screen.revision(), &Revision::Named("v1".into()));
        assert_eq!(screen.commit(), Some(oid(&app, "v1^{commit}")));
        assert_eq!(screen.revision_label(cx).as_ref(), "v1");
        assert_eq!(screen.viewer().read(cx).commit(), Some(oid(&app, "v1")));
    });
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert_eq!(content(&screen, cx), FileContent::Text);
    // The file as it was at the tag: four lines there, six at HEAD.
    let at_tag = app.repo().git(&["show", "v1:src/lib.rs"]);
    assert_eq!(line_count(&screen, cx), at_tag.lines().count());
    assert_eq!(line_count(&screen, cx), 4);
    let size: u64 = app
        .repo()
        .git(&["cat-file", "-s", "v1:src/lib.rs"])
        .trim()
        .parse()
        .expect("a size");
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.viewer().read(cx).size()),
        Some(size)
    );
    assert_eq!(cursor(&screen, cx), Some(2), "line 3, zero-based");
    // The file is shown in the tree: its folder is open and the row is selected.
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.selected().map(ToOwned::to_owned)),
        Some(BString::from("src/lib.rs"))
    );
    assert!(rows(&screen, cx).contains(&("src/lib.rs".to_owned(), 1)));
}

#[gpui::test]
fn open_code_takes_any_revision_git_resolves_and_keeps_it_as_head_moves(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let first = oid(&app, "HEAD~2");

    // A full commit id; the file exists only there.
    let screen = open(&app, Some(&first.to_string()), "old.txt", None, cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(first)
    );
    assert_eq!(open_file(&screen, cx).as_deref(), Some("old.txt"));
    assert_eq!(content(&screen, cx), FileContent::Text);

    // An expression.
    let screen = open(&app, Some("HEAD~1"), "zeta.txt", None, cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(oid(&app, "v2"))
    );

    // A new commit moves HEAD; the named revision stays where it was resolved.
    app.repo().git(&["commit", "--allow-empty", "-m", "fourth"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(oid(&app, "v2"))
    );
}

#[gpui::test]
fn open_code_without_a_revision_follows_head(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "src/lib.rs", Some(6), cx);
    screen.read_with(cx, |screen, cx| {
        assert_eq!(screen.revision(), &Revision::Head);
        assert_eq!(screen.commit(), Some(oid(&app, "HEAD")));
        assert_eq!(screen.revision_label(cx).as_ref(), "main");
    });
    assert_eq!(line_count(&screen, cx), 6);
    assert_eq!(cursor(&screen, cx), Some(5));

    // HEAD moves: the screen follows, and the open file is read at the new commit.
    app.repo().write("src/lib.rs", "one line\n");
    app.repo().git(&["commit", "-am", "shorter"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(oid(&app, "HEAD"))
    );
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert_eq!(line_count(&screen, cx), 1);
}

#[gpui::test]
fn open_code_with_an_empty_path_shows_the_overview_and_a_folder_opens_in_the_tree(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, Some("v2"), "", None, cx);
    assert_eq!(open_file(&screen, cx), None);
    assert_eq!(
        rows(&screen, cx),
        ls_tree(&app, "v2", "")
            .into_iter()
            .map(|path| (path, 0))
            .collect::<Vec<_>>()
    );

    let screen = open(&app, Some("v2"), "src/a", None, cx);
    assert_eq!(open_file(&screen, cx), None, "a folder is not a file");
    let shown = rows(&screen, cx);
    for path in ls_tree(&app, "v2", "src/a") {
        assert!(shown.contains(&(path.clone(), 2)), "{path} in {shown:?}");
    }
}

#[gpui::test]
fn open_code_for_something_the_commit_lacks_says_so_and_keeps_what_was_shown(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, Some("v1"), "README.md", None, cx);
    assert_eq!(open_file(&screen, cx).as_deref(), Some("README.md"));

    // zeta.txt arrived in v2.
    open(&app, Some("v1"), "zeta.txt", None, cx);
    assert_eq!(open_file(&screen, cx).as_deref(), Some("README.md"));
    let said = warnings(cx);
    assert!(
        said.iter().any(|title| title.contains("zeta.txt")),
        "{said:?}"
    );

    open(&app, Some("no-such-rev"), "README.md", None, cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(oid(&app, "v1"))
    );
    let said = warnings(cx);
    assert!(
        said.iter().any(|title| title.contains("no-such-rev")),
        "{said:?}"
    );
}

#[gpui::test]
fn the_tree_matches_ls_tree_and_reads_one_level_per_folder_opened(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    for rev in ["HEAD", "v1"] {
        let screen = open(&app, Some(rev), "", None, cx);
        let before = screen.read_with(cx, |screen, _| screen.levels_read());
        let root: Vec<(String, usize)> = ls_tree(&app, rev, "")
            .into_iter()
            .map(|path| (path, 0))
            .collect();
        assert_eq!(rows(&screen, cx), root, "the root of {rev}");

        // Up to the first row (`docs`; the selection outlives a change of revision), down
        // to `src`; Right opens it: one more level read, and only it.
        screen.update_in(cx, |screen, window, cx| {
            screen.tree_focus().focus(window, cx);
        });
        for _ in 0..root.len() {
            cx.dispatch_action(SelectPrevious);
        }
        cx.dispatch_action(SelectNext);
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.selected().map(ToString::to_string)),
            Some("src".to_owned())
        );
        cx.dispatch_action(Expand);
        settle(cx);
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.levels_read()),
            before + 1
        );
        let mut expected = Vec::new();
        for (path, depth) in &root {
            expected.push((path.clone(), *depth));
            if path == "src" {
                expected.extend(ls_tree(&app, rev, "src").into_iter().map(|path| (path, 1)));
            }
        }
        assert_eq!(rows(&screen, cx), expected, "src opened at {rev}");

        // Closing and opening it again shows what is held: nothing is read twice.
        cx.dispatch_action(Collapse);
        settle(cx);
        assert_eq!(rows(&screen, cx), root);
        cx.dispatch_action(Open);
        settle(cx);
        assert_eq!(rows(&screen, cx), expected);
        assert_eq!(
            screen.read_with(cx, |screen, _| screen.levels_read()),
            before + 1
        );
        // Closed, so the next revision starts from its root.
        cx.dispatch_action(Collapse);
        settle(cx);
    }

    // A folder left open stays open when the revision changes: the root and that folder
    // are read at the new commit, one level each, and nothing below them.
    let screen = code(&app, cx);
    cx.dispatch_action(Expand);
    settle(cx);
    let before = screen.read_with(cx, |screen, _| screen.levels_read());
    open(&app, Some("v2"), "", None, cx);
    let mut expected = Vec::new();
    for path in ls_tree(&app, "v2", "") {
        let is_src = path == "src";
        expected.push((path, 0));
        if is_src {
            expected.extend(ls_tree(&app, "v2", "src").into_iter().map(|path| (path, 1)));
        }
    }
    assert_eq!(rows(&screen, cx), expected, "src stays open at v2");
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.levels_read()),
        before + 2
    );
}

#[gpui::test]
fn opening_a_deep_file_reads_only_the_levels_above_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "src/a/deep/leaf.rs", None, cx);
    assert_eq!(
        open_file(&screen, cx).as_deref(),
        Some("src/a/deep/leaf.rs")
    );
    // The root, src, src/a and src/a/deep: four levels; docs was never read.
    assert_eq!(screen.read_with(cx, |screen, _| screen.levels_read()), 4);
    let shown = rows(&screen, cx);
    assert!(shown.contains(&("src/a/deep/leaf.rs".to_owned(), 3)));
    assert!(!shown.iter().any(|(path, _)| path == "docs/guide.md"));
}

#[gpui::test]
fn history_browses_the_files_of_the_selected_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let first = oid(&app, "v1");
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::History, window, cx);
    });
    settle(cx);
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen was built");
    history.update_in(cx, |history, window, cx| {
        history.select_commit(first, window, cx);
    });
    settle(cx);

    cx.dispatch_action(BrowseCommit);
    settle(cx);

    assert_eq!(screen_shown(&app, cx), Screen::Code);
    let screen = code(&app, cx);
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.commit(), Some(first));
        assert_eq!(
            screen.revision(),
            &Revision::Named(first.to_string().into())
        );
    });
    // The tree is that commit's: old.txt is there, zeta.txt is not yet.
    assert_eq!(
        rows(&screen, cx),
        ls_tree(&app, "v1", "")
            .into_iter()
            .map(|path| (path, 0))
            .collect::<Vec<_>>()
    );
}

#[gpui::test]
fn the_permalink_names_the_full_commit_id_and_the_cursor_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, Some("v1"), "src/lib.rs", Some(2), cx);
    let link = screen.read_with(cx, |screen, cx| screen.viewer().read(cx).permalink(cx));
    assert_eq!(
        link,
        Some(format!(
            "https://github.com/octo/demo/blob/{}/src/lib.rs#L2",
            oid(&app, "v1")
        ))
    );
}

// ---- "Go to file" and the revision picker ----

fn picker(app: &TestApp, cx: &mut VisualTestContext) -> Entity<CodePicker> {
    dialog::<CodePicker>(app, cx).expect("the picker is open")
}

fn listed(picker: &Entity<CodePicker>, cx: &mut VisualTestContext) -> Vec<String> {
    picker.read_with(cx, |picker, _| {
        picker
            .listed()
            .iter()
            .map(|name| name.to_str_lossy().into_owned())
            .collect()
    })
}

#[gpui::test]
fn go_to_file_lists_the_commits_files_once_and_opens_the_pick(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "", None, cx);

    cx.dispatch_action(GoToFile);
    settle(cx);
    let pick = picker(&app, cx);
    assert_eq!(
        pick.read_with(cx, |picker, _| picker.kind()),
        PickKind::File
    );
    // Before anything is typed: the commit's files in git's order.
    let all: Vec<String> = app
        .repo()
        .git(&["ls-tree", "-r", "--name-only", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        listed(&pick, cx),
        all.iter().take(SHOWN).cloned().collect::<Vec<_>>()
    );

    cx.simulate_input("leaf");
    settle(cx);
    assert_eq!(listed(&pick, cx), ["src/a/deep/leaf.rs"]);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(
        dialog::<CodePicker>(&app, cx).is_none(),
        "the pick closes the dialog"
    );
    assert_eq!(
        open_file(&screen, cx).as_deref(),
        Some("src/a/deep/leaf.rs")
    );
    assert!(rows(&screen, cx).contains(&("src/a/deep/leaf.rs".to_owned(), 3)));

    // Down moves the highlight; the second match opens.
    cx.dispatch_action(GoToFile);
    settle(cx);
    cx.simulate_input("lib");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.file_listings()),
        1,
        "the second opening used the list of the first"
    );

    // Another commit has other files: listed again, once.
    open(&app, Some("v1"), "", None, cx);
    cx.dispatch_action(GoToFile);
    settle(cx);
    cx.simulate_input("old");
    settle(cx);
    assert_eq!(listed(&picker(&app, cx), cx), ["old.txt"]);
    assert_eq!(screen.read_with(cx, |screen, _| screen.file_listings()), 2);
}

/// Enter right behind the typed name, before its matches are ranked (a fast typist, or a
/// pasted path), opens the file the name matches, not the row the list had before.
#[gpui::test]
fn go_to_file_typed_and_confirmed_at_once_opens_the_typed_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "", None, cx);
    cx.dispatch_action(GoToFile);
    settle(cx);
    assert_ne!(
        listed(&picker(&app, cx), cx).first().map(String::as_str),
        Some("src/a/deep/leaf.rs"),
        "before typing, the highlighted first row is another file"
    );

    // One burst: every key is handled before any background work runs.
    cx.simulate_keystrokes("l e a f enter");
    settle(cx);
    assert!(
        dialog::<CodePicker>(&app, cx).is_none(),
        "the pick closes the dialog"
    );
    assert_eq!(
        open_file(&screen, cx).as_deref(),
        Some("src/a/deep/leaf.rs")
    );
}

#[gpui::test]
fn the_revision_picker_lists_head_branches_and_tags_and_takes_a_typed_revision(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    app.repo().git(&["branch", "topic", "v1"]);
    cx.dispatch_action(lycoris_app::Refresh);
    let screen = open(&app, None, "src/lib.rs", None, cx);

    cx.dispatch_action(PickRevision);
    settle(cx);
    let pick = picker(&app, cx);
    assert_eq!(
        pick.read_with(cx, |picker, _| picker.kind()),
        PickKind::Revision
    );
    assert_eq!(listed(&pick, cx), ["HEAD", "main", "topic", "v1", "v2"]);

    // A branch: the open file is shown as it is there (four lines at v1, six at HEAD).
    cx.simulate_input("topic");
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.revision(), &Revision::Named("topic".into()));
        assert_eq!(screen.commit(), Some(oid(&app, "v1")));
    });
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert_eq!(line_count(&screen, cx), 4);

    // Text that names no branch or tag is offered as it stands: any revision git resolves.
    cx.dispatch_action(PickRevision);
    settle(cx);
    cx.simulate_input("main~1");
    settle(cx);
    let pick = picker(&app, cx);
    assert_eq!(listed(&pick, cx), Vec::<String>::new());
    assert_eq!(
        pick.read_with(cx, |picker, _| picker.typed().map(str::to_owned)),
        Some("main~1".to_owned())
    );
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.commit()),
        Some(oid(&app, "v2"))
    );

    // "HEAD" follows the branch again.
    cx.dispatch_action(PickRevision);
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.revision(), &Revision::Head);
        assert_eq!(screen.commit(), Some(oid(&app, "HEAD")));
    });
}

// ---- Code search ----

/// `(path, line)` of every line `git grep` finds at `rev`.
fn git_grep(app: &TestApp, rev: &str, flags: &[&str], pattern: &str) -> Vec<(String, u32)> {
    let mut args = vec!["grep", "-n", "-I"];
    args.extend_from_slice(flags);
    args.extend_from_slice(&["-e", pattern, rev]);
    let prefix = format!("{rev}:");
    app.repo()
        .git(&args)
        .lines()
        .map(|line| {
            let line = line
                .strip_prefix(&prefix)
                .expect("the revision heads a line");
            let mut parts = line.splitn(3, ':');
            let path = parts.next().expect("a path").to_owned();
            let number = parts.next().expect("a line").parse().expect("a number");
            (path, number)
        })
        .collect()
}

fn results(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Vec<(String, u32)> {
    screen.read_with(cx, |screen, cx| {
        screen
            .search()
            .read(cx)
            .results()
            .iter()
            .map(|found| (found.path.to_str_lossy().into_owned(), found.line))
            .collect()
    })
}

fn search_state(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> SearchState {
    screen.read_with(cx, |screen, cx| screen.search().read(cx).state().clone())
}

/// Types `text` into the focused field, lets it rest, and waits for the search.
fn search_for(text: &str, cx: &mut VisualTestContext) {
    cx.simulate_input(text);
    cx.executor().advance_clock(DEBOUNCE);
    settle(cx);
}

/// Enter right after typing: the results listed still belong to the text before, so none of
/// them is opened. The search starts at once instead of waiting for the text to rest.
#[gpui::test]
fn enter_before_the_query_rested_searches_and_opens_no_older_result(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "", None, cx);
    cx.dispatch_action(SearchCode);
    settle(cx);
    search_for("// t", cx);
    assert_ne!(results(&screen, cx), []);

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("nothing says this");
    cx.dispatch_action(lycoris_ui::text_actions::Confirm);
    settle(cx);
    assert!(
        screen.read_with(cx, |screen, _| screen.is_searching()),
        "no file was opened"
    );
    assert_eq!(open_file(&screen, cx), None);
    assert_eq!(results(&screen, cx), []);
    assert_eq!(search_state(&screen, cx), SearchState::Done);
}

#[gpui::test]
fn code_search_equals_git_grep_at_the_commit_and_enter_opens_the_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "", None, cx);

    cx.dispatch_action(SearchCode);
    settle(cx);
    assert!(screen.read_with(cx, |screen, _| screen.is_searching()));
    assert_eq!(search_state(&screen, cx), SearchState::Idle);

    // Plain text, letter case ignored.
    search_for("// T", cx);
    assert_eq!(search_state(&screen, cx), SearchState::Done);
    assert_eq!(
        results(&screen, cx),
        git_grep(&app, "HEAD", &["-i", "-F"], "// T"),
        "`// two` and `// three`, whatever the case of the query"
    );
    cx.simulate_keystrokes("ctrl-a");
    search_for("//", cx);
    let expected = git_grep(&app, "HEAD", &["-i", "-F"], "//");
    assert!(expected.len() >= 3, "{expected:?}");
    assert_eq!(results(&screen, cx), expected);
    let files: std::collections::BTreeSet<&String> =
        expected.iter().map(|(path, _)| path).collect();
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.search().read(cx).file_count()),
        files.len()
    );

    // Down, Down, Enter: the second result's file at its line.
    cx.simulate_keystrokes("down down enter");
    settle(cx);
    let (path, line) = expected[1].clone();
    assert!(!screen.read_with(cx, |screen, _| screen.is_searching()));
    assert_eq!(open_file(&screen, cx), Some(path));
    assert_eq!(
        cursor(&screen, cx),
        Some(usize::try_from(line).unwrap() - 1)
    );
    let lines = line_count(&screen, cx);
    assert!(
        usize::try_from(line).unwrap() <= lines,
        "line {line} of {lines}"
    );

    // `/` returns to the results as they were.
    cx.dispatch_action(SearchCode);
    settle(cx);
    assert_eq!(results(&screen, cx), expected);

    // A regular expression, at another commit: the search follows the shown revision.
    cx.dispatch_action(ToggleRegex);
    cx.simulate_keystrokes("ctrl-a");
    search_for("^// (two|five)$", cx);
    assert_eq!(
        results(&screen, cx),
        git_grep(&app, "HEAD", &["-i", "-E"], "^// (two|five)$")
    );
    open(&app, Some("v1"), "", None, cx);
    cx.dispatch_action(SearchCode);
    cx.executor().advance_clock(DEBOUNCE);
    settle(cx);
    let at_tag = git_grep(&app, "v1", &["-i", "-E"], "^// (two|five)$");
    assert_eq!(at_tag.len(), 1, "line five arrived after v1");
    assert_eq!(results(&screen, cx), at_tag);

    // A pattern git rejects is said, not thrown.
    cx.simulate_keystrokes("ctrl-a");
    search_for("(", cx);
    assert!(
        matches!(search_state(&screen, cx), SearchState::InvalidPattern(_)),
        "{:?}",
        search_state(&screen, cx)
    );
    assert_eq!(results(&screen, cx), Vec::new());
}

#[gpui::test]
fn typing_starts_one_search_once_the_text_rests_and_a_new_query_stops_the_old(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, None, "", None, cx);
    let search = screen.read_with(cx, |screen, _| screen.search().clone());
    cx.dispatch_action(SearchCode);
    settle(cx);

    // Three keystrokes within the debounce: no search yet.
    cx.simulate_input("p");
    cx.simulate_input("u");
    cx.simulate_input("b");
    cx.executor().advance_clock(DEBOUNCE / 2);
    cx.run_until_parked();
    assert_eq!(
        search.read_with(cx, |search, _| search.searches_started()),
        0
    );
    // Rested: one search, for the whole text.
    cx.executor().advance_clock(DEBOUNCE);
    settle(cx);
    assert_eq!(
        search.read_with(cx, |search, _| search.searches_started()),
        1
    );
    assert_eq!(
        results(&screen, cx),
        git_grep(&app, "HEAD", &["-i", "-F"], "pub")
    );
    assert_eq!(
        search.read_with(cx, |search, _| search.limit()),
        RESULT_LIMIT
    );

    // The text changes: whatever was running is dropped in the same turn, before the next
    // search starts.
    cx.simulate_input("x");
    assert!(!search.read_with(cx, |search, _| search.is_searching()));
    assert_eq!(
        search.read_with(cx, |search, _| search.searches_started()),
        1
    );
    cx.executor().advance_clock(DEBOUNCE);
    settle(cx);
    assert_eq!(
        search.read_with(cx, |search, _| search.searches_started()),
        2
    );
    assert_eq!(results(&screen, cx), Vec::new());
    assert_eq!(search_state(&screen, cx), SearchState::Done);

    // Esc closes the panel; the tree has the keyboard again.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!screen.read_with(cx, |screen, _| screen.is_searching()));
}

// ---- README and About ----

/// The app over `repo` (whose origin is ada/widgets), signed in to github.com, serving
/// `exchanges` after the sign-in.
fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<ReplayTransport>,
    &mut VisualTestContext,
) {
    let mut all = vec![viewer()];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

fn widgets(script: &str) -> TestRepo {
    let repo = TestRepo::script(script);
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo
}

fn rate_limit() -> Value {
    json!({ "cost": 1, "remaining": 4990, "resetAt": "2026-12-12T22:00:00Z" })
}

pub(crate) fn about() -> String {
    graphql(
        "RepositoryAbout",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({
            "rateLimit": rate_limit(),
            "repository": {
                "description": "Widgets for everyone", "homepageUrl": "https://widgets.example.com",
                "isArchived": false, "stargazerCount": 1280, "forkCount": 96,
                "watchers": { "totalCount": 41 },
                "licenseInfo": { "name": "MIT License", "spdxId": "MIT" },
                "defaultBranchRef": { "name": "main" },
                "repositoryTopics": { "nodes": [
                    { "topic": { "name": "rust" } }, { "topic": { "name": "widgets" } }
                ] }
            }
        }),
    )
}

pub(crate) fn contributors() -> String {
    get(
        "https://api.github.com/repos/ada/widgets/contributors?per_page=12",
        json!([
            { "login": "ada", "avatar_url": "https://avatars.example.com/u/1", "contributions": 40 },
            { "login": "grace", "avatar_url": "https://avatars.example.com/u/2", "contributions": 7 }
        ]),
    )
}

/// How many requests named `what` (a GraphQL operation, or a part of a REST path) went out.
fn asked(transport: &ReplayTransport, what: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| {
            request.url().path().contains(what)
                || serde_json::from_slice::<Value>(request.body_bytes())
                    .is_ok_and(|body| body["operationName"] == what)
        })
        .count()
}

fn show_code(app: &TestApp, cx: &mut VisualTestContext) -> Entity<CodeScreen> {
    cx.simulate_keystrokes("ctrl-7");
    settle(cx);
    code(app, cx)
}

fn readme(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> (ReadmeState, bool, usize) {
    screen.read_with(cx, |screen, cx| {
        let overview = screen.overview().read(cx);
        (
            overview.readme().clone(),
            overview.has_readme_text(),
            overview.remote_readme_reads(),
        )
    })
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

#[gpui::test]
fn the_readme_is_the_clones_and_is_drawn_without_github(cx: &mut TestAppContext) {
    // No account: nothing can be asked, and nothing needs to be.
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = show_code(&app, cx);
    assert_eq!(
        readme(&screen, cx),
        (ReadmeState::Local("README.md".into()), true, 0)
    );
    assert!(screen.read_with(cx, |screen, cx| {
        screen.overview().read(cx).has_about_column()
    }));
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.overview().read(cx).about(cx)),
        None,
        "About has no answer; the README is drawn all the same"
    );
    bounds("code-readme", cx);

    // The README of the shown revision, searched where github.com searches: `.github/`
    // before the root, the root before `docs/`.
    app.repo().write(".github/README.md", "# From dot github\n");
    app.repo().write("docs/README.md", "# From docs\n");
    app.repo().git(&["add", "."]);
    app.repo().git(&["commit", "-q", "-m", "more readmes"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert_eq!(
        readme(&screen, cx).0,
        ReadmeState::Local(".github/README.md".into())
    );
    app.repo()
        .git(&["rm", "-q", ".github/README.md", "README.md"]);
    app.repo().git(&["commit", "-q", "-m", "docs only"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert_eq!(
        readme(&screen, cx).0,
        ReadmeState::Local("docs/README.md".into())
    );

    // Its heading opens the file; "Show README and About" returns.
    open(&app, None, "src/lib.rs", None, cx);
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    cx.dispatch_action(ShowOverview);
    settle(cx);
    assert_eq!(open_file(&screen, cx), None);
}

#[gpui::test]
fn a_signed_in_clone_with_a_readme_never_asks_github_for_one(cx: &mut TestAppContext) {
    // GitHub refuses About and the contributors here (403), and the README is drawn all the
    // same, from the clone.
    let repo = widgets("printf README.md #\\x20Widgets\\n\ncommit First");
    let refused = json!({ "message": "Resource not accessible by personal access token" });
    let (app, transport, cx) = signed_in(
        repo,
        vec![
            exchange(
                json!({
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": {
                        "operationName": "RepositoryAbout",
                        "variables": { "owner": "ada", "name": "widgets" }
                    }
                }),
                403,
                refused.clone(),
            ),
            exchange(
                json!({
                    "method": "GET",
                    "url": "https://api.github.com/repos/ada/widgets/contributors?per_page=12"
                }),
                403,
                refused,
            ),
        ],
        cx,
    );
    let screen = show_code(&app, cx);
    assert_eq!(
        readme(&screen, cx),
        (ReadmeState::Local("README.md".into()), true, 0)
    );
    bounds("code-readme", cx);
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.overview().read(cx).about(cx)),
        None
    );
    assert_eq!(
        asked(&transport, "RepositoryAbout"),
        1,
        "asked, and refused"
    );
    assert_eq!(asked(&transport, "/readme"), 0);
    assert_eq!(asked(&transport, "/contents"), 0);
}

#[gpui::test]
fn a_clone_without_a_readme_reads_it_from_github_once(cx: &mut TestAppContext) {
    let repo = widgets("write a.txt one\ncommit First");
    let head = repo.rev_parse("HEAD");
    let mut readme_exchange = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.raw+json; charset=utf-8" },
        "body_text": "# Widgets\n\nFrom GitHub.\n"
    } });
    readme_exchange["request"] = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/readme?ref={head}"),
        "headers": { "accept": "application/vnd.github.raw+json" }
    });
    let (app, transport, cx) = signed_in(
        repo,
        vec![readme_exchange.to_string(), about(), contributors()],
        cx,
    );
    let screen = show_code(&app, cx);
    assert_eq!(readme(&screen, cx), (ReadmeState::FromGitHub, true, 1));

    // Leaving and coming back asks nothing more.
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "/readme"), 1);
}

#[gpui::test]
fn a_repository_github_has_no_readme_for_says_so(cx: &mut TestAppContext) {
    let repo = widgets("write a.txt one\ncommit First");
    let head = repo.rev_parse("HEAD");
    let missing = exchange(
        json!({
            "method": "GET",
            "url": format!("https://api.github.com/repos/ada/widgets/readme?ref={head}")
        }),
        404,
        json!({ "message": "Not Found", "status": "404" }),
    );
    let (app, _transport, cx) = signed_in(repo, vec![missing, about(), contributors()], cx);
    let screen = show_code(&app, cx);
    assert_eq!(readme(&screen, cx), (ReadmeState::Missing, false, 1));
    bounds("code-readme-missing", cx);
}

#[gpui::test]
fn about_and_contributors_are_asked_once_and_stand_beside_a_wide_readme(cx: &mut TestAppContext) {
    let repo = widgets("printf README.md #\\x20Widgets\\n\\nA\\x20readme.\\n\ncommit First");
    let (app, transport, cx) = signed_in(repo, vec![about(), contributors()], cx);
    cx.simulate_resize(size(px(1400.), px(900.)));
    let screen = show_code(&app, cx);

    let shown = screen.read_with(cx, |screen, cx| screen.overview().read(cx).about(cx));
    let shown = shown.expect("About answered");
    assert_eq!(shown.description.as_deref(), Some("Widgets for everyone"));
    assert_eq!(shown.topics, ["rust", "widgets"]);
    assert_eq!((shown.stars, shown.forks, shown.watchers), (1280, 96, 41));
    assert_eq!(shown.license.as_deref(), Some("MIT"));
    let people: Vec<String> = screen.read_with(cx, |screen, cx| {
        screen
            .overview()
            .read(cx)
            .contributors(cx)
            .into_iter()
            .map(|contributor| contributor.login)
            .collect()
    });
    assert_eq!(people, ["ada", "grace"]);

    // The request bodies, exactly.
    let sent: Vec<Value> = transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "RepositoryAbout")
        .collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["variables"],
        json!({ "owner": "ada", "name": "widgets" })
    );
    assert_eq!(asked(&transport, "/contributors"), 1);

    // Wide: beside the README. Narrow: below it.
    let (readme_wide, about_wide) = (bounds("code-readme", cx), bounds("code-about", cx));
    assert!(
        about_wide.left() >= readme_wide.right(),
        "{about_wide:?} beside {readme_wide:?}"
    );
    bounds("code-about-facts", cx);
    bounds("code-about-topics", cx);
    bounds("code-about-contributors", cx);
    cx.simulate_resize(size(px(1100.), px(900.)));
    let (readme_narrow, about_narrow) = (bounds("code-readme", cx), bounds("code-about", cx));
    assert!(
        about_narrow.top() >= readme_narrow.bottom(),
        "{about_narrow:?} below {readme_narrow:?}"
    );

    // Once per repository per run: other screens, files and focus ask nothing again.
    open(&app, None, "README.md", None, cx);
    cx.dispatch_action(ShowOverview);
    settle(cx);
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "RepositoryAbout"), 1);
    assert_eq!(asked(&transport, "/contributors"), 1);
}

// ---- Releases ----

pub(crate) fn release(tag: &str, name: &str, notes: Option<&str>, assets: Value) -> Value {
    let mut release = json!({
        "name": name, "tagName": tag, "isLatest": false, "isPrerelease": false, "isDraft": false,
        "createdAt": "2026-11-01T10:00:00Z", "publishedAt": "2026-11-01T12:30:00Z",
        "url": format!("https://github.com/ada/widgets/releases/tag/{tag}"),
        "description": notes, "author": { "login": "ada" },
        "tagCommit": { "oid": "6dcb09b5b57875f334f61aebed695e2e4193db5e" }
    });
    release["releaseAssets"] = assets;
    release
}

pub(crate) fn releases_page(after: Option<&str>, nodes: Vec<Value>, next: Option<&str>) -> String {
    let mut data = json!({
        "rateLimit": rate_limit(),
        "repository": { "releases": {
            "totalCount": 3,
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next }
        } }
    });
    data["repository"]["releases"]["nodes"] = Value::Array(nodes);
    graphql(
        "Releases",
        json!({ "owner": "ada", "name": "widgets", "after": after }),
        data,
    )
}

const RELEASES_PROBE: &str = "https://api.github.com/repos/ada/widgets/releases?per_page=1";

/// The Actions badge's reads of the current branch's runs (none) while `elapsed` passes from
/// the sign-in: it shows its watch one idle interval after it starts following the branch, then
/// polls at that cadence (`screens/actions/badge.rs`), whatever screen shows.
pub(crate) fn badge_polls(elapsed: std::time::Duration) -> Vec<String> {
    let reads = elapsed.as_secs() / lycoris_state::RUN_LIST_IDLE_POLL.as_secs();
    (0..reads).map(|_| runs_on_main(&[])).collect()
}

pub(crate) fn releases_probe() -> String {
    let mut answer = json!({ "response": {
        "status": 200, "headers": { "etag": "W/\"releases-1\"" }, "body": [{ "id": 1 }]
    } });
    answer["request"] = json!({ "method": "GET", "url": RELEASES_PROBE });
    answer.to_string()
}

pub(crate) fn releases_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ReleasesScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Releases))
        .and_then(|view| view.downcast::<ReleasesScreen>().ok())
        .expect("the Releases screen was built")
}

#[gpui::test]
fn releases_list_marks_notes_and_assets_and_older_pages_come_on_request(cx: &mut TestAppContext) {
    let mut latest = release(
        "v2.0.0",
        "Widgets 2.0",
        Some("## New\n\n- Faster widgets\n"),
        json!({ "totalCount": 1, "nodes": [{
            "name": "widgets-2.0.0.tar.gz", "size": 4_801_024, "downloadCount": 1532,
            "downloadUrl": "https://github.com/ada/widgets/releases/download/v2.0.0/widgets-2.0.0.tar.gz",
            "contentType": "application/gzip"
        }] }),
    );
    latest["isLatest"] = json!(true);
    let mut candidate = release(
        "v2.1.0-rc.1",
        "",
        None,
        json!({ "totalCount": 0, "nodes": [] }),
    );
    candidate["isPrerelease"] = json!(true);
    let first = release(
        "v0.9.0",
        "0.9",
        Some("First."),
        json!({ "totalCount": 0, "nodes": [] }),
    );
    let repo = widgets("write a.txt one\ncommit First");
    let mut exchanges = vec![
        releases_probe(),
        releases_page(None, vec![candidate, latest], Some("CURSOR")),
        releases_page(Some("CURSOR"), vec![first], None),
    ];
    exchanges.extend(badge_polls(lycoris_state::RELEASES_INTERVAL * 3));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);

    // Hidden, the screen does not exist and nothing was asked.
    assert_eq!(asked(&transport, "Releases"), 0);
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    assert_eq!(screen_shown(&app, cx), Screen::Releases);
    let screen = releases_screen(&app, cx);
    let listed: Vec<(String, String, bool, bool)> = screen.read_with(cx, |screen, cx| {
        screen
            .releases(cx)
            .iter()
            .map(|release| {
                (
                    release.title().to_owned(),
                    release.tag.clone(),
                    release.is_latest,
                    release.is_prerelease,
                )
            })
            .collect()
    });
    assert_eq!(
        listed,
        [
            (
                "v2.1.0-rc.1".to_owned(),
                "v2.1.0-rc.1".to_owned(),
                false,
                true
            ),
            ("Widgets 2.0".to_owned(), "v2.0.0".to_owned(), true, false),
        ]
    );
    assert!(screen.read_with(cx, |screen, _| screen.has_notes("v2.0.0")));
    // The asset row and the two source archives of the latest release are drawn.
    for row in 0..3 {
        let selector: &'static str = Box::leak(format!("release-asset-1-{row}").into_boxed_str());
        bounds(selector, cx);
    }
    assert_eq!(asked(&transport, "Releases"), 1);

    // Older releases: one request, appended.
    assert!(screen.read_with(cx, ReleasesScreen::has_older));
    let older = bounds("releases-older", cx);
    cx.simulate_click(older.center(), gpui::Modifiers::none());
    settle(cx);
    let tags: Vec<String> = screen.read_with(cx, |screen, cx| {
        screen
            .releases(cx)
            .iter()
            .map(|release| release.tag.clone())
            .collect()
    });
    assert_eq!(tags, ["v2.1.0-rc.1", "v2.0.0", "v0.9.0"]);
    assert!(!screen.read_with(cx, ReleasesScreen::has_older));
    assert_eq!(asked(&transport, "Releases"), 2);

    // Behind another screen, time passing asks nothing.
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    let before = transport.requests().len();
    cx.executor()
        .advance_clock(lycoris_state::RELEASES_INTERVAL * 3);
    settle(cx);
    let after: Vec<String> = transport
        .requests()
        .iter()
        .skip(before)
        .map(|request| request.url().path().to_owned())
        .filter(|path| path.contains("/releases"))
        .collect();
    assert_eq!(
        after,
        Vec::<String>::new(),
        "hidden, the releases are not asked for"
    );
}

// ---- The viewer's other kinds of file (the diff's image view, hosted by the Code screen) ----

#[gpui::test]
fn the_viewer_draws_images_once_and_names_what_it_does_not_show(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let repo = app.repo();
    repo.write(
        "art/logo.png",
        crate::image_diff::png(64, 32, [200, 30, 30, 255]),
    );
    repo.write("art/icon.svg", crate::image_diff::svg(12));
    repo.write("blob.bin", [0_u8, 159, 146, 150, 0, 1, 2]);
    repo.write(
        "video.mp4",
        "version https://git-lfs.github.com/spec/v1\n\
         oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
         size 12345\n",
    );
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "media"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);

    // A raster image is drawn by the media view: read once, decoded once.
    let before = cx.update(|_, cx| media_loads(cx));
    let screen = open(&app, None, "art/logo.png", None, cx);
    assert_eq!(content(&screen, cx), FileContent::Image);
    cx.update(|window, _| window.refresh());
    settle(cx);
    let first = cx.update(|_, cx| media_loads(cx));
    assert_eq!(first.decodes - before.decodes, 1, "{before:?} -> {first:?}");

    // An SVG is drawn, with its source a toggle away.
    open(&app, None, "art/icon.svg", None, cx);
    assert_eq!(content(&screen, cx), FileContent::Svg);
    assert!(screen.read_with(cx, |screen, cx| screen.viewer().read(cx).is_preview()));
    cx.dispatch_action(TogglePreview);
    settle(cx);
    assert!(!screen.read_with(cx, |screen, cx| screen.viewer().read(cx).is_preview()));
    assert_eq!(line_count(&screen, cx), 3, "the SVG's three source lines");

    // Back on the image: what was decoded is shown again, nothing is decoded twice.
    let between = cx.update(|_, cx| media_loads(cx));
    open(&app, None, "art/logo.png", None, cx);
    cx.update(|window, _| window.refresh());
    settle(cx);
    assert_eq!(content(&screen, cx), FileContent::Image);
    assert_eq!(cx.update(|_, cx| media_loads(cx)).decodes, between.decodes);

    // A binary file and a Git LFS pointer say what they are, with their sizes.
    open(&app, None, "blob.bin", None, cx);
    assert_eq!(content(&screen, cx), FileContent::Binary(7));
    open(&app, None, "video.mp4", None, cx);
    assert_eq!(content(&screen, cx), FileContent::LfsPointer(12345));
}

/// An icon (`.ico`) was "Binary file not shown", and a committed image opened from the
/// tree was captioned "Added", the word of a diff. The icon draws; the caption names no
/// change.
#[gpui::test]
fn the_viewer_draws_an_icon_and_captions_no_change(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let mut icon = Vec::new();
    image::RgbaImage::from_pixel(48, 48, image::Rgba([220, 90, 60, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut icon),
            image::ImageFormat::Ico,
        )
        .unwrap();
    app.repo().write("public/favicon.ico", icon);
    app.repo().git(&["add", "."]);
    app.repo().git(&["commit", "-q", "-m", "favicon"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);

    let before = cx.update(|_, cx| media_loads(cx));
    let screen = open(&app, None, "public/favicon.ico", None, cx);
    assert_eq!(content(&screen, cx), FileContent::Image);
    cx.update(|window, _| window.refresh());
    settle(cx);
    let after = cx.update(|_, cx| media_loads(cx));
    assert_eq!(
        after.decodes - before.decodes,
        1,
        "the icon is read and decoded once"
    );
    cx.update(|window, _| window.refresh());
    settle(cx);
    let drawn = screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).media().read(cx).drawn_boxes()
    });
    assert!(
        drawn.iter().any(|picture| picture.decoded),
        "its pixels are drawn: {drawn:?}"
    );
    let label = screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).media().read(cx).alone_label()
    });
    assert_eq!(label, None, "a file of a commit, not a change");
}

#[gpui::test]
fn releases_say_when_there_are_none(cx: &mut TestAppContext) {
    let repo = widgets("write a.txt one\ncommit First");
    let (app, transport, cx) = signed_in(
        repo,
        vec![releases_probe(), releases_page(None, Vec::new(), None)],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    let screen = releases_screen(&app, cx);
    assert_eq!(screen.read_with(cx, ReleasesScreen::releases), Vec::new());
    bounds("releases-empty", cx);
    assert_eq!(asked(&transport, "Releases"), 1);
}

#[gpui::test]
fn releases_github_refuses_show_the_problem(cx: &mut TestAppContext) {
    // Signed in, and GitHub refuses this repository's releases.
    let repo = widgets("write a.txt one\ncommit First");
    let refused = exchange(
        json!({ "method": "GET", "url": RELEASES_PROBE }),
        403,
        json!({ "message": "Resource not accessible by personal access token" }),
    );
    let (app, _transport, cx) = signed_in(repo, vec![refused], cx);
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    assert_eq!(screen_shown(&app, cx), Screen::Releases);
    bounds("releases-problem", cx);
}

#[gpui::test]
fn releases_without_an_account_are_not_shown_and_ask_nothing(cx: &mut TestAppContext) {
    // A GitHub remote, no account: the screen is not offered, and nothing is sent.
    let (app, transport, cx) = open_app(
        Some(widgets("write a.txt one\ncommit First")),
        &[],
        None,
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    assert_ne!(screen_shown(&app, cx), Screen::Releases);
    assert_eq!(
        asked(&transport, "/releases") + asked(&transport, "Releases"),
        0
    );
}

// ---- Find, go to line and Ctrl+Shift+G in the Code screen ----

/// Opens `path` at `v2` and puts the keyboard in the file, as Enter on its tree row does.
fn open_with_keyboard(app: &TestApp, path: &str, cx: &mut VisualTestContext) -> Entity<CodeScreen> {
    let screen = open(app, Some("v2"), path, None, cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    screen
}

/// The viewer's find count: the current match (from 1) and how many there are.
fn find_status(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Option<(usize, usize)> {
    settle(cx);
    screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).code().read(cx).find_status()
    })
}

fn bar(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> Option<Bar> {
    screen.read_with(cx, |screen, cx| screen.viewer().read(cx).bar())
}

/// Whether the keyboard is in the file's text (not in the tree, not in a field).
fn keyboard_in_the_file(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> bool {
    let code = screen.read_with(cx, |screen, cx| screen.viewer().read(cx).code().clone());
    cx.update(|window, cx| gpui::Focusable::focus_handle(code.read(cx), cx).is_focused(window))
}

#[gpui::test]
fn ctrl_f_marks_every_match_in_the_file_and_f3_walks_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    // v2's src/lib.rs: "pub mod a;", then "// two" … "// six".
    let screen = open_with_keyboard(&app, "src/lib.rs", cx);
    assert!(keyboard_in_the_file(&screen, cx));
    assert_eq!(bar(&screen, cx), None);

    cx.simulate_keystrokes("ctrl-f");
    settle(cx);
    assert_eq!(bar(&screen, cx), Some(Bar::Find));
    bounds("code-find", cx);
    cx.simulate_input("//");
    // Git's count of the lines that match: five, so a step forward and a step back land on
    // different matches.
    let expected = app
        .repo()
        .git(&["grep", "-c", "-F", "//", "v2", "--", "src/lib.rs"]);
    assert!(expected.trim().ends_with(":5"), "{expected}");
    assert_eq!(
        find_status(&screen, cx),
        Some((1, 5)),
        "every match, the first current"
    );

    cx.simulate_keystrokes("f3");
    assert_eq!(find_status(&screen, cx), Some((2, 5)), "F3 from the field");
    cx.simulate_keystrokes("f3");
    assert_eq!(find_status(&screen, cx), Some((3, 5)));
    cx.simulate_keystrokes("shift-f3");
    assert_eq!(
        find_status(&screen, cx),
        Some((2, 5)),
        "Shift+F3 steps back"
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(
        find_status(&screen, cx),
        Some((3, 5)),
        "Enter is the next match"
    );
    cx.simulate_keystrokes("shift-enter");
    assert_eq!(
        find_status(&screen, cx),
        Some((2, 5)),
        "Shift+Enter the previous"
    );
    cx.simulate_keystrokes("shift-f3 shift-f3");
    assert_eq!(find_status(&screen, cx), Some((5, 5)), "around the start");
    cx.simulate_keystrokes("f3");
    assert_eq!(find_status(&screen, cx), Some((1, 5)), "around the end");

    // Letter case is ignored, as `git grep -i` does: "// four" and "// five".
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("// F");
    let expected = app
        .repo()
        .git(&["grep", "-c", "-i", "-F", "// f", "v2", "--", "src/lib.rs"]);
    assert!(expected.trim().ends_with(":2"), "{expected}");
    assert_eq!(
        find_status(&screen, cx).map(|(_, total)| total),
        Some(2),
        "letter case ignored"
    );
    assert_eq!(bar(&screen, cx), Some(Bar::Find), "the field stays open");

    // A text nothing matches says so, and the file stays open.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("zebra");
    assert_eq!(find_status(&screen, cx), Some((0, 0)));

    // Esc closes the field, clears the marks and returns to the file: not to the tree,
    // which is where the screen's own Esc goes.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(bar(&screen, cx), None);
    assert_eq!(find_status(&screen, cx), None, "the marks are gone");
    assert!(keyboard_in_the_file(&screen, cx), "back in the file");
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert!(cx.debug_bounds("code-find").is_none());

    // From the palette's command, with the keyboard in the tree.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(
        !keyboard_in_the_file(&screen, cx),
        "Esc in the file goes to the tree"
    );
    cx.dispatch_action(lycoris_app::browse::actions::Find);
    settle(cx);
    assert_eq!(bar(&screen, cx), Some(Bar::Find));
}

#[gpui::test]
fn ctrl_g_moves_the_cursor_to_the_typed_line(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open_with_keyboard(&app, "src/lib.rs", cx);
    let lines = line_count(&screen, cx);
    assert_eq!(lines, 6);

    cx.simulate_keystrokes("ctrl-g");
    settle(cx);
    assert_eq!(bar(&screen, cx), Some(Bar::GoToLine));
    cx.simulate_input("4");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(cursor(&screen, cx), Some(3), "line 4, counted from 0");
    assert_eq!(bar(&screen, cx), None, "Enter closes the field");
    assert!(keyboard_in_the_file(&screen, cx));

    // Past the end: the last line.
    cx.simulate_keystrokes("ctrl-g");
    settle(cx);
    cx.simulate_input("99");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(cursor(&screen, cx), Some(lines - 1));

    // Not a number: said under the field, which stays; the cursor stays too.
    cx.simulate_keystrokes("ctrl-g");
    settle(cx);
    cx.simulate_input("four");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(bar(&screen, cx), Some(Bar::GoToLine));
    let complaint = screen.read_with(cx, |screen, cx| {
        screen
            .viewer()
            .read(cx)
            .line_field()
            .read(cx)
            .error()
            .cloned()
    });
    assert_eq!(complaint.as_deref(), Some("Type a line number"));
    assert_eq!(cursor(&screen, cx), Some(lines - 1));
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(bar(&screen, cx), None);
    assert!(keyboard_in_the_file(&screen, cx));
}

/// `count` numbered lines.
fn numbered(count: usize) -> String {
    (1..=count).fold(String::new(), |mut text, line| {
        writeln!(text, "line {line}").unwrap();
        text
    })
}

/// The rows of the open file the last frame drew.
fn drawn_rows(screen: &Entity<CodeScreen>, cx: &mut VisualTestContext) -> std::ops::Range<usize> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    screen.read_with(cx, |screen, cx| {
        screen.viewer().read(cx).code().read(cx).drawn_rows()
    })
}

/// A commit made while a file is read (in a terminal, or here) must not take the reader back
/// to the top of the file.
#[gpui::test]
fn a_new_commit_keeps_the_place_in_the_open_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    app.repo().write("long.txt", numbered(600));
    app.repo().git(&["add", "."]);
    app.repo().git(&["commit", "-q", "-m", "long"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    let screen = open(&app, None, "long.txt", Some(400), cx);
    let before = drawn_rows(&screen, cx);
    assert!(before.contains(&399), "{before:?}");

    let commit_and_refresh = |cx: &mut VisualTestContext| {
        app.repo().git(&["commit", "-q", "-am", "next"]);
        cx.dispatch_action(lycoris_app::Refresh);
        settle(cx);
        assert_eq!(
            screen.read_with(cx, |screen, cx| screen.viewer().read(cx).commit()),
            Some(oid(&app, "HEAD"))
        );
    };
    // Another file changed: this one stays as it is.
    app.repo().write("zeta.txt", "changed\n");
    commit_and_refresh(cx);
    assert_eq!(drawn_rows(&screen, cx), before);
    assert_eq!(cursor(&screen, cx), Some(399));

    // The file itself changed: the new text, at the same place.
    app.repo().write("long.txt", numbered(700));
    commit_and_refresh(cx);
    assert_eq!(line_count(&screen, cx), 700);
    assert_eq!(drawn_rows(&screen, cx), before);
    assert_eq!(cursor(&screen, cx), Some(399));

    // Shorter than the place: its end.
    app.repo().write("long.txt", numbered(20));
    commit_and_refresh(cx);
    assert_eq!(line_count(&screen, cx), 20);
    assert_eq!(cursor(&screen, cx), Some(19));
}

/// The source of a Markdown file stays the source, and another file starts at its top.
#[gpui::test]
fn a_markdown_file_keeps_its_view_over_a_commit_and_the_next_one_starts_at_its_top(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let page = |title: &str| {
        (1..=200).fold(format!("# {title}\n"), |mut text, line| {
            writeln!(text, "\nParagraph {line}.").unwrap();
            text
        })
    };
    app.repo().write("one.md", page("One"));
    app.repo().write("two.md", page("Two"));
    app.repo().git(&["add", "."]);
    app.repo().git(&["commit", "-q", "-m", "pages"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);

    let screen = open(&app, None, "one.md", None, cx);
    let top = bounds("code-markdown-text", cx).top();
    let position = bounds("code-markdown", cx).center();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-900.))),
        ..Default::default()
    });
    let scrolled = bounds("code-markdown-text", cx).top();
    assert!(scrolled < top, "{scrolled:?} is above {top:?}");

    app.repo().write("zeta.txt", "changed\n");
    app.repo().git(&["commit", "-q", "-am", "elsewhere"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert_eq!(bounds("code-markdown-text", cx).top(), scrolled);

    open(&app, None, "two.md", None, cx);
    assert_eq!(
        bounds("code-markdown-text", cx).top(),
        top,
        "the next file is not scrolled as the last one was"
    );

    cx.dispatch_action(TogglePreview);
    settle(cx);
    app.repo().write("zeta.txt", "changed again\n");
    app.repo().git(&["commit", "-q", "-am", "elsewhere again"]);
    cx.dispatch_action(lycoris_app::Refresh);
    settle(cx);
    assert!(!screen.read_with(cx, |screen, cx| screen.viewer().read(cx).is_preview()));
}

/// A rendered Markdown file has no lines to go to: `Ctrl+G` switches to its source first.
#[gpui::test]
fn find_in_a_rendered_markdown_file_switches_to_its_source(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open_with_keyboard(&app, "README.md", cx);
    assert_eq!(content(&screen, cx), FileContent::Markdown);
    assert!(screen.read_with(cx, |screen, cx| screen.viewer().read(cx).is_preview()));
    cx.simulate_keystrokes("ctrl-f");
    settle(cx);
    assert_eq!(bar(&screen, cx), Some(Bar::Find));
    assert!(!screen.read_with(cx, |screen, cx| screen.viewer().read(cx).is_preview()));
    cx.simulate_input("hello");
    assert_eq!(find_status(&screen, cx), Some((1, 1)));
}

#[gpui::test]
fn ctrl_shift_g_opens_the_file_at_the_cursors_line_and_the_tree_without_a_file(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let screen = open(&app, Some("v1"), "src/lib.rs", Some(2), cx);
    cx.simulate_keystrokes("ctrl-shift-g");
    settle(cx);
    assert_eq!(
        cx.opened_url(),
        Some(format!(
            "https://github.com/octo/demo/blob/{}/src/lib.rs#L2",
            oid(&app, "v1")
        )),
        "the file in view, not the repository's home"
    );

    // No file open: the tree of the commit shown.
    cx.dispatch_action(ShowOverview);
    settle(cx);
    assert_eq!(open_file(&screen, cx), None);
    cx.simulate_keystrokes("ctrl-shift-g");
    settle(cx);
    assert_eq!(
        cx.opened_url(),
        Some(format!(
            "https://github.com/octo/demo/tree/{}",
            oid(&app, "v1")
        ))
    );
}

// ---- Non-UTF-8 text, a linked repository path ----

/// A Latin-1 file (bytes that are not UTF-8, no NUL) is text: shown with the bad bytes
/// replaced, counted and searchable, not called binary.
#[gpui::test]
fn a_latin_1_file_is_shown_lossily_not_as_binary(cx: &mut TestAppContext) {
    let script = "printf latin.txt caf\\xe9\\x20au\\x20lait\\nna\\xefve\\n\ncommit first";
    let (app, cx) = TestApp::with_repo(script, cx);
    let bytes = std::fs::read(app.repo().path().join("latin.txt")).expect("the file");
    assert!(
        std::str::from_utf8(&bytes).is_err(),
        "the fixture is not UTF-8"
    );
    let screen = open(&app, None, "latin.txt", None, cx);
    assert_eq!(content(&screen, cx), FileContent::Text, "text, not binary");
    assert_eq!(line_count(&screen, cx), 2);
    let size = screen.read_with(cx, |screen, cx| screen.viewer().read(cx).size());
    assert_eq!(size, Some(u64::try_from(bytes.len()).unwrap()));
    assert!(
        cx.debug_bounds("code-file-note").is_none(),
        "no \"Binary file\" note"
    );

    // The text around the bad bytes is there to find.
    cx.simulate_keystrokes("enter");
    settle(cx);
    cx.simulate_keystrokes("ctrl-f");
    settle(cx);
    cx.simulate_input("au lait");
    assert_eq!(find_status(&screen, cx), Some((1, 1)));
}

/// `OpenCode` with the repository's folder spelled through a symbolic link opens that
/// repository; a folder the app does not list says so instead of doing nothing.
#[gpui::test]
fn open_code_through_a_symbolic_link_opens_the_repository_and_an_unknown_folder_says_so(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    let real = app.repo().path().to_owned();
    let link = real.parent().expect("a parent").join("linked-repo");
    std::os::unix::fs::symlink(&real, &link).expect("a symbolic link");
    cx.dispatch_action(OpenCode {
        repo_path: link,
        rev: Some("v1".to_owned()),
        path: BString::from("src/lib.rs"),
        line: Some(2),
    });
    settle(cx);
    cx.run_until_parked();
    settle(cx);
    assert_eq!(screen_shown(&app, cx), Screen::Code);
    let screen = code(&app, cx);
    assert_eq!(open_file(&screen, cx).as_deref(), Some("src/lib.rs"));
    assert_eq!(cursor(&screen, cx), Some(1));
    assert_eq!(warnings(cx), Vec::<String>::new());

    let elsewhere = real.parent().expect("a parent").join("not-a-repository");
    cx.dispatch_action(OpenCode {
        repo_path: elsewhere.clone(),
        rev: None,
        path: BString::from("src/lib.rs"),
        line: None,
    });
    settle(cx);
    cx.run_until_parked();
    settle(cx);
    assert_eq!(
        warnings(cx),
        [format!(
            "{} isn't one of your repositories",
            elsewhere.display()
        )]
    );
    assert_eq!(
        open_file(&screen, cx).as_deref(),
        Some("src/lib.rs"),
        "what was shown stays"
    );
}

// ---- Full-width tree rows, About by the room there is ----

/// A tree row spans the pane: its fill and its click target reach the right edge, whatever
/// the length of the name.
#[gpui::test]
fn a_tree_row_spans_the_pane_and_takes_a_click_at_its_far_end(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(PROJECT, cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    let screen = open(&app, None, "", None, cx);
    let rows_drawn = rows(&screen, cx);
    let last = rows_drawn.len() - 1;
    let (first, short) = (
        bounds("code-tree-row-0", cx),
        bounds(
            Box::leak(format!("code-tree-row-{last}").into_boxed_str()),
            cx,
        ),
    );
    assert_eq!(first.size.width, short.size.width, "every row is as wide");
    // The pane is 280 wide by default, with 8 of padding on each side.
    assert_eq!(first.size.width, px(264.), "{first:?}");

    // A click far right of the name still chooses the row.
    let far_end = gpui::point(short.right() - px(4.), short.center().y);
    cx.simulate_click(far_end, gpui::Modifiers::none());
    settle(cx);
    let chosen = screen.read_with(cx, |screen, _| screen.selected().map(ToString::to_string));
    assert_eq!(chosen.as_deref(), Some(rows_drawn[last].0.as_str()));
}

/// About stands beside the README only while the README keeps a conversation's minimum
/// width: at 1280 with the default tree it does not, so About follows the README.
#[gpui::test]
fn about_follows_the_readme_at_1280_and_stands_beside_it_at_1400(cx: &mut TestAppContext) {
    let repo = widgets("printf README.md #\\x20Widgets\\n\\nA\\x20readme.\\n\ncommit First");
    let (app, _transport, cx) = signed_in(repo, vec![about(), contributors()], cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    let screen = show_code(&app, cx);
    settle(cx);
    let (readme_at_1280, about_at_1280) = (bounds("code-readme", cx), bounds("code-about", cx));
    assert!(
        about_at_1280.top() >= readme_at_1280.bottom(),
        "{about_at_1280:?} below {readme_at_1280:?}"
    );
    let pane = screen
        .read_with(cx, |screen, cx| screen.overview().read(cx).pane_width())
        .expect("the pane was measured");
    assert!(
        pane < lycoris_theme::metrics::CODE_ABOUT_BESIDE_FROM,
        "{pane:?}"
    );

    cx.simulate_resize(size(px(1400.), px(800.)));
    settle(cx);
    let (readme_at_1400, about_at_1400) = (bounds("code-readme", cx), bounds("code-about", cx));
    assert!(
        about_at_1400.left() >= readme_at_1400.right(),
        "{about_at_1400:?} beside {readme_at_1400:?}"
    );
    assert!(
        readme_at_1400.size.width >= lycoris_theme::metrics::CONVERSATION_TIMELINE_MIN_WIDTH,
        "the README keeps its width: {readme_at_1400:?}"
    );
}

// ---- Releases: keyboard, first visit, the unchanged poll, the cache ----

/// Two releases as GitHub lists them: a release candidate, then the latest release.
fn two_releases() -> Vec<Value> {
    let mut latest = release(
        "v2.0.0",
        "Widgets 2.0",
        Some("## New\n\n- Faster widgets\n"),
        json!({ "totalCount": 0, "nodes": [] }),
    );
    latest["isLatest"] = json!(true);
    let mut candidate = release(
        "v2.1.0-rc.1",
        "",
        None,
        json!({ "totalCount": 0, "nodes": [] }),
    );
    candidate["isPrerelease"] = json!(true);
    vec![candidate, latest]
}

/// The releases probe revalidated with the ETag [`releases_probe`] gave: nothing new.
fn releases_unchanged() -> String {
    json!({
        "request": { "method": "GET", "url": RELEASES_PROBE,
                     "headers": { "if-none-match": "W/\"releases-1\"" } },
        "response": { "status": 304, "headers": { "etag": "W/\"releases-1\"" } }
    })
    .to_string()
}

#[gpui::test]
fn releases_take_the_keyboard_and_ctrl_shift_g_opens_the_release_under_the_cursor(
    cx: &mut TestAppContext,
) {
    let repo = widgets("write a.txt one\ncommit First");
    let (app, _transport, cx) = signed_in(
        repo,
        vec![releases_probe(), releases_page(None, two_releases(), None)],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    let screen = releases_screen(&app, cx);
    let cursor = |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.cursor());
    assert_eq!(cursor(cx), None, "no cursor until a key asks for one");

    // No release under a cursor: the repository's releases page.
    cx.simulate_keystrokes("ctrl-shift-g");
    settle(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases")
    );
    // Enter without a cursor opens nothing more.
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases")
    );

    cx.simulate_keystrokes("down");
    assert_eq!(cursor(cx), Some(0));
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(cx), Some(1));
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(cx), Some(1), "stops at the last release");
    cx.simulate_keystrokes("k");
    assert_eq!(cursor(cx), Some(0), "K is Up");
    cx.simulate_keystrokes("j");
    assert_eq!(cursor(cx), Some(1), "J is Down");
    cx.simulate_keystrokes("up");
    cx.simulate_keystrokes("up");
    assert_eq!(cursor(cx), Some(0), "stops at the first");

    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases/tag/v2.1.0-rc.1"),
        "Enter opens the release under the cursor"
    );
    cx.simulate_keystrokes("j ctrl-shift-g");
    settle(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases/tag/v2.0.0")
    );
}

/// A right click on a release's head opens its menu: copy its tag name and its link, open
/// it on GitHub.
#[gpui::test]
fn a_releases_menu_copies_its_tag_and_link_and_opens_it(cx: &mut TestAppContext) {
    let repo = widgets("write a.txt one\ncommit First");
    let (app, _transport, cx) = signed_in(
        repo,
        vec![releases_probe(), releases_page(None, two_releases(), None)],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    let screen = releases_screen(&app, cx);
    let choose = |label: &str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        settle(cx);
        let head = cx
            .debug_bounds("release-head-1")
            .expect("the release is drawn");
        cx.simulate_mouse_down(
            head.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        cx.simulate_mouse_up(
            head.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        settle(cx);
        for _ in 0..8 {
            let at = screen.read_with(cx, |screen, cx| {
                screen
                    .row_menu()
                    .and_then(|menu| menu.read(cx).highlighted_label())
            });
            if at.as_deref() == Some(label) {
                cx.simulate_keystrokes("enter");
                settle(cx);
                return;
            }
            cx.simulate_keystrokes("down");
            settle(cx);
        }
        panic!("the release's menu has no {label:?}");
    };
    let clipboard =
        |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());

    choose("Copy tag name", cx);
    assert_eq!(clipboard(cx).as_deref(), Some("v2.0.0"));
    choose("Copy link", cx);
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("https://github.com/ada/widgets/releases/tag/v2.0.0")
    );
    choose("Open on GitHub", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases/tag/v2.0.0")
    );
}

/// A first visit with nothing cached and GitHub slow: after the shared loading delay the
/// page shows skeleton rows instead of staying blank; a quick answer never shows them.
#[gpui::test]
fn a_slow_first_visit_to_releases_shows_a_skeleton_not_a_blank_page(cx: &mut TestAppContext) {
    let (app, gate, cx) = crate::pull_request_detail::gated_over(
        vec![releases_probe(), releases_page(None, two_releases(), None)],
        cx,
    );
    gate.hold();
    cx.dispatch_action(lycoris_app::releases::Show);
    cx.run_until_parked();
    assert_eq!(screen_shown(&app, cx), Screen::Releases);
    assert!(
        cx.debug_bounds("releases-skeleton").is_none(),
        "nothing flashes at once"
    );
    cx.executor()
        .advance_clock(lycoris_theme::motion::LOADING_DELAY);
    bounds("releases-skeleton", cx);

    gate.release();
    settle(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("releases-skeleton").is_none());
    bounds("release-0", cx);
}

/// The ten-minute revalidation that finds nothing new (a 304) draws no frame of the screen:
/// the screen is told of nothing, so it has nothing to redraw. (Frames the window draws for
/// its own clocks in those ten minutes are not the screen's doing and are not counted.)
#[gpui::test]
fn a_304_on_releases_draws_no_frame(cx: &mut TestAppContext) {
    let repo = widgets("write a.txt one\ncommit First");
    let mut exchanges = vec![
        releases_probe(),
        releases_page(None, two_releases(), None),
        releases_unchanged(),
    ];
    exchanges.extend(badge_polls(lycoris_state::RELEASES_INTERVAL));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    let screen = releases_screen(&app, cx);
    assert_eq!(screen.read_with(cx, ReleasesScreen::releases).len(), 2);
    assert_eq!(asked(&transport, "/releases"), 1);
    settle(cx);
    let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = redraws.clone();
    let _counting =
        cx.update(|_, cx| cx.observe(&screen, move |_, _| counted.set(counted.get() + 1)));

    cx.executor()
        .advance_clock(lycoris_state::RELEASES_INTERVAL);
    cx.run_until_parked();
    assert_eq!(
        asked(&transport, "/releases"),
        2,
        "the probe went out again"
    );
    assert_eq!(asked(&transport, "Releases"), 1, "and spared the list");
    assert_eq!(redraws.get(), 0, "nothing new: the screen redraws nothing");
    assert_eq!(screen.read_with(cx, ReleasesScreen::releases).len(), 2);
}

/// After a restart the releases are drawn from the cache: the list is on screen although
/// GitHub is never asked for it again (the probe says "nothing new"), and no skeleton or
/// blank page comes first.
#[gpui::test]
fn releases_draw_from_the_cache_in_the_first_frame(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let repo = widgets("write a.txt one\ncommit First");
    let (app, _transport, cx) = signed_in(
        repo,
        vec![releases_probe(), releases_page(None, two_releases(), None)],
        first,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    assert_eq!(
        releases_screen(&app, cx)
            .read_with(cx, ReleasesScreen::releases)
            .len(),
        2
    );

    // The second run over the same data directory. GitHub holds every answer back.
    let TestApp { dirs, repo, .. } = app;
    let home = repo.as_ref().expect("a repository").home().to_owned();
    let exchanges = [
        viewer(),
        crate::repositories::quiet_inbox(),
        releases_unchanged(),
    ];
    let transport = std::sync::Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .expect("a replay"),
    );
    let (paths, served) = (dirs.paths.clone(), transport.clone());
    second.update(|cx| {
        let mut services = crate::support::test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = second.add_window_view(lycoris_app::Shell::new);
    cx.run_until_parked();
    let app = TestApp { dirs, repo, shell };
    sign_in(cx);
    cx.run_until_parked();

    cx.dispatch_action(lycoris_app::releases::Show);
    cx.run_until_parked();
    assert_eq!(screen_shown(&app, cx), Screen::Releases);
    let screen = releases_screen(&app, cx);
    // The first frame the screen draws after its cache read holds the list: no clock has
    // advanced, so no skeleton could have shown, and nothing was asked for the list.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let tags: Vec<String> = screen.read_with(cx, |screen, cx| {
        screen
            .releases(cx)
            .iter()
            .map(|release| release.tag.clone())
            .collect()
    });
    assert_eq!(tags, ["v2.1.0-rc.1", "v2.0.0"]);
    assert!(cx.debug_bounds("release-0").is_some(), "drawn");
    assert!(cx.debug_bounds("releases-skeleton").is_none());
    assert_eq!(
        asked(&transport, "Releases"),
        0,
        "the list came from the cache"
    );
}
// ---- Images in a repository's Markdown ----

/// A `width` × `height` PNG.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([60, 120, 200, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// The README patterns of real repositories (the T3 Code README's centred logo with
/// `width` and `height`, a `<picture>` with a dark source, a plain image in `docs/`, a
/// badge on another host, an image that is not in the commit).
const README_WITH_IMAGES: &str = r#"<p align="center">
  <img src="./assets/logo.png" width="80" height="80" alt="Logo" />
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/banner-dark.png">
  <img src="./assets/banner-light.png" alt="Banner">
</picture>

![Shot](docs/shot.png)

![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)

![Gone](missing.png)
"#;

/// The drawn bounds of the element `selector` names (`code-readme-markdown-image-0 loaded`:
/// the README's first image, loaded), or `None` when it is not drawn.
fn image_bounds(
    selector: &'static str,
    cx: &mut VisualTestContext,
) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector)
}

/// A README's images written as paths were never drawn (only web URLs on GitHub's
/// hosts loaded). They are read from the clone at the shown commit, sized as their
/// attributes ask, with no request; one that is not in the commit is a calm card.
#[gpui::test]
fn readme_images_written_as_paths_load_from_the_shown_commit(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.write("README.md", README_WITH_IMAGES);
    repo.write("assets/logo.png", png(192, 192));
    repo.write("assets/banner-dark.png", png(30, 10));
    repo.write("assets/banner-light.png", png(20, 10));
    repo.write("docs/shot.png", png(40, 30));
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Images"]);
    repo.git(&["tag", "v1"]);
    repo.write("docs/shot.png", png(60, 20));
    repo.git(&["commit", "-q", "-am", "A wider shot"]);
    let (app, cx) = TestApp::with(repo, cx);
    let screen = show_code(&app, cx);
    assert_eq!(
        readme(&screen, cx),
        (ReadmeState::Local("README.md".into()), true, 0)
    );

    let logo = image_bounds("code-readme-markdown-image-0 loaded", cx).expect("the logo is drawn");
    assert_eq!(logo.size, size(px(80.), px(80.)), "at its attributes' size");
    let dark = cx.update(|_, cx| {
        lycoris_theme::ActiveTheme::theme(cx).appearance == lycoris_theme::Appearance::Dark
    });
    let banner =
        image_bounds("code-readme-markdown-image-1 loaded", cx).expect("the banner is drawn");
    let themed = if dark { px(30.) } else { px(20.) };
    assert_eq!(banner.size, size(themed, px(10.)), "the theme's own source");
    let shot = image_bounds("code-readme-markdown-image-2 loaded", cx).expect("the shot is drawn");
    assert_eq!(
        shot.size,
        size(px(60.), px(20.)),
        "HEAD's version of the file"
    );
    assert!(
        image_bounds("code-readme-markdown-image-3 failed", cx).is_some(),
        "a badge on another host is never fetched from it: its card"
    );
    assert!(
        image_bounds("code-readme-markdown-image-4 failed", cx).is_some(),
        "an image not in the commit is a card, never a blank"
    );

    // The same README opened at v1 draws v1's files.
    open(&app, Some("v1"), "README.md", None, cx);
    let shot = image_bounds("code-markdown-image-2 loaded", cx).expect("v1's shot is drawn");
    assert_eq!(
        shot.size,
        size(px(40.), px(30.)),
        "the shown commit's version"
    );
}

/// A README's badge on another host (a licence badge) was only ever its alt text. The
/// README is asked for once as GitHub renders it, and the badge loads through GitHub's image
/// proxy, never from its own host; leaving and coming back asks nothing more.
#[gpui::test]
fn a_readme_badge_on_another_host_loads_through_githubs_proxy(cx: &mut TestAppContext) {
    let badge = "https://img.shields.io/badge/License-MIT-yellow.svg";
    let proxied = "https://camo.githubusercontent.com/2fd0/68747470";
    let repo = widgets(&format!(
        "printf README.md #\\x20Widgets\\n\\n![License:\\x20MIT]({badge})\\n\ncommit First"
    ));
    let head = repo.rev_parse("HEAD");
    let html = format!(
        r#"<article class="markdown-body"><p><img src="{proxied}" alt="License: MIT" data-canonical-src="{badge}"></p></article>"#
    );
    let mut rendered = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.html+json; charset=utf-8" },
        "body_text": html
    } });
    rendered["request"] = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/contents/README.md?ref={head}"),
        "headers": { "accept": "application/vnd.github.html+json" }
    });
    let download = json!({
        "request": { "method": "GET", "url": proxied, "headers": { "range": "bytes=0-10485760" } },
        "response": { "status": 200, "body_bytes": png(90, 20) }
    });
    let (app, transport, cx) = signed_in(
        repo,
        vec![
            rendered.to_string(),
            download.to_string(),
            about(),
            contributors(),
        ],
        cx,
    );
    let screen = show_code(&app, cx);
    assert_eq!(
        readme(&screen, cx),
        (ReadmeState::Local("README.md".into()), true, 0),
        "the README is still the clone's"
    );
    let shown =
        image_bounds("code-readme-markdown-image-0 loaded", cx).expect("the badge is drawn");
    assert_eq!(shown.size, size(px(90.), px(20.)));
    assert!(
        transport
            .requests()
            .iter()
            .all(|request| request.url().host_str() != Some("img.shields.io")),
        "the badge's own host is never contacted"
    );

    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "/contents/"), 1, "remembered for the run");
}

/// GitHub has no rendering of a README at a commit it does not have yet (a 404 until the
/// commit is pushed), so its badge stays a card. That answer was kept for the whole run, and
/// after the push the badge never came; now it is believed for a few minutes, then GitHub is
/// asked again.
#[gpui::test]
fn a_readme_github_cannot_render_yet_is_asked_for_again_after_a_while(cx: &mut TestAppContext) {
    let badge = "https://img.shields.io/badge/License-MIT-yellow.svg";
    let proxied = "https://camo.githubusercontent.com/2fd0/68747470";
    let repo = widgets(&format!(
        "printf README.md #\\x20Widgets\\n\\n![License:\\x20MIT]({badge})\\n\ncommit First"
    ));
    let head = repo.rev_parse("HEAD");
    let request = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/contents/README.md?ref={head}"),
        "headers": { "accept": "application/vnd.github.html+json" }
    });
    let mut missing = json!({ "response": {
        "status": 404, "body": { "message": "No commit found for the ref" }
    } });
    missing["request"] = request.clone();
    let html = format!(
        r#"<article class="markdown-body"><p><img src="{proxied}" alt="License: MIT" data-canonical-src="{badge}"></p></article>"#
    );
    let mut rendered = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.html+json; charset=utf-8" },
        "body_text": html
    } });
    rendered["request"] = request;
    let download = json!({
        "request": { "method": "GET", "url": proxied, "headers": { "range": "bytes=0-10485760" } },
        "response": { "status": 200, "body_bytes": png(90, 20) }
    });
    let wait = std::time::Duration::from_mins(6);
    let mut exchanges = vec![
        missing.to_string(),
        about(),
        contributors(),
        rendered.to_string(),
        download.to_string(),
    ];
    exchanges.extend(badge_polls(wait));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    show_code(&app, cx);
    assert!(
        image_bounds("code-readme-markdown-image-0 failed", cx).is_some(),
        "not on GitHub yet: the badge is a card"
    );

    // Shown again soon after: the answer still holds, nothing is asked.
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "/contents/"), 1);

    // Minutes later (the commit was pushed meanwhile), showing it asks again.
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    cx.executor().advance_clock(wait);
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "/contents/"), 2, "asked again");
    let shown =
        image_bounds("code-readme-markdown-image-0 loaded", cx).expect("the badge is drawn");
    assert_eq!(shown.size, size(px(90.), px(20.)));
}

/// The same for a Markdown file that stays open in the viewer: it asked once and kept its
/// cards for as long as it was open, however long ago the commit was pushed. Showing the
/// screen again (or F5) now asks again once the "no rendering" answer is no longer believed.
#[gpui::test]
fn an_open_file_github_cannot_render_yet_is_asked_for_again_after_a_while(cx: &mut TestAppContext) {
    let badge = "https://img.shields.io/badge/License-MIT-yellow.svg";
    let proxied = "https://camo.githubusercontent.com/2fd0/68747470";
    let repo = widgets(&format!(
        "printf README.md #\\x20Widgets\\n\\n![License:\\x20MIT]({badge})\\n\ncommit First"
    ));
    let head = repo.rev_parse("HEAD");
    let request = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/contents/README.md?ref={head}"),
        "headers": { "accept": "application/vnd.github.html+json" }
    });
    let mut missing = json!({ "response": {
        "status": 404, "body": { "message": "No commit found for the ref" }
    } });
    missing["request"] = request.clone();
    let html = format!(
        r#"<article class="markdown-body"><p><img src="{proxied}" alt="License: MIT" data-canonical-src="{badge}"></p></article>"#
    );
    let mut rendered = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.html+json; charset=utf-8" },
        "body_text": html
    } });
    rendered["request"] = request;
    let download = json!({
        "request": { "method": "GET", "url": proxied, "headers": { "range": "bytes=0-10485760" } },
        "response": { "status": 200, "body_bytes": png(90, 20) }
    });
    let wait = std::time::Duration::from_mins(6);
    let mut exchanges = vec![
        missing.to_string(),
        about(),
        contributors(),
        rendered.to_string(),
        download.to_string(),
    ];
    exchanges.extend(badge_polls(wait));
    let (app, transport, cx) = signed_in(repo, exchanges, cx);
    show_code(&app, cx);
    open(&app, None, "README.md", None, cx);
    settle(cx);
    assert!(
        image_bounds("code-markdown-image-0 failed", cx).is_some(),
        "not on GitHub yet: the badge is a card in the open file too"
    );
    assert_eq!(
        asked(&transport, "/contents/"),
        1,
        "the answer the overview got still holds"
    );

    // Minutes later (the commit was pushed meanwhile), the screen shows again with the file
    // still open: the file asks again and draws its badge.
    cx.simulate_keystrokes("ctrl-1");
    settle(cx);
    cx.executor().advance_clock(wait);
    settle(cx);
    show_code(&app, cx);
    assert_eq!(asked(&transport, "/contents/"), 2, "asked again");
    let shown = image_bounds("code-markdown-image-0 loaded", cx).expect("the badge is drawn");
    assert_eq!(shown.size, size(px(90.), px(20.)));
}
