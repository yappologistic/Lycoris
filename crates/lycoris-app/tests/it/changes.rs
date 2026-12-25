//! The Changes screen against real repositories, with git as the oracle: staging from the
//! list and from the diff (hunks and lines, compared with `git apply --cached` of the same
//! selection), discarding and its undo, ignoring, committing (message, amend, co-authors,
//! template, hook and signing failures, commit and push) and undoing the last commit.
//!
//! Undo of staging, driven by keys with `git ls-files -s` as the oracle: Ctrl+Z
//! and Ctrl+Shift+Z over a file, everything and a line; the two-second fold; the refusal
//! after an outside change; and the frame guard that recording happens in the job.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::{Action, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_git::OpKind;
use lycoris_state::NoticeAction;
use lycoris_testkit::{TestRepo, porcelain_status};
use lycoris_theme::metrics;

use crate::support::{TestApp, active_model, notices};

/// `(path, XY)` for every record of `git status`, in git's order.
fn status(repo: &TestRepo) -> Vec<(String, String)> {
    porcelain_status(repo.path())
        .into_iter()
        .map(|entry| (entry.path.to_string(), entry.xy))
        .collect()
}

fn xy(repo: &TestRepo, path: &str) -> String {
    status(repo)
        .into_iter()
        .find(|(entry, _)| entry == path)
        .map_or_else(String::new, |(_, xy)| xy)
}

/// The staged content of `path`.
fn index(repo: &TestRepo, path: &str) -> String {
    repo.git(&["show", &format!(":{path}")])
}

/// The message of `HEAD` as `git log -1 --format=%B` prints it.
fn head_message(repo: &TestRepo) -> String {
    repo.git(&["log", "-1", "--format=%B"])
}

/// Dispatches the action named `name` (`changes::*` actions are crate-private) to the
/// focused element, then lets the jobs and refreshes it caused finish.
fn dispatch(cx: &mut VisualTestContext, name: &str) {
    let action: Box<dyn Action> = cx.update(|_, cx| cx.build_action(name, None)).unwrap();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn has(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.debug_bounds(selector).is_some()
}

/// A repository opened on the Changes screen.
fn open<'a>(script: &str, cx: &'a mut TestAppContext) -> (TestApp, &'a mut VisualTestContext) {
    let (app, cx) = TestApp::with_repo(script, cx);
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes
    );
    (app, cx)
}

const THREE_FILES: &str = "
    write a.txt one
    write b.txt one
    write c.txt one
    commit initial
    write a.txt two
    write b.txt two
    write c.txt two
";

#[gpui::test]
fn the_app_opens_on_changes_with_the_files_listed(cx: &mut TestAppContext) {
    let (_app, cx) = open(THREE_FILES, cx);
    for selector in [
        "changes-row-a.txt",
        "changes-row-b.txt",
        "changes-row-c.txt",
    ] {
        assert!(has(cx, selector), "{selector}");
    }
}

#[gpui::test]
fn the_status_bar_summary_follows_the_screen(cx: &mut TestAppContext) {
    let (_app, cx) = open(THREE_FILES, cx);
    assert!(has(cx, "changes-summary"), "shown on the home screen");
    keys(cx, "ctrl-,");
    assert!(
        !has(cx, "changes-summary"),
        "taken out when the screen is left"
    );
    keys(cx, "ctrl-1");
    assert!(has(cx, "changes-summary"), "back with the screen");
}

#[gpui::test]
fn space_stages_the_selection_and_moves_to_the_next_file(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    keys(cx, "space");
    assert_eq!(
        status(repo),
        [
            ("a.txt".into(), "M.".into()),
            ("b.txt".into(), ".M".into()),
            ("c.txt".into(), ".M".into())
        ]
    );
    // The selection moved on, so the next Space stages b.txt.
    keys(cx, "space");
    assert_eq!(xy(repo, "b.txt"), "M.");
    assert_eq!(xy(repo, "c.txt"), ".M");
    // Space on a staged file unstages it.
    keys(cx, "up space");
    assert_eq!(xy(repo, "b.txt"), ".M");
}

#[gpui::test]
fn stage_all_and_unstage_all_follow_the_index(cx: &mut TestAppContext) {
    let (app, cx) = open(&format!("{THREE_FILES}\nwrite new.txt fresh"), cx);
    let repo = app.repo();
    keys(cx, "ctrl-alt-a");
    assert!(
        status(repo).iter().all(|(_, xy)| xy.ends_with('.')),
        "{:?}",
        status(repo)
    );
    assert_eq!(xy(repo, "new.txt"), "A.");
    keys(cx, "ctrl-alt-shift-a");
    assert_eq!(xy(repo, "a.txt"), ".M");
    assert_eq!(xy(repo, "new.txt"), "??");
}

#[gpui::test]
fn shift_and_ctrl_extend_the_selection_that_space_stages(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    keys(cx, "shift-down space");
    assert_eq!(xy(repo, "a.txt"), "M.");
    assert_eq!(xy(repo, "b.txt"), "M.");
    assert_eq!(xy(repo, "c.txt"), ".M");
    // Ctrl+A selects everything; Space then unstages nothing that is not staged: it stages.
    keys(cx, "ctrl-a space");
    assert_eq!(xy(repo, "c.txt"), "M.");
}

#[gpui::test]
fn clicking_a_row_selects_it(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    click(cx, "changes-row-c.txt");
    keys(cx, "space");
    assert_eq!(xy(app.repo(), "c.txt"), "M.");
    assert_eq!(xy(app.repo(), "a.txt"), ".M");
}

#[gpui::test]
fn split_mode_shows_both_sides_of_a_partially_staged_file(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\\ntwo\ncommit initial\nwrite a.txt ONE\\ntwo\nadd a.txt\nwrite a.txt ONE\\nTWO",
        cx,
    );
    assert_eq!(xy(app.repo(), "a.txt"), "MM");
    let settings = crate::support::app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.staging_mode = lycoris_store::StagingMode::Split,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(has(cx, "changes-staged-a.txt"));
    assert!(has(cx, "changes-unstaged-a.txt"));
    // Space in the Staged section unstages.
    click(cx, "changes-staged-a.txt");
    keys(cx, "space");
    assert_eq!(xy(app.repo(), "a.txt"), ".M");
    assert!(!has(cx, "changes-staged-a.txt"));
}

/// Stages through the diff of the first file: Enter focuses the diff, `down` × `steps`
/// moves the line cursor, Space selects that line and Enter applies the hunk action.
fn stage_one_line(cx: &mut VisualTestContext, steps: usize) {
    keys(cx, "enter");
    for _ in 0..steps {
        keys(cx, "down");
    }
    keys(cx, "space enter");
}

/// `twin` is the same fixture as the app's repository; `patch` the selection as a patch.
fn assert_index_matches_git_apply(
    app: &TestApp,
    twin: &TestRepo,
    path: &str,
    patch: &str,
    reverse: bool,
) {
    let mut args = vec!["apply", "--cached"];
    if reverse {
        args.push("--reverse");
    }
    twin.git_with_stdin(&args, patch.as_bytes());
    assert_eq!(index(app.repo(), path), index(twin, path));
}

const MODIFIED: &str = "write f.txt a\\nb\\nc\ncommit initial\nwrite f.txt a\\nB\\nc";

#[gpui::test]
fn one_line_of_a_modified_file_stages_like_git_apply(cx: &mut TestAppContext) {
    let (app, cx) = open(MODIFIED, cx);
    // Rows: " a", "-b", "+B", " c": three steps reach "+B".
    stage_one_line(cx, 3);
    let twin = TestRepo::script(MODIFIED);
    let patch =
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,4 @@\n a\n b\n+B\n c\n";
    assert_index_matches_git_apply(&app, &twin, "f.txt", patch, false);
    assert_eq!(index(app.repo(), "f.txt"), "a\nb\nB\nc\n");
}

const ADDED: &str = "write keep.txt k\ncommit initial\nwrite new.txt one\\ntwo";

#[gpui::test]
fn one_line_of_an_added_file_stages_like_git_apply(cx: &mut TestAppContext) {
    let (app, cx) = open(ADDED, cx);
    stage_one_line(cx, 1);
    let twin = TestRepo::script(ADDED);
    let patch = "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+one\n";
    assert_index_matches_git_apply(&app, &twin, "new.txt", patch, false);
    assert_eq!(index(app.repo(), "new.txt"), "one\n");
}

const DELETED: &str = "write gone.txt x\\ny\ncommit initial\nrm gone.txt";

#[gpui::test]
fn one_line_of_a_deleted_file_stages_like_git_apply(cx: &mut TestAppContext) {
    let (app, cx) = open(DELETED, cx);
    stage_one_line(cx, 1);
    let twin = TestRepo::script(DELETED);
    let patch =
        "diff --git a/gone.txt b/gone.txt\n--- a/gone.txt\n+++ b/gone.txt\n@@ -1,2 +1 @@\n-x\n y\n";
    assert_index_matches_git_apply(&app, &twin, "gone.txt", patch, false);
    assert_eq!(index(app.repo(), "gone.txt"), "y\n");
}

const RENAMED: &str = "
    write old.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10
    commit initial
    git mv old.txt new.txt
    write new.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\nTEN
    add new.txt
";

#[gpui::test]
fn one_line_of_a_staged_rename_unstages_like_git_apply(cx: &mut TestAppContext) {
    let (app, cx) = open(RENAMED, cx);
    assert_eq!(xy(app.repo(), "new.txt"), "R.");
    // The fully staged rename shows its staged diff: " 7", " 8", " 9", "-10", "+TEN".
    stage_one_line(cx, 5);
    let twin = TestRepo::script(RENAMED);
    let patch = "diff --git a/new.txt b/new.txt\n--- a/new.txt\n+++ b/new.txt\n@@ -7,3 +7,4 @@\n 7\n 8\n 9\n+TEN\n";
    assert_index_matches_git_apply(&app, &twin, "new.txt", patch, true);
    assert_eq!(index(app.repo(), "new.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
}

#[gpui::test]
fn enter_in_the_diff_stages_the_whole_hunk_and_shift_enter_the_file(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\ncommit initial\n\
         write f.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\ntwelve",
        cx,
    );
    keys(cx, "enter down enter");
    // Only the first hunk is staged.
    assert_eq!(xy(app.repo(), "f.txt"), "MM");
    assert!(index(app.repo(), "f.txt").starts_with("one\n"));
    assert!(index(app.repo(), "f.txt").ends_with("\n12\n"));
    keys(cx, "shift-enter");
    assert_eq!(xy(app.repo(), "f.txt"), "M.");
}

#[gpui::test]
fn ctrl_alt_down_in_the_diff_moves_to_the_next_file(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    // The diff follows: Shift+Enter then stages the file now shown, b.txt.
    keys(cx, "enter ctrl-alt-down shift-enter");
    assert_eq!(xy(app.repo(), "a.txt"), ".M");
    assert_eq!(xy(app.repo(), "b.txt"), "M.");
    keys(cx, "ctrl-alt-up shift-enter");
    assert_eq!(xy(app.repo(), "a.txt"), "M.");
}

#[gpui::test]
fn l_hides_the_line_gutter_so_space_selects_nothing(cx: &mut TestAppContext) {
    let (app, cx) = open(MODIFIED, cx);
    keys(cx, "enter l down down down space");
    // Without line selection, Enter has no hunk action either: nothing is staged.
    keys(cx, "enter");
    assert_eq!(xy(app.repo(), "f.txt"), ".M");
    // The cursor kept moving while the gutter was hidden: it is on "+B", which Space selects.
    keys(cx, "l space enter");
    assert_eq!(xy(app.repo(), "f.txt"), "MM");
    assert_eq!(index(app.repo(), "f.txt"), "a\nb\nB\nc\n");
}

/// Performs the Undo of the current toast.
fn undo_toast(cx: &mut VisualTestContext) {
    let notices = notices(cx);
    let toast = notices.read_with(cx, |notices, _| notices.current_toast().cloned());
    let toast = toast.expect("a toast is shown");
    let action = toast
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Undo(_)))
        .cloned()
        .expect("the toast offers Undo");
    cx.update(|window, cx| lycoris_app::notices::perform(&toast, &action, window, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn discarding_a_file_is_undone_by_the_toast(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    keys(cx, "delete");
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert_eq!(xy(repo, "a.txt"), "");
    undo_toast(cx);
    assert_eq!(repo.read("a.txt"), b"two\n");
    assert_eq!(xy(repo, "a.txt"), ".M");
}

#[gpui::test]
fn delete_pressed_twice_at_once_discards_two_files(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();

    // One burst: the list has not refreshed between the two presses.
    keys(cx, "delete delete");

    assert_eq!(xy(repo, "a.txt"), "");
    assert_eq!(xy(repo, "b.txt"), "", "the second press took the next file");
    assert_eq!(xy(repo, "c.txt"), ".M");
}

#[gpui::test]
fn discarding_a_partly_staged_file_says_the_staged_changes_went_too(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit initial\nwrite a.txt two\ngit add a.txt\nwrite a.txt three",
        cx,
    );
    assert_eq!(xy(app.repo(), "a.txt"), "MM");

    keys(cx, "delete");

    assert_eq!(app.repo().read("a.txt"), b"one\n");
    assert_eq!(
        xy(app.repo(), "a.txt"),
        "",
        "index and working tree both reset"
    );
    let notices = notices(cx);
    let toast = notices.read_with(cx, |notices, _| notices.current_toast().cloned());
    assert_eq!(
        toast.expect("a toast is shown").title.as_ref(),
        "Discarded changes in a.txt, staged changes too"
    );
}

#[gpui::test]
fn discarding_lines_is_undone_by_ctrl_z(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write f.txt a\\nb\ncommit initial\nwrite f.txt a\\nb\\nc\\nd",
        cx,
    );
    let repo = app.repo();
    // Rows: " a", " b", "+c", "+d": select "+c" and discard it.
    keys(cx, "enter down down down space delete");
    assert_eq!(repo.read("f.txt"), b"a\nb\nd\n");
    keys(cx, "ctrl-z");
    assert_eq!(repo.read("f.txt"), b"a\nb\nc\nd\n");
}

#[gpui::test]
fn discard_all_is_undone_exactly(cx: &mut TestAppContext) {
    let (app, cx) = open(
        &format!("{THREE_FILES}\nwrite new.txt fresh\nadd b.txt"),
        cx,
    );
    let repo = app.repo();
    let before = status(repo);
    keys(cx, "ctrl-shift-backspace");
    assert_eq!(status(repo), Vec::<(String, String)>::new());
    keys(cx, "ctrl-z");
    assert_eq!(status(repo), before);
    assert_eq!(repo.read("new.txt"), b"fresh\n");
    assert_eq!(repo.read("c.txt"), b"two\n");
}

#[gpui::test]
fn untracked_directories_collapse_to_one_row_that_can_be_ignored(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write keep.txt k\ncommit initial\nwrite build/a.o x\nwrite build/deep/b.o y\nwrite top.txt t",
        cx,
    );
    assert!(has(cx, "changes-row-build"));
    assert!(!has(cx, "changes-row-build/a.o"));
    assert!(has(cx, "changes-row-top.txt"));
    click(cx, "changes-row-build");
    click(cx, "ignore-directory");
    assert_eq!(app.repo().read(".gitignore"), b"/build/\n");
    assert!(!has(cx, "changes-row-build"));
}

#[gpui::test]
fn the_file_menu_ignores_a_file_and_an_extension(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write keep.txt k\ncommit initial\nwrite debug.log x\nwrite notes.txt n",
        cx,
    );
    let open_menu = |cx: &mut VisualTestContext, selector: &'static str| {
        let row = cx.debug_bounds(selector).unwrap();
        cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    };
    // Stage, Discard changes, Ignore file, Ignore all *.log files.
    open_menu(cx, "changes-row-debug.log");
    keys(cx, "down down down down enter");
    assert_eq!(app.repo().read(".gitignore"), b"*.log\n");
    open_menu(cx, "changes-row-notes.txt");
    keys(cx, "down down down enter");
    assert_eq!(app.repo().read(".gitignore"), b"*.log\n/notes.txt\n");
}

/// Types a summary and description into the composer (Ctrl+G, Enter between them).
fn write_message(cx: &mut VisualTestContext, summary: &str, description: &str) {
    keys(cx, "ctrl-g");
    cx.simulate_input(summary);
    if !description.is_empty() {
        keys(cx, "enter");
        cx.simulate_input(description);
    }
    cx.run_until_parked();
}

#[gpui::test]
fn ctrl_enter_commits_the_message_byte_exact_and_clears_the_fields(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    keys(cx, "space");
    write_message(cx, "Back off fetches", "Retries wait longer.\n\n#123 stays");
    keys(cx, "ctrl-enter");
    assert_eq!(
        head_message(repo),
        "Back off fetches\n\nRetries wait longer.\n\n#123 stays\n\n"
    );
    assert_eq!(xy(repo, "a.txt"), "");
    // Focus is back in the list: Space stages the next file.
    keys(cx, "space");
    assert_eq!(xy(repo, "b.txt"), "M.");
    // The fields are empty: committing again needs a new summary.
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]).trim(), "2");
}

#[gpui::test]
fn nothing_is_committed_without_a_summary_or_without_staged_files(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let head = app.repo().rev_parse("HEAD");
    write_message(cx, "Nothing staged", "");
    keys(cx, "ctrl-enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    keys(cx, "escape");
    dispatch(cx, "changes::StageAll");
    keys(cx, "ctrl-g ctrl-a backspace ctrl-enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head);
}

#[gpui::test]
fn amend_prefills_the_message_and_keeps_the_author(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit initial\nwrite a.txt two\n\
         git commit -qam Second '--author=Ada <ada@example.com>'\nwrite a.txt three",
        cx,
    );
    let repo = app.repo();
    let parent = repo.rev_parse("HEAD~1");
    keys(cx, "space");
    dispatch(cx, "changes::AmendLastCommit");
    keys(cx, "ctrl-enter");
    assert_eq!(repo.rev_parse("HEAD~1"), parent);
    assert_eq!(head_message(repo), "Second\n\n");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%an <%ae>"]).trim(),
        "Ada <ada@example.com>"
    );
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "three\n");
}

/// Amend loads the last commit's message when it is ticked. A commit made after that (in a
/// terminal, say) is a different commit: amending must not give it the older message and
/// the staged changes.
#[gpui::test]
fn amend_never_replaces_a_commit_made_after_its_message_was_loaded(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\nwrite b.txt one\ncommit initial\nwrite a.txt two\ncommit Second\n\
         write a.txt three\nwrite b.txt two",
        cx,
    );
    let repo = app.repo();
    dispatch(cx, "changes::StageAll");
    dispatch(cx, "changes::AmendLastCommit");
    // Made outside while Amend is ticked; only `b.txt` goes into it.
    repo.git(&["commit", "-q", "-m", "Third, made outside", "b.txt"]);
    let third = repo.rev_parse("HEAD");
    keys(cx, "ctrl-enter");
    assert_eq!(
        repo.rev_parse("HEAD"),
        third,
        "the commit made outside is still the last one, untouched"
    );
    assert_eq!(head_message(repo), "Third, made outside\n\n");
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]).trim(),
        "a.txt",
        "what was staged for the amend still waits"
    );
}

#[gpui::test]
fn co_authors_from_history_become_trailers(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ngit add a.txt\ngit commit -qm initial '--author=Ada <ada@example.com>'\n\
         write a.txt two",
        cx,
    );
    keys(cx, "space");
    write_message(cx, "Pair work", "");
    click(cx, "co-authors-button");
    cx.simulate_input("ada");
    keys(cx, "enter escape");
    keys(cx, "ctrl-g ctrl-enter");
    assert_eq!(
        head_message(app.repo()),
        "Pair work\n\nCo-authored-by: Ada <ada@example.com>\n\n"
    );
}

#[gpui::test]
fn a_pasted_co_author_with_a_line_break_is_refused(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    keys(cx, "space");
    write_message(cx, "No forged trailers", "");
    click(cx, "co-authors-button");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
        "Eve\nSigned-off-by: Mallory <m@example.com> <eve@example.com>".to_owned(),
    ));
    keys(cx, "ctrl-v");
    assert!(has(cx, "co-author-error"), "refused inline");
    keys(cx, "escape ctrl-g ctrl-enter");
    let message = head_message(app.repo());
    assert_eq!(message, "No forged trailers\n\n");
}

#[gpui::test]
fn a_typed_co_author_without_an_email_blocks_the_commit(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let head = app.repo().rev_parse("HEAD");
    keys(cx, "space");
    write_message(cx, "Half a co-author", "");
    click(cx, "co-authors-button");
    cx.simulate_input("Nobody");
    keys(cx, "ctrl-enter");
    assert!(has(cx, "co-author-error"));
    assert_eq!(app.repo().rev_parse("HEAD"), head);
}

#[gpui::test]
fn commit_template_fills_the_description(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write .gitmessage Why:\\n# a comment git would keep\\n\nwrite a.txt one\ncommit initial\n\
         git config commit.template .gitmessage\nwrite a.txt two",
        cx,
    );
    keys(cx, "space");
    write_message(cx, "Templated", "");
    keys(cx, "ctrl-enter");
    assert_eq!(head_message(app.repo()), "Templated\n\nWhy:\n\n");
}

#[gpui::test]
fn a_failing_pre_commit_hook_shows_inline_and_commits_nothing(cx: &mut TestAppContext) {
    let (app, cx) = open(
        &format!(
            "{THREE_FILES}\nwrite .git/hooks/pre-commit #!/bin/sh\\necho lint failed >&2\\nexit 1\\n\n\
             chmod +x .git/hooks/pre-commit"
        ),
        cx,
    );
    let head = app.repo().rev_parse("HEAD");
    keys(cx, "space");
    write_message(cx, "Blocked by the hook", "");
    keys(cx, "ctrl-enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    assert!(has(cx, "commit-problem"));
    assert_eq!(xy(app.repo(), "a.txt"), "M.", "the staged change stays");
}

#[gpui::test]
fn a_failing_signing_program_shows_inline_and_commits_nothing(cx: &mut TestAppContext) {
    let (app, cx) = open(
        &format!("{THREE_FILES}\ngit config commit.gpgSign true\ngit config gpg.program false"),
        cx,
    );
    let head = app.repo().rev_parse("HEAD");
    keys(cx, "space");
    write_message(cx, "Unsigned", "");
    keys(cx, "ctrl-enter");
    assert_eq!(app.repo().rev_parse("HEAD"), head);
    assert!(has(cx, "commit-problem"));
}

#[gpui::test]
fn undo_last_commit_resets_softly_and_restores_the_message(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit initial\nwrite a.txt two\ncommit Second\\n\\nBody",
        cx,
    );
    let repo = app.repo();
    let first = repo.rev_parse("HEAD~1");
    dispatch(cx, "changes::UndoLastCommit");
    assert_eq!(repo.rev_parse("HEAD"), first);
    assert_eq!(xy(repo, "a.txt"), "M.", "the commit's changes stay staged");
    // The message is back in the composer: committing again reproduces it.
    keys(cx, "ctrl-enter");
    assert_eq!(head_message(repo), "Second\n\nBody\n\n");
}

/// Taking a merge commit back leaves everything it merged staged. With no merge in progress
/// the next commit would have one parent (the merge silently becomes a squash), so the merge
/// is put back: committing again makes the merge commit again.
#[gpui::test]
fn undo_last_commit_on_a_merge_commit_puts_the_merge_back_in_progress(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt base\ncommit first\nswitch -c feature\nwrite f.txt feature\n\
         commit feature work\nswitch main\nwrite m.txt main\ncommit main work\n\
         git merge -q --no-ff --no-edit feature",
        cx,
    );
    let repo = app.repo();
    let (main, feature) = (repo.rev_parse("HEAD^1"), repo.rev_parse("HEAD^2"));
    dispatch(cx, "changes::UndoLastCommit");
    assert_eq!(repo.rev_parse("HEAD"), main);
    assert_eq!(
        xy(repo, "f.txt"),
        "A.",
        "what the merge brought stays staged"
    );
    assert!(
        repo.path().join(".git/MERGE_HEAD").exists(),
        "the merge is in progress again"
    );
    // The message is back in the composer: committing again is the merge, with both parents.
    keys(cx, "ctrl-enter");
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^1", "HEAD^2"]),
        format!("{main}\n{feature}\n")
    );
    assert!(!repo.path().join(".git/MERGE_HEAD").exists());
}

/// A commit made since the app last read the repository (in a terminal, a moment ago) is not
/// the one "Undo last commit" was asked about. Resetting to the parent of the commit the app
/// still shows would take both back; the commit below the new one must survive.
#[gpui::test]
fn undo_last_commit_never_takes_back_a_commit_below_one_made_since(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit initial\nwrite a.txt two\ncommit second",
        cx,
    );
    let repo = app.repo();
    let second = repo.rev_parse("HEAD");
    // Made outside; the app has not read the repository again.
    repo.write("b.txt", "outside\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "-q", "-m", "third, made outside"]);
    dispatch(cx, "changes::UndoLastCommit");
    assert_eq!(
        repo.git_output(&["merge-base", "--is-ancestor", &second, "HEAD"])
            .status
            .code(),
        Some(0),
        "`second` is still in the branch: HEAD is {}",
        repo.git(&["log", "-1", "--format=%s"])
    );
}

#[gpui::test]
fn undo_last_commit_on_a_root_commit_leaves_the_branch_unborn_and_undoes(cx: &mut TestAppContext) {
    let (app, cx) = open("write a.txt one\nwrite b.txt two\ncommit Initial", cx);
    let repo = app.repo();
    let root = repo.rev_parse("HEAD");
    dispatch(cx, "changes::UndoLastCommit");
    assert_ne!(
        repo.git_output(&["rev-parse", "--verify", "HEAD"])
            .status
            .code(),
        Some(0),
        "the branch is unborn again"
    );
    assert_eq!(xy(repo, "a.txt"), "A.", "the root's files stay staged");
    assert_eq!(xy(repo, "b.txt"), "A.");
    keys(cx, "ctrl-z");
    assert_eq!(repo.rev_parse("HEAD"), root, "undo puts the commit back");
}

#[gpui::test]
fn undo_last_commit_is_unavailable_on_an_unborn_branch(cx: &mut TestAppContext) {
    let (app, cx) = open("write a.txt one", cx);
    dispatch(cx, "changes::UndoLastCommit");
    assert_ne!(
        app.repo()
            .git_output(&["rev-parse", "--verify", "HEAD"])
            .status
            .code(),
        Some(0),
        "still unborn"
    );
    let model = active_model(cx).unwrap();
    assert!(model.read_with(cx, |model, _| {
        model.snapshot().unwrap().head.oid().is_none()
    }));
}

#[gpui::test]
fn the_first_commit_works_on_an_unborn_branch(cx: &mut TestAppContext) {
    let (app, cx) = open("write a.txt one", cx);
    keys(cx, "space");
    write_message(cx, "Initial commit", "");
    keys(cx, "ctrl-enter");
    assert_eq!(head_message(app.repo()), "Initial commit\n\n");
}

#[gpui::test]
fn commit_and_push_pushes_after_committing(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit initial\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("write a.txt two");
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();
    keys(cx, "space");
    write_message(cx, "Pushed right away", "");
    keys(cx, "ctrl-shift-enter");
    let head = app.repo().rev_parse("HEAD");
    let branch = app.repo().git(&["branch", "--show-current"]);
    assert_eq!(origin.rev_parse(branch.trim()), head);
}

/// "Commit and push" stopped by a hook still means to push: committing without hooks pushes.
#[gpui::test]
fn commit_and_push_past_a_failing_hook_pushes_too(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit initial\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "write .git/hooks/pre-commit #!/bin/sh\\nexit 1\\n
         chmod +x .git/hooks/pre-commit
         write a.txt two",
    );
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();
    let before = app.repo().rev_parse("HEAD");
    keys(cx, "space");
    write_message(cx, "Past the hook", "");
    keys(cx, "ctrl-shift-enter");
    assert_eq!(app.repo().rev_parse("HEAD"), before, "the hook refused it");
    let button = cx
        .debug_bounds("commit-without-hooks")
        .expect("the way past the hook is offered");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    let head = app.repo().rev_parse("HEAD");
    assert_ne!(head, before);
    let branch = app.repo().git(&["branch", "--show-current"]);
    assert_eq!(origin.rev_parse(branch.trim()), head);
}

/// "Commit and push" on `feature`, which starts at `main`, refused by a hook, and the origin.
fn refused_on_feature(cx: &mut TestAppContext) -> (TestApp, TestRepo, &mut VisualTestContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit initial\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "git switch -q -c feature
         write .git/hooks/pre-commit #!/bin/sh\\nexit 1\\n
         chmod +x .git/hooks/pre-commit
         write a.txt two",
    );
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();
    keys(cx, "space");
    write_message(cx, "For the feature", "");
    keys(cx, "ctrl-shift-enter");
    assert!(cx.debug_bounds("commit-without-hooks").is_some());
    (app, origin, cx)
}

/// The way past a hook belongs to the branch the commit was refused on: after a switch it
/// would commit to the other branch, and push that one.
#[gpui::test]
fn the_way_past_a_hook_goes_with_the_branch_it_was_offered_on(cx: &mut TestAppContext) {
    let (app, origin, cx) = refused_on_feature(cx);
    let before = app.repo().rev_parse("main");

    app.repo().git(&["switch", "-q", "main"]);
    cx.dispatch_action(lycoris_app::Refresh);
    cx.run_until_parked();
    if let Some(button) = cx.debug_bounds("commit-without-hooks") {
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
    }
    assert_eq!(app.repo().rev_parse("main"), before, "nothing goes to main");
    assert_eq!(origin.rev_parse("main"), before);
}

/// Asks for `branch` with the changes there are, as the branch switcher does.
fn queue_switch(
    model: &gpui::Entity<lycoris_state::RepositoryModel>,
    branch: &str,
    cx: &mut gpui::App,
) {
    let target = lycoris_git::CheckoutTarget::Branch(branch.into());
    let job = lycoris_state::Job::local("Switching", move |job| {
        job.repository()
            .checkout(&target, lycoris_git::CarryChanges::Carry)
    });
    model
        .update(cx, |model, cx| model.enqueue(job, cx))
        .detach();
}

/// In one update, before any of it runs: asks for `main`, and presses the way past the hook,
/// which is still on screen. The commit then waits behind the checkout.
fn press_behind_a_switch_to_main(cx: &mut VisualTestContext) {
    let button = cx
        .debug_bounds("commit-without-hooks")
        .expect("the way past the hook is offered")
        .center();
    let model = active_model(cx).unwrap();
    cx.update(|window, cx| {
        queue_switch(&model, "main", cx);
        let down = gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: button,
            click_count: 1,
            ..gpui::MouseDownEvent::default()
        };
        let up = gpui::MouseUpEvent {
            button: MouseButton::Left,
            position: button,
            click_count: 1,
            ..gpui::MouseUpEvent::default()
        };
        window.dispatch_event(gpui::PlatformInput::MouseDown(down), cx);
        window.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
    });
}

/// Nothing is on `main`, here or at `origin`, and a notice says why.
fn nothing_went_to_main(app: &TestApp, origin: &TestRepo, cx: &mut VisualTestContext) {
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "main",
        "the checkout came first"
    );
    let feature = app.repo().rev_parse("feature");
    assert_eq!(app.repo().rev_parse("main"), feature, "nothing on main");
    assert_eq!(origin.rev_parse("main"), feature, "nothing pushed");
    let said = crate::operations::all_notices(cx)
        .iter()
        .any(|notice| format!("{notice:?}").contains("Nothing was committed"));
    assert!(said, "{:?}", crate::operations::all_notices(cx));
}

/// Pressed while a checkout asked for before it still runs, the way past a hook commits and
/// pushes nothing: the job looks where it is.
#[gpui::test]
fn the_way_past_a_hook_never_commits_behind_a_checkout(cx: &mut TestAppContext) {
    let (app, origin, cx) = refused_on_feature(cx);
    press_behind_a_switch_to_main(cx);
    cx.run_until_parked();
    nothing_went_to_main(&app, &origin, cx);
}

/// The same when the press waits for the size check of the staged files first.
#[gpui::test]
fn the_way_past_a_hook_never_commits_elsewhere_after_the_size_check(cx: &mut TestAppContext) {
    let (app, origin, cx) = refused_on_feature(cx);
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
        .and_then(|view| view.downcast::<lycoris_app::changes::Changes>().ok())
        .expect("the Changes screen");
    app.repo().write("b.txt", "new\n");
    let stage = cx
        .update(|_, cx| cx.build_action("changes::StageAll", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(stage, cx));
    while !screen.read_with(cx, lycoris_app::changes::Changes::is_measuring_staged_files) {
        assert!(cx.executor().tick(), "the staged files are measured");
    }
    press_behind_a_switch_to_main(cx);
    cx.run_until_parked();
    nothing_went_to_main(&app, &origin, cx);
}

/// An ordinary commit too goes to the branch its button named, or nowhere.
#[gpui::test]
fn a_commit_never_lands_on_a_branch_checked_out_before_its_turn(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit first\nbranch topic\nwrite a.txt two",
        cx,
    );
    let before = app.repo().rev_parse("topic");
    keys(cx, "space");
    write_message(cx, "For main", "");
    let model = active_model(cx).unwrap();
    cx.update(|window, cx| {
        queue_switch(&model, "topic", cx);
        window.dispatch_keystroke(Keystroke::parse("ctrl-enter").unwrap(), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "topic"
    );
    assert_eq!(app.repo().rev_parse("topic"), before);
    assert_eq!(app.repo().rev_parse("main"), before);
    // The message is still there, for the branch shown now.
    keys(cx, "ctrl-enter");
    assert_eq!(
        app.repo()
            .git(&["log", "-1", "--format=%s", "topic"])
            .trim(),
        "For main"
    );
}

#[gpui::test]
fn a_clean_repository_shows_the_empty_state_and_keeps_keys_working(cx: &mut TestAppContext) {
    let (app, cx) = open("write a.txt one\ncommit initial", cx);
    assert!(has(cx, "changes-empty"));
    // The focus the shell gave the screen is drawn without a list, so keys still dispatch.
    keys(cx, "ctrl-,");
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Settings
    );
}

#[gpui::test]
fn lines_at_a_missing_final_newline_stage_to_the_exact_bytes(cx: &mut TestAppContext) {
    // Neither side ends in a newline: the patch carries git's "No newline" markers.
    let (app, cx) = open("printf f.txt a\\nb\ncommit initial\nprintf f.txt a\\nB", cx);
    // Rows: " a", "-b", "+B" (the first step reaches " a"): select both changed lines, then
    // stage them.
    keys(cx, "enter down down space down space enter");
    assert_eq!(index(app.repo(), "f.txt"), "a\nB");
    assert_eq!(xy(app.repo(), "f.txt"), "M.");
}

const CRLF: &str = "write f.txt a\\r\\nb\\r\\nc\\r\ncommit initial\nwrite f.txt a\\r\\nB\\r\\nc\\r";

#[gpui::test]
fn one_line_of_a_crlf_file_stages_like_git_apply(cx: &mut TestAppContext) {
    let (app, cx) = open(CRLF, cx);
    // Rows: " a", "-b", "+B", " c": three steps reach "+B".
    stage_one_line(cx, 3);
    let twin = TestRepo::script(CRLF);
    let patch = "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n\
                 @@ -1,3 +1,4 @@\n a\r\n b\r\n+B\r\n c\r\n";
    assert_index_matches_git_apply(&app, &twin, "f.txt", patch, false);
    assert_eq!(index(app.repo(), "f.txt"), "a\r\nb\r\nB\r\nc\r\n");
}

/// A fixture with `count` untracked files at the root, after one commit.
fn untracked_files(count: usize) -> String {
    let mut script = String::from("write keep.txt k\ncommit initial\n");
    for n in 0..count {
        writeln!(script, "write f{n:02}.txt {n}").unwrap();
    }
    script
}

fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

#[gpui::test]
fn discarding_more_than_fifty_files_asks_first(cx: &mut TestAppContext) {
    let (app, cx) = open(&untracked_files(51), cx);
    let repo = app.repo();
    keys(cx, "ctrl-shift-backspace");
    assert!(dialog_open(&app, cx), "the bulk discard asks");
    assert!(
        repo.path().join("f50.txt").exists(),
        "nothing is discarded yet"
    );
    keys(cx, "escape");
    assert!(!dialog_open(&app, cx));
    assert_eq!(status(repo).len(), 51, "Cancel keeps everything");

    keys(cx, "ctrl-shift-backspace enter");
    assert!(!dialog_open(&app, cx));
    assert_eq!(status(repo), Vec::<(String, String)>::new());
    keys(cx, "ctrl-z");
    assert_eq!(status(repo).len(), 51, "and it is still undoable");
}

#[gpui::test]
fn discarding_more_than_ten_megabytes_asks_first(cx: &mut TestAppContext) {
    let (app, cx) = open("write keep.txt k\ncommit initial", cx);
    let big = vec![b'x'; 11 * 1024 * 1024];
    std::fs::write(app.repo().path().join("big.bin"), big).unwrap();
    keys(cx, "f5");
    keys(cx, "ctrl-shift-backspace");
    assert!(dialog_open(&app, cx), "one large file asks too");
    assert!(app.repo().path().join("big.bin").exists());
}

#[gpui::test]
fn ignoring_a_file_offers_undo(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write .gitignore *.tmp\nwrite keep.txt k\ncommit initial\nwrite notes.txt n",
        cx,
    );
    let row = cx.debug_bounds("changes-row-notes.txt").unwrap();
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    // Stage, Discard changes, Ignore file.
    keys(cx, "down down down enter");
    assert_eq!(app.repo().read(".gitignore"), b"*.tmp\n/notes.txt\n");
    let toast = notices(cx).read_with(cx, |notices, _| notices.current_toast().cloned());
    assert_eq!(
        toast.map(|toast| toast.title.to_string()).as_deref(),
        Some("Added to .gitignore")
    );
    undo_toast(cx);
    assert_eq!(app.repo().read(".gitignore"), b"*.tmp\n");
    assert_eq!(xy(app.repo(), "notes.txt"), "??");
    let undone = notices(cx).read_with(cx, |notices, _| notices.current_toast().cloned());
    assert_eq!(
        undone.map(|toast| toast.title.to_string()).as_deref(),
        Some("Undid the ignore"),
        "recorded as an ignore, not as a discard"
    );
}

/// "Ignore only for me" writes the file's rule to `.git/info/exclude`: the file leaves the
/// list and `.gitignore` stays as it was.
#[gpui::test]
fn ignoring_a_file_only_for_me_leaves_the_gitignore_alone(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write .gitignore *.tmp\nwrite keep.txt k\ncommit initial\nwrite notes.txt n",
        cx,
    );
    let row = cx.debug_bounds("changes-row-notes.txt").unwrap();
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    // Stage, Discard changes, Ignore file, Ignore all *.txt files, Ignore only for me.
    keys(cx, "down down down down down enter");
    let exclude = std::fs::read_to_string(app.repo().path().join(".git/info/exclude")).unwrap();
    assert!(
        exclude.ends_with("\n/notes.txt\n") || exclude == "/notes.txt\n",
        "{exclude:?}"
    );
    assert_eq!(app.repo().read(".gitignore"), b"*.tmp\n");
    assert_eq!(status(app.repo()), Vec::<(String, String)>::new());
    let toast = notices(cx).read_with(cx, |notices, _| notices.current_toast().cloned());
    assert_eq!(
        toast.map(|toast| toast.title.to_string()).as_deref(),
        Some("Added to .git/info/exclude")
    );
    assert!(
        cx.debug_bounds("changes-row-notes.txt").is_none(),
        "the file left the list"
    );
}

#[gpui::test]
fn ignoring_a_file_with_wildcard_characters_ignores_only_it(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write keep.txt k\ncommit initial\nwrite notes[1].md a\nwrite notes1.md b",
        cx,
    );
    let row = cx.debug_bounds("changes-row-notes[1].md").unwrap();
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    keys(cx, "down down down enter");
    assert_eq!(app.repo().read(".gitignore"), b"/notes\\[1].md\n");
    let untracked: Vec<String> = status(app.repo())
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(untracked, [".gitignore", "notes1.md"], "git agrees");
}

#[gpui::test]
fn committing_with_staged_files_hidden_by_the_filter_asks_once(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    let head = repo.rev_parse("HEAD");
    keys(cx, "ctrl-alt-a ctrl-l");
    cx.simulate_input("a.txt");
    cx.run_until_parked();
    write_message(cx, "All three", "");
    keys(cx, "ctrl-enter");
    assert_eq!(
        repo.rev_parse("HEAD"),
        head,
        "the first Ctrl+Enter only asks"
    );
    assert!(has(cx, "commit-problem"));
    keys(cx, "ctrl-enter");
    assert_ne!(repo.rev_parse("HEAD"), head);
    assert_eq!(
        status(repo),
        Vec::<(String, String)>::new(),
        "hidden files too"
    );
}

#[gpui::test]
fn the_question_about_hidden_files_can_be_turned_off(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let settings = crate::support::app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.ask_before_committing_hidden = false,
                cx,
            );
        });
    });
    let repo = app.repo();
    let head = repo.rev_parse("HEAD");
    keys(cx, "ctrl-alt-a ctrl-l");
    cx.simulate_input("a.txt");
    cx.run_until_parked();
    write_message(cx, "All three", "");
    keys(cx, "ctrl-enter");
    assert_ne!(repo.rev_parse("HEAD"), head, "the first Ctrl+Enter commits");
    assert_eq!(status(repo), Vec::<(String, String)>::new());
}

#[gpui::test]
fn a_detached_head_warns_that_commits_are_on_no_branch(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\n\
         git checkout --detach HEAD~1\nwrite a.txt three",
        cx,
    );
    assert!(has(cx, "detached-warning"));
    keys(cx, "space");
    write_message(cx, "Detached work", "");
    keys(cx, "ctrl-enter");
    assert_eq!(head_message(app.repo()), "Detached work\n\n");
    assert_eq!(app.repo().git(&["branch", "--show-current"]).trim(), "");
}

#[gpui::test]
fn shift_f10_opens_the_cursor_rows_menu(cx: &mut TestAppContext) {
    let (app, cx) = open("write keep.txt k\ncommit initial\nwrite notes.txt n", cx);
    keys(cx, "shift-f10");
    // The same menu a right click opens (Stage, Discard changes, Ignore file); opened from
    // the keyboard it starts on its first entry.
    keys(cx, "down down enter");
    assert_eq!(app.repo().read(".gitignore"), b"/notes.txt\n");
}

#[gpui::test]
fn ctrl_9_and_ctrl_8_resize_the_file_list_within_its_limits(cx: &mut TestAppContext) {
    let (_app, cx) = open("write keep.txt k\ncommit initial\nwrite notes.txt n", cx);
    let width = |cx: &mut VisualTestContext| {
        cx.debug_bounds("changes-row-notes.txt")
            .expect("the row is drawn")
            .size
            .width
    };
    let before = width(cx);
    keys(cx, "ctrl-9");
    assert_eq!(width(cx), before + metrics::PANE_RESIZE_STEP);
    keys(cx, "ctrl-8 ctrl-8");
    assert_eq!(width(cx), before - metrics::PANE_RESIZE_STEP);
    for _ in 0..100 {
        keys(cx, "ctrl-9");
    }
    let widest = width(cx);
    keys(cx, "ctrl-9");
    assert_eq!(width(cx), widest, "the list stops at its maximum width");
}

// Undo of staging.

/// `git ls-files -s`: every index entry as mode, object, stage and path.
fn ls_files(repo: &TestRepo) -> String {
    repo.git(&["ls-files", "-s"])
}

/// The kinds of the active repository's undo entries, newest first.
fn undo_entries(cx: &mut VisualTestContext) -> Vec<OpKind> {
    let model = active_model(cx).expect("a repository is open");
    model.read_with(cx, |model, _| {
        model
            .undo_history()
            .iter()
            .map(|entry| entry.kind)
            .collect()
    })
}

/// The sentence of the newest notice.
fn toast(cx: &mut VisualTestContext) -> String {
    notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .last()
            .map_or_else(String::new, |notice| notice.title.to_string())
    })
}

/// Lets `time` pass on the executor's clock, which is what stage actions are timed by.
fn wait(cx: &mut VisualTestContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

/// Longer than the window in which stage actions fold into one entry.
const PAST_THE_FOLD: Duration = Duration::from_secs(3);

#[gpui::test]
fn ctrl_z_takes_back_a_stage_and_ctrl_shift_z_stages_it_again(cx: &mut TestAppContext) {
    let (app, cx) = open(&format!("{THREE_FILES}\nwrite new.txt fresh"), cx);
    let repo = app.repo();
    let clean = ls_files(repo);

    // A whole file, with Space. The file is edited afterwards: undo is about the index.
    keys(cx, "space");
    let one = ls_files(repo);
    assert_eq!(xy(repo, "a.txt"), "M.");
    assert_eq!(undo_entries(cx), [OpKind::Stage]);
    repo.write("a.txt", "three\n");
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), clean, "Ctrl+Z takes the stage back");
    assert_eq!(repo.read("a.txt"), b"three\n", "and leaves the file alone");
    assert_eq!(toast(cx), "Undid the staging change");
    keys(cx, "ctrl-shift-z");
    assert_eq!(ls_files(repo), one, "Ctrl+Shift+Z stages it again");
    assert_eq!(
        index(repo, "a.txt"),
        "two\n",
        "as it was staged, not as it is now"
    );
    assert_eq!(toast(cx), "Redid the staging change");
    assert_eq!(repo.read("a.txt"), b"three\n");

    // Everything, with Ctrl+Alt+A; then everything unstaged, with Ctrl+Alt+Shift+A.
    wait(cx, PAST_THE_FOLD);
    keys(cx, "ctrl-alt-a");
    let all = ls_files(repo);
    assert_eq!(xy(repo, "new.txt"), "A.");
    assert_ne!(all, one);
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), one, "stage all is one undo");
    keys(cx, "ctrl-shift-z");
    assert_eq!(ls_files(repo), all);
    wait(cx, PAST_THE_FOLD);
    keys(cx, "ctrl-alt-shift-a");
    assert_eq!(ls_files(repo), clean);
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), all, "unstage all is one undo");
    keys(cx, "ctrl-shift-z");
    assert_eq!(ls_files(repo), clean);

    // One line, in the diff of the file under the cursor.
    wait(cx, PAST_THE_FOLD);
    stage_one_line(cx, 1);
    let line = ls_files(repo);
    assert_ne!(line, clean);
    let touched = status(repo)
        .iter()
        .filter(|(_, xy)| !xy.starts_with('.') && xy != "??")
        .count();
    assert_eq!(touched, 1, "one file has a line staged: {:?}", status(repo));
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), clean, "Ctrl+Z takes the line back");
    keys(cx, "ctrl-shift-z");
    assert_eq!(ls_files(repo), line);
}

#[gpui::test]
fn stage_actions_on_one_path_within_two_seconds_are_one_entry(cx: &mut TestAppContext) {
    let (app, cx) = open(
        "write f.txt a\\nb\nwrite g.txt one\ncommit initial\n\
         write f.txt a\\nb\\nc\\nd\nwrite g.txt two",
        cx,
    );
    let repo = app.repo();
    let clean = ls_files(repo);

    // More than two seconds apart, a stage and its unstage are two entries, two undos.
    keys(cx, "space");
    assert_eq!(xy(repo, "f.txt"), "M.");
    let staged = ls_files(repo);
    wait(cx, Duration::from_millis(2500));
    keys(cx, "up space");
    assert_eq!(ls_files(repo), clean);
    assert_eq!(undo_entries(cx), [OpKind::Stage, OpKind::Stage]);
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), staged);
    keys(cx, "ctrl-z");
    assert_eq!(ls_files(repo), clean);
    assert_eq!(undo_entries(cx), []);

    // Within two seconds they fold, and a fold back to the start leaves nothing to undo.
    wait(cx, PAST_THE_FOLD);
    keys(cx, "up space");
    assert_eq!(ls_files(repo), staged);
    assert_eq!(undo_entries(cx), [OpKind::Stage]);
    wait(cx, Duration::from_millis(1500));
    keys(cx, "up space");
    assert_eq!(ls_files(repo), clean);
    assert_eq!(undo_entries(cx), []);

    // A line, then half a second later the rest of the file: one entry, one Ctrl+Z.
    wait(cx, PAST_THE_FOLD);
    // Rows of f.txt: " a", " b", "+c", "+d": three steps reach "+c".
    keys(cx, "up");
    stage_one_line(cx, 3);
    assert_eq!(index(repo, "f.txt"), "a\nb\nc\n");
    assert_eq!(undo_entries(cx), [OpKind::Stage]);
    wait(cx, Duration::from_millis(500));
    keys(cx, "shift-enter");
    assert_eq!(index(repo, "f.txt"), "a\nb\nc\nd\n");
    assert_eq!(undo_entries(cx), [OpKind::Stage], "the two are one entry");
    // Another path inside the window is an entry of its own.
    keys(cx, "ctrl-alt-a");
    assert_eq!(xy(repo, "g.txt"), "M.");
    assert_eq!(undo_entries(cx), [OpKind::Stage, OpKind::Stage]);
    keys(cx, "ctrl-z");
    assert_eq!(xy(repo, "g.txt"), ".M");
    assert_eq!(index(repo, "f.txt"), "a\nb\nc\nd\n");
    keys(cx, "ctrl-z");
    assert_eq!(
        ls_files(repo),
        clean,
        "one press takes back the line and the file"
    );
    keys(cx, "ctrl-shift-z");
    assert_eq!(index(repo, "f.txt"), "a\nb\nc\nd\n");
}

#[gpui::test]
fn ctrl_z_refuses_a_stage_that_was_changed_outside_and_says_why(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    // An older operation first: a.txt discarded.
    keys(cx, "delete");
    assert_eq!(repo.read("a.txt"), b"one\n");
    keys(cx, "space");
    let staged: Vec<String> = status(repo)
        .into_iter()
        .filter(|(_, xy)| xy == "M.")
        .map(|(path, _)| path)
        .collect();
    let [staged] = staged.as_slice() else {
        panic!("Space staged one file: {staged:?}");
    };
    assert_eq!(undo_entries(cx), [OpKind::Stage, OpKind::Discard]);

    // In a terminal the file is staged with other content.
    repo.write(staged, "outside\n");
    repo.git(&["add", staged]);
    let outside = ls_files(repo);
    keys(cx, "ctrl-z");
    assert_eq!(
        ls_files(repo),
        outside,
        "the outside change is not clobbered"
    );
    assert_eq!(index(repo, staged), "outside\n");
    assert_eq!(toast(cx), "what is staged changed since");
    assert_eq!(
        repo.read("a.txt"),
        b"one\n",
        "and nothing older was undone instead"
    );

    // The stale entry is gone, so the next press reaches the discard.
    assert_eq!(undo_entries(cx), [OpKind::Discard]);
    keys(cx, "ctrl-z");
    assert_eq!(repo.read("a.txt"), b"two\n");
    assert_eq!(ls_files(repo), outside);
}

/// Makes every git process run with `repo`'s home log its start to a file, and returns the
/// file. The app runs git with that home.
fn trace_git(repo: &TestRepo) -> PathBuf {
    let log = repo.home().join("git-trace.log");
    let config = repo.home().join(".gitconfig");
    let mut text = std::fs::read_to_string(&config).unwrap();
    let _ = write!(text, "[trace2]\n\tnormalTarget = {}\n", log.display());
    std::fs::write(&config, text).unwrap();
    log
}

/// How many git processes have started since [`trace_git`].
fn git_started(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(" start "))
        .count()
}

/// Counts the spans named `name` opened while it is the thread's subscriber: how a test
/// sees that an engine call ran (`Repository::capture_index` is instrumented).
struct SpanCounter {
    name: &'static str,
    opened: Arc<AtomicUsize>,
}

impl tracing::Subscriber for SpanCounter {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_span() && metadata.name() == self.name
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        self.opened.fetch_add(1, Ordering::Relaxed);
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, _: &tracing::Event<'_>) {}

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Frame rule of staging: recording a stage for undo costs the key press nothing.
/// In the press's own turn the job is queued and that is all: no git process starts, the
/// index is not read for the record (`Repository::capture_index` does not run), nothing is
/// stored, and the turn fits the frame budget over a 3,000-file index. The capture and the
/// entry come from the job, off the UI thread, and a plain stage starts no git process
/// besides its own `git add` and the refresh's reads (no keep-alive refs).
///
/// The key goes through `dispatch_keystroke`, which returns when the press's own turn is
/// over (`simulate_keystrokes` would run the job too).
#[gpui::test]
fn staging_is_recorded_off_the_ui_thread(cx: &mut TestAppContext) {
    const PRESSES: usize = 12;
    let repo = TestRepo::new();
    for file in 0..3_000 {
        let dir = repo.path().join(format!("src/d{:02}", file % 50));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("f{file:04}.txt")), "one\n").unwrap();
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "initial"]);
    for file in 0..PRESSES {
        repo.write(&format!("src/d{file:02}/f{file:04}.txt"), "two\n");
    }
    let trace = trace_git(&repo);
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();
    let repo = app.repo();
    let model = active_model(cx).expect("a repository is open");
    let entries =
        |cx: &mut VisualTestContext| model.read_with(cx, |model, _| model.undo_history().len());

    let captures = Arc::new(AtomicUsize::new(0));
    let counter = tracing::Dispatch::new(SpanCounter {
        name: "capture_index",
        opened: Arc::clone(&captures),
    });
    let mut turns = Vec::new();
    let mut jobs = Vec::new();
    for press in 0..PRESSES {
        let started = git_started(&trace);
        let index = std::fs::read(repo.path().join(".git/index")).unwrap();
        let begun = Instant::now();
        tracing::dispatcher::with_default(&counter, || {
            cx.update(|window, cx| {
                window.dispatch_keystroke(Keystroke::parse("space").unwrap(), cx)
            });
        });
        turns.push(begun.elapsed());

        // The press's own turn: queued, and nothing else.
        assert_eq!(git_started(&trace), started, "no git in the press's turn");
        assert_eq!(
            captures.load(Ordering::Relaxed),
            press,
            "the index is not read for the record on the UI thread"
        );
        assert_eq!(
            entries(cx),
            press,
            "nothing is recorded in the press's turn"
        );
        assert_eq!(
            std::fs::read(repo.path().join(".git/index")).unwrap(),
            index,
            "the index is untouched in the press's turn"
        );
        assert!(
            model.read_with(cx, |model, _| model.is_busy()),
            "the stage is queued"
        );

        // The job: the capture, the stage and the entry, off the UI thread.
        let begun = Instant::now();
        tracing::dispatcher::with_default(&counter, || cx.run_until_parked());
        jobs.push(begun.elapsed());
        assert_eq!(
            captures.load(Ordering::Relaxed),
            press + 1,
            "captured in the job"
        );
        assert_eq!(entries(cx), press + 1, "recorded by the job");
        // Each press its own entry: past the fold window (they are on different paths anyway).
        wait(cx, PAST_THE_FOLD);
    }
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"])
            .lines()
            .count(),
        PRESSES,
        "every press staged its file"
    );
    assert_eq!(
        repo.git(&["for-each-ref", "refs/lycoris/oplog"]),
        "",
        "recording a plain stage writes no ref"
    );

    turns.sort();
    jobs.sort();
    let (median, slowest) = (turns[turns.len() / 2], turns[turns.len() - 1]);
    eprintln!(
        "stage key presses over a 3,000-file index: turn median {median:?}, slowest \
         {slowest:?}; job and refresh median {:?}",
        jobs[jobs.len() / 2]
    );
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(50)
    } else {
        Duration::from_micros(8_300)
    };
    assert!(
        median <= budget,
        "stage key presses: median {median:?}, slowest {slowest:?}"
    );
}

// Rank 5: the empty screen's one button names the real next step.

/// The app on the pull request fixture's clone (`feature` checked out, `origin` a GitHub
/// URL pushed to a bare repository), nobody signed in, with `setup` run first. The bare
/// repository is returned so it lives as long as the test pushes to it.
fn clean_clone(
    publish: bool,
    setup: impl FnOnce(&TestRepo),
    cx: &mut TestAppContext,
) -> (
    TestApp,
    TestRepo,
    Arc<lycoris_github::ReplayTransport>,
    &mut VisualTestContext,
) {
    let (repo, bare) = crate::pull_requests::fixture(publish);
    setup(&repo);
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &[], None, cx);
    cx.run_until_parked();
    assert!(has(cx, "changes-empty"), "nothing to commit");
    (app, bare, transport, cx)
}

/// Which of the empty screen's buttons is drawn.
fn next_step(cx: &mut VisualTestContext) -> Vec<&'static str> {
    [
        "empty-publish",
        "empty-pull",
        "empty-push",
        "empty-create-pull-request",
        "empty-open-editor",
    ]
    .into_iter()
    .filter(|selector| cx.debug_bounds(selector).is_some())
    .collect()
}

#[gpui::test]
fn the_empty_state_offers_to_publish_a_branch_without_an_upstream(cx: &mut TestAppContext) {
    let (app, _bare, transport, cx) = clean_clone(false, |_| {}, cx);
    assert_eq!(next_step(cx), ["empty-publish"]);
    assert!(transport.requests().is_empty(), "GitHub was asked nothing");

    // The button is the command: the branch is pushed and tracked.
    click(cx, "empty-publish");
    let said: Vec<String> = notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .map(|notice| format!("{}: {:?}", notice.title, notice.detail))
            .collect()
    });
    assert_eq!(
        app.repo()
            .git(&[
                "for-each-ref",
                "--format=%(upstream:short)",
                "refs/heads/feature"
            ])
            .trim(),
        "origin/feature",
        "the branch is published: {said:?}"
    );
    // Pushed, but nobody is signed in: no pull request to offer, so back to the editor.
    assert_eq!(next_step(cx), ["empty-open-editor"]);
}

#[gpui::test]
fn the_empty_state_offers_to_pull_when_the_branch_is_behind(cx: &mut TestAppContext) {
    let (_app, _bare, transport, cx) = clean_clone(
        true,
        |repo| {
            repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
        },
        cx,
    );
    assert_eq!(next_step(cx), ["empty-pull"]);
    assert!(transport.requests().is_empty(), "GitHub was asked nothing");
}

#[gpui::test]
fn the_empty_state_offers_to_push_when_the_branch_is_ahead(cx: &mut TestAppContext) {
    let (_app, _bare, transport, cx) =
        clean_clone(true, |repo| repo.run("write c.txt three\ncommit More"), cx);
    assert_eq!(next_step(cx), ["empty-push"]);
    assert!(transport.requests().is_empty(), "GitHub was asked nothing");
}

/// A pushed branch of a GitHub repository without a pull request: the button offers one,
/// from what the title bar's indicator already knows. Every request made is one of the
/// indicator's own; the button adds none.
#[gpui::test]
fn the_empty_state_offers_a_pull_request_once_the_branch_is_pushed(cx: &mut TestAppContext) {
    use crate::pull_requests::{PULLS, get, no_rules};
    let (repo, _bare) = crate::pull_requests::fixture(true);
    let pushed = repo.rev_parse("feature");
    let base = format!("https://api.github.com/repos/ada/widgets/commits/{pushed}");
    let exchanges = vec![
        crate::repositories::viewer(),
        get(PULLS, serde_json::json!([])),
        get(
            &format!("{base}/check-runs?per_page=100"),
            serde_json::json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{base}/status?per_page=100"),
            serde_json::json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules("feature"),
    ];
    let (_app, transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    cx.run_until_parked();
    assert_eq!(
        next_step(cx),
        ["empty-open-editor"],
        "signed out, GitHub is not in the picture"
    );
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    assert!(has(cx, "pull-request-create"), "the title bar offers it");
    assert_eq!(next_step(cx), ["empty-create-pull-request"]);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A clean clone of `ada/widgets` whose default branch is `trunk` (`origin/HEAD` names it),
/// with `trunk` and `main` both pushed and tracked, on `branch`, signed in; GitHub knows no
/// pull request from it. Returns the empty screen's button once everything settled.
fn trunk_clone_next_step(branch: &str, cx: &mut TestAppContext) -> Vec<&'static str> {
    use crate::pull_requests::{get, no_rules};
    let (repo, _bare) = crate::pull_requests::fixture(true);
    repo.git(&["switch", "-q", "-c", "trunk", "main"]);
    repo.git(&["push", "-q", "-u", "origin", "trunk"]);
    repo.git(&["branch", "-q", "--set-upstream-to", "origin/main", "main"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    repo.git(&["switch", "-q", branch]);
    let tip = repo.rev_parse(branch);
    let base = format!("https://api.github.com/repos/ada/widgets/commits/{tip}");
    let exchanges = vec![
        crate::repositories::viewer(),
        get(
            &format!(
                "https://api.github.com/repos/ada/widgets/pulls?head=ada%3A{branch}\
                 &state=all&sort=updated&direction=desc&per_page=10"
            ),
            serde_json::json!([]),
        ),
        get(
            &format!("{base}/check-runs?per_page=100"),
            serde_json::json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{base}/status?per_page=100"),
            serde_json::json!({ "state": "pending", "statuses": [] }),
        ),
        no_rules(branch),
    ];
    let (_app, transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    assert!(has(cx, "changes-empty"), "nothing to commit");
    assert!(
        has(cx, "pull-request-create"),
        "the title bar offers a pull request"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    next_step(cx)
}

/// The default branch is the one the clone recorded for its remote, not a guess by name: in
/// a repository whose default is `trunk`, `trunk` is not offered a pull request...
#[gpui::test]
fn the_empty_state_offers_no_pull_request_from_a_default_branch_named_trunk(
    cx: &mut TestAppContext,
) {
    assert_eq!(trunk_clone_next_step("trunk", cx), ["empty-open-editor"]);
}

/// ...and `main`, an ordinary branch there, is.
#[gpui::test]
fn the_empty_state_offers_a_pull_request_from_main_when_trunk_is_the_default(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        trunk_clone_next_step("main", cx),
        ["empty-create-pull-request"]
    );
}

// Rank 14.

/// A double-click: a click, then a second press and release that the platform counts as
/// the second of the pair.
fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
    let position = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
        .center();
    cx.simulate_click(position, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
}

/// What the stand-in editor logged once it ran, read a moment later so a launch too many
/// shows as well.
fn editor_launches(log: &Path) -> Vec<String> {
    fn sleep(duration: Duration) {
        #[expect(
            clippy::disallowed_methods,
            reason = "waits on a real process the app started"
        )]
        std::thread::sleep(duration);
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.lines().count() >= 1 {
            sleep(Duration::from_millis(300));
            let text = std::fs::read_to_string(log).unwrap_or_default();
            return text.lines().map(str::to_owned).collect();
        }
        assert!(Instant::now() < deadline, "the editor never ran");
        sleep(Duration::from_millis(10));
    }
}

/// Double-clicking a changed file opens it in the editor, once; a deleted file has nothing
/// to open and starts nothing; a single click only selects.
#[gpui::test]
fn double_clicking_a_file_opens_it_in_the_editor_once(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = tempfile::tempdir().unwrap();
    let log = bin.path().join("launches");
    let editor = bin.path().join("zed");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n", log.display());
    std::fs::write(&editor, script).unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = bin.path().to_owned();
    let env: crate::repositories::EnvFor = Box::new(move |home| {
        let mut paths = vec![dir];
        #[expect(
            clippy::disallowed_methods,
            reason = "puts the stand-in editor first on PATH and keeps git findable"
        )]
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let joined = std::env::join_paths(paths).unwrap();
        lycoris_git::GitEnv::hermetic(home).with_var("PATH", joined)
    });
    let repo = TestRepo::script(
        "write a.txt one\nwrite gone.txt x\ncommit initial\nwrite a.txt two\nrm gone.txt",
    );
    let (app, _transport, cx) = crate::repositories::open_app(Some(repo), &[], Some(env), cx);
    cx.update(|_, cx| {
        let settings = lycoris_app::AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
        });
    });
    cx.run_until_parked();

    click(cx, "changes-row-a.txt");
    double_click(cx, "changes-row-gone.txt");
    assert!(!log.exists(), "one click, and a deleted file, open nothing");
    double_click(cx, "changes-row-a.txt");
    let launches = editor_launches(&log);
    let file = std::fs::canonicalize(app.repo().path())
        .unwrap()
        .join("a.txt");
    assert_eq!(launches, [file.to_string_lossy()], "one launch, of a.txt");
}

/// Cancel in the task list stops a commit: nothing is committed, nothing is reported as failed
/// or offered for undo, and the message waits in the fields for the next try.
#[gpui::test]
fn a_cancelled_commit_keeps_the_message_and_leaves_nothing_to_undo(cx: &mut TestAppContext) {
    let (app, cx) = open(THREE_FILES, cx);
    let repo = app.repo();
    let head = repo.rev_parse("HEAD");
    keys(cx, "space");
    write_message(cx, "Second thoughts", "Not yet");

    // Cancels the commit as the task list shows it running.
    let tasks = crate::support::app_state(cx, |state, _| state.tasks.clone());
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = cancelled.clone();
    let cancelling = cx.update(|_, cx| {
        cx.observe(&tasks, move |tasks, cx| {
            tasks.update(cx, |tasks, _| {
                let committing = tasks.running().find(|task| task.label == "Committing");
                if let Some(id) = committing.map(|task| task.id)
                    && tasks.cancel(id)
                {
                    count.set(count.get() + 1);
                }
            });
        })
    });
    keys(cx, "ctrl-enter");
    assert!(cancelled.get() > 0, "the running commit can be cancelled");
    drop(cancelling);
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(xy(repo, "a.txt"), "M.", "the change stays staged");
    assert!(!has(cx, "commit-problem"));
    let notices =
        crate::support::app_state(cx, |state, cx| state.notices.read(cx).notices().to_vec());
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(repo.git(&["for-each-ref", "refs/lycoris"]), "");

    keys(cx, "ctrl-enter");
    assert_eq!(head_message(repo), "Second thoughts\n\nNot yet\n\n");
}
