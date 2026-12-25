//! Operations checked against git: squash merge (`Ctrl+Shift+H`), update from the
//! default branch (`Ctrl+Shift+U`) in its merge and rebase forms, stashing only some files
//! or only what is staged, and a stash compared with the working tree.

use std::os::unix::fs::PermissionsExt as _;

use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::operations::{MergePicker, squash_message};
use lycoris_app::stashes::{CompareWithWorkingTree, StashesScreen};
use lycoris_store::UpdateFromDefault;
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, dialog, last_toast};
use crate::support::{TestApp, app_state};

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

/// Presses `keystrokes` with the shell root focused (outside any text field).
fn press_keys(app: &TestApp, keystrokes: &str, cx: &mut VisualTestContext) {
    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    keys(cx, keystrokes);
}

fn toast(cx: &mut VisualTestContext) -> String {
    last_toast(cx).map_or_else(String::new, |toast| toast.title.to_string())
}

fn lines(repo: &TestRepo, args: &[&str]) -> Vec<String> {
    repo.git(args).lines().map(str::to_owned).collect()
}

// ---- Squash merge ----

/// `main` and `feature` diverged; `feature` has two commits.
const DIVERGED: &str = "write a.txt one
commit first
branch feature
switch feature
write f.txt f1
commit add f
write g.txt g1
commit add g
switch main
write m.txt m
commit main work";

#[gpui::test]
fn ctrl_shift_h_squash_merges_like_git_and_fills_the_commit_fields(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(DIVERGED, cx);
    let repo = app.repo();
    // The oracle: plain git in a twin repository.
    let twin = TestRepo::script(DIVERGED);
    twin.git(&["merge", "-q", "--squash", "feature"]);
    let expected_tree = twin.git(&["write-tree"]);
    let head = repo.rev_parse("HEAD");

    press_keys(&app, "ctrl-shift-h", cx);
    let picker = dialog::<MergePicker>(&app, cx).expect("Ctrl+Shift+H opens the picker");
    assert!(picker.read_with(cx, |picker, _| picker.is_squash()));
    assert_eq!(
        picker.read_with(cx, |picker, _| picker
            .selection()
            .map(|candidate| candidate.name.to_string())),
        Some("feature".to_owned())
    );
    keys(cx, "enter");

    assert!(dialog::<MergePicker>(&app, cx).is_none());
    assert_eq!(repo.rev_parse("HEAD"), head, "nothing is committed");
    assert_eq!(
        repo.git(&["write-tree"]),
        expected_tree,
        "the index is git's"
    );
    assert!(
        !repo.path().join(".git/MERGE_HEAD").exists(),
        "no merge in progress"
    );
    assert_eq!(
        toast(cx),
        "Staged the changes of feature; commit to finish the squash merge"
    );

    // The commit fields hold the summaries: committing (Ctrl+1 shows Changes, Ctrl+Enter
    // commits) writes them.
    keys(cx, "ctrl-1");
    keys(cx, "ctrl-enter");
    let message = repo.git(&["log", "-1", "--format=%B"]);
    assert_eq!(
        message.trim_end(),
        "Squash merge feature\n\nSquashed commits:\n\n- add f\n- add g"
    );
    assert_eq!(
        message.trim_end(),
        squash_message("feature", &["add g".into(), "add f".into()])
    );
    assert_eq!(
        lines(repo, &["rev-list", "--parents", "-n1", "HEAD"])[0]
            .split(' ')
            .count(),
        2,
        "one ordinary commit, not a merge"
    );
    assert_eq!(repo.rev_parse("HEAD~1"), head);
}

#[gpui::test]
fn a_squash_merge_is_one_undo_entry(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(DIVERGED, cx);
    let repo = app.repo();
    let index_before = repo.git(&["ls-files", "-s"]);
    let status_before = repo.git(&["status", "--porcelain"]);

    press_keys(&app, "ctrl-shift-h", cx);
    keys(cx, "enter");
    let staged = repo.git(&["ls-files", "-s"]);
    assert_ne!(staged, index_before);
    assert!(repo.path().join("f.txt").exists());

    // Ctrl+Z takes the staged changes back out, Ctrl+Shift+Z stages them again.
    press_keys(&app, "ctrl-z", cx);
    assert_eq!(repo.git(&["ls-files", "-s"]), index_before);
    assert_eq!(repo.git(&["status", "--porcelain"]), status_before);
    assert!(!repo.path().join("f.txt").exists());
    press_keys(&app, "ctrl-shift-z", cx);
    assert_eq!(repo.git(&["ls-files", "-s"]), staged);
    assert!(repo.path().join("g.txt").exists());
}

// ---- Update from the default branch ----

/// A bare remote whose `main` moved on after the app's clone branched `topic` off it and
/// committed there. Returns (origin, clone).
fn behind_default() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("git switch -q -c topic\nwrite t.txt topic\ncommit topic work");
    seed.run("write r.txt remote\ncommit remote work\ngit push -q origin HEAD");
    (origin, repo)
}

fn set_mode(mode: UpdateFromDefault, cx: &mut VisualTestContext) {
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.git.update_from_default = mode, cx);
        });
    });
    cx.run_until_parked();
}

fn graph(repo: &TestRepo) -> String {
    repo.git(&["log", "--graph", "--format=%H"])
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

#[gpui::test]
fn ctrl_shift_u_fetches_and_merges_the_default_branch(cx: &mut TestAppContext) {
    let (origin, repo) = behind_default();
    // A tag of the same name is not the default branch.
    repo.git(&["tag", "origin/main", "main"]);
    let (app, cx) = TestApp::with(repo, cx);
    let repo = app.repo();
    let (first, topic) = (repo.rev_parse("main"), repo.rev_parse("HEAD"));
    let remote = origin.rev_parse("main");

    press_keys(&app, "ctrl-shift-u", cx);

    assert_eq!(
        repo.rev_parse("refs/remotes/origin/main"),
        remote,
        "it fetched"
    );
    let merge = repo.rev_parse("HEAD");
    assert_eq!(
        graph(repo),
        format!("*   {merge}\n|\\\n| * {remote}\n* | {topic}\n|/\n* {first}"),
        "a merge of origin/main into topic"
    );
    assert_eq!(toast(cx), "Updated topic from origin/main");

    press_keys(&app, "ctrl-z", cx);
    assert_eq!(
        repo.rev_parse("HEAD"),
        topic,
        "one undo takes the merge back"
    );
    press_keys(&app, "ctrl-shift-z", cx);
    assert_eq!(repo.rev_parse("HEAD"), merge);
}

/// The update is meant for the branch it was asked on: switching while the fetch runs (here
/// from the fetch itself) leaves the branch switched to alone.
#[gpui::test]
fn a_branch_switched_to_while_the_default_branch_is_fetched_is_not_updated(
    cx: &mut TestAppContext,
) {
    let (_origin, repo) = behind_default();
    repo.git(&["branch", "elsewhere"]);
    let before = repo.rev_parse("elsewhere");
    let pack = repo.home().join("switching-upload-pack");
    std::fs::write(
        &pack,
        format!(
            "#!/bin/sh\nenv -u GIT_DIR git -C '{}' checkout -q elsewhere\nexec git-upload-pack \"$@\"\n",
            repo.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&pack, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&[
        "config",
        "remote.origin.uploadpack",
        &pack.to_string_lossy(),
    ]);
    let (app, cx) = TestApp::with(repo, cx);

    keys(cx, "ctrl-shift-u");

    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "elsewhere"
    );
    assert_eq!(app.repo().rev_parse("elsewhere"), before);
    let said: Vec<String> = all_notices(cx)
        .iter()
        .flat_map(|notice| [Some(&notice.title), notice.detail.as_ref()])
        .flatten()
        .map(ToString::to_string)
        .collect();
    assert!(
        said.iter().any(|text| text.contains("elsewhere is")),
        "{said:?}"
    );
}

/// A fork whose contributions go to the fork itself (`DataDb::contribution_target`)
/// updates from its own default branch (`origin/main`), not the parent's (`upstream/main`).
#[gpui::test]
fn contributing_to_the_fork_updates_from_the_forks_default_branch(cx: &mut TestAppContext) {
    let (origin, repo) = behind_default();
    let parent = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&parent);
    seed.run("write p.txt parent\ncommit parent work\ngit push -q origin HEAD");
    let parent_url = parent.path().to_str().unwrap().to_owned();
    repo.git(&["remote", "add", "upstream", &parent_url]);
    let (app, cx) = TestApp::with(repo, cx);
    let id = crate::support::active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    lycoris_store::DataDb::open(&app.dirs.paths)
        .unwrap()
        .set_contribution_target(id, lycoris_store::ContributionTarget::Fork)
        .unwrap();
    let repo = app.repo();
    let remote = origin.rev_parse("main");

    press_keys(&app, "ctrl-shift-u", cx);

    assert_eq!(repo.rev_parse("origin/main"), remote, "it fetched the fork");
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^2"]).trim(),
        remote,
        "origin/main was merged"
    );
    assert_eq!(toast(cx), "Updated topic from origin/main");
    assert!(
        repo.git_output(&["rev-parse", "--verify", "--quiet", "upstream/main"])
            .stdout
            .is_empty(),
        "the parent was not fetched"
    );
}

#[gpui::test]
fn the_rebase_setting_rebases_onto_the_default_branch(cx: &mut TestAppContext) {
    let (origin, repo) = behind_default();
    let (app, cx) = TestApp::with(repo, cx);
    let repo = app.repo();
    let (first, topic) = (repo.rev_parse("main"), repo.rev_parse("HEAD"));
    let remote = origin.rev_parse("main");
    set_mode(UpdateFromDefault::Rebase, cx);

    press_keys(&app, "ctrl-shift-u", cx);

    let head = repo.rev_parse("HEAD");
    assert_ne!(head, topic);
    assert_eq!(
        graph(repo),
        format!("* {head}\n* {remote}\n* {first}"),
        "topic replayed on origin/main"
    );
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]).trim(), "topic work");

    press_keys(&app, "ctrl-z", cx);
    assert_eq!(
        repo.rev_parse("HEAD"),
        topic,
        "one undo takes the rebase back"
    );
}

#[gpui::test]
fn the_default_setting_follows_gits_pull_rebase(cx: &mut TestAppContext) {
    let (origin, repo) = behind_default();
    repo.git(&["config", "pull.rebase", "true"]);
    let (app, cx) = TestApp::with(repo, cx);
    let repo = app.repo();
    let first = repo.rev_parse("main");
    let remote = origin.rev_parse("main");

    press_keys(&app, "ctrl-shift-u", cx);

    let head = repo.rev_parse("HEAD");
    assert_eq!(
        graph(repo),
        format!("* {head}\n* {remote}\n* {first}"),
        "pull.rebase = true rebases"
    );
}

#[gpui::test]
fn rebasing_a_pushed_branch_onto_the_default_branch_asks_first(cx: &mut TestAppContext) {
    let (origin, repo) = behind_default();
    repo.git(&["push", "-q", "-u", "origin", "topic"]);
    let (app, cx) = TestApp::with(repo, cx);
    let repo = app.repo();
    let topic = repo.rev_parse("HEAD");
    let remote = origin.rev_parse("main");
    set_mode(UpdateFromDefault::Rebase, cx);

    press_keys(&app, "ctrl-shift-u", cx);
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed-history question is asked"
    );
    assert_eq!(repo.rev_parse("HEAD"), topic, "nothing is rewritten yet");
    cx.dispatch_action(lycoris_ui::dialog::Cancel);
    cx.run_until_parked();
    assert_eq!(repo.rev_parse("HEAD"), topic, "Cancel rewrites nothing");

    press_keys(&app, "ctrl-shift-u", cx);
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert_eq!(repo.rev_parse("HEAD~1"), remote, "confirmed, it rebases");
}

#[gpui::test]
fn without_a_remote_the_update_says_so_and_runs_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let head = app.repo().rev_parse("HEAD");
    press_keys(&app, "ctrl-shift-u", cx);
    assert_eq!(toast(cx), "This repository has no remote to update from");
    assert_eq!(app.repo().rev_parse("HEAD"), head);
}

// ---- Stash selected files, stash staged changes ----

const THREE_CHANGED: &str = "
    write a.txt one
    write b.txt one
    write c.txt one
    commit initial
    write a.txt two
    write b.txt two
    write c.txt two
";

fn open_row_menu(cx: &mut VisualTestContext, selector: &'static str) {
    let row = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

fn stashed_files(repo: &TestRepo) -> Vec<String> {
    lines(
        repo,
        &[
            "stash",
            "show",
            "--include-untracked",
            "--name-only",
            "stash@{0}",
        ],
    )
}

fn status(repo: &TestRepo) -> Vec<String> {
    lines(repo, &["status", "--porcelain"])
}

#[gpui::test]
fn the_file_menu_stashes_only_that_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_CHANGED, cx);
    let repo = app.repo();

    // The stash entries are the menu's last; with nothing staged, "Stash file" is the last
    // enabled one, which ↑ reaches first.
    open_row_menu(cx, "changes-row-b.txt");
    keys(cx, "up enter");

    assert_eq!(stashed_files(repo), ["b.txt"]);
    assert_eq!(status(repo), [" M a.txt", " M c.txt"], "the others stay");
    assert_eq!(repo.read("b.txt"), b"one\n");
    assert_eq!(toast(cx), "Stashed 1 file");
}

#[gpui::test]
fn stashing_staged_changes_leaves_the_unstaged_ones(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_CHANGED, cx);
    let repo = app.repo();
    repo.git(&["add", "c.txt"]);
    crate::operations::refresh(cx);

    // With something staged, the last entry ("Stash staged changes") is enabled.
    open_row_menu(cx, "changes-row-a.txt");
    keys(cx, "up enter");

    assert_eq!(stashed_files(repo), ["c.txt"]);
    assert_eq!(
        status(repo),
        [" M a.txt", " M b.txt"],
        "unstaged changes stay"
    );
    assert_eq!(toast(cx), "Stashed the staged changes");
}

// ---- A stash compared with the working tree ----

/// One stash holding an edit of `a.txt`; since then the working tree changed `b.txt`.
const STASH_THEN_EDIT: &str = "write a.txt base
write b.txt base
commit first
write a.txt stashed
git stash push -m 'half-done parser'
write b.txt later";

#[gpui::test]
fn a_stash_is_compared_with_the_working_tree_and_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STASH_THEN_EDIT, cx);
    // Ctrl+H on the Changes screen shows the Stashes screen, its newest stash selected.
    keys(cx, "ctrl-h");
    let screen: Entity<StashesScreen> = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Stashes))
        .expect("the screen was built")
        .downcast::<StashesScreen>()
        .expect("a stashes screen");
    let files = |cx: &mut VisualTestContext| -> Option<Vec<String>> {
        screen.read_with(cx, |screen, _| {
            screen
                .selected_files()
                .map(|files| files.iter().map(ToString::to_string).collect())
        })
    };
    assert_eq!(
        files(cx),
        Some(vec!["a.txt".to_owned()]),
        "the stash's own change"
    );
    assert!(!screen.read_with(cx, |screen, _| screen.is_comparing()));
    let stash_list = app.repo().git(&["stash", "list"]);

    cx.dispatch_action(CompareWithWorkingTree);
    cx.run_until_parked();

    assert!(screen.read_with(cx, |screen, _| screen.is_comparing()));
    // `git diff <stash>`: the stash has a.txt edited, the working tree has b.txt edited.
    let expected = lines(app.repo(), &["diff", "--name-only", "stash@{0}"]);
    assert_eq!(expected, ["a.txt", "b.txt"]);
    assert_eq!(files(cx), Some(expected));
    assert!(
        cx.debug_bounds("stash-compare").is_some(),
        "the header button"
    );
    assert_eq!(
        app.repo().git(&["stash", "list"]),
        stash_list,
        "reading the working tree stores no stash"
    );
    assert_eq!(app.repo().read("b.txt"), b"later\n", "and touches no file");

    // The same command goes back to the stash's own changes.
    cx.dispatch_action(CompareWithWorkingTree);
    cx.run_until_parked();
    assert!(!screen.read_with(cx, |screen, _| screen.is_comparing()));
    assert_eq!(files(cx), Some(vec!["a.txt".to_owned()]));

    // And a method call does what the command does.
    screen.update(cx, StashesScreen::toggle_compare);
    cx.run_until_parked();
    assert!(screen.read_with(cx, |screen, _| screen.is_comparing()));
}

/// Settings › Git › "Bring the default branch in by" saves each choice, which is what
/// `Ctrl+Shift+U` reads: the right-hand segment rebases, the middle merges, the left follows
/// `pull.rebase`.
#[gpui::test]
fn the_update_setting_row_saves_each_choice(cx: &mut TestAppContext) {
    use lycoris_app::settings_screen::{Page, SettingsScreen};
    let (app, cx) = TestApp::with(TestRepo::script("write a.txt one\ncommit c0"), cx);
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Settings))
        .and_then(|view| view.downcast::<SettingsScreen>().ok())
        .expect("the settings screen is shown");
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Git, window, cx);
    });
    cx.run_until_parked();
    screen.update_in(cx, SettingsScreen::start_search);
    let field = screen.read_with(cx, |screen, _| screen.search_field().clone());
    field.update(cx, |field, cx| {
        field.set_text("Bring the default branch in by", cx);
    });
    cx.run_until_parked();
    let saved = |app: &TestApp| {
        lycoris_store::load_settings(&app.dirs.paths)
            .0
            .git
            .update_from_default
    };

    for (place, expected) in [
        (1.0_f32, UpdateFromDefault::Rebase),
        (0.5, UpdateFromDefault::Merge),
        (0.0, UpdateFromDefault::Follow),
    ] {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let control = cx
            .debug_bounds("settings-control-git-update-from-default")
            .expect("the row's control is drawn");
        // A few pixels inside the edge for the outer segments.
        let x = control.left() + control.size.width * place + gpui::px(12. - 24. * place);
        cx.simulate_click(gpui::point(x, control.center().y), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(saved(&app), expected);
    }
}

/// The button says that the working tree is being read. Going back to the stash's own files
/// draws neither an empty list nor an empty diff on the way.
#[gpui::test]
fn comparing_a_stash_gives_a_sign_and_going_back_is_there_at_once(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(STASH_THEN_EDIT, cx);
    keys(cx, "ctrl-h");
    let screen: Entity<StashesScreen> = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Stashes))
        .expect("the screen was built")
        .downcast::<StashesScreen>()
        .expect("a stashes screen");
    let files = |cx: &mut VisualTestContext| {
        let files = screen.read_with(cx, |screen, _| screen.selected_files())?;
        Some(files.iter().map(ToString::to_string).collect::<Vec<_>>())
    };
    let toggle = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| screen.update(cx, StashesScreen::toggle_compare));
    };
    let width = |cx: &mut VisualTestContext| cx.debug_bounds("stash-compare").unwrap().size.width;

    let at_rest = width(cx);
    toggle(cx);
    let reading = width(cx);
    cx.run_until_parked();
    assert_eq!(files(cx), Some(vec!["a.txt".into(), "b.txt".into()]));

    toggle(cx);
    let shows_diff = screen.read_with(cx, |screen, cx| {
        screen.diff_pane().read(cx).diff(cx).is_some()
    });
    assert_eq!(files(cx), Some(vec!["a.txt".into()]), "its own files");
    assert!(shows_diff, "the diff went away");
    assert!(reading > at_rest, "the button gave no sign");
}
