//! Long user sessions of a solo developer, end to end through the real UI layer: keys pressed
//! and elements clicked the way a keyboard-heavy person works, with git as the oracle after
//! every step. Each test is one user story; the comment above it tells the story.
//!
//! The person switched from another desktop client and the git CLI. They are impatient: they
//! press keys twice, change their mind halfway, close dialogs while a job runs, switch screens
//! during a push, and keep a terminal and an editor open beside the app.
//!
//! Two limits of the test platform shape the stories:
//!
//! - There is no file watcher (inotify delivers on its own thread, which the deterministic
//!   executor rejects). Work done in an editor or a terminal happens while the window is
//!   inactive, and the app notices when the window is activated again, as it does for a
//!   person switching back with Alt+Tab. Nothing here presses F5 to help it.
//! - Every simulated key batch runs the background executor only once it is through, so the
//!   keys of one `simulate_keystrokes` call arrive before any job they start has run: that is
//!   how a double press or a key pressed during a running push is simulated.

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use gpui::{Entity, Modifiers, SharedString, TestAppContext, VisualTestContext};
use lycoris_app::changes::Changes;
use lycoris_app::repositories::{CloneDialog, CloneSource};
use lycoris_app::settings_screen::{DesktopFonts, FontQueries};
use lycoris_app::{Screen, Shell};
use lycoris_diff::{Content, SizeClass, size_class};
use lycoris_state::{RepoState, Severity};
use lycoris_store::{FontChoice, ThemeSetting, load_settings};
use lycoris_testkit::TestRepo;
use lycoris_theme::{ActiveTheme as _, Appearance};

use crate::operations::{all_notices, banners, dialog};
use crate::repositories::{open_app_with, viewer};
use crate::support::{Dirs, TestApp, active_model, test_services};

// ---------------------------------------------------------------------------------------------
// The person's hands: keys, clicks, the palette, and the other windows on their desktop.

/// Presses `keystrokes` (space-separated) and lets everything they started finish.
fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

/// Types `text` into whatever has the focus.
fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// Clicks the middle of the element drawn with the debug selector `selector`.
fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.debug_bounds(selector).is_some()
}

/// Runs the palette command titled `title`: Ctrl+K, the title typed, Enter. Fails when the
/// typed title does not put that command first, as a person would notice before pressing Enter.
fn command(app: &TestApp, cx: &mut VisualTestContext, title: &str) {
    keys(cx, "ctrl-k");
    type_text(cx, title);
    let first = app.shell.read_with(cx, |shell, cx| {
        shell
            .palette()
            .and_then(|palette| palette.read(cx).titles(cx).first().cloned())
    });
    assert_eq!(
        first.as_ref().map(SharedString::as_ref),
        Some(title),
        "typing the title puts the command first"
    );
    keys(cx, "enter");
}

/// Leaves the window for another program (an editor, a terminal, the file manager), does
/// `work` there, and switches back. The app sees the window lose and regain activation.
fn elsewhere(cx: &mut VisualTestContext, work: impl FnOnce()) {
    cx.deactivate_window();
    work();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn changes_view(app: &TestApp, cx: &mut VisualTestContext) -> Entity<Changes> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
        .and_then(|view| view.downcast::<Changes>().ok())
        .expect("the Changes screen was built")
}

// ---------------------------------------------------------------------------------------------
// The oracle: what git itself says.

/// `git status --porcelain` (v1), the way the person checks in their terminal.
fn status(repo: &TestRepo) -> String {
    repo.git(&["status", "--porcelain"])
}

/// Subjects from HEAD down.
fn subjects(repo: &TestRepo) -> Vec<String> {
    repo.git(&["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Every commit id from HEAD down: equal lists mean the history is exactly the same.
fn commit_ids(repo: &TestRepo) -> Vec<String> {
    repo.git(&["rev-list", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn current_branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

fn head_message(repo: &TestRepo) -> String {
    repo.git(&["log", "-1", "--format=%B"])
}

/// What HEAD the app believes in.
fn app_head(cx: &mut VisualTestContext) -> Option<String> {
    let model = active_model(cx)?;
    model.read_with(cx, |model, _| {
        model
            .snapshot()
            .and_then(|snapshot| snapshot.head.oid().map(|oid| oid.to_string()))
    })
}

/// The error and warning notices showing, as titles.
fn problems(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .into_iter()
        .filter(|notice| matches!(notice.severity, Severity::Error | Severity::Warning))
        .map(|notice| notice.title.to_string())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Fixtures.

/// A bare remote whose `main` holds a twelve-line `f.txt`, committed by Ada (so she is a
/// co-author the composer can suggest), and the clone that pushed it.
fn remote_with_history() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run(
        "write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\n\
         git add -A\n\
         git commit -qm 'Start the notes' '--author=Ada Lovelace <ada@example.com>'\n\
         git push -q origin HEAD",
    );
    (origin, seed)
}

/// Adds a commit on the remote's `main` through `seed`, as a collaborator's push would.
fn move_remote(seed: &TestRepo, file: &str) {
    seed.run(&format!(
        "git pull -q --ff-only\nwrite {file} remote\ncommit remote {file}\ngit push -q origin HEAD"
    ));
}

/// Four commits on `main`, each adding a file.
const FOUR: &str = "write a.txt zero
commit c0
write b.txt one
commit c1
write c.txt two
commit c2
write d.txt three
commit c3";

/// Boots the app over an existing data directory `paths`, with git configured by `home` and
/// `repo` listed as the last opened (when given): a launch of the real program. Font lookups
/// get fixed answers, never the desktop's.
fn launch<'a>(
    paths: &lycoris_store::Paths,
    home: &Path,
    repo: Option<&Path>,
    cx: &'a mut TestAppContext,
) -> (Entity<Shell>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        cx.set_global(
            FontQueries::fixed(
                DesktopFonts {
                    interface: Some("Cantarell".to_owned()),
                    monospace: Some("Adwaita Mono".to_owned()),
                },
                vec!["Adwaita Mono".to_owned(), "Fira Code".to_owned()],
            )
            .with_installed(vec![
                "Cantarell".to_owned(),
                "Adwaita Mono".to_owned(),
                "Fira Code".to_owned(),
            ]),
        );
        let services = test_services(Some(paths.clone()), Some(home), cx);
        if let Some(repo) = repo {
            let id = services.data.add_repo(repo, chrono::Utc::now()).unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (shell, cx)
}

// ---------------------------------------------------------------------------------------------
// Stories.

/// "First launch. I tell it who I am, paste a token because I won't install another CLI,
/// then clone my notes from the server (a bare repository on disk here)."
#[gpui::test]
fn first_run_identity_token_sign_in_and_clone(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let my_repos = r#"{
        "request": { "method": "GET", "url": "https://api.github.com/user/repos?per_page=100&sort=pushed" },
        "response": { "status": 200, "body": [] }
    }"#
    .to_owned();
    // The token has every scope the app asks for, so the dialog closes once signed in.
    let viewer = viewer().replace(
        r#""x-oauth-scopes": "repo, read:org""#,
        r#""x-oauth-scopes": "repo, read:org, user:email, workflow""#,
    );
    let (app, transport, cx) = open_app_with(None, &[viewer, my_repos], None, false, cx);
    let env = lycoris_git::GitEnv::hermetic(&app.dirs.home());

    // Step 1: the identity, typed and confirmed with Enter.
    for (field, text) in [
        ("first-run-name", "Sam Solo"),
        ("first-run-email", "sam@example.com"),
    ] {
        click(cx, field);
        keys(cx, "ctrl-a");
        type_text(cx, text);
        keys(cx, "enter");
    }
    assert_eq!(
        lycoris_git::config_get_global("user.email", &env)
            .unwrap()
            .as_deref(),
        Some("sam@example.com"),
        "git agrees about the identity"
    );

    // Step 2: sign in with a pasted token; Enter signs in.
    command(&app, cx, "Sign in to GitHub");
    assert!(
        dialog::<lycoris_app::accounts::SignInDialog>(&app, cx).is_some(),
        "the sign-in dialog opens with the token field focused"
    );
    type_text(cx, crate::repositories::TOKEN);
    keys(cx, "enter");
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_none()),
        "a token with every scope signs in and closes the dialog"
    );
    let signed_in = crate::support::app_state(cx, |state, cx| {
        state.session.read(cx).client_for("github.com").is_some()
    });
    assert!(signed_in, "the session holds the account");

    // Step 3: clone by URL. The folder is typed in full (never the real home's clone folder).
    keys(cx, "ctrl-shift-o");
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    clone.update_in(cx, |clone, window, cx| {
        clone.set_source(CloneSource::Url, window, cx);
    });
    cx.run_until_parked();
    type_text(cx, &origin.path().to_string_lossy());
    let dest = app.dirs.home().join("code").join("notes");
    let typed = dest.display().to_string();
    clone.update(cx, |clone, cx| {
        clone
            .path_input()
            .update(cx, |input, cx| input.set_text(&typed, cx));
    });
    let request = clone
        .read_with(cx, CloneDialog::request)
        .expect("the form names a repository and a folder");
    assert_eq!(request.dest, dest, "the clone goes where it was told");
    keys(cx, "enter");

    let dest = std::fs::canonicalize(&dest).unwrap();
    let active =
        active_model(cx).map(|model| model.read_with(cx, |model, _| model.path().to_owned()));
    assert_eq!(active.as_deref(), Some(dest.as_path()), "the clone opens");
    assert_eq!(screen(&app, cx), Screen::Changes);
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["rev-parse", "HEAD"]),
        origin.git(&["rev-parse", "main"]),
        "the clone holds the remote's main"
    );
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["status", "--porcelain"]),
        "",
        "and nothing else"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "My usual morning: I add two lines and fix a third in my editor, stage only the first
/// line, throw the file's changes away by mistake and get them back, commit with Ada as
/// co-author, notice I forgot the rest, amend, and push."
#[gpui::test]
fn a_morning_of_partial_staging_discard_undo_commit_amend_and_push(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let (app, cx) = TestApp::with(TestRepo::clone_of(&origin), cx);
    let repo = app.repo();
    let parent = repo.rev_parse("HEAD");
    assert!(drawn(cx, "changes-empty"), "a fresh clone has no changes");

    // In the editor: a line added after line 1 and another after line 2 (one hunk), and
    // line 12 changed (a second hunk).
    let edited = "1\nalpha\n2\nbeta\n3\n4\n5\n6\n7\n8\n9\n10\n11\ntwelve\n";
    let first_line_only = "1\nalpha\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
    elsewhere(cx, || repo.write("f.txt", edited));
    assert!(
        drawn(cx, "changes-row-f.txt"),
        "switching back to the window shows the edit without F5"
    );

    // Into the diff; the first hunk reads " 1", "+alpha", " 2", "+beta": select "+alpha" and
    // stage just that line.
    keys(cx, "enter down down space enter");
    assert_eq!(
        repo.git(&["show", ":f.txt"]),
        first_line_only,
        "only the selected line is staged"
    );

    // Delete on the row throws away the whole file's changes, staged line included (the
    // unified list discards staged and unstaged together); Ctrl+Z puts back both the file and
    // the index exactly.
    click(cx, "changes-row-f.txt");
    keys(cx, "delete");
    assert_eq!(status(repo), "", "file and index are back at HEAD");
    keys(cx, "ctrl-z");
    assert_eq!(
        repo.read("f.txt"),
        edited.as_bytes(),
        "Ctrl+Z brings back the exact file"
    );
    assert_eq!(
        repo.git(&["show", ":f.txt"]),
        first_line_only,
        "and the staged line"
    );

    // Commit with Ada as co-author.
    keys(cx, "ctrl-g");
    type_text(cx, "Name the first section");
    click(cx, "co-authors-button");
    type_text(cx, "ada");
    keys(cx, "enter escape ctrl-g ctrl-enter");
    assert_eq!(
        head_message(repo),
        "Name the first section\n\nCo-authored-by: Ada Lovelace <ada@example.com>\n\n"
    );
    assert_eq!(repo.rev_parse("HEAD~1"), parent);
    assert_eq!(status(repo), " M f.txt\n", "the rest stays unstaged");

    // Forgot the rest: stage everything and amend.
    keys(cx, "ctrl-alt-a");
    command(&app, cx, "Amend last commit");
    keys(cx, "ctrl-enter");
    assert_eq!(
        repo.rev_parse("HEAD~1"),
        parent,
        "amended, not a new commit"
    );
    assert_eq!(repo.git(&["show", "HEAD:f.txt"]), edited);
    let message = head_message(repo);
    assert!(
        message.starts_with("Name the first section\n"),
        "the amend keeps the summary: {message:?}"
    );
    assert_eq!(
        message.matches("Co-authored-by:").count(),
        1,
        "the co-author is kept once: {message:?}"
    );
    assert_eq!(status(repo), "");

    // Push.
    keys(cx, "ctrl-shift-up");
    assert_eq!(origin.rev_parse("main"), repo.rev_parse("HEAD"));
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "I commit something from my terminal while the app is open, a colleague pushes meanwhile,
/// and I pull: it asks how to join the two, I pick rebase, then push."
#[gpui::test]
fn a_terminal_commit_then_a_diverged_pull_rebases_and_pushes(cx: &mut TestAppContext) {
    let (origin, seed) = remote_with_history();
    let (app, cx) = TestApp::with(TestRepo::clone_of(&origin), cx);
    let repo = app.repo();

    elsewhere(cx, || {
        repo.run("write todo.txt buy milk\ncommit Add a todo list");
    });
    assert_eq!(
        app_head(cx),
        Some(repo.rev_parse("HEAD")),
        "the app follows the terminal's commit"
    );
    assert!(drawn(cx, "changes-empty"), "and has nothing left to commit");

    move_remote(&seed, "theirs.txt");
    keys(cx, "ctrl-shift-down");
    let controller = cx
        .update(|_, cx| lycoris_app::sync::SyncController::global(cx))
        .expect("the sync controller is installed");
    assert!(
        cx.read(|cx| controller.read(cx).is_asking_how_to_pull(cx)),
        "a diverged pull asks first"
    );
    click(cx, "sync-ask-rebase");
    assert_eq!(
        repo.rev_parse("HEAD~1"),
        origin.rev_parse("main"),
        "my commit is replayed on theirs"
    );
    assert_eq!(subjects(repo)[0], "Add a todo list");
    assert_eq!(repo.read("theirs.txt"), b"remote\n");

    // The hand is on the mouse already: the sync button now says Push.
    click(cx, "sync-button");
    assert_eq!(origin.rev_parse("main"), repo.rev_parse("HEAD"));
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "Half-done work: I stash it with a name, hop to the feature branch, pop it there; later I
/// switch back with the changes and let them come along."
#[gpui::test]
fn stash_with_a_message_switch_branches_and_pop(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\nwrite b.txt base\ncommit first\nbranch feature\nwrite a.txt half done",
        cx,
    );
    let repo = app.repo();

    command(&app, cx, "Stash with message…");
    type_text(cx, "parser, half done");
    keys(cx, "enter");
    assert_eq!(
        repo.git(&["stash", "list", "--format=%gs"]),
        "On main: parser, half done\n"
    );
    assert_eq!(status(repo), "");

    // The tree is clean, so the switcher switches at once.
    keys(cx, "ctrl-b");
    type_text(cx, "feature");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "feature");

    // Pop it on the feature branch from the Stashes screen.
    keys(cx, "ctrl-h");
    assert_eq!(screen(&app, cx), Screen::Stashes);
    command(&app, cx, "Pop stash");
    assert_eq!(status(repo), " M a.txt\n");
    assert_eq!(repo.git(&["stash", "list"]), "", "pop dropped it");
    assert_eq!(repo.read("a.txt"), b"half done\n");

    // Back to main with the change: the switcher asks in place, Enter brings it along.
    keys(cx, "ctrl-1 ctrl-b");
    type_text(cx, "main");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "feature", "it asks before switching");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "main");
    assert_eq!(status(repo), " M a.txt\n");
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "Cleaning up before pushing: I reword a commit, squash the top one, drop one, and undo
/// each to be sure I can — undo must give back exactly the same commits."
#[gpui::test]
fn history_reword_squash_and_drop_each_undo_exactly(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FOUR, cx);
    let repo = app.repo();
    let original = commit_ids(repo);
    keys(cx, "ctrl-2");
    assert_eq!(screen(&app, cx), Screen::History);

    // Reword the second commit.
    keys(cx, "down f2");
    keys(cx, "ctrl-a");
    type_text(cx, "Add the c file");
    keys(cx, "ctrl-enter");
    assert_eq!(subjects(repo), ["c3", "Add the c file", "c1", "c0"]);
    keys(cx, "ctrl-z");
    assert_eq!(
        commit_ids(repo),
        original,
        "undo restores the very same commits"
    );
    assert_eq!(current_branch(repo), "main", "still on the branch");

    // Squash the top commit into its parent.
    keys(cx, "home s");
    keys(cx, "ctrl-enter");
    assert_eq!(subjects(repo), ["c2", "c1", "c0"]);
    keys(cx, "ctrl-z");
    assert_eq!(commit_ids(repo), original);

    // Drop the second commit.
    keys(cx, "home down delete");
    assert_eq!(subjects(repo), ["c3", "c1", "c0"]);
    assert!(!repo.path().join("c.txt").exists());
    keys(cx, "ctrl-z");
    assert_eq!(commit_ids(repo), original);
    assert!(repo.path().join("c.txt").exists());
    assert_eq!(status(repo), "", "no leftovers in the tree");
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "Release day: tag the top commit from History, push the tags; then delete the spike branch
/// from the Branches screen, and undo that because I still needed it."
#[gpui::test]
fn tag_push_tags_then_delete_a_branch_and_undo(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let clone = TestRepo::clone_of(&origin);
    clone.run("branch spike");
    let (app, cx) = TestApp::with(clone, cx);
    let repo = app.repo();

    keys(cx, "ctrl-2");
    keys(cx, "t");
    assert!(
        dialog::<lycoris_app::tags::CreateTagDialog>(&app, cx).is_some(),
        "T on a commit opens the tag dialog"
    );
    type_text(cx, "v1.0");
    keys(cx, "enter");
    assert_eq!(repo.rev_parse("v1.0"), repo.rev_parse("HEAD"));

    command(&app, cx, "Push all tags");
    assert!(
        origin
            .git(&["ls-remote", "--tags", "."])
            .contains("refs/tags/v1.0"),
        "the tag is on the remote"
    );

    let spike = repo.rev_parse("spike");
    command(&app, cx, "Show branches");
    assert_eq!(screen(&app, cx), Screen::Branches);
    // The list opens on the checked-out branch; the spike branch is the next row.
    keys(cx, "down delete");
    assert!(
        dialog::<lycoris_app::branches::DeleteBranchDialog>(&app, cx).is_some(),
        "Delete asks first"
    );
    keys(cx, "enter");
    assert_eq!(repo.git(&["branch", "--list", "spike"]), "");
    keys(cx, "ctrl-z");
    assert_eq!(
        repo.rev_parse("spike"),
        spike,
        "Ctrl+Z brings the branch back"
    );
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "I renamed the project folder in the file manager while the app was open. Coming back, the
/// app should say the folder is gone (not show stale files), and let me point it at the new
/// place."
#[gpui::test]
fn renaming_the_folder_while_open_shows_the_gate_and_locate_recovers(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let original = app.repo().path().to_owned();
    let moved = app.dirs.home().join("renamed-project");
    assert!(drawn(cx, "changes-row-a.txt"));

    elsewhere(cx, || std::fs::rename(&original, &moved).unwrap());
    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Missing,
        "switching back notices the folder is gone"
    );
    assert!(drawn(cx, "repository-gate"), "the screen shows the gate");
    assert!(!drawn(cx, "changes-row-a.txt"), "no stale files");

    // Keys still work behind the gate.
    keys(cx, "ctrl-2");
    assert_eq!(screen(&app, cx), Screen::History);
    keys(cx, "ctrl-1");

    click(cx, "gate-locate");
    let target = moved.clone();
    cx.simulate_path_prompt_response(move |_| Some(vec![target]));
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Open
    );
    assert!(drawn(cx, "changes-row-a.txt"), "the changes are back");
    // Put the folder back so the fixture cleans up after itself.
    std::fs::rename(&moved, &original).unwrap();
}

/// "I picked the light theme and a code font I like, quit, and started the app again: both
/// must still be there."
#[gpui::test]
fn theme_and_fonts_survive_a_restart(first: &mut TestAppContext, second: &mut TestAppContext) {
    let dirs = Dirs::new();
    let home = dirs.home();
    let repo = TestRepo::script("write a.txt one\ncommit first");

    let (shell, cx) = launch(&dirs.paths, &home, Some(repo.path()), first);
    keys(cx, "ctrl-,");
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Settings
    );
    let settings = shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Settings))
        .and_then(|view| {
            view.downcast::<lycoris_app::settings_screen::SettingsScreen>()
                .ok()
        })
        .expect("the settings screen is shown");
    settings.update_in(cx, |screen, window, cx| {
        screen.show_page(lycoris_app::settings_screen::Page::Appearance, window, cx);
    });
    cx.run_until_parked();
    click(cx, "theme-Light");
    assert_eq!(cx.update(|_, cx| cx.theme().appearance), Appearance::Light);
    let code = settings.read_with(cx, |screen, _| {
        screen
            .font_picker(lycoris_app::settings_screen::FontRole::Code)
            .clone()
    });
    code.update_in(cx, |picker, window, cx| {
        picker.choose(FontChoice::Family("Fira Code".to_owned()), window, cx);
    });
    cx.run_until_parked();
    let saved = load_settings(&dirs.paths).0.appearance;
    assert_eq!(saved.theme, ThemeSetting::Light);
    assert_eq!(saved.code_font, FontChoice::Family("Fira Code".to_owned()));

    // Quit (the first app goes away with its window) and launch again over the same data.
    let (shell, cx) = launch(&dirs.paths, &home, Some(repo.path()), second);
    let (appearance, code_family) = cx.update(|_, cx| {
        (
            cx.theme().appearance,
            cx.theme().typography.code_family.clone(),
        )
    });
    assert_eq!(appearance, Appearance::Light, "the theme came back");
    assert_eq!(code_family.as_ref(), "Fira Code", "the code font came back");
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes,
        "the last repository opens on Changes"
    );
}

/// "A generated data file (thirty thousand lines) and a screenshot changed. The diff must stay
/// usable, and both must commit byte for byte."
#[gpui::test]
fn large_and_binary_files_show_summaries_and_commit_exactly(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write keep.txt k\ncommit first", cx);
    let repo = app.repo();
    let mut big = String::new();
    for n in 0..30_000 {
        writeln!(big, "row {n}").unwrap();
    }
    let png: Vec<u8> = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
        .iter()
        .copied()
        .chain((0..=255u8).cycle().take(4096))
        .collect();
    elsewhere(cx, || {
        repo.write("data.csv", &big);
        repo.write("shot.png", &png);
    });

    // Rows are in path order: data.csv, then shot.png.
    click(cx, "changes-row-data.csv");
    let pane = changes_view(&app, cx).read_with(cx, |changes, _| changes.diff_pane().clone());
    let diff = pane
        .read_with(cx, lycoris_app::DiffPane::diff)
        .expect("the large diff loads");
    assert_eq!(size_class(&diff), SizeClass::Large, "drawn collapsed");
    click(cx, "changes-row-shot.png");
    let diff = pane
        .read_with(cx, lycoris_app::DiffPane::diff)
        .expect("the binary diff loads");
    assert!(
        matches!(diff.content, Content::Binary { .. }),
        "a binary file shows a summary, not bytes"
    );

    keys(cx, "ctrl-alt-a ctrl-g");
    type_text(cx, "Add data and a screenshot");
    keys(cx, "ctrl-enter");
    assert_eq!(status(repo), "");
    assert_eq!(repo.git(&["show", "HEAD:data.csv"]), big);
    let committed = repo
        .git_output(&["cat-file", "blob", "HEAD:shot.png"])
        .stdout;
    assert_eq!(committed, png, "the binary is committed byte for byte");
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "An old project: a file name in Latin-1 (not UTF-8) and a Windows-style CRLF file. Staging,
/// committing, discarding and undoing must keep every byte."
#[gpui::test]
fn non_utf8_names_and_crlf_files_keep_every_byte(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write keep.txt k\nwrite crlf.txt a\\r\\nb\\r\ncommit first",
        cx,
    );
    let repo = app.repo();
    let latin1 = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    elsewhere(cx, || {
        std::fs::write(repo.path().join(latin1), b"menu\n").unwrap();
        repo.write("crlf.txt", b"a\r\nB\r\n");
    });

    // Everything listed: stage it all and commit.
    keys(cx, "ctrl-alt-a ctrl-g");
    type_text(cx, "Old files");
    keys(cx, "ctrl-enter");
    assert_eq!(status(repo), "", "git sees nothing left");
    let names = repo
        .git_output(&["ls-tree", "-z", "--name-only", "HEAD"])
        .stdout;
    assert!(
        names
            .split(|byte| *byte == 0)
            .any(|name| name == b"caf\xe9.txt"),
        "the raw name is committed: {:?}",
        bstr::BStr::new(&names)
    );
    assert_eq!(
        repo.git_output(&["cat-file", "blob", "HEAD:crlf.txt"])
            .stdout,
        b"a\r\nB\r\n"
    );

    // Discard a CRLF edit from the list, then undo it.
    elsewhere(cx, || repo.write("crlf.txt", b"a\r\nB\r\nc\r\n"));
    click(cx, "changes-row-crlf.txt");
    keys(cx, "delete");
    assert_eq!(repo.read("crlf.txt"), b"a\r\nB\r\n");
    keys(cx, "ctrl-z");
    assert_eq!(
        repo.read("crlf.txt"),
        b"a\r\nB\r\nc\r\n",
        "undo restores the CRLF bytes"
    );
    assert_eq!(problems(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Abuse: impatient hands.

/// "I hit push twice because nothing seemed to happen." One push, no error.
#[gpui::test]
fn pressing_push_twice_pushes_once_without_errors(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let clone = TestRepo::clone_of(&origin);
    clone.run("write g.txt mine\ncommit Mine");
    let (app, cx) = TestApp::with(clone, cx);

    keys(cx, "ctrl-shift-up ctrl-shift-up");

    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert_eq!(problems(cx), Vec::<String>::new());
    assert_eq!(banners(cx).len(), 0);
}

/// "I start a push and immediately jump to History, press Esc, then open Settings." The push
/// finishes, nothing complains, and I end up where I went.
#[gpui::test]
fn navigating_away_during_a_push_lets_it_finish(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let clone = TestRepo::clone_of(&origin);
    clone.run("write g.txt mine\ncommit Mine");
    let (app, cx) = TestApp::with(clone, cx);

    keys(cx, "ctrl-shift-up ctrl-2 escape ctrl-,");

    assert_eq!(screen(&app, cx), Screen::Settings);
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "Space, space, space — quickly." Three files, three stages, as git sees it.
#[gpui::test]
fn rapid_space_presses_stage_one_file_each(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt 1\nwrite b.txt 1\nwrite c.txt 1\ncommit first\n\
         write a.txt 2\nwrite b.txt 2\nwrite c.txt 2",
        cx,
    );
    keys(cx, "space space space");
    assert_eq!(
        status(app.repo()),
        "M  a.txt\nM  b.txt\nM  c.txt\n",
        "each press staged the next file"
    );
}

/// "I pressed Delete, then Delete again on the file list." Each press discards the next file,
/// and two quick Ctrl+Z bring both back.
#[gpui::test]
fn a_double_delete_discards_two_files_and_two_undos_restore_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt 1\nwrite b.txt 1\nwrite c.txt 1\ncommit first\n\
         write a.txt 2\nwrite b.txt 2\nwrite c.txt 2",
        cx,
    );
    let repo = app.repo();
    keys(cx, "delete");
    assert_eq!(
        status(repo),
        " M b.txt\n M c.txt\n",
        "the first file is discarded"
    );
    keys(cx, "delete");
    assert_eq!(
        status(repo),
        " M c.txt\n",
        "the selection moved on to the next file"
    );
    keys(cx, "ctrl-z ctrl-z");
    assert_eq!(status(repo), " M a.txt\n M b.txt\n M c.txt\n");
    assert_eq!(repo.read("a.txt"), b"2\n");
    assert_eq!(repo.read("b.txt"), b"2\n");
}

/// "Ctrl+Enter, and Ctrl+Enter again because I wasn't sure." One commit, no error.
#[gpui::test]
fn committing_twice_quickly_makes_one_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt 1\ncommit first\nwrite a.txt 2", cx);
    let repo = app.repo();
    keys(cx, "space ctrl-g");
    type_text(cx, "Only once");
    keys(cx, "ctrl-enter ctrl-enter");
    assert_eq!(subjects(repo), ["Only once", "first"]);
    assert_eq!(status(repo), "");
    assert_eq!(problems(cx), Vec::<String>::new());
}

/// "I started a clone and closed the dialog with Esc right away." The clone keeps going in
/// the background and opens when done; nothing is left half-made.
#[gpui::test]
fn escape_right_after_starting_a_clone_keeps_it_going(cx: &mut TestAppContext) {
    let (origin, _seed) = remote_with_history();
    let (app, cx) = TestApp::new(cx);
    keys(cx, "ctrl-shift-o");
    let clone = dialog::<CloneDialog>(&app, cx).expect("the clone dialog opens");
    let dest = app.dirs.home().join("notes");
    let (url, typed) = (
        origin.path().to_string_lossy().into_owned(),
        dest.display().to_string(),
    );
    clone.update(cx, |clone, cx| {
        clone
            .url_input()
            .update(cx, |input, cx| input.set_text(&url, cx));
        clone
            .path_input()
            .update(cx, |input, cx| input.set_text(&typed, cx));
    });
    keys(cx, "enter escape");

    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    let dest = std::fs::canonicalize(&dest).expect("the clone finished");
    let active =
        active_model(cx).map(|model| model.read_with(cx, |model, _| model.path().to_owned()));
    assert_eq!(active.as_deref(), Some(dest.as_path()));
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["rev-parse", "HEAD"]),
        origin.git(&["rev-parse", "main"])
    );
}

/// "Escape on the stash-message dialog means no." Nothing is stashed.
#[gpui::test]
fn escape_on_the_stash_message_dialog_stashes_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt 1\ncommit first\nwrite a.txt 2", cx);
    command(&app, cx, "Stash with message…");
    type_text(cx, "never mind");
    keys(cx, "escape");
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    assert_eq!(app.repo().git(&["stash", "list"]), "");
    assert_eq!(status(app.repo()), " M a.txt\n");
    // The focus went back to the list: Space still stages.
    keys(cx, "space");
    assert_eq!(status(app.repo()), "M  a.txt\n");
}

// ---------------------------------------------------------------------------------------------
// Two programs on one repository: the app and the terminal (or a second app window).

/// "I committed in the app, then made another commit in the terminal, then pressed Ctrl+Z in
/// the app." The terminal's commit must survive: undo refuses, or undoes without losing it.
#[gpui::test]
fn undo_after_the_terminal_moved_the_branch_keeps_the_terminal_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt 1\ncommit first\nwrite a.txt 2", cx);
    let repo = app.repo();
    keys(cx, "space ctrl-g");
    type_text(cx, "From the app");
    keys(cx, "ctrl-enter");
    elsewhere(cx, || {
        repo.run("write t.txt terminal\ncommit From the terminal");
    });
    let terminal = repo.rev_parse("HEAD");

    keys(cx, "ctrl-z");

    let reachable = repo
        .git_output(&["merge-base", "--is-ancestor", &terminal, "HEAD"])
        .status
        .success();
    assert!(
        reachable,
        "the terminal's commit is still on the branch: {:?}",
        subjects(repo)
    );
    assert_eq!(repo.read("t.txt"), b"terminal\n");
}

/// "I discarded a file in the app, then kept editing it in my editor, then pressed Ctrl+Z."
/// Undo must not overwrite the newer edit without asking.
#[gpui::test]
fn undoing_a_discard_does_not_overwrite_a_newer_edit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt 1\ncommit first\nwrite a.txt discarded", cx);
    let repo = app.repo();
    keys(cx, "delete");
    assert_eq!(repo.read("a.txt"), b"1\n");
    elsewhere(cx, || repo.write("a.txt", "typed after the discard\n"));

    keys(cx, "ctrl-z");

    assert_eq!(
        repo.read("a.txt"),
        b"typed after the discard\n",
        "the newer edit survives"
    );
}

/// "Two app windows on the same repository (two launches): what one commits, the other shows
/// once I switch to it."
#[gpui::test]
fn a_second_app_on_the_same_repository_follows_the_first(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt 1\ncommit first\nwrite a.txt 2");
    let (dirs_a, dirs_b) = (Dirs::new(), Dirs::new());
    let (_shell_a, a) = launch(&dirs_a.paths, repo.home(), Some(repo.path()), first);
    let (_shell_b, b) = launch(&dirs_b.paths, repo.home(), Some(repo.path()), second);

    b.deactivate_window();
    keys(a, "space ctrl-g");
    type_text(a, "From window A");
    keys(a, "ctrl-enter");
    assert_eq!(subjects(&repo), ["From window A", "first"]);

    a.deactivate_window();
    b.update(|window, _| window.activate_window());
    b.run_until_parked();
    assert_eq!(
        app_head(b),
        Some(repo.rev_parse("HEAD")),
        "B follows A's commit"
    );
    assert!(
        drawn(b, "changes-empty"),
        "and shows nothing left to commit"
    );
}
