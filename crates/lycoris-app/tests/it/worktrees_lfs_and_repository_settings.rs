//! Worktrees, Git LFS, submodules and repository settings, with speed guards.
//!
//! - **Worktrees:** Ctrl+Alt+W lists the main worktree and the linked ones from memory (no
//!   `git worktree list` when it opens) and Enter switches; a listed worktree becomes active
//!   with its snapshot in the same update; the repository switcher draws worktrees under
//!   their repository; Ctrl+Shift+W creates one on a new or an existing branch and refuses a
//!   branch checked out elsewhere without asking git; a dirty worktree is removed only after
//!   "Remove and stash changes", which stashes first; one with submodules is offered the same
//!   stash-then-force removal and is kept while a submodule holds unpushed work; move and
//!   prune match `git worktree list`.
//! - **Repository settings:** the Remotes tab matches `git remote -v`, a URL git cannot read
//!   is refused before anything is written and "Save anyway" writes it; the Identity tab
//!   names the file each value comes from (`git config --show-origin` oracle) and saves an
//!   override for this repository; an account's identity is written only when its button is
//!   clicked; the editor override is stored and cleared.
//! - **Submodules:** the Submodules tab matches `git submodule status` and draws a button
//!   only where a state calls for one; submodules behind the recorded commit show a banner
//!   whose button updates them, one the user moved on purpose shows none and is left alone;
//!   `submodule.recurse` keeps the banner away; a repository without submodules never starts
//!   `git submodule`.
//! - **Scan a folder:** 40 repositories among 2,000 folders all arrive in the checklist,
//!   nested ones are skipped, the one already listed is marked and cannot be ticked, and
//!   "Add 39 repositories" adds 39; results arrive while the walk is held at a gate, closing
//!   the dialog stops the walk, and the list is driven from the keyboard.
//! - **Create from a template:** the dialog lists the templates and owners from one read per
//!   run (the GitHub crate's fixtures), a refusal shows in the dialog and starts no clone,
//!   and a created repository is cloned from the URL GitHub returned, once the remote lists
//!   a branch.
//! - **LFS banners:** a repository that uses LFS says so when `git-lfs` is missing ("Copy
//!   command" copies the install command and nothing else), offers "Set up Git LFS" when its
//!   hooks are missing (`git lfs install --local`, hook file oracle), and a repository
//!   without `filter=lfs` never starts `git lfs`.

use std::path::{Path, PathBuf};

use gpui::{Entity, Render, TestAppContext, VisualTestContext};
use lycoris_app::lfs::{
    COPY_COMMAND_ACTION, INITIALIZE_ACTION, INITIALIZE_TITLE, MISSING_TITLE, package_hint,
};
use lycoris_app::repositories::scan::{self, ScanDialog};
use lycoris_app::repositories::settings::{
    GeneralTab, IdentityTab, RemotesTab, RepositorySettings, SettingsTab, SubmoduleCommand,
    SubmodulesTab,
};
use lycoris_app::repositories::submodules::{OUT_OF_DATE_TITLE, UPDATE_SUBMODULES_ACTION};
use lycoris_app::repositories::template_dialog::{READY_WAITS, STILL_EMPTY, TemplateDialog};
use lycoris_app::repositories::{self, main_switcher};
use lycoris_app::worktrees::{
    self, BranchMode, MoveWorktreeDialog, NewWorktreeDialog, Prune, STASHED_NOTE,
    SUBMODULES_QUESTION, WorktreeSwitcher,
};
use lycoris_app::{AppState, Shell};
use lycoris_git::command_log;
use lycoris_state::{Notice, NoticeAction, Placement, Severity};
use lycoris_testkit::{TestRepo, ToolPath};

use crate::support::{Dirs, TestApp, active_model, app_state, notices, test_services};

/// A repository on `main` with the branches `free`, `other` and `topic`, the last two
/// checked out in the linked worktrees `../wt-other` and `../wt-topic`.
const WORKTREES: &str = "write a.txt one
commit first
branch free
branch other
branch topic
git worktree add ../wt-other other
git worktree add ../wt-topic topic";

/// The folder beside the fixture repository called `name`.
fn beside(app: &TestApp, name: &str) -> PathBuf {
    app.repo().path().parent().unwrap().join(name)
}

/// The dialog the shell shows, as a `V`.
fn dialog<V: Render>(app: &TestApp, cx: &mut VisualTestContext) -> Entity<V> {
    app.shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .expect("a dialog is open")
        .downcast::<V>()
        .unwrap_or_else(|_| panic!("the open dialog is of another kind"))
}

fn dialog_is_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

fn active_path(cx: &mut VisualTestContext) -> PathBuf {
    let model = active_model(cx).expect("a repository is active");
    model.read_with(cx, |model, _| model.path().to_owned())
}

/// git's own list: each worktree's folder and branch.
fn git_worktrees(repo: &TestRepo) -> Vec<(PathBuf, Option<String>)> {
    repo.git(&["worktree", "list", "--porcelain"])
        .split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .map(str::to_owned)
            };
            (
                PathBuf::from(field("worktree ").unwrap()),
                field("branch refs/heads/"),
            )
        })
        .collect()
}

/// The engine's git processes since log position `since` whose line contains `needle`.
fn processes_since(since: u64, needle: &str) -> usize {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.contains(needle))
        .count()
}

fn notice_titles(cx: &mut VisualTestContext) -> Vec<String> {
    notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect()
    })
}

#[gpui::test]
fn the_worktree_switcher_lists_from_memory_and_enter_switches(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let main = app.repo().path().to_owned();
    let since = command_log().recorded();

    cx.simulate_keystrokes("ctrl-alt-w");

    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    let rows = switcher.read_with(cx, WorktreeSwitcher::rows);
    let shown: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.title.to_string(),
                row.path.clone(),
                row.is_main,
                row.is_current,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("main".to_owned(), main.clone(), true, true),
            ("other".to_owned(), beside(&app, "wt-other"), false, false),
            ("topic".to_owned(), beside(&app, "wt-topic"), false, false),
        ]
    );
    assert_eq!(
        processes_since(since, "worktree list"),
        0,
        "the switcher draws the list held in memory; opening it reads nothing"
    );
    cx.simulate_keystrokes("escape");
    assert!(!dialog_is_open(&app, cx));

    // Pressed in one burst, nothing runs between the keys: the list Enter acts on is the
    // one of the dialog's first frame.
    cx.simulate_keystrokes("ctrl-alt-w down enter");
    cx.run_until_parked();

    assert!(!dialog_is_open(&app, cx));
    assert_eq!(active_path(cx), beside(&app, "wt-other"));
    // From a linked worktree the list is the same, and that worktree is the current one.
    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    let rows = switcher.read_with(cx, WorktreeSwitcher::rows);
    let current: Vec<_> = rows
        .iter()
        .map(|row| (row.path.clone(), row.is_current))
        .collect();
    assert_eq!(
        current,
        [
            (main, false),
            (beside(&app, "wt-other"), true),
            (beside(&app, "wt-topic"), false),
        ]
    );
}

#[gpui::test]
fn the_filter_narrows_the_list_and_dirty_dots_arrive_after_it_opens(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    std::fs::write(beside(&app, "wt-topic").join("scratch.txt"), "untracked").unwrap();

    cx.simulate_keystrokes("ctrl-alt-w");
    cx.run_until_parked();

    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    let dirty: Vec<_> = switcher
        .read_with(cx, WorktreeSwitcher::rows)
        .into_iter()
        .map(|row| (row.title.to_string(), row.dirty))
        .collect();
    assert_eq!(
        dirty,
        [
            ("main".to_owned(), Some(false)),
            ("other".to_owned(), Some(false)),
            ("topic".to_owned(), Some(true)),
        ]
    );

    cx.simulate_input("TOP");
    let rows = switcher.read_with(cx, WorktreeSwitcher::rows);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title.as_ref(), "topic");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(active_path(cx), beside(&app, "wt-topic"));
}

#[gpui::test]
fn switching_to_a_listed_worktree_shows_its_snapshot_in_the_same_update(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let (main, topic) = (app.repo().path().to_owned(), beside(&app, "wt-topic"));
    // The first switch adds the worktree to the list and opens it.
    cx.update(|_, cx| worktrees::switch_to(&topic, cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx), topic);
    cx.update(|_, cx| worktrees::switch_to(&main, cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx), main);

    cx.update(|_, cx| {
        worktrees::switch_to(&topic, cx);
        // Nothing in the background has run: this is what the next frame draws.
        let workspace = AppState::global(cx).workspace.read(cx);
        let active = workspace
            .active(cx)
            .expect("a repository is active")
            .read(cx);
        assert_eq!(active.path(), topic, "active in the update that switched");
        let snapshot = active.snapshot().expect("its last snapshot is kept");
        assert_eq!(
            snapshot.head.branch_name().map(ToString::to_string),
            Some("topic".to_owned())
        );
    });
}

#[gpui::test]
fn the_repository_switcher_draws_worktrees_under_their_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let main_id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    for name in ["wt-topic", "wt-other"] {
        let path = beside(&app, name);
        cx.update(|_, cx| worktrees::switch_to(&path, cx));
        cx.run_until_parked();
    }

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();

    let popover = cx
        .update(|_, cx| main_switcher(cx))
        .and_then(|switcher| switcher.read_with(cx, |switcher, _| switcher.popover().cloned()))
        .expect("Ctrl+T opens the repository switcher");
    assert_eq!(
        popover.read_with(cx, |popover, _| popover.listed()),
        ["# Local", "repo", "wt-topic", "wt-other"],
        "each worktree directly below its repository, in the order they were added"
    );
    let nested: Vec<_> = popover.read_with(cx, |popover, _| {
        popover.rows().map(|row| row.worktree_of).collect()
    });
    assert_eq!(nested, [None, Some(main_id), Some(main_id)]);
}

#[gpui::test]
fn a_new_worktree_goes_beside_the_repository_on_a_new_branch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let expected = beside(&app, "repo-worktrees").join("feature/login");

    cx.simulate_keystrokes("ctrl-shift-w");
    let new = dialog::<NewWorktreeDialog>(&app, cx);
    assert_eq!(new.read_with(cx, |new, _| new.mode()), BranchMode::New);
    cx.simulate_input("feature/login");
    assert_eq!(
        new.read_with(cx, |new, cx| new.path_field().read(cx).text().to_owned()),
        expected.to_str().unwrap(),
        "the folder follows the branch name"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(!dialog_is_open(&app, cx), "{:?}", notice_titles(cx));
    assert!(
        git_worktrees(app.repo()).contains(&(expected.clone(), Some("feature/login".to_owned()))),
        "{:?}",
        git_worktrees(app.repo())
    );
    assert_eq!(
        app.repo().rev_parse("feature/login"),
        app.repo().rev_parse("main"),
        "the new branch starts at the current one"
    );
    assert_eq!(
        active_path(cx),
        expected,
        "the app switched to the new worktree"
    );
}

#[gpui::test]
fn a_branch_checked_out_elsewhere_is_refused_without_asking_git(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    cx.simulate_keystrokes("ctrl-shift-w");
    let new = dialog::<NewWorktreeDialog>(&app, cx);
    new.update(cx, |new, cx| new.set_mode(BranchMode::Existing, cx));

    let options: Vec<_> = new
        .read_with(cx, NewWorktreeDialog::options)
        .into_iter()
        .map(|option| {
            (
                option.name.to_string(),
                option.checked_out_in.map(|at| at.to_string()),
            )
        })
        .collect();
    let at = |path: &Path| Some(path.to_str().unwrap().to_owned());
    assert_eq!(
        options,
        [
            ("free".to_owned(), None),
            ("main".to_owned(), at(app.repo().path())),
            ("other".to_owned(), at(&beside(&app, "wt-other"))),
            ("topic".to_owned(), at(&beside(&app, "wt-topic"))),
        ]
    );

    // ↓ twice: "other", which is checked out in its own worktree.
    let since = command_log().recorded();
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        new.read_with(cx, |new, _| new.error().map(ToString::to_string)),
        Some(format!(
            "Checked out in {}",
            beside(&app, "wt-other").display()
        ))
    );
    assert_eq!(
        processes_since(since, "worktree add"),
        0,
        "git was never asked"
    );
    assert!(dialog_is_open(&app, cx));

    // Back up to "free": that one works, in its default folder.
    cx.simulate_keystrokes("up up enter");
    cx.run_until_parked();
    let expected = beside(&app, "repo-worktrees").join("free");
    assert!(!dialog_is_open(&app, cx), "{:?}", notice_titles(cx));
    assert!(git_worktrees(app.repo()).contains(&(expected.clone(), Some("free".to_owned()))));
    assert_eq!(active_path(cx), expected);
}

/// The branch list of "New worktree" follows the highlight from the keyboard.
#[gpui::test]
fn the_branch_list_of_a_new_worktree_scrolls_to_the_highlighted_branch(cx: &mut TestAppContext) {
    let branches = (1..=20)
        .map(|n| format!("\nbranch b-{n:02}"))
        .collect::<Vec<_>>()
        .concat();
    let (app, cx) = TestApp::with_repo(&format!("write a.txt one\ncommit first{branches}"), cx);
    cx.simulate_keystrokes("ctrl-shift-w");
    let new = dialog::<NewWorktreeDialog>(&app, cx);
    new.update(cx, |new, cx| new.set_mode(BranchMode::Existing, cx));
    let in_view = |row: &'static str, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let list = cx
            .debug_bounds("worktree-branches")
            .expect("the list is drawn");
        let row = cx.debug_bounds(row).expect("the row is laid out");
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(!in_view("worktree-branch-20", cx));
    assert!(cx.debug_bounds("worktree-branch-row-0").is_some());
    let drawn = cx.debug_bounds("worktree-branch-row-20");
    assert!(drawn.is_none(), "a branch out of view is not drawn");
    // Up from the first row goes to the last.
    cx.simulate_keystrokes("up");
    assert!(in_view("worktree-branch-20", cx));
    cx.simulate_keystrokes("down");
    assert!(in_view("worktree-branch-0", cx));
}

/// The worktree switcher's list follows the highlight from the keyboard.
#[gpui::test]
fn the_worktree_switcher_scrolls_to_the_highlighted_worktree(cx: &mut TestAppContext) {
    let worktrees = (1..=12)
        .map(|n| format!("\nbranch b-{n:02}\ngit worktree add ../wt-{n:02} b-{n:02}"))
        .collect::<Vec<_>>()
        .concat();
    let (app, cx) = TestApp::with_repo(&format!("write a.txt one\ncommit first{worktrees}"), cx);
    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    assert_eq!(switcher.read_with(cx, WorktreeSwitcher::rows).len(), 13);
    let in_view = |row: &'static str, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let list = cx
            .debug_bounds("worktree-switcher-list")
            .expect("the list is drawn");
        let row = cx.debug_bounds(row).expect("the row is laid out");
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(!in_view("worktree-row-12", cx));
    // Up from the first row goes to the last.
    cx.simulate_keystrokes("up");
    assert!(in_view("worktree-row-12", cx));
}

/// Reads the active repository again, as after something changed it in a terminal.
fn reread(cx: &mut VisualTestContext) {
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();
}

/// A worktree or branch made in a terminal while a dialog is open moves the rows. The
/// highlight stays on what the user chose, so "Remove" and Enter act on that.
#[gpui::test]
fn the_worktree_dialogs_keep_the_chosen_row_when_the_list_changes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    cx.simulate_keystrokes("ctrl-alt-w down down");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    let chosen = |cx: &mut VisualTestContext| {
        switcher.read_with(cx, |switcher, cx| {
            let at = switcher.highlighted(cx).map(|row| row.path);
            let rows = switcher.rows(cx);
            (
                rows.iter().position(|row| Some(&row.path) == at.as_ref()),
                at,
            )
        })
    };
    let topic = beside(&app, "wt-topic");
    assert_eq!(chosen(cx), (Some(2), Some(topic.clone())));
    app.repo()
        .git(&["worktree", "add", "-b", "aaa", "../wt-aaa"]);
    reread(cx);
    assert_eq!(chosen(cx), (Some(3), Some(topic)));
    cx.simulate_keystrokes("escape");

    cx.simulate_keystrokes("ctrl-shift-w");
    let new = dialog::<NewWorktreeDialog>(&app, cx);
    new.update(cx, |new, cx| new.set_mode(BranchMode::Existing, cx));
    // The branches: aaa, free, main, other, topic.
    cx.simulate_keystrokes("down");
    app.repo().git(&["branch", "early"]);
    reread(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!dialog_is_open(&app, cx), "{:?}", notice_titles(cx));
    let made = beside(&app, "repo-worktrees").join("free");
    assert!(git_worktrees(app.repo()).contains(&(made, Some("free".to_owned()))));
}

/// A chosen worktree or branch that is gone leaves nothing chosen: "Remove" and Enter must not
/// act on the row that took its place.
#[gpui::test]
fn a_chosen_worktree_or_branch_that_is_gone_leaves_nothing_chosen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    cx.simulate_input("wt-");
    cx.simulate_keystrokes("down");
    let chosen = |cx: &mut VisualTestContext| {
        switcher.read_with(cx, |switcher, cx| {
            switcher.highlighted(cx).map(|row| row.path)
        })
    };
    let gone = chosen(cx).expect("the second match is chosen");
    app.repo()
        .git(&["worktree", "remove", gone.to_str().unwrap()]);
    reread(cx);
    let rows = switcher.read_with(cx, WorktreeSwitcher::rows);
    assert!(rows.iter().any(|row| row.path != gone), "a match is left");
    assert_eq!(chosen(cx), None);
    let left = git_worktrees(app.repo());
    switcher.update_in(cx, WorktreeSwitcher::remove_highlighted);
    cx.run_until_parked();
    assert_eq!(git_worktrees(app.repo()), left, "no other one is removed");
    cx.simulate_keystrokes("down");
    assert!(chosen(cx).is_some(), "the arrows choose again");
    cx.simulate_keystrokes("escape");

    cx.simulate_keystrokes("ctrl-shift-w");
    let new = dialog::<NewWorktreeDialog>(&app, cx);
    new.update(cx, |new, cx| new.set_mode(BranchMode::Existing, cx));
    cx.simulate_input("free");
    cx.run_until_parked();
    app.repo().git(&["branch", "a-free-one"]);
    app.repo().git(&["branch", "-D", "free"]);
    reread(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(git_worktrees(app.repo()), left, "no other branch is taken");
    assert_eq!(
        new.read_with(cx, |new, _| new.error().cloned()).as_deref(),
        Some("Choose a branch")
    );
}

#[gpui::test]
fn a_dirty_worktree_is_removed_only_after_force_and_its_changes_are_stashed(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let topic = beside(&app, "wt-topic");
    std::fs::write(topic.join("a.txt"), "edited\n").unwrap();
    std::fs::write(topic.join("scratch.txt"), "untracked\n").unwrap();

    cx.simulate_keystrokes("ctrl-alt-w down down");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    cx.update(|window, cx| {
        switcher.update(cx, |switcher, cx| switcher.remove_highlighted(window, cx));
    });
    cx.run_until_parked();

    // git refused; the app asks before forcing.
    assert!(topic.exists(), "nothing is removed before the confirmation");
    assert!(dialog_is_open(&app, cx), "the confirmation is open");
    assert_eq!(app.repo().git(&["stash", "list"]), "");

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(!topic.exists());
    assert!(
        !git_worktrees(app.repo())
            .iter()
            .any(|(path, _)| *path == topic)
    );
    let stashes = app.repo().git(&["stash", "list"]);
    assert!(
        stashes.contains("Lycoris: before removing worktree"),
        "{stashes}"
    );
    let stashed = app
        .repo()
        .git(&["stash", "show", "-p", "--include-untracked", "stash@{0}"]);
    assert!(stashed.contains("+edited"), "{stashed}");
    assert!(stashed.contains("+untracked"), "{stashed}");
    assert_eq!(
        app.repo().git(&["branch", "--list", "topic"]).trim(),
        "topic",
        "the branch is kept"
    );
    let titles = notice_titles(cx);
    assert!(
        titles.iter().any(|title| title.ends_with(STASHED_NOTE)),
        "{titles:?}"
    );
}

/// A worktree git calls clean can still hold ignored files (an `.env`, build
/// output) that removing it deletes for good. Remove asks first, as it does for changes.
#[gpui::test]
fn a_worktree_with_ignored_files_is_removed_only_after_a_confirmation(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let topic = beside(&app, "wt-topic");
    std::fs::write(app.repo().path().join(".git/info/exclude"), ".env\n").unwrap();
    std::fs::write(topic.join(".env"), "SECRET=1\n").unwrap();

    cx.simulate_keystrokes("ctrl-alt-w down down");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    cx.update(|window, cx| {
        switcher.update(cx, |switcher, cx| switcher.remove_highlighted(window, cx));
    });
    cx.run_until_parked();

    assert!(
        topic.join(".env").exists(),
        "nothing is deleted before the confirmation"
    );
    assert!(dialog_is_open(&app, cx), "the confirmation is open");

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(!topic.exists());
    assert_eq!(
        app.repo().git(&["branch", "--list", "topic"]).trim(),
        "topic",
        "the branch is kept"
    );
}

/// A worktree whose folder is gone has a next step in the switcher, and only then.
#[gpui::test]
fn the_switcher_offers_to_prune_only_while_a_worktree_is_missing(cx: &mut TestAppContext) {
    let repo = TestRepo::script(WORKTREES);
    std::fs::remove_dir_all(repo.path().parent().unwrap().join("wt-other")).unwrap();
    let (app, cx) = TestApp::with(repo, cx);

    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    assert!(switcher.read_with(cx, WorktreeSwitcher::offers_prune));
    cx.simulate_keystrokes("escape");

    cx.dispatch_action(Prune);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    assert!(!switcher.read_with(cx, WorktreeSwitcher::offers_prune));
}

/// Gives the linked worktree `wt-topic` the submodule `deps/lib`, committed there, and
/// returns the library it is a clone of.
fn give_topic_a_submodule(app: &TestApp) -> TestRepo {
    let library = TestRepo::script("write lib.txt one\ncommit lib one");
    let repo = app.repo();
    repo.git(&["config", "--global", "protocol.file.allow", "always"]);
    let topic = beside(app, "wt-topic");
    let (at, url) = (topic.to_str().unwrap(), library.path().to_str().unwrap());
    repo.git(&["-C", at, "submodule", "--quiet", "add", url, "deps/lib"]);
    repo.git(&["-C", at, "commit", "-q", "-m", "add the submodule"]);
    library
}

/// Asks to remove the third row of the worktree switcher, `wt-topic`.
fn ask_to_remove_topic(app: &TestApp, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-alt-w down down");
    let switcher = dialog::<WorktreeSwitcher>(app, cx);
    cx.update(|window, cx| {
        switcher.update(cx, |switcher, cx| switcher.remove_highlighted(window, cx));
    });
    cx.run_until_parked();
}

/// Git removes a worktree with submodules only when forced. The app offers its own
/// stash-then-force removal; it does not send the user off to delete the folder, which
/// would lose whatever is in it.
#[gpui::test]
fn a_worktree_with_submodules_offers_the_stash_then_force_removal(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let _library = give_topic_a_submodule(&app);
    let topic = beside(&app, "wt-topic");

    // Clean, so the submodule is the only thing in git's way.
    ask_to_remove_topic(&app, cx);

    assert!(topic.exists(), "nothing is removed before the confirmation");
    assert!(
        cx.debug_bounds("confirm-dialog").is_some(),
        "the removal is offered: {:?}",
        notice_titles(cx)
    );
    let titles = notice_titles(cx);
    assert!(
        !titles.iter().any(|title| title.contains("submodule")),
        "and no notice sends the user off to delete the folder: {titles:?}"
    );
    // An edit made while the question is open is stashed like any other.
    std::fs::write(topic.join("a.txt"), "edited\n").unwrap();

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(!topic.exists(), "{:?}", notice_titles(cx));
    assert!(
        !git_worktrees(app.repo())
            .iter()
            .any(|(path, _)| *path == topic)
    );
    // The worktree's own edit went into a stash first.
    let stashed = app.repo().git(&["stash", "show", "-p", "stash@{0}"]);
    assert!(stashed.contains("+edited"), "{stashed}");
    let titles = notice_titles(cx);
    assert!(
        titles.iter().any(|title| title.ends_with(STASHED_NOTE)),
        "{titles:?}"
    );
}

/// A linked worktree keeps its submodules' repositories inside its own git folder, so
/// forcing the removal deletes commits made in a submodule that were pushed nowhere. The
/// app refuses, says which submodule, and removes nothing.
#[gpui::test]
fn a_worktree_whose_submodule_holds_unpushed_commits_is_kept(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let _library = give_topic_a_submodule(&app);
    let topic = beside(&app, "wt-topic");
    let submodule = topic.join("deps/lib");
    let inside = submodule.to_str().unwrap();
    std::fs::write(submodule.join("lib.txt"), "local work\n").unwrap();
    app.repo()
        .git(&["-C", inside, "commit", "-q", "-a", "-m", "local only"]);
    let local_only = app.repo().git(&["-C", inside, "rev-parse", "HEAD"]);

    ask_to_remove_topic(&app, cx);
    assert!(dialog_is_open(&app, cx), "the removal is offered");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(topic.exists(), "the worktree is kept");
    assert_eq!(
        app.repo().git(&["-C", inside, "rev-parse", "HEAD"]),
        local_only,
        "and so is the commit"
    );
    assert_eq!(
        app.repo().git(&["stash", "list"]),
        "",
        "nothing was stashed"
    );
    let titles = notice_titles(cx);
    assert!(
        titles
            .iter()
            .any(|title| title.contains("wasn't removed") && title.contains("deps/lib")),
        "{titles:?}"
    );
    assert!(
        SUBMODULES_QUESTION.contains("submodules"),
        "the question names what is special about this worktree"
    );
}

#[gpui::test]
fn the_main_worktree_and_the_current_one_cannot_be_removed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let before = git_worktrees(app.repo());

    // The highlight starts on the worktree the user is in, here the main one.
    cx.simulate_keystrokes("ctrl-alt-w");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    cx.update(|window, cx| {
        switcher.update(cx, |switcher, cx| switcher.remove_highlighted(window, cx));
    });
    cx.run_until_parked();

    assert!(dialog_is_open(&app, cx), "nothing happened");
    assert_eq!(git_worktrees(app.repo()), before);
}

/// Closing a dialog while git works does not stop git, so what follows still happens: a new
/// worktree is announced (and nothing switches), and a moved one keeps its list entry.
#[gpui::test]
fn closing_a_worktree_dialog_while_git_works_loses_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let (main, topic) = (app.repo().path().to_owned(), beside(&app, "wt-topic"));

    cx.simulate_keystrokes("ctrl-shift-w");
    cx.simulate_input("feature/login");
    cx.simulate_keystrokes("enter escape");
    cx.run_until_parked();
    let added = beside(&app, "repo-worktrees").join("feature/login");
    assert!(git_worktrees(app.repo()).contains(&(added, Some("feature/login".to_owned()))));
    assert_eq!(active_path(cx), main, "nobody waited for it");
    let titles = notice_titles(cx);
    assert!(
        titles.contains(&"Added worktree login".to_owned()),
        "{titles:?}"
    );

    cx.update(|_, cx| worktrees::switch_to(&topic, cx));
    cx.run_until_parked();
    let topic_id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    cx.update(|_, cx| worktrees::switch_to(&main, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-w");
    cx.simulate_input("topic");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    switcher.update(cx, WorktreeSwitcher::move_highlighted);
    cx.run_until_parked();
    let moving = dialog::<MoveWorktreeDialog>(&app, cx);
    moving.update(cx, |moving, cx| {
        moving
            .field()
            .update(cx, |field, cx| field.set_text("moved/topic", cx));
    });
    cx.simulate_keystrokes("enter escape");
    cx.run_until_parked();
    let moved = beside(&app, "moved").join("topic");
    assert!(moved.exists());
    let listed_at = app_state(cx, |state, cx| {
        let workspace = state.workspace.read(cx);
        workspace
            .repository(topic_id, cx)
            .map(|model| model.read(cx).path().to_owned())
    });
    assert_eq!(listed_at, Some(moved), "the list entry followed the folder");
}

/// What git refused after the dialog was closed is said with its reason in the title, the only
/// part of a notice a toast draws.
#[gpui::test]
fn a_worktree_refused_after_its_dialog_closed_says_why(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    cx.simulate_keystrokes("ctrl-shift-w");
    cx.simulate_input("feature/login");
    let taken = beside(&app, "repo-worktrees").join("feature/login");
    std::fs::create_dir_all(&taken).unwrap();
    std::fs::write(taken.join("mine.txt"), "mine").unwrap();
    cx.simulate_keystrokes("enter escape");
    cx.run_until_parked();

    let titles = notice_titles(cx);
    let refused = "The worktree wasn't added: That folder already exists and isn't empty";
    assert!(titles.contains(&refused.to_owned()), "{titles:?}");
}

#[gpui::test]
fn moving_a_worktree_keeps_its_entry_and_pruning_forgets_missing_ones(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(WORKTREES, cx);
    let (main, topic) = (app.repo().path().to_owned(), beside(&app, "wt-topic"));
    // List the worktree, then go back to the main one to move it from there.
    cx.update(|_, cx| worktrees::switch_to(&topic, cx));
    cx.run_until_parked();
    let topic_id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    cx.update(|_, cx| worktrees::switch_to(&main, cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-alt-w down down");
    let switcher = dialog::<WorktreeSwitcher>(&app, cx);
    switcher.update(cx, WorktreeSwitcher::move_highlighted);
    cx.run_until_parked();
    let moving = dialog::<MoveWorktreeDialog>(&app, cx);
    assert_eq!(
        moving.read_with(cx, |moving, cx| moving.field().read(cx).text().to_owned()),
        topic.to_str().unwrap()
    );
    // A relative path is taken beside where the worktree is now.
    moving.update(cx, |moving, cx| {
        moving
            .field()
            .update(cx, |field, cx| field.set_text("moved/topic", cx));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let moved = beside(&app, "moved").join("topic");
    assert!(!dialog_is_open(&app, cx), "{:?}", notice_titles(cx));
    assert!(git_worktrees(app.repo()).contains(&(moved.clone(), Some("topic".to_owned()))));
    assert!(!topic.exists());
    let listed_at = app_state(cx, |state, cx| {
        let workspace = state.workspace.read(cx);
        workspace
            .repository(topic_id, cx)
            .map(|model| model.read(cx).path().to_owned())
    });
    assert_eq!(listed_at, Some(moved), "the list entry followed the folder");

    // A worktree whose folder was deleted by hand is forgotten by "Prune worktrees".
    std::fs::remove_dir_all(beside(&app, "wt-other")).unwrap();
    cx.dispatch_action(Prune);
    cx.run_until_parked();

    assert!(
        !git_worktrees(app.repo())
            .iter()
            .any(|(path, _)| *path == beside(&app, "wt-other"))
    );
    let titles = notice_titles(cx);
    assert!(
        titles.contains(&"Pruned 1 worktree".to_owned()),
        "{titles:?}"
    );
}

/// A main window over `repo` whose git runs with `tools` as its whole `PATH`.
fn open_with_tools<'a>(
    repo: &TestRepo,
    tools: &ToolPath,
    dirs: &Dirs,
    cx: &'a mut TestAppContext,
) -> (Entity<Shell>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        let mut services = test_services(Some(dirs.paths.clone()), Some(repo.home()), cx);
        services.options.env = services
            .options
            .env
            .clone()
            .with_var("PATH", tools.path_var());
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (shell, cx)
}

/// The banners the active repository shows.
fn banners(cx: &mut VisualTestContext) -> Vec<Notice> {
    let repo = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    notices(cx).read_with(cx, |notices, _| {
        notices.banners(Some(repo)).cloned().collect()
    })
}

const USES_LFS: &str = "write .gitattributes *.bin filter=lfs diff=lfs merge=lfs -text
commit first";

#[gpui::test]
fn a_repository_that_uses_lfs_says_so_when_the_tool_is_missing(cx: &mut TestAppContext) {
    let repo = TestRepo::script(USES_LFS);
    let (tools, dirs) = (ToolPath::without_git_lfs(), Dirs::new());
    let (_shell, cx) = open_with_tools(&repo, &tools, &dirs, cx);

    let shown = banners(cx);

    assert_eq!(shown.len(), 1, "{shown:?}");
    let banner = &shown[0];
    assert!(banner.title.starts_with(MISSING_TITLE), "{}", banner.title);
    assert!(
        banner.title.contains("git-lfs"),
        "it names the package to install: {}",
        banner.title
    );
    assert_eq!(banner.severity, Severity::Warning);
    assert_eq!(banner.placement, Placement::Banner);
    // It never blocks: the repository is open and usable.
    assert!(
        active_model(cx)
            .unwrap()
            .read_with(cx, |model, _| model.snapshot().is_some())
    );
}

/// "Copy command" exists only when there is a command, and copies the command alone,
/// never the sentence around it.
#[gpui::test]
fn the_missing_lfs_banner_copies_the_install_command_and_nothing_else(cx: &mut TestAppContext) {
    let repo = TestRepo::script(USES_LFS);
    let (tools, dirs) = (ToolPath::without_git_lfs(), Dirs::new());
    let (_shell, cx) = open_with_tools(&repo, &tools, &dirs, cx);
    // What the machine the test runs on installs it with, if the app knows.
    let command = package_hint(&std::fs::read_to_string("/etc/os-release").unwrap_or_default());

    let shown = banners(cx);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let banner = shown[0].clone();
    let copy = NoticeAction::Custom(COPY_COMMAND_ACTION.into());

    assert_eq!(
        banner.actions.contains(&copy),
        command.is_some(),
        "{:?}",
        banner.actions
    );
    assert_eq!(banner.detail.as_deref(), command);
    if let Some(command) = command {
        assert!(banner.title.ends_with(command), "{}", banner.title);
        cx.update(|window, cx| lycoris_app::notices::perform(&banner, &copy, window, cx));
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(command));
    }
}

#[gpui::test]
fn initialize_installs_the_hooks_and_the_banner_goes(cx: &mut TestAppContext) {
    let repo = TestRepo::script(USES_LFS);
    let (tools, dirs) = (ToolPath::with_fake_git_lfs(), Dirs::new());
    let (_shell, cx) = open_with_tools(&repo, &tools, &dirs, cx);
    let hook = repo.path().join(".git/hooks/pre-push");
    assert!(!hook.exists());

    let shown = banners(cx);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let banner = shown[0].clone();
    assert_eq!(banner.title.as_ref(), INITIALIZE_TITLE);
    let action = banner.primary_action().cloned().expect("it has a button");
    assert_eq!(action, NoticeAction::Custom(INITIALIZE_ACTION.into()));

    cx.update(|window, cx| lycoris_app::notices::perform(&banner, &action, window, cx));
    cx.run_until_parked();

    let installed = std::fs::read_to_string(&hook).expect("git lfs install wrote the hook");
    assert!(installed.contains("git lfs"), "{installed}");
    assert_eq!(
        repo.git(&["config", "--local", "filter.lfs.clean"]).trim(),
        "git-lfs clean -- %f"
    );
    assert_eq!(banners(cx), [], "set up: nothing left to say");
}

#[gpui::test]
fn a_repository_without_lfs_never_starts_git_lfs(cx: &mut TestAppContext) {
    let since = command_log().recorded();
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);

    // Open, then everything a session does to it: a refresh of every part and a focus.
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();
    app_state(cx, |state, _| state.workspace.clone())
        .update(cx, lycoris_state::Workspace::window_activated);
    cx.run_until_parked();

    assert!(model.read_with(cx, |model, _| model.snapshot().is_some()));
    assert_eq!(processes_since(since, " lfs "), 0);
    assert_eq!(banners(cx), []);
    drop(app);
}

/// The address my clone's `origin` names; fetches reach the bare remote through `insteadOf`.
const ORIGIN: &str = "https://github.com/ada/widgets.git";

/// A remote on which alice pushed `fix-login`, and my clone on `main` without it, whose
/// `origin` is `address`.
fn alice_pushed_a_branch(address: &str) -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let alice = TestRepo::clone_of(&origin);
    alice.run(
        "write a.txt base
         commit Start the project
         git push -q origin HEAD
         switch -c fix-login
         write login.txt redirect fixed
         commit Fix the login redirect
         git push -q origin fix-login",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.git(&["remote", "set-url", "origin", address]);
    let rewrite = format!("url.{}.insteadOf", origin.path().display());
    repo.git(&["config", "--global", &rewrite, address]);
    (origin, repo)
}

/// Pull request #31 of ada/widgets from `fix-login`, whose head is `head`.
fn pull_31(head: &str) -> lycoris_github::PullSummary {
    lycoris_github::PullSummary {
        number: 31,
        title: "Fix the login redirect".to_owned(),
        state: lycoris_github::PullState::Open,
        draft: false,
        url: "https://github.com/ada/widgets/pull/31".to_owned(),
        author: Some("alice".to_owned()),
        base: "main".to_owned(),
        head: lycoris_github::PullHead {
            branch: "fix-login".to_owned(),
            sha: head.to_owned(),
            repo: Some(lycoris_github::RepoRef::new("ada", "widgets")),
        },
        updated_at: chrono::Utc::now(),
        maintainer_can_modify: None,
        review_decision: None,
        checks: None,
    }
}

/// GitHub ignores the case of names and spells them its own way in its answers. A clone made
/// with another spelling is still the pull request's repository, not a fork of it.
#[gpui::test]
fn a_clone_spelled_in_another_case_gets_no_second_remote(cx: &mut TestAppContext) {
    let (origin, repo) = alice_pushed_a_branch("https://github.com/Ada/Widgets.git");
    let head = origin.rev_parse("fix-login");
    let (app, cx) = TestApp::with(repo, cx);
    let model = active_model(cx).unwrap();
    cx.update(|_, cx| worktrees::check_out_pull_request(&model, &pull_31(&head), cx))
        .detach();
    cx.run_until_parked();

    assert_eq!(app.repo().git(&["remote"]).trim(), "origin");
    assert_eq!(app.repo().rev_parse("fix-login"), head);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "fix-login@{upstream}"])
            .trim(),
        "origin/fix-login"
    );
}

#[gpui::test]
fn a_pull_request_checks_out_in_a_new_worktree_and_leaves_this_one_alone(cx: &mut TestAppContext) {
    let (origin, repo) = alice_pushed_a_branch(ORIGIN);
    let head = origin.rev_parse("fix-login");
    let (app, cx) = TestApp::with(repo, cx);
    let main = app.repo().path().to_owned();
    app.repo().write("notes.txt", "work in progress\n");
    let pull = pull_31(&head);

    let model = active_model(cx).unwrap();
    cx.update(|_, cx| worktrees::check_out_pull_request(&model, &pull, cx))
        .detach();
    cx.run_until_parked();

    let worktree = main.parent().unwrap().join("repo-worktrees/fix-login");
    assert!(
        git_worktrees(app.repo()).contains(&(worktree.clone(), Some("fix-login".to_owned()))),
        "{:?} {:?}",
        git_worktrees(app.repo()),
        notice_titles(cx)
    );
    let in_worktree = |args: &[&str]| {
        let mut all = vec!["-C", worktree.to_str().unwrap()];
        all.extend_from_slice(args);
        app.repo().git(&all)
    };
    assert_eq!(in_worktree(&["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(
        std::fs::read(worktree.join("login.txt")).unwrap(),
        b"redirect fixed\n"
    );
    assert_eq!(
        in_worktree(&["rev-parse", "--abbrev-ref", "fix-login@{upstream}"]).trim(),
        "origin/fix-login",
        "the branch tracks the pull request's head"
    );
    // The worktree the user was in: same branch, same uncommitted work.
    assert_eq!(app.repo().git(&["branch", "--show-current"]).trim(), "main");
    assert_eq!(app.repo().read("notes.txt"), b"work in progress\n");
    assert!(!main.join("login.txt").exists());
    assert_eq!(
        active_path(cx),
        worktree,
        "the app switched to the worktree"
    );
}

/// Opens the active repository's settings sheet.
fn open_settings(app: &TestApp, cx: &mut VisualTestContext) -> Entity<RepositorySettings> {
    cx.dispatch_action(repositories::Settings);
    cx.run_until_parked();
    dialog::<RepositorySettings>(app, cx)
}

/// The name and fetch URL of every remote, as `git remote -v` lists them.
fn git_remotes(repo: &TestRepo) -> Vec<(String, String)> {
    repo.git(&["remote", "-v"])
        .lines()
        .filter_map(|line| line.strip_suffix(" (fetch)"))
        .map(|line| {
            let (name, url) = line.split_once('\t').unwrap();
            (name.to_owned(), url.to_owned())
        })
        .collect()
}

/// What `git config --local --get <key>` prints; empty when the repository does not set it.
fn local_config(repo: &TestRepo, key: &str) -> String {
    String::from_utf8(repo.git_output(&["config", "--local", "--get", key]).stdout)
        .unwrap()
        .trim()
        .to_owned()
}

fn set_text(field: &Entity<lycoris_ui::TextInput>, text: &str, cx: &mut VisualTestContext) {
    field.update(cx, |field, cx| field.set_text(text, cx));
}

/// Speed guard: the sheet is drawn from what is in memory, in the update that opens it.
/// What needs git (the identity's origins) or the database (the editor override) is not
/// waited for: it is absent in the first frame and fills in afterwards.
#[gpui::test]
fn the_settings_sheet_opens_from_memory_and_the_reads_fill_in_after(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let (app, cx) = TestApp::with(repo, cx);
    let id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let since = command_log().recorded();

    // No `run_until_parked`: nothing in the background has run when the sheet is read.
    cx.update(|_, cx| repositories::settings::open(id, cx));

    let settings = dialog::<RepositorySettings>(&app, cx);
    let (remotes, identity, general) = settings.read_with(cx, |settings, _| {
        (
            settings.remotes().clone(),
            settings.identity().clone(),
            settings.general().clone(),
        )
    });
    assert_eq!(
        remotes.read_with(cx, RemotesTab::remotes),
        [("origin".into(), ORIGIN.into())],
        "the remotes are there in the first frame"
    );
    assert_eq!(identity.read_with(cx, IdentityTab::name_line), None);
    assert!(!general.read_with(cx, |tab, _| tab.is_editor_read()));
    assert_eq!(
        command_log().recorded(),
        since,
        "no git process before the first frame"
    );

    cx.run_until_parked();

    assert!(identity.read_with(cx, IdentityTab::name_line).is_some());
    assert!(general.read_with(cx, |tab, _| tab.is_editor_read()));

    // Saving a remote does not wait either: the check runs in a job while the form stays.
    let (name, url) = remotes.read_with(cx, |tab, _| {
        (tab.name_field().clone(), tab.url_field().clone())
    });
    set_text(&name, "backup", cx);
    set_text(&url, beside(&app, "nowhere.git").to_str().unwrap(), cx);
    let before = command_log().recorded();
    remotes.update(cx, |tab, cx| tab.save(false, cx));
    assert!(remotes.read_with(cx, |tab, _| tab.is_saving()));
    assert_eq!(
        command_log().recorded(),
        before,
        "the check has not run on the UI thread"
    );
    cx.run_until_parked();
    assert!(!remotes.read_with(cx, |tab, _| tab.is_saving()));
}

#[gpui::test]
fn the_remotes_tab_matches_git_and_refuses_a_url_git_cannot_read(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let mirror = TestRepo::new_bare();
    let (app, cx) = TestApp::with(repo, cx);

    let settings = open_settings(&app, cx);

    assert_eq!(
        settings.read_with(cx, |settings, _| settings.tab()),
        SettingsTab::Remotes
    );
    let tab = settings.read_with(cx, |settings, _| settings.remotes().clone());
    let listed = |cx: &mut VisualTestContext| -> Vec<(String, String)> {
        tab.read_with(cx, |tab, cx| {
            tab.remotes(cx)
                .into_iter()
                .map(|(name, url)| (name.to_string(), url.to_string()))
                .collect()
        })
    };
    let before = git_remotes(app.repo());
    assert_eq!(before.len(), 1);
    assert_eq!(listed(cx), before);

    // A URL git cannot read: refused, and nothing is written.
    let (name, url) = tab.read_with(cx, |tab, _| {
        (tab.name_field().clone(), tab.url_field().clone())
    });
    let nowhere = beside(&app, "nowhere.git");
    set_text(&name, "backup", cx);
    set_text(&url, nowhere.to_str().unwrap(), cx);
    tab.update(cx, |tab, cx| tab.save(false, cx));
    cx.run_until_parked();

    let error = tab
        .read_with(cx, |tab, _| tab.error().cloned())
        .expect("the tab says why it did not save");
    assert!(error.contains("nothing was saved"), "{error}");
    assert_eq!(git_remotes(app.repo()), before);

    // "Save anyway" writes it unchecked.
    tab.update(cx, |tab, cx| tab.save(true, cx));
    cx.run_until_parked();

    assert_eq!(
        app.repo().git(&["remote", "get-url", "backup"]).trim(),
        nowhere.to_str().unwrap()
    );
    assert_eq!(listed(cx), git_remotes(app.repo()));

    // Editing it: a new name and a URL git can read, saved in one go.
    tab.update(cx, |tab, cx| tab.edit(Some("backup"), cx));
    set_text(&name, "mirror", cx);
    set_text(&url, mirror.path().to_str().unwrap(), cx);
    tab.update(cx, |tab, cx| tab.save(false, cx));
    cx.run_until_parked();

    assert_eq!(tab.read_with(cx, |tab, _| tab.error().cloned()), None);
    let after = git_remotes(app.repo());
    assert!(
        after.contains(&(
            "mirror".to_owned(),
            mirror.path().to_str().unwrap().to_owned()
        )),
        "{after:?}"
    );
    assert!(!after.iter().any(|(name, _)| name == "backup"), "{after:?}");
    assert_eq!(listed(cx), after);

    // Removing asks first: the question takes the buttons' place, and Cancel takes
    // it away again.
    tab.update(cx, |tab, cx| tab.edit(Some("mirror"), cx));
    tab.update(cx, RemotesTab::remove);
    cx.run_until_parked();
    assert_eq!(git_remotes(app.repo()), after, "one click only asks");
    assert!(tab.read_with(cx, |tab, _| tab.is_asking_to_remove()));
    assert!(cx.debug_bounds("repository-remote-confirm").is_some());
    tab.update(cx, RemotesTab::cancel_remove);
    cx.run_until_parked();
    assert!(cx.debug_bounds("repository-remote-confirm").is_none());
    assert_eq!(git_remotes(app.repo()), after);
    tab.update(cx, RemotesTab::remove);
    tab.update(cx, RemotesTab::remove);
    cx.run_until_parked();
    assert_eq!(git_remotes(app.repo()), before);
    assert_eq!(listed(cx), before);
}

/// Removing a remote while a quiet auto-fetch waits on a slow remote stops the
/// auto-fetch, as a pull or a push does, instead of waiting behind it (up to the fetch's five
/// minutes).
#[gpui::test]
fn removing_a_remote_stops_a_quiet_auto_fetch_instead_of_waiting(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    // `slow` answers after half a minute, so a fetch of every remote takes that long.
    repo.write(
        ".git/slow-upload-pack",
        "#!/bin/sh\nsleep 30\nexec git-upload-pack \"$@\"\n",
    );
    repo.run("chmod +x .git/slow-upload-pack");
    let script = repo.path().join(".git/slow-upload-pack");
    repo.git(&["remote", "add", "slow", &origin.path().to_string_lossy()]);
    repo.git(&[
        "config",
        "remote.slow.uploadpack",
        &script.to_string_lossy(),
    ]);
    let (app, cx) = TestApp::with(repo, cx);
    let settings = open_settings(&app, cx);
    let tab = settings.read_with(cx, |settings, _| settings.remotes().clone());
    let controller = cx
        .update(|_, cx| lycoris_app::sync::SyncController::global(cx))
        .expect("the sync controller is installed");
    let started = std::time::Instant::now();

    // In one update, as a timer would: the auto-fetch is on its way when the user removes.
    cx.update(|_, cx| {
        controller.update(cx, |controller, cx| controller.fetch(true, cx));
        tab.update(cx, |tab, cx| tab.edit(Some("slow"), cx));
        tab.update(cx, RemotesTab::remove);
        tab.update(cx, RemotesTab::remove);
    });
    cx.run_until_parked();

    assert!(
        !git_remotes(app.repo())
            .iter()
            .any(|(name, _)| name == "slow"),
        "the remote is gone"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "the removal waited for the slow remote: {:?}",
        started.elapsed()
    );
    let fetches: Vec<String> = cx.read(|cx| {
        AppState::global(cx)
            .tasks
            .read(cx)
            .tasks()
            .filter(|entry| entry.label.as_ref() == "Fetching" && entry.state.is_finished())
            .map(|entry| format!("{:?}", entry.state))
            .collect()
    });
    assert_eq!(fetches, ["Cancelled"], "the auto-fetch was stopped");
}

#[gpui::test]
fn the_identity_tab_names_where_each_value_comes_from_and_saves_an_override(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (app, _transport, cx) = crate::repositories::open_app(Some(repo), &[], None, cx);
    // git's own answer: scope, file and value of the effective name.
    let oracle = app.repo().git(&[
        "config",
        "--show-origin",
        "--show-scope",
        "--get",
        "user.name",
    ]);
    let mut fields = oracle.trim().split('\t');
    let (scope, file, value) = (
        fields.next().unwrap(),
        fields.next().unwrap().strip_prefix("file:").unwrap(),
        fields.next().unwrap(),
    );
    assert_eq!(scope, "global");

    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| settings.show(SettingsTab::Identity, cx));
    let tab = settings.read_with(cx, |settings, _| settings.identity().clone());
    cx.run_until_parked();

    let line = tab.read_with(cx, IdentityTab::name_line).expect("read");
    let file_name = Path::new(file).file_name().unwrap().to_str().unwrap();
    assert!(line.starts_with(value), "{line}");
    assert!(line.contains("your global config"), "{line}");
    assert!(line.contains(file_name), "{line}");
    assert_eq!(tab.read_with(cx, IdentityTab::account_login), None);

    // An override for this repository only.
    let (name, email) = tab.read_with(cx, |tab, _| {
        (tab.name_field().clone(), tab.email_field().clone())
    });
    set_text(&name, "Ada at Work", cx);
    set_text(&email, "ada@work.example", cx);
    tab.update(cx, IdentityTab::save);
    cx.run_until_parked();

    assert_eq!(local_config(app.repo(), "user.name"), "Ada at Work");
    assert_eq!(local_config(app.repo(), "user.email"), "ada@work.example");
    let line = tab.read_with(cx, IdentityTab::name_line).unwrap();
    assert!(line.starts_with("Ada at Work"), "{line}");
    assert!(line.contains("this repository's config"), "{line}");
    let line = tab.read_with(cx, IdentityTab::email_line).unwrap();
    assert!(line.starts_with("ada@work.example"), "{line}");

    // Empty fields remove it again: the global value applies.
    set_text(&name, "", cx);
    set_text(&email, "", cx);
    tab.update(cx, IdentityTab::save);
    cx.run_until_parked();

    assert_eq!(local_config(app.repo(), "user.name"), "");
    assert_eq!(local_config(app.repo(), "user.email"), "");
    let line = tab.read_with(cx, IdentityTab::name_line).unwrap();
    assert!(
        line.starts_with(value) && line.contains("your global config"),
        "{line}"
    );
}

/// The fields hold the repository's own values only once they were read; a
/// save before that would write empty fields, which removes the repository's identity.
#[gpui::test]
fn saving_the_identity_before_it_was_read_keeps_the_repositorys_own(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--local", "user.name", "Kept Name"]);
    repo.git(&["config", "--local", "user.email", "kept@example.com"]);
    let (app, cx) = TestApp::with(repo, cx);
    let id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);

    // No `run_until_parked`: the identity read has not run when Save is pressed.
    cx.update(|_, cx| repositories::settings::open(id, cx));
    let settings = dialog::<RepositorySettings>(&app, cx);
    let tab = settings.read_with(cx, |settings, _| settings.identity().clone());
    assert_eq!(
        tab.read_with(cx, IdentityTab::name_line),
        None,
        "not read yet"
    );
    tab.update(cx, IdentityTab::save);
    cx.run_until_parked();

    assert_eq!(local_config(app.repo(), "user.name"), "Kept Name");
    assert_eq!(local_config(app.repo(), "user.email"), "kept@example.com");
    let (name, email) = tab.read_with(cx, |tab, _| {
        (tab.name_field().clone(), tab.email_field().clone())
    });
    assert_eq!(
        name.read_with(cx, |field, _| field.text().to_owned()),
        "Kept Name"
    );
    assert_eq!(
        email.read_with(cx, |field, _| field.text().to_owned()),
        "kept@example.com"
    );
}

#[gpui::test]
fn an_accounts_identity_is_written_only_when_its_button_is_clicked(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let exchanges = [crate::repositories::viewer()];
    let (app, _transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();

    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| settings.show(SettingsTab::Identity, cx));
    let tab = settings.read_with(cx, |settings, _| settings.identity().clone());
    cx.run_until_parked();

    // Opening the sheet offers the account and writes nothing.
    assert_eq!(
        tab.read_with(cx, IdentityTab::account_login).as_deref(),
        Some("ada")
    );
    assert_eq!(local_config(app.repo(), "user.name"), "");
    assert_eq!(local_config(app.repo(), "user.email"), "");

    tab.update(cx, IdentityTab::use_account_identity);
    cx.run_until_parked();

    assert_eq!(local_config(app.repo(), "user.name"), "ada");
    assert_eq!(
        local_config(app.repo(), "user.email"),
        "1+ada@users.noreply.github.com"
    );
    let line = tab.read_with(cx, IdentityTab::email_line).unwrap();
    assert!(line.contains("this repository's config"), "{line}");

    // The account tab lists the host's accounts and binds the repository to one.
    let general = settings.read_with(cx, |settings, _| settings.general().clone());
    let ada = lycoris_store::AccountKey::new("github.com", "ada");
    assert_eq!(
        general.read_with(cx, GeneralTab::accounts),
        (vec![ada.clone()], None)
    );
    general.update(cx, |tab, cx| tab.bind(Some(ada.clone()), cx));
    cx.run_until_parked();
    assert_eq!(general.read_with(cx, GeneralTab::accounts).1, Some(ada));
}

#[gpui::test]
fn a_repositorys_editor_override_is_stored_and_cleared(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let db = app_state(cx, |state, cx| {
        state.workspace.read(cx).services().db.clone()
    });

    let settings = open_settings(&app, cx);
    let tab = settings.read_with(cx, |settings, _| settings.general().clone());
    assert!(tab.read_with(cx, |tab, _| tab.is_editor_read()));
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.saved_editor().map(str::to_owned)),
        None
    );

    let field = tab.read_with(cx, |tab, _| tab.editor_field().clone());
    set_text(&field, " zed ", cx);
    tab.update(cx, GeneralTab::save_editor);
    cx.run_until_parked();

    assert_eq!(db.repository_editor(id).unwrap().as_deref(), Some("zed"));
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.saved_editor().map(str::to_owned)),
        Some("zed".to_owned())
    );

    set_text(&field, "", cx);
    tab.update(cx, GeneralTab::save_editor);
    cx.run_until_parked();

    assert_eq!(db.repository_editor(id).unwrap(), None);
}

fn focus(field: &Entity<lycoris_ui::TextInput>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.focus(&gpui::Focusable::focus_handle(field, cx), cx));
}

/// Enter in a field of the sheet saves the tab shown, as its primary button does.
#[gpui::test]
fn enter_in_a_settings_field_saves_the_tab_shown(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let mirror = TestRepo::new_bare();
    let (app, cx) = TestApp::with(repo, cx);
    let id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let db = app_state(cx, |state, cx| {
        state.workspace.read(cx).services().db.clone()
    });
    let settings = open_settings(&app, cx);

    // Remotes: the form is the tab's, Enter adds the remote.
    let tab = settings.read_with(cx, |settings, _| settings.remotes().clone());
    let (name, url) = tab.read_with(cx, |tab, _| {
        (tab.name_field().clone(), tab.url_field().clone())
    });
    set_text(&name, "mirror", cx);
    set_text(&url, mirror.path().to_str().unwrap(), cx);
    focus(&url, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        git_remotes(app.repo()),
        [(
            "mirror".to_owned(),
            mirror.path().to_str().unwrap().to_owned()
        )]
    );
    assert!(dialog_is_open(&app, cx), "Enter saves; it does not close");

    // Identity.
    settings.update(cx, |settings, cx| settings.show(SettingsTab::Identity, cx));
    cx.run_until_parked();
    let tab = settings.read_with(cx, |settings, _| settings.identity().clone());
    let name = tab.read_with(cx, |tab, _| tab.name_field().clone());
    set_text(&name, "Ada at Work", cx);
    focus(&name, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(local_config(app.repo(), "user.name"), "Ada at Work");

    // The editor.
    settings.update(cx, |settings, cx| settings.show(SettingsTab::General, cx));
    cx.run_until_parked();
    let tab = settings.read_with(cx, |settings, _| settings.general().clone());
    let editor = tab.read_with(cx, |tab, _| tab.editor_field().clone());
    set_text(&editor, "zed", cx);
    focus(&editor, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(db.repository_editor(id).unwrap().as_deref(), Some("zed"));

    // Nothing to save on the Submodules tab: Enter changes nothing and closes nothing.
    settings.update(cx, |settings, cx| {
        settings.show(SettingsTab::Submodules, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog_is_open(&app, cx));
    assert_eq!(local_config(app.repo(), "user.name"), "Ada at Work");
}

/// A read that fails is said in the tab, with git's reason and a way to try
/// again. "Reading…" does not stand for ever.
#[gpui::test]
fn a_failed_identity_read_shows_the_error_and_retry_reads_again(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--local", "user.name", "Kept Name"]);
    let (app, cx) = TestApp::with(repo, cx);
    let config = app.repo().path().join(".git/config");
    let good = std::fs::read_to_string(&config).unwrap();
    // git cannot read this, so it cannot say where the identity comes from.
    std::fs::write(&config, "[user\n").unwrap();

    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| settings.show(SettingsTab::Identity, cx));
    let tab = settings.read_with(cx, |settings, _| settings.identity().clone());
    cx.run_until_parked();

    let error = tab
        .read_with(cx, |tab, _| tab.read_error().cloned())
        .expect("the failed read is kept");
    assert!(
        error.starts_with("Couldn't read the commit identity: "),
        "{error}"
    );
    assert!(error.contains("bad config"), "git's reason: {error}");
    assert_eq!(tab.read_with(cx, IdentityTab::name_line), None);
    assert!(
        cx.debug_bounds("repository-identity-error").is_some(),
        "the error is drawn"
    );
    // Saving now would write the empty fields over the repository's own values.
    tab.update(cx, IdentityTab::save);
    cx.run_until_parked();

    std::fs::write(&config, good).unwrap();
    assert_eq!(local_config(app.repo(), "user.name"), "Kept Name");
    tab.update(cx, IdentityTab::retry);
    cx.run_until_parked();

    assert_eq!(tab.read_with(cx, |tab, _| tab.read_error().cloned()), None);
    assert!(cx.debug_bounds("repository-identity-error").is_none());
    let line = tab.read_with(cx, IdentityTab::name_line).expect("read");
    assert!(line.starts_with("Kept Name"), "{line}");
    let name = tab.read_with(cx, |tab, _| tab.name_field().clone());
    assert_eq!(
        name.read_with(cx, |field, _| field.text().to_owned()),
        "Kept Name"
    );
}

/// A library and a repository that has it as the submodules `deps/one` and `deps/two`,
/// committed. `deps/two` then follows the library one commit further: the user moved it,
/// so it is checked out on a commit ahead of the one recorded.
fn superproject_with_a_moved_submodule() -> (TestRepo, TestRepo) {
    let library = TestRepo::script("write lib.txt one\ncommit lib one");
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--global", "protocol.file.allow", "always"]);
    let url = library.path().to_str().unwrap();
    repo.git(&["submodule", "--quiet", "add", url, "deps/one"]);
    repo.git(&["submodule", "--quiet", "add", url, "deps/two"]);
    repo.git(&["commit", "-q", "-m", "add submodules"]);
    library.run("write lib.txt two\ncommit lib two");
    lycoris_testkit::git_in(
        &repo.path().join("deps/two"),
        &["-c", "protocol.file.allow=always", "pull", "-q"],
    );
    (library, repo)
}

/// [`superproject_with_a_moved_submodule`] one step on, as after a pull: the repository
/// records the library's newer commit for `deps/two`, whose checkout is still the one
/// before. `deps/two` is behind; `deps/one` is where it is recorded.
fn superproject_with_a_submodule_behind() -> (TestRepo, TestRepo) {
    let (library, repo) = superproject_with_a_moved_submodule();
    repo.git(&["commit", "-q", "-a", "-m", "follow the library"]);
    let two = repo.path().join("deps/two");
    repo.git(&[
        "-C",
        two.to_str().unwrap(),
        "checkout",
        "-q",
        "--detach",
        "HEAD~1",
    ]);
    (library, repo)
}

/// git's own verdict: the flag and path of every line of `git submodule status`.
fn submodule_flags(repo: &TestRepo) -> Vec<(char, String)> {
    repo.git(&["submodule", "status"])
        .lines()
        .map(|line| {
            let flag = line.chars().next().unwrap();
            let (_, rest) = line[1..].split_once(' ').unwrap();
            let path = rest.rsplit_once(" (").map_or(rest, |(path, _)| path);
            (flag, path.to_owned())
        })
        .collect()
}

#[gpui::test]
fn the_submodules_tab_matches_git_and_update_checks_out_the_recorded_commit(
    cx: &mut TestAppContext,
) {
    use lycoris_git::SubmoduleState;
    let (_library, repo) = superproject_with_a_moved_submodule();
    let (app, cx) = TestApp::with(repo, cx);

    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| {
        settings.show(SettingsTab::Submodules, cx);
    });
    let tab = settings.read_with(cx, |settings, _| settings.submodules().clone());
    cx.run_until_parked();

    let flags = |cx: &mut VisualTestContext| -> Vec<(char, String)> {
        tab.read_with(cx, SubmodulesTab::rows)
            .expect("the list was read")
            .into_iter()
            .map(|row| {
                let flag = match row.state {
                    SubmoduleState::NotInitialized => '-',
                    SubmoduleState::UpToDate => ' ',
                    SubmoduleState::OutOfDate => '+',
                    SubmoduleState::Conflicted => 'U',
                };
                (flag, row.path.to_string())
            })
            .collect()
    };
    assert_eq!(flags(cx), submodule_flags(app.repo()));
    assert_eq!(
        flags(cx),
        [(' ', "deps/one".to_owned()), ('+', "deps/two".to_owned())]
    );
    let rows = tab.read_with(cx, SubmodulesTab::rows).unwrap();
    // The user moved it: it is not "out of date", and no button offers to move it back.
    assert_eq!(rows[1].status(), "On another commit");
    assert_eq!(rows[1].primary(), None);
    assert_eq!(
        rows[1].menu().first(),
        Some(&SubmoduleCommand::CheckOutRecorded)
    );
    assert_ne!(
        rows[1].checked_out.as_deref(),
        Some(rows[1].recorded.as_str())
    );

    tab.update(cx, |tab, cx| tab.update(&"deps/two".into(), cx));
    cx.run_until_parked();

    assert!(!tab.read_with(cx, |tab, _| tab.is_running()));
    assert_eq!(
        submodule_flags(app.repo()),
        [(' ', "deps/one".to_owned()), (' ', "deps/two".to_owned())]
    );
    assert_eq!(flags(cx), submodule_flags(app.repo()));
    assert_eq!(banners(cx), []);
}

/// A row draws a button only where its state calls for one; the rest is in its menu,
/// and Escape in the menu closes the menu, not the sheet.
#[gpui::test]
fn a_submodule_row_draws_one_button_only_when_it_is_behind(cx: &mut TestAppContext) {
    let (_library, repo) = superproject_with_a_submodule_behind();
    let (app, cx) = TestApp::with(repo, cx);
    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| {
        settings.show(SettingsTab::Submodules, cx);
    });
    let tab = settings.read_with(cx, |settings, _| settings.submodules().clone());
    cx.run_until_parked();

    let rows = tab.read_with(cx, SubmodulesTab::rows).unwrap();
    assert_eq!(
        rows.iter()
            .map(repositories::settings::SubmoduleRow::status)
            .collect::<Vec<_>>(),
        ["Up to date", "Out of date"]
    );
    assert_eq!(rows[1].primary(), Some(SubmoduleCommand::Update));
    assert!(cx.debug_bounds("submodule-row-0").is_some());
    assert!(cx.debug_bounds("submodule-row-1").is_some());
    assert!(
        cx.debug_bounds("submodule-primary-0").is_none(),
        "up to date: no button"
    );
    assert!(cx.debug_bounds("submodule-primary-1").is_some());

    tab.update_in(cx, |tab, window, cx| {
        tab.open_menu(
            &rows[0],
            gpui::point(gpui::px(40.), gpui::px(40.)),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(tab.read_with(cx, |tab, _| tab.is_menu_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!tab.read_with(cx, |tab, _| tab.is_menu_open()));
    assert!(dialog_is_open(&app, cx), "the sheet stays");

    tab.update_in(cx, |tab, window, cx| {
        tab.run_command(SubmoduleCommand::Update, "deps/two".into(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        submodule_flags(app.repo()),
        [(' ', "deps/one".to_owned()), (' ', "deps/two".to_owned())]
    );
    assert!(cx.debug_bounds("submodule-primary-1").is_none());
}

/// Git's `+` is also what a submodule the user moved on purpose shows. It gets no
/// banner: accepting one would check out the recorded commit and leave the user's commits
/// behind.
#[gpui::test]
fn a_submodule_moved_on_purpose_gets_no_banner_on_open(cx: &mut TestAppContext) {
    let (_library, repo) = superproject_with_a_moved_submodule();
    let (app, cx) = TestApp::with(repo, cx);

    assert_eq!(banners(cx), []);
    assert_eq!(
        submodule_flags(app.repo()),
        [(' ', "deps/one".to_owned()), ('+', "deps/two".to_owned())],
        "git still marks it"
    );
}

/// With one submodule behind and one moved on purpose, the banner is about the first
/// and its button leaves the second where the user put it.
#[gpui::test]
fn the_banners_button_leaves_a_submodule_moved_on_purpose_alone(cx: &mut TestAppContext) {
    let (_library, repo) = superproject_with_a_submodule_behind();
    // A commit made inside `deps/one`, on its detached HEAD, pushed nowhere.
    let one = repo.path().join("deps/one");
    let inside = one.to_str().unwrap();
    std::fs::write(one.join("lib.txt"), "mine\n").unwrap();
    repo.git(&["-C", inside, "commit", "-q", "-a", "-m", "local work"]);
    let mine = repo.git(&["-C", inside, "rev-parse", "HEAD"]);
    let (app, cx) = TestApp::with(repo, cx);

    let shown = banners(cx);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let banner = shown[0].clone();
    let action = banner.primary_action().cloned().expect("it has a button");
    cx.update(|window, cx| lycoris_app::notices::perform(&banner, &action, window, cx));
    cx.run_until_parked();

    assert_eq!(
        submodule_flags(app.repo()),
        [('+', "deps/one".to_owned()), (' ', "deps/two".to_owned())],
        "{:?}",
        notice_titles(cx)
    );
    assert_eq!(app.repo().git(&["-C", inside, "rev-parse", "HEAD"]), mine);
    assert_eq!(banners(cx), [], "nothing behind is left");
}

#[gpui::test]
fn out_of_date_submodules_show_a_banner_whose_button_updates_them(cx: &mut TestAppContext) {
    let (_library, repo) = superproject_with_a_submodule_behind();
    let (app, cx) = TestApp::with(repo, cx);

    let shown = banners(cx);

    assert_eq!(shown.len(), 1, "{shown:?}");
    let banner = shown[0].clone();
    assert_eq!(banner.title.as_ref(), OUT_OF_DATE_TITLE);
    assert_eq!(banner.placement, Placement::Banner);
    let action = banner.primary_action().cloned().expect("it has a button");
    assert_eq!(
        action,
        NoticeAction::Custom(UPDATE_SUBMODULES_ACTION.into())
    );
    // It never blocks: the repository is open and usable.
    assert!(
        active_model(cx)
            .unwrap()
            .read_with(cx, |model, _| model.snapshot().is_some())
    );

    cx.update(|window, cx| lycoris_app::notices::perform(&banner, &action, window, cx));
    cx.run_until_parked();

    assert!(
        submodule_flags(app.repo())
            .iter()
            .all(|(flag, _)| *flag == ' '),
        "{:?} {:?}",
        submodule_flags(app.repo()),
        notice_titles(cx)
    );
    assert_eq!(banners(cx), []);
}

#[gpui::test]
fn submodules_git_moves_itself_show_no_banner(cx: &mut TestAppContext) {
    let (_library, repo) = superproject_with_a_submodule_behind();
    repo.git(&["config", "submodule.recurse", "true"]);
    let (app, cx) = TestApp::with(repo, cx);

    assert_eq!(banners(cx), []);
    assert!(
        submodule_flags(app.repo())
            .iter()
            .any(|(flag, _)| *flag == '+')
    );
}

#[gpui::test]
fn a_repository_without_submodules_never_starts_git_submodule(cx: &mut TestAppContext) {
    let since = command_log().recorded();
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);

    let settings = open_settings(&app, cx);
    settings.update(cx, |settings, cx| {
        settings.show(SettingsTab::Submodules, cx);
    });
    cx.run_until_parked();

    let tab = settings.read_with(cx, |settings, _| settings.submodules().clone());
    assert_eq!(tab.read_with(cx, SubmodulesTab::rows), Some(Vec::new()));
    let started = processes_since(since, " submodule ");
    assert_eq!(started, 0);
    assert_eq!(banners(cx), []);
}

/// A folder with 40 repositories (`group-NN/repo`, each with a repository nested in its
/// `vendor/inner`) among more than 2,000 plain folders.
fn forty_repositories_among_two_thousand_folders() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for group in 0..40 {
        let group_dir = dir.path().join(format!("group-{group:02}"));
        for project in 0..7 {
            for part in 0..6 {
                std::fs::create_dir_all(group_dir.join(format!("p{project}/part{part}"))).unwrap();
            }
        }
        let repo = group_dir.join("repo");
        std::fs::create_dir_all(repo.join("vendor/inner")).unwrap();
        lycoris_testkit::git_in(&repo, &["init", "-q"]);
        lycoris_testkit::git_in(&repo.join("vendor/inner"), &["init", "-q"]);
    }
    dir
}

#[gpui::test]
fn scanning_a_folder_lists_every_repository_and_adds_the_ticked_ones(cx: &mut TestAppContext) {
    let folder = forty_repositories_among_two_thousand_folders();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let (app, cx) = TestApp::new(cx);
    // One of them is in the list already.
    let listed = root.join("group-07/repo");
    cx.update(|_, cx| repositories::add_folder(listed.clone(), cx));
    cx.run_until_parked();
    let count = |cx: &mut VisualTestContext| {
        app_state(cx, |state, cx| {
            state.workspace.read(cx).repositories().len()
        })
    };
    assert_eq!(count(cx), 1);

    cx.update(|_, cx| scan::open(root.clone(), cx));
    cx.run_until_parked();

    let dialog = dialog::<ScanDialog>(&app, cx);
    let rows = dialog.read_with(cx, |dialog, _| dialog.rows().to_vec());
    assert!(!dialog.read_with(cx, |dialog, _| dialog.is_scanning()));
    let expected: Vec<PathBuf> = (0..40)
        .map(|group| root.join(format!("group-{group:02}/repo")))
        .collect();
    assert_eq!(
        rows.iter().map(|row| row.path.clone()).collect::<Vec<_>>(),
        expected,
        "all 40, none of the nested ones"
    );
    let marked: Vec<&Path> = rows
        .iter()
        .filter(|row| row.already_added)
        .map(|row| row.path.as_path())
        .collect();
    assert_eq!(marked, [listed.as_path()]);
    assert!(rows.iter().all(|row| row.checked != row.already_added));
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected_count()),
        39
    );
    assert_eq!(scan::add_label(39), "Add 39 repositories");

    // The listed one cannot be ticked; unticking and ticking another works.
    dialog.update(cx, |dialog, cx| {
        dialog.set_checked(7, true, cx);
        dialog.set_checked(0, false, cx);
    });
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected_count()),
        38
    );
    dialog.update(cx, |dialog, cx| dialog.set_all(true, cx));
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.selected_count()),
        39
    );

    dialog.update_in(cx, ScanDialog::add_selected);
    cx.run_until_parked();

    assert!(!dialog_is_open(&app, cx));
    assert_eq!(count(cx), 40);
    let titles = notice_titles(cx);
    assert!(
        titles.iter().any(|title| title == "Added 39 repositories"),
        "{titles:?}"
    );
}

#[gpui::test]
fn the_scan_dialog_draws_before_the_walk_reports(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(folder.path().join("a/.git")).unwrap();
    let (app, cx) = TestApp::new(cx);

    cx.update(|_, cx| scan::open(folder.path().to_owned(), cx));
    let dialog = dialog::<ScanDialog>(&app, cx);
    // The dialog draws before the walk has reported anything.
    assert!(dialog.read_with(cx, |dialog, _| dialog.is_scanning()
        && dialog.rows().is_empty()));

    cx.run_until_parked();
    assert_eq!(dialog.read_with(cx, |dialog, _| dialog.rows().len()), 1);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.rows()[0].name.to_string()),
        "a"
    );
}

fn scan_names(dialog: &Entity<ScanDialog>, cx: &mut VisualTestContext) -> Vec<String> {
    dialog.read_with(cx, |dialog, _| {
        dialog
            .rows()
            .iter()
            .map(|row| row.name.to_string())
            .collect()
    })
}

/// Results stream. With the walk held at a gate after each repository it reports, the
/// repositories found so far are in the list and drawn while the rest of the tree has not
/// been read.
#[gpui::test]
fn scan_results_arrive_while_the_walk_is_held(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    make_folders(folder.path(), &["a/.git", "b/.git", "c/deep/.git"]);
    let (app, cx) = TestApp::new(cx);
    let (gate, handle) = scan::WalkGate::pair();

    cx.update(|_, cx| scan::open_gated(folder.path().to_owned(), gate, cx));
    cx.run_until_parked();

    let dialog = dialog::<ScanDialog>(&app, cx);
    assert_eq!(scan_names(&dialog, cx), ["a"]);
    assert!(dialog.read_with(cx, |dialog, _| dialog.is_scanning()));
    assert!(cx.debug_bounds("scan-row-0").is_some(), "and it is drawn");
    assert_eq!(
        handle.looked_at(),
        2,
        "the chosen folder and `a`: nothing else was read"
    );

    handle.pass();
    cx.run_until_parked();
    assert_eq!(scan_names(&dialog, cx), ["a", "b"]);
    assert!(dialog.read_with(cx, |dialog, _| dialog.is_scanning()));

    // The gate stays open once its handle is gone: the walk runs to its end.
    drop(handle);
    cx.run_until_parked();
    assert_eq!(scan_names(&dialog, cx), ["a", "b", "deep"]);
    assert!(!dialog.read_with(cx, |dialog, _| dialog.is_scanning()));
}

/// Closing the dialog stops the walk. No folder is read after it closed, however
/// often the walk is let through its gate.
#[gpui::test]
fn closing_the_scan_dialog_stops_the_walk(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    make_folders(folder.path(), &["a/.git", "b/.git", "c/.git", "d/.git"]);
    let (app, cx) = TestApp::new(cx);
    let (gate, handle) = scan::WalkGate::pair();
    cx.update(|_, cx| scan::open_gated(folder.path().to_owned(), gate, cx));
    cx.run_until_parked();
    let dialog = dialog::<ScanDialog>(&app, cx);
    assert_eq!(scan_names(&dialog, cx), ["a"]);
    let held_at = handle.looked_at();
    assert_eq!(held_at, 2);

    cx.simulate_keystrokes("escape");
    assert!(!dialog_is_open(&app, cx));
    let gone = dialog.downgrade();
    drop(dialog);
    // An update, so the app lets go of what nothing holds any more.
    cx.update(|_, _| {});
    cx.run_until_parked();
    assert!(gone.upgrade().is_none(), "the dialog is gone");

    for _ in 0..3 {
        handle.pass();
        cx.run_until_parked();
    }
    assert_eq!(
        handle.looked_at(),
        held_at,
        "`b`, `c` and `d` were queued and never looked at"
    );
}

/// The list is a keyboard list. Arrows move the cursor, Space ticks the row
/// under it, Enter adds what is ticked.
#[gpui::test]
fn the_scan_list_is_driven_from_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    for name in ["a", "b", "c"] {
        std::fs::create_dir(root.join(name)).unwrap();
        lycoris_testkit::git_in(&root.join(name), &["init", "-q"]);
    }
    let (app, cx) = TestApp::new(cx);
    cx.update(|_, cx| scan::open(root.clone(), cx));
    cx.run_until_parked();
    let dialog = dialog::<ScanDialog>(&app, cx);
    let state = |cx: &mut VisualTestContext| {
        dialog.read_with(cx, |dialog, _| {
            let ticked: Vec<bool> = dialog.rows().iter().map(|row| row.checked).collect();
            (dialog.cursor(), ticked)
        })
    };
    assert_eq!(state(cx), (0, vec![true, true, true]));

    cx.simulate_keystrokes("down space");
    assert_eq!(state(cx), (1, vec![true, false, true]));
    cx.simulate_keystrokes("end up up up home space space");
    assert_eq!(state(cx), (0, vec![true, false, true]), "the ends stop");

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(!dialog_is_open(&app, cx));
    let added: Vec<PathBuf> = app_state(cx, |state, cx| {
        state
            .workspace
            .read(cx)
            .repositories()
            .iter()
            .map(|model| model.read(cx).path().to_owned())
            .collect()
    });
    assert_eq!(added, [root.join("a"), root.join("c")]);
}

/// The exchanges of a fixture of the GitHub crate.
fn exchanges_of(file: &str) -> Vec<String> {
    let fixture: serde_json::Value = serde_json::from_str(file).unwrap();
    fixture["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(serde_json::Value::to_string)
        .collect()
}

/// GitHub's side of "create from a template": the repository the mutation's URL reaches,
/// empty as GitHub leaves it at first, and a clone of it holding the template's first
/// commit, which [`fill`] pushes. `repo`'s global configuration sends the URL there.
fn template_remote(repo: &TestRepo) -> (TestRepo, TestRepo) {
    let created = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&created);
    seed.run("write README.md from the template\ncommit Initial commit");
    let rewrite = format!("url.{}.insteadOf", created.path().display());
    repo.git(&[
        "config",
        "--global",
        &rewrite,
        "https://github.com/widgets-inc/billing.git",
    ]);
    (created, seed)
}

/// GitHub finishes copying the template: the new repository gets its first commit.
fn fill(seed: &TestRepo) {
    seed.run("git push -q origin HEAD");
}

/// What the clone of `widgets-inc/billing` asks GitHub around the clone itself: the clone
/// dialog that shows its progress lists the account's repositories (once per run, none
/// here), and once the clone opens on `main` at `pushed`, the branch indicator follows it.
fn billing_clone_reads(pushed: Option<&str>) -> Vec<String> {
    let mut exchanges = vec![crate::pull_requests::get(
        "https://api.github.com/user/repos?per_page=100&sort=pushed",
        serde_json::json!([]),
    )];
    if let Some(pushed) = pushed {
        exchanges.extend(crate::branches::quiet_followed_branch(
            "widgets-inc/billing",
            "main",
            pushed,
        ));
    }
    exchanges
}

/// A signed-in app whose GitHub lists the templates and creates `widgets-inc/billing`, with
/// the dialog's fields filled the way that creation expects and "Create" pressed. The
/// mutation has answered when this returns; no time has passed since. `clone_reads` are
/// served too ([`billing_clone_reads`]).
fn create_billing_from_a_template(
    repo: TestRepo,
    clone_reads: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, &mut VisualTestContext) {
    let mut exchanges = vec![crate::repositories::viewer()];
    exchanges.extend(clone_reads);
    exchanges.extend(exchanges_of(include_str!(
        "../../../lycoris-github/tests/fixtures/repo_templates_list.json"
    )));
    // The fixture's first exchange is the creation that works.
    exchanges.extend(
        exchanges_of(include_str!(
            "../../../lycoris-github/tests/fixtures/repo_templates_create.json"
        ))
        .into_iter()
        .take(1),
    );
    let (app, _transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    cx.dispatch_action(repositories::CreateFromTemplate);
    cx.run_until_parked();
    let dialog = dialog::<TemplateDialog>(&app, cx);
    let (name, description) = dialog.read_with(cx, |dialog, _| {
        (
            dialog.name_field().clone(),
            dialog.description_field().clone(),
        )
    });
    // The disabled button says what is missing.
    assert_eq!(
        dialog.read_with(cx, TemplateDialog::create_refusal),
        Some("Enter a repository name")
    );
    set_text(&name, "billing", cx);
    assert_eq!(dialog.read_with(cx, TemplateDialog::create_refusal), None);
    set_text(&description, "Invoices and receipts", cx);
    dialog.update(cx, |dialog, cx| {
        dialog.set_owner(1, cx);
        dialog.set_private(true, cx);
        dialog.set_all_branches(true, cx);
        dialog.create(cx);
    });
    cx.run_until_parked();
    (app, cx)
}

/// GitHub fills a repository made from a template in the background, and
/// a fixed wait is a guess. The clone starts only once the new repository lists a branch:
/// here it is still empty after the first three looks (3.5 s, past the old fixed 2 s), and
/// nothing is cloned until the fourth finds the first commit.
#[gpui::test]
fn a_template_clone_waits_until_the_remote_lists_a_branch(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_created, seed) = template_remote(&repo);
    let desktop = repo.home().join("Desktop");
    let since = command_log().recorded();
    let reads = billing_clone_reads(Some(seed.rev_parse("HEAD").as_str()));
    let (_app, cx) = create_billing_from_a_template(repo, reads, cx);
    assert_eq!(
        processes_since(since, "ls-remote"),
        0,
        "the first look comes after the first wait"
    );

    for (looks, wait) in READY_WAITS.iter().take(3).enumerate() {
        cx.executor().advance_clock(*wait);
        cx.run_until_parked();
        assert_eq!(processes_since(since, "ls-remote"), looks + 1);
        assert!(
            !desktop.join("billing").exists(),
            "nothing is cloned while the repository lists no branch"
        );
    }

    fill(&seed);
    cx.executor().advance_clock(READY_WAITS[3]);
    cx.run_until_parked();

    assert_eq!(
        std::fs::read_to_string(desktop.join("billing/README.md"))
            .unwrap()
            .trim(),
        "from the template",
        "{:?}",
        notice_titles(cx)
    );
    // Nothing looks again once a branch was listed.
    cx.executor().advance_clock(READY_WAITS[4] + READY_WAITS[5]);
    cx.run_until_parked();
    assert_eq!(processes_since(since, "ls-remote"), 4);
    let titles = notice_titles(cx);
    assert!(
        !titles.iter().any(|title| title.contains(STILL_EMPTY)),
        "{titles:?}"
    );
}

/// The other end: a repository that never lists a branch within the waits is cloned
/// anyway, and a notice says that it was still empty.
#[gpui::test]
fn a_template_that_stays_empty_is_cloned_anyway_and_says_so(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_created, _seed) = template_remote(&repo);
    let desktop = repo.home().join("Desktop");
    let since = command_log().recorded();
    // The empty clone has no branch for the indicator to follow.
    let (_app, cx) = create_billing_from_a_template(repo, billing_clone_reads(None), cx);

    for wait in READY_WAITS.iter().take(READY_WAITS.len() - 1) {
        cx.executor().advance_clock(*wait);
        cx.run_until_parked();
    }
    assert!(!desktop.join("billing").exists(), "still waiting");
    assert!(
        !notice_titles(cx)
            .iter()
            .any(|title| title.contains(STILL_EMPTY))
    );

    cx.executor()
        .advance_clock(READY_WAITS[READY_WAITS.len() - 1]);
    cx.run_until_parked();

    assert_eq!(processes_since(since, "ls-remote"), READY_WAITS.len());
    assert!(
        desktop.join("billing/.git").exists(),
        "cloned after the last look: {:?}",
        notice_titles(cx)
    );
    let titles = notice_titles(cx);
    assert!(
        titles
            .iter()
            .any(|title| title == &format!("widgets-inc/billing {STILL_EMPTY}")),
        "{titles:?}"
    );
    let total: std::time::Duration = READY_WAITS.iter().sum();
    assert_eq!(total, std::time::Duration::from_secs(30));
}

#[gpui::test]
fn a_repository_is_created_from_a_template_and_cloned_from_the_returned_url(
    cx: &mut TestAppContext,
) {
    // What GitHub "creates": a repository with the template's first commit, which git
    // reaches under the URL the mutation returns.
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_created, seed) = template_remote(&repo);
    fill(&seed);
    let mut exchanges = vec![crate::repositories::viewer()];
    exchanges.extend(exchanges_of(include_str!(
        "../../../lycoris-github/tests/fixtures/repo_templates_list.json"
    )));
    exchanges.extend(exchanges_of(include_str!(
        "../../../lycoris-github/tests/fixtures/repo_templates_create.json"
    )));
    exchanges.extend(billing_clone_reads(Some(seed.rev_parse("HEAD").as_str())));
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    let sent = |operation: &str| {
        transport
            .requests()
            .iter()
            .filter_map(|request| {
                serde_json::from_slice::<serde_json::Value>(request.body_bytes()).ok()
            })
            .filter(|body| body["operationName"] == operation)
            .count()
    };

    let shown = |cx: &mut VisualTestContext| dialog::<TemplateDialog>(&app, cx);
    cx.dispatch_action(repositories::CreateFromTemplate);
    cx.run_until_parked();

    let dialog = shown(cx);
    let (templates, owners) = dialog.read_with(cx, |dialog, _| {
        (
            dialog
                .templates()
                .iter()
                .map(|template| format!("{}/{}", template.owner, template.name))
                .collect::<Vec<_>>(),
            dialog
                .owners()
                .iter()
                .map(|owner| owner.login.clone())
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(
        templates,
        [
            "widgets-inc/service-template",
            "ada/paper-template",
            "grace/cli-template"
        ]
    );
    assert_eq!(owners, ["ada", "widgets-inc"]);
    assert_eq!(sent("TemplateRepositories"), 2, "both pages, once");

    // A name that is taken: GitHub's refusal shows in the dialog and nothing is cloned.
    let name = dialog.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&name, "scratch", cx);
    dialog.update(cx, |dialog, cx| {
        dialog.set_private(false, cx);
        dialog.create(cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(READY_WAITS[0]);
    cx.run_until_parked();

    let error = dialog
        .read_with(cx, |dialog, _| dialog.error().cloned())
        .expect("the dialog says why");
    assert!(
        error.contains("Name already exists on this account"),
        "{error}"
    );
    let desktop = app.repo().home().join("Desktop");
    assert!(!desktop.join("scratch").exists());

    // The real one: owner, visibility, description and all branches as chosen.
    let description = dialog.read_with(cx, |dialog, _| dialog.description_field().clone());
    set_text(&name, "billing", cx);
    set_text(&description, "Invoices and receipts", cx);
    dialog.update(cx, |dialog, cx| {
        dialog.set_owner(1, cx);
        dialog.set_private(true, cx);
        dialog.set_all_branches(true, cx);
        dialog.create(cx);
    });
    cx.run_until_parked();
    assert!(
        !desktop.join("billing").exists(),
        "the clone waits for GitHub to fill the repository"
    );
    assert_eq!(
        dialog.read_with(cx, |dialog, cx| dialog.destination(cx).to_string()),
        "Clones into ~/Desktop/billing",
        "the dialog says where the clone goes"
    );
    cx.executor().advance_clock(READY_WAITS[0]);
    cx.run_until_parked();

    assert_eq!(sent("CloneTemplate"), 2);
    let unused: Vec<String> = transport
        .unused()
        .into_iter()
        .filter(|exchange| exchange.contains("/graphql"))
        .collect();
    assert_eq!(unused, Vec::<String>::new(), "{:?}", transport.unmatched());
    let cloned = desktop.join("billing");
    assert_eq!(
        std::fs::read_to_string(cloned.join("README.md"))
            .unwrap()
            .trim(),
        "from the template",
        "{:?}",
        notice_titles(cx)
    );
    assert_eq!(
        lycoris_testkit::git_in(&cloned, &["remote", "get-url", "origin"]).trim(),
        "https://github.com/widgets-inc/billing.git",
        "cloned from the URL GitHub returned"
    );
    assert_eq!(active_path(cx), std::fs::canonicalize(&cloned).unwrap());

    // Opening the dialog again reads nothing: the list is kept for the run.
    cx.dispatch_action(repositories::CreateFromTemplate);
    cx.run_until_parked();
    let reopened = shown(cx);
    assert_eq!(
        reopened.read_with(cx, |dialog, _| dialog.templates().len()),
        3
    );
    assert_eq!(sent("TemplateRepositories"), 2);
}

// The folder scan's walk, without the app.

fn walked(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    scan::walk(root, &std::sync::atomic::AtomicBool::new(false), |folder| {
        found.push(
            folder
                .strip_prefix(root)
                .map(Path::to_owned)
                .unwrap_or(folder),
        );
    });
    found
}

fn make_folders(root: &Path, folders: &[&str]) {
    for folder in folders {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
}

#[test]
fn the_walk_finds_repositories_nearest_first_and_does_not_enter_them() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(
        dir.path(),
        &[
            "work/deep/api/.git",
            "alpha/.git",
            "alpha/vendor/nested/.git",
            "work/web/.git",
            "plain/folder",
        ],
    );
    // A linked worktree and a submodule have a `.git` file, not a folder.
    make_folders(dir.path(), &["work/linked"]);
    std::fs::write(dir.path().join("work/linked/.git"), "gitdir: elsewhere\n").unwrap();

    assert_eq!(
        walked(dir.path()),
        ["alpha", "work/linked", "work/web", "work/deep/api"].map(PathBuf::from)
    );
}

#[test]
fn hidden_dependency_and_build_folders_and_links_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(
        dir.path(),
        &[
            ".cache/repo/.git",
            "app/node_modules/package/.git",
            "app/target/debug/thing/.git",
            "app/src/.git",
            "elsewhere/real/.git",
        ],
    );
    std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join("app/link")).unwrap();

    assert_eq!(
        walked(dir.path()),
        ["app/src", "elsewhere/real"].map(PathBuf::from)
    );
}

#[test]
fn the_walk_stops_at_six_levels() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(dir.path(), &["1/2/3/4/5/6/.git", "a/b/c/d/e/f/g/.git"]);

    assert_eq!(walked(dir.path()), [PathBuf::from("1/2/3/4/5/6")]);
}

#[test]
fn a_chosen_folder_that_is_a_repository_is_the_only_result() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(dir.path(), &[".git", "sub/.git"]);

    assert_eq!(walked(dir.path()), [PathBuf::new()]);
}

#[test]
fn a_set_stop_flag_ends_the_walk_before_the_next_folder() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(dir.path(), &["a/.git", "b/.git", "c/.git"]);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut found = Vec::new();

    let looked_at = scan::walk(dir.path(), &stop, |folder| {
        found.push(folder);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });

    assert_eq!(found.len(), 1);
    // The chosen folder and `a`; `b` and `c` were queued and never looked at.
    assert_eq!(looked_at, 2);
}

/// Speed guard (perceived-speed budget), counted and not timed: among 2,000 folders with
/// 40 repositories the walk returns its first repository after looking at 49 folders (the
/// chosen folder, its 40 groups, and the first group's 8 folders), not after reading the
/// tree. A wall-clock bound here could not fail: reading 2,000 folders takes a few
/// milliseconds on any disk.
#[test]
fn the_first_repository_is_returned_after_a_fraction_of_the_tree() {
    let dir = tempfile::tempdir().unwrap();
    let mut folders = 1;
    for group in 0..40 {
        let group_dir = dir.path().join(format!("group-{group:02}"));
        for project in 0..7 {
            for part in 0..6 {
                std::fs::create_dir_all(group_dir.join(format!("p{project}/part{part}"))).unwrap();
            }
        }
        std::fs::create_dir_all(group_dir.join("repo/.git")).unwrap();
        // The group, its 7 projects with 6 parts each, and the repository.
        folders += 1 + 7 + 7 * 6 + 1;
    }
    assert!(folders >= 2000, "{folders}");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut walk = scan::Walk::new(dir.path());

    let first = walk.next_repository(&stop);

    assert_eq!(first, Some(dir.path().join("group-00/repo")));
    assert_eq!(walk.looked_at(), 49);
    let mut count = 1;
    while walk.next_repository(&stop).is_some() {
        count += 1;
    }
    assert_eq!(count, 40);
    assert_eq!(
        walk.looked_at(),
        folders,
        "every folder once, none inside a repository"
    );
}
