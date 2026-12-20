//! The command line, single instance and desktop integrations, with speed guards:
//!
//! - **Command line and single instance:** `lycoris [path]`, `lycoris clone`,
//!   `lycoris pr <n|url>`, `lycoris issue <n|url>` and `lycoris <github-url>` are routed the
//!   same on a cold start and a second launch (`cli::route`), and a known repository is shown
//!   from its cached snapshot in the first frame.
//! - **GitHub URLs:** the "Open GitHub URL…" dialog routes pull requests, issues, commits and
//!   `/blob/` links, and falls back to `open_web` for unknown links.
//! - **Open at a line, per-repository editor:** the diff pane (`Shift+F10` context-menu
//!   helper), review thread blocks (gated on a local clone), the blame sheet, CI annotations,
//!   the per-repository editor override winning over `integrations.editor`, and a launch
//!   that never blocks.
//! - **Keymap and settings live reload:** inotify on the config directory (direct write and
//!   atomic rename) reloads without a focus change; broken TOML keeps the old working
//!   bindings; `OpenKeymapFile` creates and opens `keymap.toml`; an idle hour has zero
//!   wake-ups and zero frames.
//! - **Watch a repository:** reads `viewerSubscription` once per repository and account per
//!   run, updates optimistically in the click frame, sends exact `UpdateSubscription`
//!   bodies, rolls back on error, links "Open on GitHub".
//! - **Launcher badge:** emits `com.canonical.Unity.LauncherEntry` `Update` only when the
//!   unread count changes (mock `LauncherBus`).
//!
//! The last section guards the URL dialog checking its text before it closes, the review
//! threads' editor button gated on the checked-out head, the lookup of an unknown path
//! staying off the UI thread, what `main` starts, the badge at quit and when the dock
//! restarts, and the Watch dialog per account and after a failed read.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use gpui::{
    AppContext as _, Entity, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, div,
};
use lycoris_app::blame::BlameSheet;
use lycoris_app::cli::{self, Command, OpenGitHubUrl, OpenUrlDialog, Target};
use lycoris_app::integrations::open_in_editor;
use lycoris_app::keymap::{self, OpenKeymapFile};
use lycoris_app::launch::{self, Desktop, Launch};
use lycoris_app::launcher_badge::{self, APP_URI, BadgeUpdate, LauncherBus};
use lycoris_app::review::{EditorAccess, PullHead, ReviewThreadBlock, ReviewThreads};
use lycoris_app::single_instance::{self, Claim, Handoff, Handoffs, Primary, Raise};
use lycoris_app::watch::{self, Remedy, WatchDialog};
use lycoris_app::{Measurement, Screen, SidebarMode, Timeline};
use lycoris_git::{GitEnv, Interrupt, Oid, RemoteRepo, ToolCommand};
use lycoris_github::Subscription;
use lycoris_state::ConfigWatcher;
use lycoris_store::{AccountKey, Paths};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::bound_account::{BOUND_TOKEN, bind_active_to_second_account, bound_viewer};
use crate::operations::dialog;
use crate::pull_requests::{exchange, get, graphql};
use crate::repositories::{EnvFor, TOKEN, open_app, sign_in, viewer};
use crate::support::{Dirs, TestApp, active_model, app_state, init_app, open_shell};

// ---------------------------------------------------------------------------------------
// Shared test helpers
// ---------------------------------------------------------------------------------------

/// Fake editor/tool bin directory with a named pipe or report file for argv verification.
struct FakeBin {
    dir: TempDir,
    pipe: PathBuf,
}

impl FakeBin {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("argv");
        ToolCommand::new("mkfifo")
            .arg(&pipe)
            .run(&Interrupt::new())
            .unwrap()
            .ensure_success()
            .unwrap();
        Self { dir, pipe }
    }

    /// Installs `name`, writing `<name>\n<arg1>\n...` into `target`.
    fn install_named(&self, name: &str, target: &Path) {
        let path = self.dir.path().join(name);
        let script = format!(
            "#!/bin/sh\n{{ printf '%s\\n' '{name}'; printf '%s\\n' \"$@\"; }} > '{}'\n",
            target.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Installs `name`, appending its arguments (one per line) to the returned file each time
    /// it runs. Nothing waits on it, so a test can also see that it did not run.
    fn install_logging(&self, name: &str) -> PathBuf {
        let log = self.dir.path().join(format!("{name}.launches"));
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n", log.display());
        let path = self.dir.path().join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        log
    }

    fn env_for(&self) -> EnvFor {
        let dir = self.dir.path().to_owned();
        Box::new(move |home| {
            let mut paths = vec![dir];
            #[expect(
                clippy::disallowed_methods,
                reason = "prepends the test FakeBin directory to PATH so git stays discoverable"
            )]
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            let joined = std::env::join_paths(paths).unwrap();
            GitEnv::hermetic(home).with_var("PATH", joined)
        })
    }

    fn reported(&self) -> Vec<String> {
        let pipe = self.pipe.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(std::fs::read_to_string(pipe));
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("the fake editor never ran")
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn real_sleep(duration: Duration) {
    #[expect(
        clippy::disallowed_methods,
        reason = "waits on a real OS thread (inotify or single-instance listener)"
    )]
    std::thread::sleep(duration);
}

fn become_primary(paths: &Paths) -> (lycoris_store::PrimaryLock, Handoffs) {
    match single_instance::claim(paths, &Raise::default()) {
        Claim::Primary(Primary {
            lock,
            handoffs: Some(handoffs),
        }) => (lock, handoffs),
        other => panic!("expected primary: {other:?}"),
    }
}

fn next_handoff(handoffs: &mut Handoffs) -> Option<Handoff> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(handoff) = handoffs.try_recv() {
            return Some(handoff);
        }
        real_sleep(Duration::from_millis(2));
    }
    None
}

fn active_path(cx: &mut VisualTestContext) -> Option<PathBuf> {
    active_model(cx).map(|model| model.read_with(cx, |model, _| model.path().to_owned()))
}

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn context_switches(name: &str) -> Option<u64> {
    for task in std::fs::read_dir("/proc/self/task").ok()? {
        let dir = task.ok()?.path();
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        if comm.trim_end() != name {
            continue;
        }
        let status = std::fs::read_to_string(dir.join("status")).ok()?;
        return status
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
            .and_then(|count| count.trim().parse().ok());
    }
    None
}

// ---------------------------------------------------------------------------------------
// CLI + single-instance hand-over + speed guards
// ---------------------------------------------------------------------------------------

#[gpui::test]
fn cli_path_handoff_adds_and_activates_repo_and_cold_route_matches(cx: &mut TestAppContext) {
    let repo_a = TestRepo::script("write a.txt one\ncommit init\n");
    let repo_b = TestRepo::script("write b.txt two\ncommit init\n");
    let (_app, cx) = TestApp::new(cx);

    let sock_dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(sock_dir.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    let (forward, served) = mpsc::unbounded();
    cx.update(|_, cx| single_instance::serve(served, cx));

    // Second launch handing over `repo_a`'s path.
    let arg = repo_a.path().as_os_str().to_owned();
    let second =
        std::thread::spawn(move || single_instance::claim(&paths, &Raise::new(&[arg], None)));
    let handoff = next_handoff(&mut handoffs).expect("listener queued path hand-over");
    forward.unbounded_send(handoff).unwrap();
    cx.run_until_parked();
    assert!(matches!(second.join().unwrap(), Claim::HandedOff));
    assert_eq!(
        active_path(cx).as_deref(),
        Some(repo_a.path()),
        "hand-over added and activated repo_a"
    );

    // Cold launch routing with the exact same `cli::route` API reaches the same state for repo_b.
    let cmd = cli::parse(&[repo_b.path().as_os_str().to_owned()], None).unwrap();
    assert_eq!(cmd, Command::OpenPath(repo_b.path().to_path_buf()));
    cx.update(|_, cx| cli::route(cmd, cx));
    cx.run_until_parked();
    assert_eq!(
        active_path(cx).as_deref(),
        Some(repo_b.path()),
        "shared route adds and activates repo_b"
    );
}

/// Speed guard: handing over a known repository activates it in memory synchronously in the
/// handler so the very first frame shows its cached snapshot without waiting on disk I/O.
#[gpui::test]
fn cli_known_repo_handoff_shows_cached_snapshot_in_first_frame(cx: &mut TestAppContext) {
    let repo_a = TestRepo::script("write a.txt one\ncommit init-a\n");
    let repo_b = TestRepo::script("write b.txt two\ncommit init-b\n");
    let (_app, _transport, cx) = open_app(Some(repo_a), &[], None, cx);
    let path_a = active_path(cx).expect("repo_a active");

    // Add and switch to repo_b, leaving repo_a warm in memory with its cached snapshot.
    cx.update(|_, cx| {
        cli::route(Command::OpenPath(repo_b.path().to_path_buf()), cx);
    });
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(repo_b.path()));

    // Hand over repo_a's path: BEFORE `run_until_parked`, repo_a must already be active with
    // its cached snapshot ready to paint in the first frame.
    let raise = Raise::new(&[path_a.as_os_str().to_owned()], None);
    let (active_immediately, has_cached_snapshot) = cx.update(|_, cx| {
        single_instance::raise_main_window(&raise, cx);
        let workspace = lycoris_app::AppState::global(cx).workspace.read(cx);
        let active = workspace.active(cx).cloned();
        let path = active.as_ref().map(|m| m.read(cx).path().to_owned());
        let has_snap = active
            .as_ref()
            .is_some_and(|m| m.read(cx).snapshot().is_some());
        (path, has_snap)
    });
    assert_eq!(
        active_immediately.as_deref(),
        Some(path_a.as_path()),
        "known repo must switch synchronously in the handler, not after a background open"
    );
    assert!(
        has_cached_snapshot,
        "cached snapshot must be available for the first frame"
    );
}

/// ada/widgets #12's conversation as GitHub answers it: `pull_conversation.json`'s #1347 of
/// octocat/Hello-World (the probe, `PullDetail`, `PullTimeline` and the review threads)
/// moved to ada/widgets #12, in every request and answer alike.
fn pull_12_conversation() -> Vec<String> {
    crate::pull_request_detail::conversation()
        .into_iter()
        .map(|exchange| {
            let moved = exchange
                .replace("octocat/Hello-World/pulls/1347", "ada/widgets/pulls/12")
                .replace("octocat/Hello-World/pull/1347", "ada/widgets/pull/12")
                .replace("octocat/Hello-World", "ada/widgets");
            let mut value: Value = serde_json::from_str(&moved).unwrap();
            if let Some(variables) = value
                .pointer_mut("/request/body/variables")
                .filter(|variables| variables["owner"] == "octocat")
            {
                variables["owner"] = json!("ada");
                variables["name"] = json!("widgets");
                variables["number"] = json!(12);
            }
            // The REST probe's answer.
            if let Some(number) = value
                .pointer_mut("/response/body/number")
                .filter(|number| **number == 1347)
            {
                *number = json!(12);
            }
            // `PullDetail`'s pull request: its number and its head, in ada/widgets.
            if let Some(pull) = value
                .pointer_mut("/response/body/data/repository/pullRequest")
                .filter(|pull| pull["number"] == 1347)
            {
                pull["number"] = json!(12);
                pull["headRepository"] = json!({ "name": "widgets", "owner": { "login": "ada" } });
                pull["headRepositoryOwner"] = json!({ "login": "ada" });
            }
            value.to_string()
        })
        .collect()
}

/// What showing the Pull requests screen of ada/widgets with #12 opened asks: whether the
/// repository is a fork, the list's probe and first page (#12), the sidebar count's search
/// and #12's conversation. Its comment box, never focused, asks nothing.
fn pull_12_shown() -> Vec<String> {
    use crate::pull_request_list::{REVIEW_SEARCH, node, open_page, probe, search};
    let mut exchanges = vec![
        crate::pull_requests::repository(),
        probe(),
        open_page(
            vec![node(12, "Back off fetches when the remote is rate limited")],
            1,
            None,
            None,
        ),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    exchanges.extend(pull_12_conversation());
    exchanges
}

/// What the Issues screen reads to show issue 7 of ada/widgets opened from elsewhere: the
/// detail alone (its probe, then the issue), since the list it replaces is not drawn.
fn issue_7_detail() -> Vec<String> {
    vec![
        crate::issues::detail_probe(7),
        crate::issues::detail(7, "The widget stops spinning", "OPEN", None),
    ]
}

#[gpui::test]
fn cli_pr_issue_and_url_handoffs_open_the_target_screen(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let subdir = repo.path().join("src");
    std::fs::create_dir_all(&subdir).unwrap();
    // `pr 12` shows the Pull requests screen with #12: the list's reads and #12's own.
    let mut exchanges = vec![viewer()];
    exchanges.extend(pull_12_shown());
    // `issue 7` shows #7 alone: the list it replaces is not drawn, so not read.
    exchanges.extend(issue_7_detail());
    // The link to #12 shows the Pull requests screen again within a minute: its list
    // revalidates; #12, kept, is opened by the user, so it asks once: its probe
    // carries no ETag here, so the conversation is read again.
    exchanges.push(crate::pull_request_list::probe_unchanged());
    exchanges.extend(pull_12_conversation());
    let (app, _transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);

    // `lycoris pr 12` from a subdirectory of the repo opens Pull Requests.
    let raise_pr = Raise::new(&["pr".into(), "12".into()], None).with_cwd(Some(subdir.clone()));
    cx.update(|_, cx| single_instance::raise_main_window(&raise_pr, cx));
    cx.run_until_parked();
    assert_eq!(screen(&app, cx), Screen::PullRequests);

    // `lycoris issue 7` from the subdirectory opens Issues.
    let raise_issue = Raise::new(&["issue".into(), "7".into()], None).with_cwd(Some(subdir));
    cx.update(|_, cx| single_instance::raise_main_window(&raise_issue, cx));
    cx.run_until_parked();
    assert_eq!(screen(&app, cx), Screen::Issues);

    // `lycoris https://github.com/ada/widgets/pull/12` opens Pull Requests.
    let raise_url = Raise::new(&["https://github.com/ada/widgets/pull/12".into()], None);
    cx.update(|_, cx| single_instance::raise_main_window(&raise_url, cx));
    cx.run_until_parked();
    assert_eq!(screen(&app, cx), Screen::PullRequests);

    // An unknown URL hands off to `open_web`.
    let raise_unknown = Raise::new(&["https://example.com/unknown".into()], None);
    cx.update(|_, cx| single_instance::raise_main_window(&raise_unknown, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/unknown")
    );
}

#[gpui::test]
fn cli_clone_clones_a_local_repository_with_branch_and_activates_it(cx: &mut TestAppContext) {
    let source = TestRepo::script(
        "write a.txt one\ncommit init\nswitch -c topic\nwrite b.txt two\ncommit on-topic\n",
    );
    let dest_root = tempfile::tempdir().unwrap();
    let dest = dest_root.path().join("cloned-repo");
    let (_app, _transport, cx) = open_app(None, &[], None, cx);

    let cmd = Command::Clone {
        target: source.path().display().to_string(),
        branch: Some("topic".into()),
        dest: Some(dest.clone()),
    };
    cx.update(|_, cx| cli::route(cmd, cx));
    cx.run_until_parked();

    assert!(dest.join("b.txt").exists(), "cloned the requested branch");
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
}

/// `lycoris clone` while another clone runs in the foreground is refused, and the
/// running clone stays in the foreground (the refusal used to send it to the background).
#[gpui::test]
fn cli_clone_while_another_clone_runs_leaves_that_clone_in_front(cx: &mut TestAppContext) {
    let first = TestRepo::script("write a.txt one\ncommit init\n");
    let second = TestRepo::script("write b.txt two\ncommit init\n");
    let dest_root = tempfile::tempdir().unwrap();
    let (_app, _transport, cx) = open_app(None, &[], None, cx);
    let clones = cx.update(|_, cx| lycoris_app::repositories::Clones::global(cx));
    clones.update(cx, |clones, cx| {
        assert!(clones.start(
            lycoris_app::repositories::CloneRequest {
                name: "first".into(),
                url: first.path().display().to_string(),
                dest: dest_root.path().join("first"),
                options: lycoris_git::CloneOptions::default(),
            },
            cx,
        ));
    });
    let cmd = Command::Clone {
        target: second.path().display().to_string(),
        branch: None,
        dest: Some(dest_root.path().join("second")),
    };
    cx.update(|_, cx| cli::route(cmd, cx));
    assert!(
        clones.read_with(cx, |clones, _| clones.is_running()
            && !clones.in_background()),
        "the first clone still runs in front of its dialog"
    );
    cx.run_until_parked();
    assert!(
        !dest_root.path().join("second").exists(),
        "the second never started"
    );
}

// ---------------------------------------------------------------------------------------
// "Open GitHub URL…" dialog
// ---------------------------------------------------------------------------------------

#[gpui::test]
fn open_github_url_dialog_routes_commit_blob_and_unknown_urls(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write src/lib.rs line1\\nline2\\nline3\\nline4\\nline5\\nline6\\nline7\\nline8\\nline9\\nline10\\nline11\\nline12\\n\ncommit first\nwrite a.txt two\ncommit second\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let first_sha = repo.rev_parse("HEAD~1").trim().to_owned();
    let file_path = repo.path().join("src/lib.rs");
    let (app, _transport, cx) = open_app(Some(repo), &[], None, cx);

    // 1) Open the dialog via its action and submit a `/blob/…#L12` URL for the open clone → Code screen.
    cx.update(|_, cx| cx.dispatch_action(&OpenGitHubUrl));
    cx.run_until_parked();
    let dlg = dialog::<OpenUrlDialog>(&app, cx).expect("OpenUrlDialog opened");
    dlg.update(cx, |dlg, cx| {
        dlg.field().update(cx, |input, cx| {
            input.set_text(
                "https://github.com/ada/widgets/blob/main/src/lib.rs#L12",
                cx,
            );
        });
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog::<OpenUrlDialog>(&app, cx).is_none(), "dialog closed");
    assert_eq!(
        screen(&app, cx),
        Screen::Code,
        "blob URL navigated to the Code screen"
    );
    let code_screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Code)
            .expect("CodeScreen built")
            .downcast::<lycoris_app::code::CodeScreen>()
            .expect("CodeScreen type")
    });
    assert_eq!(
        code_screen.read_with(cx, |s, _| s.open_file().map(|p| p.to_vec())),
        Some(b"src/lib.rs".to_vec()),
        "blob URL opened src/lib.rs in CodeScreen"
    );
    assert_eq!(
        code_screen.read_with(cx, |s, cx| s
            .viewer()
            .read(cx)
            .code()
            .read(cx)
            .cursor_line()),
        Some(11),
        "blob URL #L12 positioned cursor on 1-based line 12 (0-based 11)"
    );

    // 2) Submit a commit URL for the open clone → History screen.
    cx.update(|window, cx| window.dispatch_action(Box::new(OpenGitHubUrl), cx));
    cx.run_until_parked();
    let dlg = dialog::<OpenUrlDialog>(&app, cx).expect("OpenUrlDialog opened");
    let commit_url = format!("https://github.com/ada/widgets/commit/{first_sha}");
    dlg.update(cx, |dlg, cx| {
        dlg.field()
            .update(cx, |input, cx| input.set_text(&commit_url, cx));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog::<OpenUrlDialog>(&app, cx).is_none(), "dialog closed");
    assert_eq!(
        screen(&app, cx),
        Screen::History,
        "commit URL navigated to History"
    );

    // 3) CLI file path hand-over (`lycoris <file>`) opens the Code screen.
    let raise_file = Raise::new(&[file_path.as_os_str().to_owned()], None);
    cx.update(|_, cx| single_instance::raise_main_window(&raise_file, cx));
    cx.run_until_parked();
    assert_eq!(
        screen(&app, cx),
        Screen::Code,
        "file path hand-over navigated to the Code screen"
    );

    // 4) Submit an unknown URL → falls back to `open_web`.
    cx.update(|window, cx| window.dispatch_action(Box::new(OpenGitHubUrl), cx));
    cx.run_until_parked();
    let dlg = dialog::<OpenUrlDialog>(&app, cx).expect("OpenUrlDialog opened");
    dlg.update(cx, |dlg, cx| {
        dlg.field().update(cx, |input, cx| {
            input.set_text("https://example.org/docs", cx);
        });
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.org/docs"));
}

// ---------------------------------------------------------------------------------------
// Open at line + per-repository editor override + non-blocking speed guard
// ---------------------------------------------------------------------------------------

#[gpui::test]
fn per_repository_editor_override_wins_and_launch_is_non_blocking(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    bin.install_named("zed", &bin.pipe);
    bin.install_named("code", &bin.pipe);
    let env = bin.env_for();

    let repo_a = TestRepo::script("write src/a.rs fn a(){}\ncommit init\n");
    let repo_b = TestRepo::script("write src/b.rs fn b(){}\ncommit init\n");
    let file_a = repo_a.path().join("src/a.rs");
    let file_b = repo_b.path().join("src/b.rs");

    let (_app, _transport, cx) = open_app(Some(repo_a), &[], Some(env), cx);
    // Add repo_b and configure global editor = "zed", repo_a override = "code".
    cx.update(|_, cx| cli::route(Command::OpenPath(repo_b.path().to_path_buf()), cx));
    cx.run_until_parked();
    let repo_a_id = app_state(cx, |state, cx| {
        state
            .workspace
            .read(cx)
            .repositories()
            .iter()
            .find(|m| m.read(cx).path() == file_a.parent().unwrap().parent().unwrap())
            .map(|m| m.read(cx).id)
            .unwrap()
    });
    let (settings, db) = app_state(cx, |state, cx| {
        (
            state.settings.clone(),
            state.workspace.read(cx).services().db.clone(),
        )
    });
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    db.set_repository_editor(repo_a_id, Some("code")).unwrap();
    cx.run_until_parked();

    // That the handler returns before the editor starts is guarded by
    // `open_in_editor_starts_the_editor_off_the_ui_thread`: a task that was only just made
    // is never ready, so asking it here would prove nothing.
    let task_a = cx.update(|_, cx| open_in_editor(&file_a, Some(12), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task_a).unwrap();
    assert_eq!(
        bin.reported(),
        vec![
            "code".to_owned(),
            "-g".to_owned(),
            format!("{}:12", file_a.display())
        ],
        "repo_a's per-repository override (`code`) wins over global `zed`"
    );

    // repo_b has no override → uses global `zed`.
    let task_b = cx.update(|_, cx| open_in_editor(&file_b, Some(5), cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task_b).unwrap();
    assert_eq!(
        bin.reported(),
        vec!["zed".to_owned(), format!("{}:5", file_b.display())],
        "repo_b falls back to global `zed`"
    );
}

#[gpui::test]
fn open_in_editor_at_line_from_diff_pane_and_shift_f10_context_menu(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    bin.install_named("zed", &bin.pipe);
    let env = bin.env_for();

    let repo = TestRepo::script(
        "write f.rs one\\ntwo\\nthree\\n\ncommit init\nwrite f.rs one\\nTWO\\nthree\\n\n",
    );
    let file_path = repo.path().join("f.rs");
    let (_app, _transport, cx) = open_app(Some(repo), &[], Some(env), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    cx.run_until_parked();

    // 1) Open the diff pane's menu ("diff-more") by click and pick "Open in editor at this line"
    // by its label: the menu's type-ahead highlights the first entry starting with the typed
    // letter, and no entry above it starts with "O", however many entries the menu gains.
    let more = cx
        .debug_bounds("diff-more")
        .expect("diff-more button drawn");
    cx.simulate_click(more.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("o");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let reported = bin.reported();
    assert_eq!(reported[0], "zed");
    assert!(
        reported[1].starts_with(&format!("{}:", file_path.display())),
        "expected path:line from diff menu, got {reported:?}"
    );

    // 2) Focus the Changes file list and pick "Open in editor" from its Shift+F10 menu, by
    // label as above: the first entry starting with "O".
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("o");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let reported = bin.reported();
    assert_eq!(reported[0], "zed");
    assert_eq!(reported[1], file_path.display().to_string());
}

#[gpui::test]
fn open_in_editor_at_line_from_blame_sheet(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    bin.install_named("zed", &bin.pipe);
    let env = bin.env_for();

    let repo = TestRepo::script("write lib.rs a\\nb\\nc\\nd\\n\ncommit init\n");
    let file_path = repo.path().join("lib.rs");
    let (app, _transport, cx) = open_app(Some(repo), &[], Some(env), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    cx.run_until_parked();

    let opened = cx.update(|_, cx| lycoris_app::blame::open("lib.rs", None, Some(3), cx));
    assert!(opened);
    cx.run_until_parked();
    let sheet = dialog::<BlameSheet>(&app, cx).expect("BlameSheet opened");
    let launched = sheet.update(cx, |sheet, cx| sheet.open_in_editor(cx));
    assert!(launched);
    cx.run_until_parked();

    assert_eq!(
        bin.reported(),
        vec!["zed".to_owned(), format!("{}:3", file_path.display())]
    );
}

/// Host view rendering one `ReviewThreadBlock` so tests can inspect and click its header button.
struct ThreadHost {
    threads: Entity<ReviewThreads>,
    id: String,
}

impl Render for ThreadHost {
    fn render(
        &mut self,
        _: &mut Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        div()
            .size_full()
            .child(ReviewThreadBlock::new(&self.threads, self.id.clone()))
    }
}

/// The editor button of a review thread acts only when the pull request's repository
/// is listed here **and** has the pull request's head checked out; otherwise it is drawn
/// disabled and its tooltip says why, briefly. "Checked out" is the head commit itself, or a
/// branch that tracks the head branch (local commits on top do not count against it).
#[gpui::test]
fn a_review_thread_without_the_clone_says_open_the_repository_and_is_disabled(
    cx: &mut TestAppContext,
) {
    let bin = FakeBin::new();
    let launches = bin.install_logging("zed");
    let env = bin.env_for();

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/review_threads.json"
    ))
    .unwrap();
    // The clone step 2 lists, made up front so that what the branch indicator asks once it
    // follows the clone's `origin/feature` can be served: the first thread's file (asserted
    // below) on a branch of its own that tracks `origin/feature`, with a local commit on top.
    let first_file = "src/backoff.rs";
    let local_repo = TestRepo::script(&format!(
        "write {first_file} line1\\nline2\\n\ncommit init\n\
         git remote add origin https://github.com/octocat/Hello-World.git\n\
         git update-ref refs/remotes/origin/feature HEAD\n\
         switch -c pr-1347-feature\n\
         git branch --set-upstream-to=origin/feature\n\
         write notes.txt mine\ncommit local-work\n"
    ));
    let mut exchanges: Vec<String> = vec![
        viewer(),
        get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
    ];
    for ex in fixture["exchanges"].as_array().unwrap() {
        exchanges.push(ex.to_string());
    }
    exchanges.extend(crate::branches::quiet_followed_branch(
        "octocat/Hello-World",
        "feature",
        &local_repo.rev_parse("origin/feature"),
    ));

    let (_app, _transport, cx) = open_app(None, &exchanges, Some(env), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    sign_in(cx);
    let remote = RemoteRepo {
        host: "github.com".into(),
        owner: "octocat".into(),
        name: "Hello-World".into(),
    };
    let threads =
        cx.update(|window, cx| cx.new(|cx| ReviewThreads::new(remote.clone(), 1347, window, cx)));
    threads.update(cx, |threads, cx| threads.set_shown(true, cx));
    cx.run_until_parked();
    let first_id = threads.read_with(cx, |t, _| t.threads().unwrap().threads[0].id.clone());
    let first_path = threads.read_with(cx, |t, _| t.threads().unwrap().threads[0].path.clone());
    let first_line = threads.read_with(cx, |t, _| {
        t.threads().unwrap().threads[0].shown_line().unwrap()
    });
    assert_eq!(first_id, "PRRT_kwDOAAABmc000001");
    assert_eq!(first_path, first_file);
    let selector: &'static str = "thread-open-editor-PRRT_kwDOAAABmc000001";

    let host_threads = threads.clone();
    let host_id = first_id.clone();
    let (_host, cx) = cx.cx.add_window_view(move |_, _| ThreadHost {
        threads: host_threads,
        id: host_id,
    });
    cx.run_until_parked();
    let access = |cx: &mut VisualTestContext| {
        threads
            .read_with(cx, |threads, cx| threads.editor_access(&first_id, cx))
            .expect("the thread is known")
    };
    // Redraws the host and clicks the control, whatever its state.
    let click = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let bounds = cx
            .debug_bounds(selector)
            .expect("the control is drawn in every state");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    };
    let some_other_commit: Oid = "6dcb09b5b57875f334f61aebed695e2e4193db5e".parse().unwrap();
    let head = |branch: &str, oid: Oid| PullHead {
        repo: remote.clone(),
        branch: branch.to_owned(),
        oid,
    };

    // 1) No clone of octocat/Hello-World is listed: disabled, and it says so.
    assert_eq!(access(cx), EditorAccess::NoClone);
    assert_eq!(
        access(cx).tooltip().as_ref(),
        "This repository isn't open here"
    );
    click(cx);

    // 2) A clone is listed, on a branch of its own that tracks `origin/feature` with a local
    // commit on top. Until the page says where the head is, nothing counts as checked out.
    let expected_file = local_repo.path().join(&first_path);
    let local_head: Oid = local_repo.rev_parse("HEAD").trim().parse().unwrap();
    cx.update(|_, cx| cli::route(Command::OpenPath(local_repo.path().to_path_buf()), cx));
    cx.run_until_parked();
    assert_eq!(access(cx), EditorAccess::NotCheckedOut { branch: None });
    assert_eq!(
        access(cx).tooltip().as_ref(),
        "Check out this pull request to open this file"
    );
    click(cx);

    // 3) The head is another branch at another commit: disabled, naming the branch.
    threads.update(cx, |threads, cx| {
        threads.set_head(Some(head("release", some_other_commit)), None, cx);
    });
    assert_eq!(
        access(cx),
        EditorAccess::NotCheckedOut {
            branch: Some("release".to_owned())
        }
    );
    assert_eq!(
        access(cx).tooltip().as_ref(),
        "Check out release to open this file"
    );
    click(cx);
    // Three clicks on a disabled control started nothing.
    real_sleep(Duration::from_millis(300));
    assert!(
        !launches.exists(),
        "a disabled control started the editor: {:?}",
        std::fs::read_to_string(&launches)
    );

    // 4) The head is the branch this clone's branch tracks (its commit is not the clone's:
    // there is local work on top): enabled, at the thread's line.
    threads.update(cx, |threads, cx| {
        threads.set_head(Some(head("feature", some_other_commit)), None, cx);
    });
    let ready = EditorAccess::Ready {
        path: expected_file.clone(),
        line: Some(u32::try_from(first_line).unwrap()),
    };
    assert_eq!(access(cx), ready);
    assert_eq!(access(cx).tooltip().as_ref(), "Open in editor at this line");
    click(cx);
    let launched = format!("{}:{first_line}\n", expected_file.display());
    assert_eq!(wait_for_launches(&launches, 1), launched);

    // 5) The head commit itself is checked out, under whatever branch name: enabled.
    threads.update(cx, |threads, cx| {
        threads.set_head(Some(head("release", local_head)), None, cx);
    });
    assert_eq!(access(cx), ready);
    click(cx);
    assert_eq!(
        wait_for_launches(&launches, 2),
        format!("{launched}{launched}"),
        "exactly the two enabled clicks started the editor"
    );
}

/// What the logging fake editor wrote once it ran `count` times (one line per launch here),
/// read a moment later so a launch too many shows as well.
fn wait_for_launches(log: &Path, count: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.lines().count() >= count {
            real_sleep(Duration::from_millis(200));
            return std::fs::read_to_string(log).unwrap_or_default();
        }
        assert!(
            Instant::now() < deadline,
            "the editor ran {} of {count} times: {text:?}",
            text.lines().count()
        );
        real_sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn ci_annotation_click_opens_file_at_line_in_editor(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    bin.install_named("zed", &bin.pipe);
    let env = bin.env_for();

    let repo = TestRepo::script(
        "write src/spin.rs fn main(){}\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let expected_file = repo.path().join("src/spin.rs");
    let api = "https://api.github.com/repos/ada/widgets";
    let sha = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let run_val = json!({
        "id": 31, "workflow_id": 5, "name": "CI", "path": ".github/workflows/ci.yml",
        "display_title": "Add widget", "run_number": 11, "run_attempt": 1, "event": "push",
        "status": "completed", "conclusion": "failure", "head_branch": "main", "head_sha": sha,
        "actor": { "login": "ada" }, "created_at": "2026-12-03T14:20:00Z",
        "run_started_at": "2026-12-03T14:20:00Z", "updated_at": "2026-12-03T14:23:12Z",
        "html_url": "https://github.com/ada/widgets/actions/runs/31",
        "pull_requests": [], "head_repository": { "full_name": "ada/widgets" }
    });
    let jobs_val = json!({
        "total_count": 1,
        "jobs": [{
            "id": 40, "run_id": 31, "run_attempt": 1, "name": "test",
            "status": "completed", "conclusion": "failure",
            "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
            "html_url": "https://github.com/ada/widgets/actions/runs/31/job/40",
            "runner_name": "GitHub Actions 2", "steps": []
        }]
    });
    let checks_val = json!({
        "total_count": 1,
        "check_runs": [{
            "id": 40, "name": "test", "status": "completed", "conclusion": "failure",
            "details_url": null, "html_url": "https://github.com/ada/widgets/runs/40",
            "app": { "slug": "github-actions", "name": "GitHub Actions" },
            "output": { "title": null, "summary": null, "text": null, "annotations_count": 1 }
        }]
    });
    let annotations_val = json!([{
        "path": "src/spin.rs", "start_line": 12, "end_line": 12,
        "annotation_level": "failure", "title": "assertion failed", "message": "boom"
    }]);
    // The run is of the active repository, so the Actions screen shows it beside that
    // repository's run list, which reads the current branch's runs (run 31 among them). The
    // run page reads what the account may do in the repository (for its run controls) and the
    // failed job's log.
    let mut exchanges = vec![
        viewer(),
        crate::actions::runs_on_main(std::slice::from_ref(&run_val)),
        crate::actions::repository_access(true),
        get(
            &format!("{api}/actions/workflows?per_page=100"),
            json!({ "total_count": 1, "workflows": [{ "id": 5, "name": "CI", "path": ".github/workflows/ci.yml", "state": "active" }] }),
        ),
        get(&format!("{api}/actions/runs/31"), run_val),
        get(
            &format!("{api}/actions/runs/31/jobs?filter=latest&per_page=100"),
            jobs_val,
        ),
        get(
            &format!("{api}/actions/runs/31/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{api}/commits/{sha}/check-runs?filter=latest&per_page=100"),
            checks_val,
        ),
        get(
            &format!("{api}/check-runs/40/annotations?per_page=100"),
            annotations_val,
        ),
    ];
    exchanges.extend(crate::actions::failed_job_log());
    let (_app, _transport, cx) = open_app(Some(repo), &exchanges, Some(env), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    sign_in(cx);
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::actions_screen::OpenRun {
                repo: RemoteRepo {
                    host: "github.com".into(),
                    owner: "ada".into(),
                    name: "widgets".into(),
                },
                run_id: 31,
                job_id: None,
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("actions-annotation-0")
        .expect("annotation row rendered");
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        bin.reported(),
        vec!["zed".to_owned(), format!("{}:12", expected_file.display())]
    );
}

// ---------------------------------------------------------------------------------------
// Live keymap/settings reload (inotify on directory, broken file, idle guard)
// ---------------------------------------------------------------------------------------

#[gpui::test]
fn config_watch_live_reloads_keymap_and_settings_and_preserves_bindings_on_broken_toml(
    cx: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let (shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    let mode = |cx: &mut VisualTestContext| shell.read_with(cx, |s, _| s.sidebar_mode());

    let (_watcher, mut raw_rx) =
        ConfigWatcher::start_with_debounce(&dirs.paths.config, Duration::from_millis(40)).unwrap();
    let (forward, served) = mpsc::unbounded();
    let _serve_task = cx.update(|_, cx| keymap::serve_config_changes(served, cx));

    let pump = |raw_rx: &mut mpsc::UnboundedReceiver<lycoris_state::ConfigChange>,
                cx: &mut VisualTestContext| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(change) = raw_rx.try_recv() {
                forward.unbounded_send(change).unwrap();
                cx.run_until_parked();
                return true;
            }
            real_sleep(Duration::from_millis(5));
        }
        false
    };

    // 1) Atomic rename write of keymap.toml (no focus change!) rebinds ToggleSidebar to f9.
    let tmp = dirs.paths.config.join("keymap.toml.tmp");
    std::fs::write(
        &tmp,
        "[[binding]]\nkeys = \"f9\"\naction = \"workspace::ToggleSidebar\"\ncontext = \"Workspace\"\n",
    )
    .unwrap();
    std::fs::rename(&tmp, dirs.paths.keymap_file()).unwrap();
    assert!(pump(&mut raw_rx, cx), "inotify delivered atomic rename");

    assert_eq!(mode(cx), SidebarMode::Expanded);
    cx.simulate_keystrokes("f9");
    assert_eq!(
        mode(cx),
        SidebarMode::Rail,
        "f9 active without focus change"
    );
    cx.simulate_keystrokes("f9");
    assert_eq!(mode(cx), SidebarMode::Expanded);

    // 2) Broken TOML keeps `f9` working and posts the issues warning notice!
    dirs.write_keymap("[[binding]\nkeys = ");
    assert!(pump(&mut raw_rx, cx), "inotify delivered broken write");
    cx.simulate_keystrokes("f9");
    assert_eq!(
        mode(cx),
        SidebarMode::Rail,
        "broken keymap.toml must NEVER drop previously working bindings (R11)"
    );
    let notices = crate::support::notices(cx).read_with(cx, |n, _| {
        n.notices()
            .iter()
            .filter(|notice| notice.title.contains("keymap"))
            .count()
    });
    assert_eq!(notices, 1, "warning notice posted for broken TOML");

    // 3) Fixing keymap.toml applies the new binding (f8) and dismisses the warning notice.
    dirs.write_keymap(
        "[[binding]]\nkeys = \"f8\"\naction = \"workspace::ToggleSidebar\"\ncontext = \"Workspace\"\n",
    );
    assert!(pump(&mut raw_rx, cx), "inotify delivered fix");
    let notices = crate::support::notices(cx).read_with(cx, |n, _| {
        n.notices()
            .iter()
            .filter(|notice| notice.title.contains("keymap"))
            .count()
    });
    assert_eq!(notices, 0, "warning notice dismissed after fix");
    cx.simulate_keystrokes("f8");
    assert_eq!(mode(cx), SidebarMode::Expanded, "new binding f8 works");

    // 4) Live settings.toml edit applies without a focus change.
    dirs.write_settings("[appearance]\nui_size = 15.0\n");
    assert!(pump(&mut raw_rx, cx), "inotify delivered settings edit");
    let ui_size = app_state(cx, |state, cx| {
        state.settings.read(cx).settings().appearance.ui_size
    });
    assert!((ui_size - 15.0).abs() < f32::EPSILON, "ui_size={ui_size}");
}

#[gpui::test]
fn open_keymap_file_command_creates_template_and_opens_in_editor(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    bin.install_named("zed", &bin.pipe);
    let (app, _transport, cx) = open_app(None, &[], Some(bin.env_for()), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    let keymap_file = app.dirs.paths.keymap_file();
    assert!(!keymap_file.exists());

    cx.update(|window, cx| window.dispatch_action(Box::new(OpenKeymapFile), cx));
    cx.run_until_parked();

    assert!(keymap_file.exists(), "keymap.toml created");
    let content = std::fs::read_to_string(&keymap_file).unwrap();
    assert!(content.contains("[[binding]]"), "{content}");
    assert_eq!(
        bin.reported(),
        vec!["zed".to_owned(), keymap_file.display().to_string()]
    );
}

// The idle guard is `config_watch_wakes_for_events_only_and_an_idle_hour_draws_nothing`, at
// the end of this file: it runs the watcher as `main` starts it and counts frames.

// ---------------------------------------------------------------------------------------
// Watch a repository
// ---------------------------------------------------------------------------------------

#[gpui::test]
fn watch_dialog_reads_once_updates_optimistically_and_rolls_back_on_error(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let exchanges = vec![
        viewer(),
        graphql(
            "RepositorySubscription",
            json!({ "owner": "ada", "name": "widgets" }),
            json!({
                "repository": { "id": "R_kgDOAAABmc", "viewerSubscription": "UNSUBSCRIBED" },
                "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-12-12T13:00:00Z" }
            }),
        ),
        graphql(
            "UpdateSubscription",
            json!({ "id": "R_kgDOAAABmc", "state": "SUBSCRIBED" }),
            json!({
                "updateSubscription": { "subscribable": { "viewerSubscription": "SUBSCRIBED" } }
            }),
        ),
        exchange(
            json!({
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "body": {
                    "operationName": "UpdateSubscription",
                    "variables": { "id": "R_kgDOAAABmc", "state": "IGNORED" }
                }
            }),
            500,
            json!({ "message": "Internal Server Error" }),
        ),
    ];
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.update(|_, cx| watch::clear_cache(cx));

    // 1) Open Watch dialog via its action → 1 RepositorySubscription read.
    cx.update(|_, cx| cx.dispatch_action(&watch::Open));
    cx.run_until_parked();
    let dlg = dialog::<WatchDialog>(&app, cx).expect("WatchDialog opened");
    assert_eq!(
        dlg.read_with(cx, |d, _| d.current_state()),
        Some(Subscription::Unsubscribed)
    );
    let count_after_first_open = transport.requests().len();

    // 2) Choose "All activity" (SUBSCRIBED): optimistic in the click's frame!
    let all_bounds = cx
        .debug_bounds("watch-option-all")
        .expect("All activity option drawn");
    // A simulated click runs the executor until it parks, so GitHub has answered by now:
    // step 4 is the one that sees the choice before the answer.
    cx.simulate_click(all_bounds.center(), Modifiers::none());
    assert_eq!(
        dlg.read_with(cx, |d, _| d.current_state()),
        Some(Subscription::Subscribed)
    );
    let count_after_mutation = transport.requests().len();
    assert_eq!(count_after_mutation, count_after_first_open + 1);

    // 3) Close and reopen Watch dialog → 0 additional requests (served from run cache!).
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<WatchDialog>(&app, cx).is_none());
    cx.update(|_, cx| cx.dispatch_action(&watch::Open));
    cx.run_until_parked();
    let dlg = dialog::<WatchDialog>(&app, cx).expect("WatchDialog reopened");
    assert_eq!(
        dlg.read_with(cx, |d, _| d.current_state()),
        Some(Subscription::Subscribed)
    );
    assert_eq!(
        transport.requests().len(),
        count_after_mutation,
        "reopening Watch dialog must read zero times from GitHub (cached for the run)"
    );

    // 4) Choose "Ignore" → optimistic in the same tick before the request lands, then server
    // returns 500 → rolls back to SUBSCRIBED and shows an inline error.
    dlg.update(cx, |d, cx| d.choose(Subscription::Ignored, cx));
    assert_eq!(
        dlg.read_with(cx, |d, _| d.current_state()),
        Some(Subscription::Ignored),
        "optimistic before failure lands"
    );
    cx.run_until_parked();
    assert_eq!(
        dlg.read_with(cx, |d, _| d.current_state()),
        Some(Subscription::Subscribed),
        "rolled back on error"
    );
    assert!(dlg.read_with(cx, |d, _| d.error().is_some()));

    // 5) "Open on GitHub" opens the repository page in the browser.
    let custom_bounds = cx
        .debug_bounds("watch-open-github")
        .expect("Open on GitHub button");
    cx.simulate_click(custom_bounds.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets")
    );
}

// ---------------------------------------------------------------------------------------
// App-icon launcher badge (D3, bus mock)
// ---------------------------------------------------------------------------------------

struct MockBus {
    sent: Arc<Mutex<Vec<BadgeUpdate>>>,
}

impl LauncherBus for MockBus {
    fn emit(&self, update: BadgeUpdate) -> BoxFuture<'static, Result<(), String>> {
        let sent = self.sent.clone();
        async move {
            sent.lock().push(update);
            Ok(())
        }
        .boxed()
    }
}

#[gpui::test]
fn launcher_badge_emits_only_when_unread_count_changes(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let bus = Arc::new(MockBus { sent: sent.clone() });

    cx.update(|_, cx| {
        launcher_badge::watch_launcher_badge_with(bus, cx);
        launcher_badge::report_unread(0, cx); // unchanged from initial 0 → not sent
        launcher_badge::report_unread(3, cx); // 0 -> 3: sent
        launcher_badge::report_unread(3, cx); // unchanged → not sent
        launcher_badge::report_unread(1, cx); // 3 -> 1: sent
        launcher_badge::report_unread(0, cx); // 1 -> 0: sent
        launcher_badge::report_unread(0, cx); // unchanged → not sent
    });
    cx.run_until_parked();

    assert_eq!(
        *sent.lock(),
        vec![
            BadgeUpdate {
                app_uri: APP_URI,
                count: 3,
                count_visible: true,
            },
            BadgeUpdate {
                app_uri: APP_URI,
                count: 1,
                count_visible: true,
            },
            BadgeUpdate {
                app_uri: APP_URI,
                count: 0,
                count_visible: false,
            },
        ]
    );
}

// ---------------------------------------------------------------------------------------
// Helper assertions for CLI parse targets
// ---------------------------------------------------------------------------------------

#[test]
fn cli_target_and_command_round_trip() {
    let cwd = Path::new("/tmp/project");
    assert_eq!(
        cli::parse(&["pr".into(), "42".into()], Some(cwd)),
        Ok(Command::PullRequest {
            target: Target::Number(42),
            cwd: Some(cwd.to_path_buf()),
        })
    );
    assert_eq!(
        cli::parse(&["issue".into(), "9".into()], Some(cwd)),
        Ok(Command::Issue {
            target: Target::Number(9),
            cwd: Some(cwd.to_path_buf()),
        })
    );
}

// ---------------------------------------------------------------------------------------
// Guards for what the first tests left open
// ---------------------------------------------------------------------------------------

/// `to` written as a path relative to `from` that climbs to the root first
/// (`../../../tmp/x/repo`), as someone inside `from` would type it.
fn climbing_path(from: &Path, to: &Path) -> String {
    let ups = from
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count();
    format!(
        "{}{}",
        "../".repeat(ups),
        to.strip_prefix("/").unwrap().display()
    )
}

/// The path of the active repository, read inside the same update as the hand-over.
fn active_path_now(cx: &gpui::App) -> Option<PathBuf> {
    lycoris_app::AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .map(|model| model.read(cx).path().to_owned())
}

/// A path with `..` in it names what the shell says it names. Typed inside
/// repository B, `lycoris ../…/<A>` goes to A (at once, from memory, as any known repository)
/// and `lycoris ../…/<A>/a.txt` opens that file in A's Code screen; neither is taken for a
/// path inside B because its text starts with B's folder.
#[gpui::test]
fn cli_paths_with_parent_components_reach_the_repository_they_name(cx: &mut TestAppContext) {
    let repo_a = TestRepo::script("write a.txt one\ncommit init-a\n");
    let repo_b = TestRepo::script("write b.txt two\ncommit init-b\n");
    let (path_a, path_b) = (repo_a.path().to_owned(), repo_b.path().to_owned());
    let (app, _transport, cx) = open_app(Some(repo_a), &[], None, cx);
    cx.update(|_, cx| cli::route(Command::OpenPath(path_b.clone()), cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(path_b.as_path()));

    let to_a = climbing_path(&path_b, &path_a);
    let raise = Raise::new(&[to_a.clone().into()], None).with_cwd(Some(path_b.clone()));
    let active_at_once = cx.update(|_, cx| {
        single_instance::raise_main_window(&raise, cx);
        active_path_now(cx)
    });
    assert_eq!(
        active_at_once.as_deref(),
        Some(path_a.as_path()),
        "{to_a} from inside B names A, a known repository: active in the handler"
    );
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(path_a.as_path()));

    // Back in B, a file of A named the same way opens in A's Code screen.
    cx.update(|_, cx| cli::route(Command::OpenPath(path_b.clone()), cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(path_b.as_path()));
    let raise = Raise::new(&[format!("{to_a}/a.txt").into()], None).with_cwd(Some(path_b.clone()));
    cx.update(|_, cx| single_instance::raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(path_a.as_path()));
    assert_eq!(screen(&app, cx), Screen::Code);
    let code_screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Code)
            .expect("CodeScreen built")
            .downcast::<lycoris_app::code::CodeScreen>()
            .expect("CodeScreen type")
    });
    assert_eq!(
        code_screen.read_with(cx, |screen, _| screen.open_file().map(|path| path.to_vec())),
        Some(b"a.txt".to_vec()),
        "the file is opened by its path inside A"
    );
}

/// `lycoris pr <n>` and `lycoris issue <n>` mean the repository of the directory the
/// command was typed in, not the one that happens to be active in the window. Two
/// repositories with different GitHub remotes; the other one is active.
#[gpui::test]
fn cli_pr_and_issue_numbers_resolve_in_the_launch_directory_not_the_active_repository(
    cx: &mut TestAppContext,
) {
    let widgets = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let gadgets = TestRepo::script(
        "write b.txt two\ncommit init\ngit remote add origin https://github.com/bob/gadgets.git\n",
    );
    let widgets_path = widgets.path().to_owned();
    let subdir = widgets_path.join("src");
    std::fs::create_dir_all(&subdir).unwrap();
    let exchanges = vec![viewer()];
    let (app, transport, cx) = open_app(Some(widgets), &exchanges, None, cx);
    // This replay answers none of the reads the screens the handoffs open send (they fail
    // as unreachable), so the test sees only where each handoff lands. The active repository
    // changes three times while the Pull requests screen is current, and what that screen
    // re-reads after successful answers cannot be pinned without fixtures for both
    // repositories; the exact requests that went unanswered are asserted at the end, so an
    // extra or repeated one still fails.
    transport.allow_unmatched(
        "the pull request and issue screens' reads go unanswered; asserted exactly at the end",
    );
    sign_in(cx);
    cx.update(|_, cx| cli::route(Command::OpenPath(gadgets.path().to_path_buf()), cx));
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(gadgets.path()));

    let raise = Raise::new(&["pr".into(), "12".into()], None).with_cwd(Some(subdir.clone()));
    cx.update(|_, cx| single_instance::raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(screen(&app, cx), Screen::PullRequests);
    let pulls = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .expect("the screen is built")
            .downcast::<lycoris_app::pull_request_list::PullRequestsScreen>()
            .expect("its type")
    });
    let opened = pulls.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (detail.repo().clone(), detail.number())
        })
    });
    let ada_widgets = RemoteRepo {
        host: "github.com".into(),
        owner: "ada".into(),
        name: "widgets".into(),
    };
    assert_eq!(opened, Some((ada_widgets.clone(), 12)));
    assert_eq!(
        active_path(cx).as_deref(),
        Some(widgets_path.as_path()),
        "the launch directory's repository becomes the active one"
    );

    // The same for an issue, with the other repository active again.
    cx.update(|_, cx| cli::route(Command::OpenPath(gadgets.path().to_path_buf()), cx));
    cx.run_until_parked();
    let raise = Raise::new(&["issue".into(), "7".into()], None).with_cwd(Some(subdir));
    cx.update(|_, cx| single_instance::raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(screen(&app, cx), Screen::Issues);
    let issues = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Issues)
            .expect("the screen is built")
            .downcast::<lycoris_app::issues::IssuesScreen>()
            .expect("its type")
    });
    let opened = issues.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (detail.repo().clone(), detail.number())
        })
    });
    assert_eq!(opened, Some((ada_widgets, 7)));

    // What went unanswered (as a set with counts; the order between the screens' tasks is
    // free): #12 and its list in ada/widgets, the fork check of bob/gadgets when it became
    // active, then ada/widgets again as it became active for #7.
    let api = "https://api.github.com";
    let widgets_api = format!("{api}/repos/ada/widgets");
    let mut unmatched = transport.unmatched();
    unmatched.sort();
    let mut expected = vec![
        format!("GET {widgets_api}/pulls/12"),
        format!("POST {api}/graphql"),
        format!("GET {widgets_api}"),
        format!("GET {widgets_api}/pulls?state=all&sort=updated&direction=desc&per_page=1"),
        format!("GET {api}/repos/bob/gadgets"),
        format!("GET {widgets_api}/pulls/12"),
        format!("GET {widgets_api}/issues/7"),
        format!("GET {widgets_api}"),
    ];
    expected.sort();
    assert_eq!(unmatched, expected);
    let mut operations: Vec<String> = transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .map(|body| {
            body["operationName"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    operations.sort();
    // No comment box was used, so nobody asked who can be mentioned.
    assert_eq!(operations, ["SearchPullRequests"]);
}

/// Launches never block the UI thread: when `open_in_editor` returns, the editor has been
/// neither looked up nor started. The test executor runs background work only when asked,
/// so an editor that ran before the executor was driven was started inside the handler.
#[gpui::test]
fn open_in_editor_starts_the_editor_off_the_ui_thread(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    // A regular file, not the pipe: the fake editor finishes without a reader.
    let started = bin.dir.path().join("started");
    bin.install_named("zed", &started);
    let env = bin.env_for();
    let repo = TestRepo::script("write src/a.rs fn a(){}\ncommit init\n");
    let file = repo.path().join("src/a.rs");
    let (_app, _transport, cx) = open_app(Some(repo), &[], Some(env), cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    cx.run_until_parked();

    let task = cx.update(|_, cx| open_in_editor(&file, Some(3), cx));
    real_sleep(Duration::from_millis(250));
    assert!(
        !started.exists(),
        "the editor ran before the background executor did: it was started in the handler"
    );
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let ran = loop {
        let text = std::fs::read_to_string(&started).unwrap_or_default();
        if text.lines().count() >= 2 || Instant::now() > deadline {
            break text;
        }
        real_sleep(Duration::from_millis(5));
    };
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        ["zed".to_owned(), format!("{}:3", file.display())]
    );
}

/// Counts the frames the window draws: a status-bar slot view the shell draws in every frame.
struct FrameProbe(std::rc::Rc<std::cell::Cell<usize>>);

impl Render for FrameProbe {
    fn render(
        &mut self,
        _: &mut Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.0.set(self.0.get() + 1);
        div()
    }
}

/// Speed guard over the wiring `main` uses (`keymap::watch_config`): while the
/// config files are unchanged the watcher's thread is not woken once in 1.25 s (so a timer
/// that looks every second is caught, not only a fast one), and an idle hour of the app's
/// clock reloads nothing and draws no frame.
#[gpui::test]
fn config_watch_wakes_for_events_only_and_an_idle_hour_draws_nothing(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    cx.update(|_, cx| keymap::watch_config(cx));
    cx.run_until_parked();

    real_sleep(Duration::from_millis(50));
    let before = context_switches("lycoris-cfg-w").expect("main's wiring started the watcher");
    real_sleep(Duration::from_millis(1250));
    assert_eq!(
        context_switches("lycoris-cfg-w"),
        Some(before),
        "blocked on the directory's events: no wake-up, not even one a second"
    );

    let settings = app_state(cx, |state, _| state.settings.clone());
    let reloads = Arc::new(Mutex::new(0usize));
    let counter = reloads.clone();
    let _watch = cx.update(|_, cx| {
        cx.observe(&settings, move |_, _| {
            *counter.lock() += 1;
        })
    });
    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let probe = cx.update(|_, cx| cx.new(|_| FrameProbe(std::rc::Rc::clone(&frames))));
    shell.update(cx, |shell, cx| {
        shell.set_status_slot(
            lycoris_app::StatusSlot::BackgroundWork,
            Some(probe.into()),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(frames.get() > 0, "the probe is drawn with the window");
    frames.set(0);
    for _ in 0..3600 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert_eq!(*reloads.lock(), 0, "nothing was reloaded");
    assert_eq!(frames.get(), 0, "an idle hour draws no frame");
}

/// Over the observer `watch_launcher_badge` installs (not `report_unread` called by
/// hand): nothing is sent while nothing is unread, and the first listing with an unread
/// thread sends its count once, however often the Inbox model notifies.
#[gpui::test]
fn launcher_badge_follows_the_inbox_itself(cx: &mut TestAppContext) {
    use crate::inbox::{listing, thread};

    let mention = thread("42", "Issue", 77, "mention", true, 10);
    // No repository: the first-run screen shows and lists the account's repositories. The
    // Inbox screen is never shown, so its rows' subjects are not read.
    let exchanges = vec![
        viewer(),
        get(
            "https://api.github.com/user/repos?per_page=100&sort=pushed",
            json!([]),
        ),
        listing(None, "W/\"e1\"", std::slice::from_ref(&mention)),
    ];
    let (_app, _transport, cx) = open_app(None, &exchanges, None, cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let bus = Arc::new(MockBus { sent: sent.clone() });
    cx.update(|_, cx| launcher_badge::watch_launcher_badge_with(bus, cx));
    cx.run_until_parked();
    assert_eq!(*sent.lock(), [], "nothing unread, nothing sent");

    sign_in(cx);
    cx.run_until_parked();
    assert_eq!(
        *sent.lock(),
        [BadgeUpdate {
            app_uri: APP_URI,
            count: 1,
            count_visible: true,
        }],
        "the Inbox's first listing has one unread thread"
    );
}

/// A choice outlives the dialog. Closing the dialog before GitHub has answered
/// still sends the change, and the next opening shows what GitHub confirmed or, when GitHub
/// refused, what it had before: never a choice nobody confirmed (the run cache is not read
/// again, so a wrong value would stay until Lycoris restarts).
#[gpui::test]
fn watch_choice_made_just_before_closing_is_sent_and_never_left_unconfirmed(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let exchanges = vec![
        viewer(),
        graphql(
            "RepositorySubscription",
            json!({ "owner": "ada", "name": "widgets" }),
            json!({
                "repository": { "id": "R_kgDOAAABmc", "viewerSubscription": "UNSUBSCRIBED" },
                "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-12-12T13:00:00Z" }
            }),
        ),
        graphql(
            "UpdateSubscription",
            json!({ "id": "R_kgDOAAABmc", "state": "SUBSCRIBED" }),
            json!({
                "updateSubscription": { "subscribable": { "viewerSubscription": "SUBSCRIBED" } }
            }),
        ),
        exchange(
            json!({
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "body": {
                    "operationName": "UpdateSubscription",
                    "variables": { "id": "R_kgDOAAABmc", "state": "IGNORED" }
                }
            }),
            500,
            json!({ "message": "Internal Server Error" }),
        ),
    ];
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.update(|_, cx| watch::clear_cache(cx));
    cx.update(|_, cx| cx.dispatch_action(&watch::Open));
    cx.run_until_parked();
    let read = transport.requests().len();

    // Chosen and closed before anything else runs: the write has not started yet.
    let choose_and_close = |state: Subscription, cx: &mut VisualTestContext| {
        let open = dialog::<WatchDialog>(&app, cx).expect("the Watch dialog is open");
        open.update(cx, |dialog, cx| dialog.choose(state, cx));
        drop(open);
        cx.simulate_keystrokes("escape");
        assert!(dialog::<WatchDialog>(&app, cx).is_none(), "closed");
    };
    let reopened = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| cx.dispatch_action(&watch::Open));
        cx.run_until_parked();
        dialog::<WatchDialog>(&app, cx)
            .expect("the Watch dialog is open again")
            .read_with(cx, |dialog, _| dialog.current_state())
    };

    choose_and_close(Subscription::Subscribed, cx);
    assert_eq!(
        transport.requests().len(),
        read + 1,
        "the change is sent though its dialog is gone"
    );
    assert_eq!(reopened(cx), Some(Subscription::Subscribed));

    choose_and_close(Subscription::Ignored, cx);
    assert_eq!(transport.requests().len(), read + 2);
    assert_eq!(
        reopened(cx),
        Some(Subscription::Subscribed),
        "GitHub refused the change after the dialog closed: its last answer stands"
    );
    assert_eq!(
        transport.requests().len(),
        read + 2,
        "and nothing is read again"
    );
}

// ---------------------------------------------------------------------------------------
// What a later review left open
// ---------------------------------------------------------------------------------------

/// The dialog checks the text before it closes. A link without its scheme and the
/// `owner/name#number` of a repository listed here open; anything else stays in the field
/// with a reason under it.
#[gpui::test]
fn open_github_url_dialog_checks_the_text_before_it_closes(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    // The link to #12 shows the Pull requests screen with #12.
    let mut exchanges = vec![viewer()];
    exchanges.extend(pull_12_shown());
    // What #7 of ada/widgets is: GitHub knows no such number here, which it answers with
    // null and a NOT_FOUND error
    // (<https://docs.github.com/en/graphql/guides/forming-calls-with-graphql>).
    let mut missing: Value =
        serde_json::from_str(&crate::links::kind_of("ada", "widgets", 7, &Value::Null)).unwrap();
    missing["response"]["body"]["errors"] = json!([{
        "type": "NOT_FOUND",
        "path": ["repository", "issueOrPullRequest"],
        "locations": [{ "line": 7, "column": 5 }],
        "message": "Could not resolve to an issue or pull request with the number of 7.",
    }]);
    exchanges.push(missing.to_string());
    let (app, _transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    let open = |cx: &mut VisualTestContext| {
        if let Some(open) = dialog::<OpenUrlDialog>(&app, cx) {
            return open;
        }
        cx.update(|window, cx| window.dispatch_action(Box::new(OpenGitHubUrl), cx));
        cx.run_until_parked();
        dialog::<OpenUrlDialog>(&app, cx).expect("the dialog opens")
    };
    // Types `text` over the field's contents and presses Enter; the field's error afterwards,
    // or `None` when the dialog closed.
    let submit = |text: &str, cx: &mut VisualTestContext| -> Option<Option<String>> {
        let dlg = open(cx);
        dlg.update(cx, |dlg, cx| {
            dlg.field().update(cx, |input, cx| input.set_text(text, cx));
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        dialog::<OpenUrlDialog>(&app, cx).map(|dlg| {
            dlg.read_with(cx, |dlg, cx| {
                dlg.field().read(cx).error().map(ToString::to_string)
            })
        })
    };
    let before = screen(&app, cx);

    // Text that is no link: the dialog stays, says what it takes, and nothing was opened.
    assert_eq!(
        submit("hello", cx),
        Some(Some("Enter a link that starts with https://".to_owned()))
    );
    assert_eq!(cx.opened_url(), None);
    assert_eq!(screen(&app, cx), before);
    // Typing again takes the error away.
    cx.simulate_input("!");
    cx.run_until_parked();
    assert_eq!(
        open(cx).read_with(cx, |dlg, cx| dlg.field().read(cx).error().cloned()),
        None,
        "the error goes when the text changes"
    );
    assert_eq!(
        submit("  ", cx),
        Some(Some("Paste a GitHub link".to_owned())),
        "an empty field"
    );
    // A repository nobody listed here cannot be told from a typo.
    assert_eq!(
        submit("nobody/nothing#3", cx),
        Some(Some(
            "nobody/nothing isn't one of your repositories here. Paste the full link.".to_owned()
        ))
    );
    assert_eq!(
        submit("ftp://github.com/ada/widgets", cx),
        Some(Some("Enter a link that starts with https://".to_owned())),
        "a scheme no browser page has"
    );
    assert_eq!(cx.opened_url(), None);
    assert_eq!(screen(&app, cx), before);

    // A link copied without its scheme.
    assert_eq!(submit("github.com/ada/widgets/pull/12", cx), None);
    assert_eq!(screen(&app, cx), Screen::PullRequests);
    // The short form of an issue or pull request of a repository listed here becomes that
    // repository's link, host and spelling from its remote. Whether #7 is an issue or a
    // pull request takes one read, which GitHub answers with "no such number": the link
    // router then hands the link to the browser, which shows the link that was built.
    assert_eq!(submit("Ada/Widgets#7", cx), None);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/issues/7")
    );
    // Another site, still without its scheme: the browser's.
    assert_eq!(submit("example.org/docs", cx), None);
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.org/docs"));
}

/// What an unknown path is (a file, a folder, a repository) is looked up off the UI
/// thread. The path is a file while the handler runs and a repository's folder right after
/// it returns: a handler that looked while it ran would add the file's parent folder.
#[gpui::test]
fn an_unknown_path_is_looked_up_off_the_ui_thread(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit init\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("thing");
    std::fs::write(&path, "a file, for now").unwrap();
    let (_app, _transport, cx) = open_app(None, &[], None, cx);
    assert_eq!(active_path(cx), None);

    cx.update(|_, cx| {
        cli::route(Command::OpenPath(path.clone()), cx);
        // The handler has returned and nothing else has run yet.
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(repo.path(), &path).unwrap();
    });
    cx.run_until_parked();

    assert_eq!(
        active_path(cx).as_deref(),
        Some(repo.path()),
        "the path was looked at after the handler returned"
    );
}

/// What `main` starts inside the application. Without its hand to the config watch a
/// hand edit of `settings.toml` waits for the next focus; without the badge the unread count
/// never reaches the dock; without the cold route `lycoris <path>` opens the wrong thing.
#[gpui::test]
fn startup_wiring_starts_the_config_watch_the_badge_and_the_cold_route(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit init\n");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let timeline = Timeline::start();
    let args = vec![repo.path().as_os_str().to_owned()];
    let window = cx.update(|cx| {
        init_app(Some(dirs.paths.clone()), cx);
        launch::start(
            Launch {
                args: &args,
                cwd: None,
                handoffs: None,
                timeline: &timeline,
                measurement: Measurement::None,
                report: Box::new(|_| {}),
            },
            Desktop {
                portal: false,
                launcher: Arc::new(MockBus { sent: sent.clone() }),
            },
            cx,
        )
    });
    let window = window.expect("the main window opens");
    cx.run_until_parked();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);

    // The cold route: the path on the command line is the active repository.
    assert_eq!(active_path(cx).as_deref(), Some(repo.path()));
    assert!(timeline.has(lycoris_app::milestone::FIRST_WINDOW));

    // The badge: an unread count reaches the bus the launch was given.
    cx.update(|_, cx| launcher_badge::report_unread(2, cx));
    cx.run_until_parked();
    assert_eq!(*sent.lock(), vec![BadgeUpdate::from_unread(2)]);

    // The config watch: its thread waits on the config directory. (An event from that thread
    // cannot be served under the test scheduler, which allows no wake-up from another
    // thread; `config_watch_live_reloads_keymap_and_settings…` covers what an event does.)
    real_sleep(Duration::from_millis(50));
    assert!(
        context_switches("lycoris-cfg-w").is_some(),
        "the launch started the config directory's watch"
    );
}

/// The count on the app icon does not outlive the app. Quitting with a count showing
/// sends one last update that hides it; quitting with none sends nothing.
#[gpui::test]
fn the_badge_is_cleared_at_quit(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let bus = Arc::new(MockBus { sent: sent.clone() });
    cx.update(|_, cx| {
        launcher_badge::watch_launcher_badge_with(bus, cx);
        launcher_badge::report_unread(4, cx);
    });
    cx.run_until_parked();
    assert_eq!(*sent.lock(), vec![BadgeUpdate::from_unread(4)]);

    cx.quit();
    assert_eq!(
        *sent.lock(),
        vec![BadgeUpdate::from_unread(4), BadgeUpdate::from_unread(0)],
        "the last thing the dock hears hides the count"
    );
}

#[gpui::test]
fn quitting_with_no_count_on_the_badge_sends_nothing(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let bus = Arc::new(MockBus { sent: sent.clone() });
    cx.update(|_, cx| {
        launcher_badge::watch_launcher_badge_with(bus, cx);
        launcher_badge::report_unread(2, cx);
        launcher_badge::report_unread(0, cx);
    });
    cx.run_until_parked();
    let before = sent.lock().len();
    assert_eq!(before, 2);

    cx.quit();
    assert_eq!(sent.lock().len(), before, "the count was hidden already");
}

/// A bus that can refuse signals, and says when a dock starts.
struct MoodyBus {
    sent: Arc<Mutex<Vec<BadgeUpdate>>>,
    failing: Arc<Mutex<bool>>,
    docks: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
}

impl LauncherBus for MoodyBus {
    fn emit(&self, update: BadgeUpdate) -> BoxFuture<'static, Result<(), String>> {
        let (sent, failing) = (self.sent.clone(), self.failing.clone());
        async move {
            if *failing.lock() {
                return Err("org.freedesktop.DBus.Error.NoServer: no session bus".to_owned());
            }
            sent.lock().push(update);
            Ok(())
        }
        .boxed()
    }

    fn dock_started(&self) -> futures::stream::BoxStream<'static, ()> {
        match self.docks.lock().take() {
            Some(docks) => futures::StreamExt::boxed(docks),
            None => futures::StreamExt::boxed(futures::stream::pending()),
        }
    }
}

/// A dock that starts after the count was sent hears it again (and hears nothing
/// when no count shows), and a session bus that is not there costs the updates sent
/// meanwhile, not the ones after it.
#[gpui::test]
fn the_badge_is_sent_again_when_a_dock_starts_and_outlives_a_missing_bus(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let failing = Arc::new(Mutex::new(true));
    let (dock_started, docks) = mpsc::unbounded();
    let bus = Arc::new(MoodyBus {
        sent: sent.clone(),
        failing: failing.clone(),
        docks: Mutex::new(Some(docks)),
    });
    cx.update(|_, cx| {
        launcher_badge::watch_launcher_badge_with(bus, cx);
        launcher_badge::report_unread(3, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        *sent.lock(),
        vec![],
        "no bus: nothing arrives, nothing breaks"
    );

    // The bus is back. The count that never arrived is what a starting dock is told.
    *failing.lock() = false;
    dock_started.unbounded_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(*sent.lock(), vec![BadgeUpdate::from_unread(3)]);

    // Later counts arrive as usual.
    cx.update(|_, cx| launcher_badge::report_unread(5, cx));
    cx.run_until_parked();
    cx.update(|_, cx| launcher_badge::report_unread(0, cx));
    cx.run_until_parked();
    let all = vec![
        BadgeUpdate::from_unread(3),
        BadgeUpdate::from_unread(5),
        BadgeUpdate::from_unread(0),
    ];
    assert_eq!(*sent.lock(), all);

    // With no count showing a starting dock has nothing to hear.
    dock_started.unbounded_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(*sent.lock(), all);
}

/// `RepositorySubscription` for ada/widgets as the account with `token`, answering `state`.
fn subscription_read(token: &str, state: &str) -> String {
    exchange(
        json!({
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "headers": { "authorization": format!("Bearer {token}") },
            "body": {
                "operationName": "RepositorySubscription",
                "variables": { "owner": "ada", "name": "widgets" }
            }
        }),
        200,
        json!({ "data": {
            "repository": { "id": "R_kgDOAAABmc", "viewerSubscription": state },
            "rateLimit": { "cost": 1, "remaining": 4999, "resetAt": "2026-12-12T13:00:00Z" }
        } }),
    )
}

fn ada_widgets() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".into(),
        owner: "ada".into(),
        name: "widgets".into(),
    }
}

/// Opens the Watch dialog for the active repository and waits for it to settle.
fn open_watch(app: &TestApp, cx: &mut VisualTestContext) -> Entity<WatchDialog> {
    cx.update(|_, cx| cx.dispatch_action(&watch::Open));
    cx.run_until_parked();
    dialog::<WatchDialog>(app, cx).expect("the Watch dialog is open")
}

/// A watch setting is an account's. After the repository goes to the host's other
/// account the dialog shows that account's setting, read once, and never the first one's;
/// each account's answer is kept for the run.
#[gpui::test]
fn watch_state_is_per_account(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let exchanges = vec![
        viewer(),
        bound_viewer(),
        // Only the host's default account (ada) has an Inbox.
        crate::repositories::quiet_inbox(),
        subscription_read(TOKEN, "UNSUBSCRIBED"),
        subscription_read(BOUND_TOKEN, "IGNORED"),
    ];
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.update(|_, cx| watch::clear_cache(cx));
    let reads = |transport: &lycoris_github::ReplayTransport| {
        crate::bound_account::tokens(transport, |url| url.ends_with("/graphql"))
            .into_iter()
            .filter(|token| token.contains(TOKEN) || token.contains(BOUND_TOKEN))
            .count()
    };
    let ada = AccountKey::new("github.com", "ada");
    let hubot = AccountKey::new("github.com", "hubot");

    // ada's setting.
    let dlg = open_watch(&app, cx);
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.current_state()),
        Some(Subscription::Unsubscribed)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let after_ada = reads(&transport);

    // The repository now answers as hubot: hubot's setting, read once.
    bind_active_to_second_account(cx);
    let after_binding = reads(&transport);
    let dlg = open_watch(&app, cx);
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.current_state()),
        Some(Subscription::Ignored),
        "hubot's own setting, not the one ada has"
    );
    assert_eq!(reads(&transport), after_binding + 1, "read once for hubot");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let dlg = open_watch(&app, cx);
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.current_state()),
        Some(Subscription::Ignored)
    );
    assert_eq!(reads(&transport), after_binding + 1, "and kept for the run");
    assert!(after_binding >= after_ada);

    // Both answers are kept, each under its account.
    let kept = |account: &AccountKey, cx: &mut VisualTestContext| {
        cx.update(|_, cx| watch::cached_for(account, &ada_widgets(), cx))
            .map(|subscription| subscription.state)
    };
    assert_eq!(kept(&ada, cx), Some(Subscription::Unsubscribed));
    assert_eq!(kept(&hubot, cx), Some(Subscription::Ignored));
    assert_eq!(
        cx.update(|_, cx| watch::cached(&ada_widgets(), cx))
            .map(|subscription| subscription.state),
        Some(Subscription::Ignored),
        "the account that answers for the repository now"
    );
}

/// A failed read is not a dead end. The line under the rows says what happened
/// and offers Retry, which reads again; the line is laid out whether or not it says
/// anything, so the dialog's buttons stay where they are.
#[gpui::test]
fn a_failed_watch_read_offers_retry_which_reads_again(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let read = json!({
        "method": "POST",
        "url": "https://api.github.com/graphql",
        "body": {
            "operationName": "RepositorySubscription",
            "variables": { "owner": "ada", "name": "widgets" }
        }
    });
    let exchanges = vec![
        viewer(),
        exchange(read, 502, json!({ "message": "Bad Gateway" })),
        subscription_read(TOKEN, "SUBSCRIBED"),
    ];
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.update(|_, cx| watch::clear_cache(cx));

    let dlg = open_watch(&app, cx);
    let failed_at = transport.requests().len();
    assert_eq!(dlg.read_with(cx, |dlg, _| dlg.current_state()), None);
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.error().map(ToString::to_string)),
        Some("GitHub is having trouble right now. Try again in a moment.".to_owned())
    );
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.remedy()),
        Some(Remedy::Retry)
    );
    assert!(cx.debug_bounds("watch-error").is_some());
    assert!(cx.debug_bounds("watch-sign-in").is_none());
    let close_while_failed = cx.debug_bounds("watch-close").expect("Close is drawn");
    let status_while_failed = cx.debug_bounds("watch-status").expect("the status line");
    // A row cannot be chosen before the setting is known.
    let all = cx.debug_bounds("watch-option-all").unwrap();
    cx.simulate_click(all.center(), Modifiers::none());
    assert_eq!(transport.requests().len(), failed_at, "nothing was sent");

    let retry = cx.debug_bounds("watch-retry").expect("Retry is offered");
    cx.simulate_click(retry.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), failed_at + 1, "read again");
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.current_state()),
        Some(Subscription::Subscribed)
    );
    assert_eq!(dlg.read_with(cx, |dlg, _| dlg.error().cloned()), None);
    assert!(cx.debug_bounds("watch-retry").is_none());
    assert!(cx.debug_bounds("watch-error").is_none());
    assert!(
        cx.debug_bounds("watch-option-all-check").is_some(),
        "the level GitHub has carries the check"
    );
    assert!(cx.debug_bounds("watch-option-ignore-check").is_none());

    // The line that held the error is still laid out, and Close did not move.
    assert_eq!(
        cx.debug_bounds("watch-status").map(|bounds| bounds.size),
        Some(status_while_failed.size)
    );
    assert_eq!(cx.debug_bounds("watch-close"), Some(close_while_failed));
}

/// With nobody signed in for the host the dialog says so and offers Sign in, which
/// opens the sign-in dialog.
#[gpui::test]
fn the_watch_dialog_offers_sign_in_when_nobody_is_signed_in(cx: &mut TestAppContext) {
    let (app, transport, cx) = open_app(None, &[], None, cx);
    cx.update(|_, cx| watch::open_for_repo(ada_widgets(), cx));
    cx.run_until_parked();
    let dlg = dialog::<WatchDialog>(&app, cx).expect("the Watch dialog is open");
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.error().map(ToString::to_string)),
        Some("Sign in to github.com to watch this repository.".to_owned())
    );
    assert_eq!(
        dlg.read_with(cx, |dlg, _| dlg.remedy()),
        Some(Remedy::SignIn)
    );
    assert!(!dlg.read_with(cx, |dlg, _| dlg.is_loading()));
    assert!(cx.debug_bounds("watch-retry").is_none());
    let before = transport.requests().len();

    let sign_in_button = cx
        .debug_bounds("watch-sign-in")
        .expect("Sign in is offered");
    cx.simulate_click(sign_in_button.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        dialog::<lycoris_app::accounts::SignInDialog>(&app, cx).is_some(),
        "the sign-in dialog opened"
    );
    assert_eq!(transport.requests().len(), before, "nothing was asked");
}

/// A repository's own editor that is not installed is named in the notice, which points
/// at the repository's settings (where that editor is set), not at the app-wide ones.
#[gpui::test]
fn a_missing_per_repository_editor_points_at_the_repositorys_settings(cx: &mut TestAppContext) {
    let bin = FakeBin::new();
    let launches = bin.install_logging("zed");
    let repo = TestRepo::script("write src/a.rs fn a(){}\ncommit init\n");
    let file = repo.path().join("src/a.rs");
    let (_app, _transport, cx) = open_app(Some(repo), &[], Some(bin.env_for()), cx);
    let (settings, db) = app_state(cx, |state, cx| {
        (
            state.settings.clone(),
            state.workspace.read(cx).services().db.clone(),
        )
    });
    settings.update(cx, |settings, cx| {
        settings.update(|s| s.integrations.editor = "zed".to_owned(), cx);
    });
    let id = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    db.set_repository_editor(id, Some("no-such-editor-fp-e"))
        .unwrap();
    cx.run_until_parked();

    let task = cx.update(|_, cx| open_in_editor(&file, Some(3), cx));
    cx.run_until_parked();
    let result = cx.foreground_executor().block_test(task);
    assert!(result.is_err(), "{result:?}");
    cx.run_until_parked();
    let shown: Vec<(String, Option<String>)> = crate::support::notices(cx).read_with(cx, |n, _| {
        n.notices()
            .iter()
            .map(|notice| {
                (
                    notice.title.to_string(),
                    notice.detail.as_ref().map(ToString::to_string),
                )
            })
            .collect()
    });
    assert_eq!(
        shown,
        vec![(
            "no-such-editor-fp-e isn't installed".to_owned(),
            Some(
                "This repository names its own editor. Choose another under Account and editor \
                 in the repository's settings."
                    .to_owned()
            )
        )]
    );
    assert!(
        !launches.exists(),
        "the app-wide editor is not started in its place"
    );
}

/// `lycoris pr 12` outside GitHub. A directory whose repository has no hosted remote
/// gets a notice. One whose remote is on a host nobody is signed in to (another forge, or a
/// GitHub server without an account here) is not asked through the API: the host's own page
/// for that number opens in the browser, as for a pasted link.
#[gpui::test]
fn a_pull_request_number_outside_github_says_so_or_opens_the_hosts_page(cx: &mut TestAppContext) {
    let bare = TestRepo::script("write a.txt one\ncommit init\n");
    let elsewhere = TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://git.example.org/ada/widgets.git\n",
    );
    let (app, transport, cx) = open_app(None, &[], None, cx);
    let before = screen(&app, cx);
    let asked = transport.requests().len();
    let titles = |cx: &mut VisualTestContext| -> Vec<String> {
        crate::support::notices(cx).read_with(cx, |n, _| {
            n.notices()
                .iter()
                .map(|notice| notice.title.to_string())
                .collect()
        })
    };

    let raise =
        Raise::new(&["pr".into(), "12".into()], None).with_cwd(Some(bare.path().to_path_buf()));
    cx.update(|_, cx| single_instance::raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(
        titles(cx),
        vec!["No GitHub repository found in that directory"]
    );
    assert_eq!(cx.opened_url(), None);

    let raise = Raise::new(&["pr".into(), "12".into()], None)
        .with_cwd(Some(elsewhere.path().to_path_buf()));
    cx.update(|_, cx| single_instance::raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://git.example.org/ada/widgets/pull/12")
    );
    assert_eq!(titles(cx).len(), 1, "no second notice");

    assert_eq!(screen(&app, cx), before);
    assert_eq!(transport.requests().len(), asked, "GitHub was not asked");
}
