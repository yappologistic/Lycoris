//! Fetch, pull and push against local bare remotes, with git as the oracle: the keys, publishing
//! a branch, the refused-push banner, the diverged-pull question, force push with lease
//! (refused when the remote moved or the branch changed), auto-fetch on the clock and on focus
//! and its pause while offline, a failed fetch, not stacking, and cancelling a slow fetch; and
//! the status bar's note while GitHub is rate-limiting.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::sync::{ForcePush, ForcePushDialog, PushGuardDialog, SyncController};
use lycoris_app::{AppState, Shell};
use lycoris_github::{ApiError, ReplayTransport, TransportError};
use lycoris_state::{Notice, NoticeAction, Session};
use lycoris_store::AccountKey;
use lycoris_testkit::TestRepo;

use crate::operations::{banners, dialog, press as press_notice, refresh, toasts};
use crate::support::{Dirs, TestApp, test_services};

/// A bare remote whose `main` holds one commit, the clone that pushed it (to move the remote
/// behind the app's back), and a second clone for the app.
fn remote_and_clones() -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    (origin, seed, repo)
}

/// Adds a commit on the remote's `main` through `seed`.
fn move_remote(seed: &TestRepo, file: &str) {
    seed.run(&format!(
        "git pull -q --ff-only\nwrite {file} remote\ncommit remote {file}\ngit push -q origin HEAD"
    ));
}

/// Presses `keys` in the main window (the Changes screen has the focus) and lets the work
/// they start finish.
fn press(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Clicks the element drawn with debug selector `selector`.
fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn controller(cx: &mut VisualTestContext) -> Entity<SyncController> {
    cx.update(|_, cx| SyncController::global(cx))
        .expect("the sync controller is installed")
}

#[gpui::test]
fn push_sends_the_current_branch(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = remote_and_clones();
    repo.run("write b.txt two\ncommit second");
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-up");

    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert_eq!(banners(cx), Vec::<Notice>::new());
}

#[gpui::test]
fn pull_brings_in_the_remote_commits(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    move_remote(&seed, "b.txt");
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-down");

    assert_eq!(app.repo().rev_parse("HEAD"), origin.rev_parse("main"));
    assert_eq!(app.repo().read("b.txt"), b"remote\n");
}

/// Pulls two remote commits into a branch with one of its own, joining them as
/// `pull.rebase` = `setting` says; the toast counts the remote commits and its Undo takes the
/// pull back.
fn pull_joining_histories(setting: &str, cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    move_remote(&seed, "b.txt");
    move_remote(&seed, "c.txt");
    repo.run(&format!(
        "write mine.txt mine\ncommit mine\ngit config pull.rebase {setting}"
    ));
    let (app, cx) = TestApp::with(repo, cx);
    let before = app.repo().rev_parse("HEAD");

    press(cx, "ctrl-shift-down");

    let theirs = origin.rev_parse("main");
    let contains = app
        .repo()
        .git_output(&["merge-base", "--is-ancestor", &theirs, "HEAD"]);
    assert!(
        contains.status.success(),
        "the remote commits are on the branch"
    );
    let toast = toasts(cx)
        .into_iter()
        .find(|notice| notice.title.starts_with("Pulled"))
        .expect("the pull says what it did");
    assert_eq!(toast.title.as_ref(), "Pulled 2 commits from origin/main");
    let undo = toast
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Undo(_)))
        .cloned()
        .expect("the toast offers Undo");
    press_notice(&toast, &undo, cx);
    assert_eq!(app.repo().rev_parse("HEAD"), before, "undone");
}

#[gpui::test]
fn a_pull_that_rebases_says_how_many_commits_came_in(cx: &mut TestAppContext) {
    pull_joining_histories("true", cx);
}

#[gpui::test]
fn a_pull_that_merges_says_how_many_commits_came_in(cx: &mut TestAppContext) {
    pull_joining_histories("false", cx);
}

#[gpui::test]
fn fetch_leaves_the_branch_alone(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    let head = repo.rev_parse("HEAD");
    let (app, cx) = TestApp::with(repo, cx);
    move_remote(&seed, "b.txt");

    press(cx, "ctrl-shift-t");

    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main")
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        head,
        "a fetch leaves the branch alone"
    );
    let controller = controller(cx);
    assert!(
        cx.read(|cx| controller.read(cx).last_fetch(cx)).is_some(),
        "the status bar has a time to show"
    );
    assert!(toasts(cx).is_empty(), "a fetch that worked says nothing");
}

/// The status bar's "Fetched …" ages on its own, while nothing else happens, and draws again
/// only when its words change.
#[gpui::test]
fn the_time_since_the_last_fetch_ages_while_idle(cx: &mut TestAppContext) {
    let (_origin, _seed, repo) = remote_and_clones();
    let (_app, cx) = TestApp::with(repo, cx);
    press(cx, "ctrl-shift-t");
    assert!(cx.debug_bounds("last-fetch Fetched just now").is_some());
    cx.executor().advance_clock(Duration::from_secs(90));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("last-fetch Fetched 1 minute ago").is_some(),
        "the words changed after a minute"
    );
}

#[gpui::test]
fn pushing_a_branch_without_upstream_publishes_it(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = remote_and_clones();
    repo.run("branch topic\nswitch topic\nwrite t.txt topic\ncommit topic work");
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-up");

    assert_eq!(origin.rev_parse("topic"), app.repo().rev_parse("HEAD"));
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "origin/topic\n"
    );
}

#[gpui::test]
fn a_refused_push_shows_the_banner_with_pull(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    repo.run("write b.txt local\ncommit local work");
    move_remote(&seed, "c.txt");
    let remote_head = origin.rev_parse("main");
    let (_app, cx) = TestApp::with(repo, cx);

    // The app has not fetched, so it believes it is only ahead and offers Push.
    press(cx, "ctrl-shift-up");

    assert_eq!(
        origin.rev_parse("main"),
        remote_head,
        "nothing was overwritten"
    );
    let banners = banners(cx);
    let banner = banners
        .iter()
        .find(|notice| notice.title.starts_with("Push rejected"))
        .expect("the rejection banner shows");
    assert!(
        banner
            .actions
            .contains(&NoticeAction::Custom("Pull".into())),
        "a non-fast-forward rejection offers Pull: {:?}",
        banner.actions
    );
}

/// The app's clone pushed a commit, then amended it: it is one ahead and one behind its
/// upstream, which only a force push publishes.
fn rewritten_history() -> (TestRepo, TestRepo, TestRepo) {
    let (origin, seed, repo) = remote_and_clones();
    repo.run("write b.txt first try\ncommit local work\ngit push -q origin HEAD");
    repo.run("write b.txt second try\ngit add -A\ngit commit -q --amend -m 'local work, again'");
    (origin, seed, repo)
}

/// Opens the force-push confirmation from the palette command (it has no key).
fn open_force_push(app: &TestApp, cx: &mut VisualTestContext) {
    cx.dispatch_action(ForcePush);
    cx.run_until_parked();
    assert!(
        dialog::<ForcePushDialog>(app, cx).is_some(),
        "force push asks first"
    );
}

#[gpui::test]
fn escape_closes_the_force_push_confirmation_without_pushing(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = rewritten_history();
    let (app, cx) = TestApp::with(repo, cx);
    let remote = origin.rev_parse("main");

    open_force_push(&app, cx);
    press(cx, "escape");

    assert!(dialog::<ForcePushDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("main"), remote);
}

#[gpui::test]
fn force_push_with_lease_replaces_the_remote_branch_after_confirming(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = rewritten_history();
    let (app, cx) = TestApp::with(repo, cx);

    open_force_push(&app, cx);
    assert_ne!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    press(cx, "enter");

    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
}

/// The confirmation is about the repository it was opened in: another clone of the same remote
/// opened under it (from the command line, say) is not what gets pushed.
#[gpui::test]
fn a_confirmed_force_push_pushes_the_repository_it_was_opened_for(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = rewritten_history();
    let other = TestRepo::clone_of(&origin);
    other.run("write c.txt unfinished\ncommit not to be pushed");
    let (app, cx) = TestApp::with(repo, cx);

    open_force_push(&app, cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    assert!(dialog::<ForcePushDialog>(&app, cx).is_some());
    press(cx, "enter");

    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
}

#[gpui::test]
fn force_push_is_refused_when_the_remote_moved_since_the_last_fetch(cx: &mut TestAppContext) {
    let (origin, seed, repo) = rewritten_history();
    let (app, cx) = TestApp::with(repo, cx);

    open_force_push(&app, cx);
    // Someone else pushes while the dialog is open.
    move_remote(&seed, "c.txt");
    let theirs = origin.rev_parse("main");
    press(cx, "enter");

    assert_eq!(origin.rev_parse("main"), theirs, "their commit survives");
    let banners = banners(cx);
    let banner = banners
        .iter()
        .find(|notice| notice.title.starts_with("Push rejected"))
        .expect("the rejection banner shows");
    assert!(
        banner.title.contains("changed since your last fetch"),
        "{}",
        banner.title
    );
    assert!(
        banner
            .actions
            .contains(&NoticeAction::Custom("Fetch".into()))
    );

    // The banner's own Fetch brings their commit in: the banner has said what it had to.
    press_notice(banner, &NoticeAction::Custom("Fetch".into()), cx);
    assert_eq!(app.repo().rev_parse("origin/main"), theirs);
    let left: Vec<String> = crate::operations::banners(cx)
        .iter()
        .map(|notice| notice.title.to_string())
        .collect();
    assert!(
        !left.iter().any(|title| title.starts_with("Push rejected")),
        "a fetch that moved origin/main clears the stale-lease banner: {left:?}"
    );
}

/// [`rewritten_history`], then a teammate pushes on top of the commit the app's clone
/// amended, and the app fetches it: `origin/main` holds a commit the branch never had.
/// Returns the remote and the teammate's commit.
fn teammate_commit_fetched(
    cx: &mut TestAppContext,
) -> (TestRepo, String, TestApp, &mut VisualTestContext) {
    let (origin, seed, repo) = rewritten_history();
    // The seed clone stands in for the teammate: it builds on the pushed (pre-amend) commit.
    move_remote(&seed, "c.txt");
    let theirs = origin.rev_parse("main");
    let (app, cx) = TestApp::with(repo, cx);
    press(cx, "ctrl-shift-t");
    assert_eq!(app.repo().rev_parse("origin/main"), theirs, "fetched");
    (origin, theirs, app, cx)
}

#[gpui::test]
fn force_push_over_a_fetched_commit_never_integrated_is_refused_and_offers_pull(
    cx: &mut TestAppContext,
) {
    let (origin, theirs, app, cx) = teammate_commit_fetched(cx);

    open_force_push(&app, cx);
    let refused = cx.debug_bounds("force-push-pull").is_some();
    assert!(refused, "the dialog offers Pull instead of a force push");
    assert!(
        cx.debug_bounds("force-push-confirm").is_none(),
        "no plain Force push button over unintegrated commits"
    );
    // Enter takes the safe step: it pulls (the histories diverged, so the app asks how).
    press(cx, "enter");

    assert!(dialog::<ForcePushDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("main"), theirs, "their commit survives");
    let controller = controller(cx);
    assert!(
        cx.read(|cx| controller.read(cx).is_asking_how_to_pull(cx)),
        "Pull ran and asks how to join the branches"
    );
}

/// In a fork the branch pulls from the parent and pushes to the fork: Pull would never bring in
/// the fork's commits, so the dialog offers to merge that branch.
#[gpui::test]
fn force_push_over_a_forks_commit_offers_to_merge_that_branch(cx: &mut TestAppContext) {
    let (origin, seed, repo) = rewritten_history();
    move_remote(&seed, "c.txt");
    let parent = TestRepo::new_bare();
    repo.git(&["remote", "add", "upstream", parent.path().to_str().unwrap()]);
    repo.git(&["push", "-q", "upstream", "HEAD:refs/heads/main"]);
    repo.git(&["fetch", "-q", "--all"]);
    repo.git(&["branch", "-q", "--set-upstream-to=upstream/main"]);
    repo.git(&["config", "branch.main.pushRemote", "origin"]);
    let theirs = origin.rev_parse("main");
    let (app, cx) = TestApp::with(repo, cx);

    open_force_push(&app, cx);
    assert!(
        cx.debug_bounds("force-push-pull").is_none(),
        "a pull brings in upstream/main, not the fork's commit"
    );
    assert!(cx.debug_bounds("force-push-merge").is_some());
    press(cx, "enter");

    let picker =
        dialog::<lycoris_app::operations::MergePicker>(&app, cx).expect("the merge picker opens");
    let selected = picker.read_with(cx, |picker, _| {
        picker
            .selection()
            .map(|candidate| candidate.name.to_string())
    });
    assert_eq!(selected.as_deref(), Some("origin/main"));
    assert_eq!(origin.rev_parse("main"), theirs, "their commit survives");
}

#[gpui::test]
fn replace_anyway_names_the_lost_commits_then_replaces_them_with_the_lease(
    cx: &mut TestAppContext,
) {
    let (origin, theirs, app, cx) = teammate_commit_fetched(cx);

    open_force_push(&app, cx);
    click("force-push-replace-anyway", cx);
    assert!(
        cx.debug_bounds("force-push-replace").is_some(),
        "a separate confirmation names what is lost"
    );
    press(cx, "enter");

    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    let toast = toasts(cx)
        .into_iter()
        .find(|notice| notice.title.starts_with("Replaced"))
        .expect("the replacement is reported");
    assert_eq!(toast.title.as_ref(), "Replaced 1 commit on origin/main");
    let detail = toast.detail.expect("the replaced commits are listed");
    assert!(
        detail.starts_with(&theirs[..7]) && detail.contains("remote c.txt"),
        "{detail}"
    );
}

#[gpui::test]
fn force_push_after_integrating_the_fetched_commit_needs_no_extra_step(cx: &mut TestAppContext) {
    let (origin, theirs, app, cx) = teammate_commit_fetched(cx);
    // Integrate their commit, then drop it again on purpose: the reflog shows it was seen.
    app.repo()
        .run("git merge -q --no-edit -X ours origin/main\ngit reset -q --hard HEAD~1");
    press(cx, "f5");

    open_force_push(&app, cx);
    assert!(
        cx.debug_bounds("force-push-pull").is_none(),
        "nothing unintegrated"
    );
    press(cx, "enter");

    assert_ne!(origin.rev_parse("main"), theirs);
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
}

/// Puts the session offline, as a failed connection to GitHub does.
fn go_offline(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let session = AppState::global(cx).session.clone();
        let key = AccountKey {
            host: "github.com".into(),
            login: "someone".into(),
        };
        let error = ApiError::Transport(TransportError::Connect("connection refused".into()));
        session.update(cx, |session, cx| session.report_error(&key, &error, cx));
    });
    cx.run_until_parked();
}

fn go_online(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let session = AppState::global(cx).session.clone();
        session.update(cx, Session::report_success);
    });
    cx.run_until_parked();
}

/// The app without a repository, signed in to github.com as ada.
fn signed_in(cx: &mut TestAppContext) -> (TestApp, &mut VisualTestContext) {
    let dirs = Dirs::new();
    let answers = format!(
        r#"{{ "exchanges": [{}, {}] }}"#,
        crate::repositories::viewer(),
        crate::repositories::quiet_inbox()
    );
    cx.update(|cx| {
        let mut services = test_services(Some(dirs.paths.clone()), Some(&dirs.home()), cx);
        services.transport = Arc::new(ReplayTransport::from_json(&answers).unwrap());
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    let repo = None;
    (TestApp { dirs, repo, shell }, cx)
}

/// Tells the session GitHub refused a request of ada's for its rate limit until `reset_at`.
fn hit_rate_limit(reset_at: i64, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let session = AppState::global(cx).session.clone();
        let key = AccountKey {
            host: "github.com".into(),
            login: "ada".into(),
        };
        let reset_at = chrono::DateTime::from_timestamp(reset_at, 0).unwrap();
        let error = ApiError::RateLimited { reset_at };
        session.update(cx, |session, cx| session.report_error(&key, &error, cx));
    });
    cx.run_until_parked();
}

fn rate_limit_shown(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("rate-limit").is_some()
}

/// The pinned time of the rate-limit test (2026-12-03 14:32:08 UTC).
const NOW: i64 = 1_796_308_328;

#[gpui::test]
fn the_status_bar_notes_githubs_rate_limit_until_it_resets_or_a_request_succeeds(
    cx: &mut TestAppContext,
) {
    /// Lets the clock run again however the test ends.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            lycoris_app::clock::pin(None);
        }
    }
    lycoris_app::clock::pin(Some(NOW));
    let _release = Release;
    {
        let (_app, cx) = signed_in(cx);
        assert!(!rate_limit_shown(cx), "nothing while GitHub answers");

        hit_rate_limit(NOW + 120, cx);
        assert!(rate_limit_shown(cx), "the note shows while the limit holds");
        go_online(cx);
        assert!(!rate_limit_shown(cx), "a request that succeeds clears it");

        hit_rate_limit(NOW + 120, cx);
        assert!(rate_limit_shown(cx));
        cx.executor().advance_clock(Duration::from_secs(119));
        assert!(
            rate_limit_shown(cx),
            "still limited a second before the reset"
        );
        cx.executor().advance_clock(Duration::from_secs(1));
        assert!(!rate_limit_shown(cx), "the reset time passing hides it");

        hit_rate_limit(NOW - 60, cx);
        assert!(
            !rate_limit_shown(cx),
            "a reset time already past is not shown"
        );
    }
}

#[gpui::test]
fn auto_fetch_runs_on_the_interval_quietly_and_pauses_while_offline(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    let (app, cx) = TestApp::with(repo, cx);
    let minutes = cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .auto_fetch_minutes
    });
    let interval = Duration::from_secs(u64::from(minutes) * 60 + 1);

    move_remote(&seed, "b.txt");
    cx.executor().advance_clock(interval);
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main")
    );
    assert!(toasts(cx).is_empty(), "auto-fetch is quiet");
    assert!(banners(cx).is_empty(), "auto-fetch is quiet");

    go_offline(cx);
    let seen = app.repo().rev_parse("origin/main");
    move_remote(&seed, "c.txt");
    cx.executor().advance_clock(interval);
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        seen,
        "paused while offline"
    );

    go_online(cx);
    cx.executor().advance_clock(interval);
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main")
    );
}

#[gpui::test]
fn cancelling_a_fetch_from_a_slow_remote_stops_git(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    // An upload-pack that takes half a minute to start: a fetch that is not stopped would
    // still finish, and move origin/main.
    repo.write(
        ".git/slow-upload-pack",
        "#!/bin/sh\nsleep 30\nexec git-upload-pack \"$@\"\n",
    );
    repo.run("chmod +x .git/slow-upload-pack");
    let script = repo.path().join(".git/slow-upload-pack");
    repo.git(&[
        "config",
        "remote.origin.uploadpack",
        &script.to_string_lossy(),
    ]);
    let before = repo.rev_parse("origin/main");
    let (app, cx) = TestApp::with(repo, cx);
    move_remote(&seed, "b.txt");
    let controller = controller(cx);

    cx.update(|_, cx| controller.update(cx, |controller, cx| controller.fetch(false, cx)));
    let running = cx.read(|cx| controller.read(cx).running(cx));
    assert!(
        running.is_some_and(|running| running.cancellable),
        "a fetch can be cancelled"
    );
    // Fetching again, by hand or by auto-fetch, does not queue a second one. (Not through
    // the key: the test platform runs until parked after a keystroke, which would wait for
    // the slow remote.)
    cx.update(|_, cx| {
        controller.update(cx, |controller, cx| {
            controller.fetch(false, cx);
            controller.fetch(true, cx);
        });
    });
    assert_eq!(queued("Fetching", cx), 1, "fetches do not stack");
    cx.update(|_, cx| controller.update(cx, SyncController::cancel));
    cx.run_until_parked();

    assert_eq!(app.repo().rev_parse("origin/main"), before);
    assert_ne!(origin.rev_parse("main"), before);
    assert!(cx.read(|cx| controller.read(cx).running(cx)).is_none());
}

#[gpui::test]
fn the_sync_keys_reach_the_button_from_the_changes_screen(cx: &mut TestAppContext) {
    // No remote and no account: the push key leads to publishing the repository, which
    // starts with signing in, instead of doing nothing.
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    press(cx, "ctrl-shift-up");
    assert!(
        dialog::<lycoris_app::accounts::SignInDialog>(&app, cx).is_some(),
        "Push without a remote starts Publish repository"
    );
}

/// The app's clone and the remote both have a commit the other lacks, and the app has fetched
/// the remote's: a plain pull must ask how to join them.
fn diverged() -> (TestRepo, TestRepo, TestRepo) {
    let (origin, seed, repo) = remote_and_clones();
    repo.run("write b.txt local\ncommit local work");
    move_remote(&seed, "c.txt");
    repo.run("git fetch -q");
    (origin, seed, repo)
}

#[gpui::test]
fn a_diverged_pull_asks_and_rebases_when_told_and_remembers(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = diverged();
    let (app, cx) = TestApp::with(repo, cx);
    let before = app.repo().rev_parse("HEAD");

    press(cx, "ctrl-shift-down");

    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing changes yet");
    let controller = controller(cx);
    assert!(cx.read(|cx| controller.read(cx).is_asking_how_to_pull(cx)));
    click("sync-remember", cx);
    click("sync-ask-rebase", cx);

    assert!(!cx.read(|cx| controller.read(cx).is_asking_how_to_pull(cx)));
    assert_eq!(
        app.repo().rev_parse("HEAD~1"),
        origin.rev_parse("main"),
        "the local commit is replayed on the remote's"
    );
    assert_eq!(app.repo().read("b.txt"), b"local\n");
    assert_eq!(
        app.repo().git(&["config", "--local", "pull.rebase"]),
        "true\n"
    );
}

/// The question waits while another repository is on screen, whatever is pulled there, and is
/// not asked about another branch.
#[gpui::test]
fn a_diverged_pull_still_asks_after_a_visit_to_another_repository(cx: &mut TestAppContext) {
    let (_origin, _seed, repo) = diverged();
    repo.run("git branch topic");
    let (_other_origin, _other_seed, other) = remote_and_clones();
    let (app, cx) = TestApp::with(repo, cx);
    let controller = controller(cx);
    let asks =
        |cx: &mut VisualTestContext| cx.read(|cx| controller.read(cx).is_asking_how_to_pull(cx));
    let open = |path: &std::path::Path, cx: &mut VisualTestContext| {
        cx.update(|_, cx| lycoris_app::repositories::add_folder(path.to_owned(), cx));
        cx.run_until_parked();
    };
    press(cx, "ctrl-shift-down");
    assert!(asks(cx));

    open(other.path(), cx);
    assert!(!asks(cx), "it is about the first repository");
    press(cx, "ctrl-shift-down");
    open(app.repo().path(), cx);
    assert!(asks(cx));

    app.repo().git(&["switch", "-q", "topic"]);
    refresh(cx);
    assert!(!asks(cx), "topic has no upstream to pull");
}

#[gpui::test]
fn a_diverged_pull_merges_without_remembering(cx: &mut TestAppContext) {
    let (origin, _seed, repo) = diverged();
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-down");
    click("sync-ask-merge", cx);

    let parents = app.repo().git(&["log", "-1", "--format=%P"]);
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "a merge commit: {parents}"
    );
    assert!(parents.contains(origin.rev_parse("main").as_str()));
    assert_eq!(
        app.repo()
            .git(&["config", "--local", "--default", "unset", "pull.rebase"]),
        "unset\n",
        "the choice is not remembered unless asked"
    );
}

#[gpui::test]
fn force_push_forces_the_confirmed_branch_only(cx: &mut TestAppContext) {
    // `other` tracks a remote branch at the same commit as `origin/main`, so the lease the
    // dialog took for `main` would also hold for it.
    let (origin, _seed, repo) = rewritten_history();
    repo.run(
        "git branch other origin/main\ngit push -q -u origin other\nswitch other\n\
         write d.txt d\ngit add -A\ngit commit -q --amend -m 'other, rewritten'\nswitch main",
    );
    let (app, cx) = TestApp::with(repo, cx);
    let remote_other = origin.rev_parse("other");

    open_force_push(&app, cx);
    // The branch changes behind the dialog's back. (The model is refreshed directly: the
    // open dialog has the focus, so the refresh key would not reach the workspace.)
    app.repo().run("switch other");
    let model = crate::support::active_model(cx).expect("a repository is active");
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();
    let current = model.read_with(cx, |model, _| {
        model
            .snapshot()
            .and_then(|snapshot| snapshot.head.branch_name().map(ToString::to_string))
    });
    assert_eq!(
        current.as_deref(),
        Some("other"),
        "the app saw the checkout"
    );
    press(cx, "enter");

    assert_eq!(
        origin.rev_parse("other"),
        remote_other,
        "a branch nobody confirmed is not forced"
    );
    assert_eq!(
        origin.rev_parse("main"),
        app.repo().rev_parse("main"),
        "the confirmed branch is"
    );
}

#[gpui::test]
fn publishing_a_branch_goes_to_the_remote_pushes_are_configured_for(cx: &mut TestAppContext) {
    // `origin` is the repository cloned from; pushes are sent to a fork (`mine`) with
    // `remote.pushDefault`, as `git push` then does for a new branch too.
    let (origin, _seed, repo) = remote_and_clones();
    let fork = TestRepo::new_bare();
    repo.git(&["remote", "add", "mine", fork.path().to_str().unwrap()]);
    repo.run(
        "git push -q mine main\ngit config remote.pushDefault mine\n\
         switch -c feature\nwrite f.txt feature\ncommit feature work",
    );
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-up");

    assert_eq!(
        fork.rev_parse("feature"),
        app.repo().rev_parse("HEAD"),
        "the branch is published where pushes go"
    );
    let on_origin = origin.git_output(&["rev-parse", "--verify", "--quiet", "refs/heads/feature"]);
    assert!(
        !on_origin.status.success(),
        "nothing was pushed to the repository pushes are configured away from"
    );
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "mine/feature\n",
        "and the branch tracks what was published"
    );
    assert_eq!(banners(cx), Vec::<Notice>::new());
}

#[gpui::test]
fn force_push_in_a_fork_replaces_the_branch_a_push_goes_to_not_the_upstream(
    cx: &mut TestAppContext,
) {
    // A fork set up by hand: `topic` pulls from `upstream/main` and pushes to `origin/topic`
    // (`remote.pushDefault`). It was pushed to the fork, then rewritten.
    let (upstream, _seed, repo) = remote_and_clones();
    let fork = TestRepo::new_bare();
    repo.git(&["remote", "rename", "origin", "upstream"]);
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.run(
        "git push -q origin main\ngit config remote.pushDefault origin\n\
         git switch -q -c topic upstream/main\nwrite b.txt first try\ncommit local work\n\
         git push -q origin topic\n\
         write b.txt second try\ngit add -A\ngit commit -q --amend -m 'local work, again'",
    );
    assert_eq!(
        repo.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "upstream/main\n",
        "the branch tracks the upstream repository's default branch"
    );
    let upstream_main = upstream.rev_parse("main");
    let (app, cx) = TestApp::with(repo, cx);
    assert_ne!(fork.rev_parse("topic"), app.repo().rev_parse("HEAD"));

    open_force_push(&app, cx);
    press(cx, "enter");

    assert_eq!(
        upstream.rev_parse("main"),
        upstream_main,
        "the upstream repository's default branch is not what a push of topic updates"
    );
    assert_eq!(
        fork.rev_parse("topic"),
        app.repo().rev_parse("HEAD"),
        "the rewritten branch replaced its copy in the fork"
    );
    assert_eq!(banners(cx), Vec::<Notice>::new());
}

#[gpui::test]
fn a_refused_push_in_a_fork_offers_the_force_push_review_not_a_pull_of_the_upstream(
    cx: &mut TestAppContext,
) {
    // `topic` pulls from `upstream/main` and pushes to `origin/topic`. It was pushed to the
    // fork, then rewritten: the fork refuses the plain push, and a pull (of `upstream/main`,
    // which has nothing new) would change nothing.
    let (upstream, _seed, repo) = remote_and_clones();
    let fork = TestRepo::new_bare();
    repo.git(&["remote", "rename", "origin", "upstream"]);
    repo.git(&["remote", "add", "origin", fork.path().to_str().unwrap()]);
    repo.run(
        "git push -q origin main\ngit config remote.pushDefault origin\n\
         git switch -q -c topic upstream/main\nwrite b.txt first try\ncommit local work\n\
         git push -q origin topic\n\
         write b.txt second try\ngit add -A\ngit commit -q --amend -m 'local work, again'",
    );
    let upstream_main = upstream.rev_parse("main");
    let pushed_before = fork.rev_parse("topic");
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-up");

    assert_eq!(fork.rev_parse("topic"), pushed_before, "the fork refused");
    let shown = banners(cx);
    let banner = shown
        .iter()
        .find(|notice| notice.title.starts_with("Push rejected"))
        .expect("the rejection banner shows");
    assert!(
        banner.title.contains("topic on origin"),
        "the banner names the branch that refused: {}",
        banner.title
    );
    assert!(
        banner
            .actions
            .contains(&NoticeAction::Custom("Force push…".into())),
        "the review of what a force push replaces is the next step: {:?}",
        banner.actions
    );
    assert!(
        !banner
            .actions
            .contains(&NoticeAction::Custom("Pull".into())),
        "pulling the upstream cannot bring in the fork's commits: {:?}",
        banner.actions
    );

    press_notice(banner, &NoticeAction::Custom("Force push…".into()), cx);
    assert!(
        dialog::<ForcePushDialog>(&app, cx).is_some(),
        "the button opens the review of what would be replaced"
    );
    press(cx, "enter");

    assert_eq!(fork.rev_parse("topic"), app.repo().rev_parse("HEAD"));
    assert_eq!(upstream.rev_parse("main"), upstream_main);
    assert_eq!(
        banners(cx),
        Vec::<Notice>::new(),
        "the push answered the banner"
    );
}

#[gpui::test]
fn auto_fetch_runs_when_the_window_gains_focus_at_most_once_a_minute(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    let (app, cx) = TestApp::with(repo, cx);
    let focus = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let workspace = AppState::global(cx).workspace.clone();
            workspace.update(cx, lycoris_state::Workspace::window_activated);
        });
        cx.run_until_parked();
    };

    move_remote(&seed, "b.txt");
    focus(cx);
    let first = origin.rev_parse("main");
    assert_eq!(app.repo().rev_parse("origin/main"), first);
    assert!(toasts(cx).is_empty(), "a focus fetch is quiet");

    move_remote(&seed, "c.txt");
    cx.executor().advance_clock(Duration::from_secs(30));
    focus(cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        first,
        "not again within a minute"
    );

    cx.executor().advance_clock(Duration::from_secs(31));
    focus(cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main")
    );
}

#[gpui::test]
fn a_failed_fetch_marks_the_button_but_claims_no_fetch(cx: &mut TestAppContext) {
    let (_origin, _seed, repo) = remote_and_clones();
    repo.git(&["remote", "set-url", "origin", "/nonexistent/remote.git"]);
    let (_app, cx) = TestApp::with(repo, cx);
    let controller = controller(cx);

    press(cx, "ctrl-shift-t");

    let (failure, last) = cx.read(|cx| {
        let controller = controller.read(cx);
        (controller.failure(cx), controller.last_fetch(cx))
    });
    assert!(failure.is_some(), "the button shows the failure");
    assert_eq!(last, None, "the status bar does not say it fetched");
}

/// The unfinished task-centre entries labelled `label`.
fn queued(label: &str, cx: &mut VisualTestContext) -> usize {
    cx.read(|cx| {
        AppState::global(cx)
            .tasks
            .read(cx)
            .tasks()
            .filter(|entry| entry.label.as_ref() == label && !entry.state.is_finished())
            .count()
    })
}

/// The active repository's status and refs generations.
fn generations(cx: &mut VisualTestContext) -> (u64, u64) {
    let model = crate::support::active_model(cx).expect("a repository is open");
    cx.read(|cx| {
        let snapshot = model.read(cx).snapshot().expect("it was read").clone();
        (snapshot.status_generation, snapshot.refs_generation)
    })
}

/// A fetch or a push moves refs only, so the working tree is not read again
/// after it: the status (and every diff keyed on it) stays, while the refs are fresh.
#[gpui::test]
fn fetch_and_push_refresh_the_refs_but_not_the_working_tree(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    repo.write("a.txt", "edited\n");
    let (app, cx) = TestApp::with(repo, cx);
    move_remote(&seed, "b.txt");
    let (status, refs) = generations(cx);

    press(cx, "ctrl-shift-t");
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        origin.rev_parse("main")
    );
    assert_eq!(generations(cx), (status, refs + 1), "after the fetch");

    app.repo()
        .run("git pull -q --ff-only\nwrite c.txt mine\ncommit mine");
    let model = crate::support::active_model(cx).expect("a repository is open");
    cx.update(|_, cx| {
        model.update(cx, |model, cx| {
            model.refresh(lycoris_state::RefreshScope::ALL, cx);
        });
    });
    cx.run_until_parked();
    let (status, refs) = generations(cx);
    press(cx, "ctrl-shift-up");
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert_eq!(generations(cx), (status, refs + 1), "after the push");
}

/// Adds a remote `slow` whose upload-pack waits half a minute before answering: a fetch of
/// every remote (what auto-fetch runs) then takes that long unless it is stopped, while
/// `origin` answers at once.
fn add_slow_remote(origin: &TestRepo, repo: &TestRepo) {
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
}

/// How the task-centre entries labelled `label` ended, newest first.
fn endings(label: &str, cx: &mut VisualTestContext) -> Vec<String> {
    cx.read(|cx| {
        AppState::global(cx)
            .tasks
            .read(cx)
            .tasks()
            .filter(|entry| entry.label.as_ref() == label && entry.state.is_finished())
            .map(|entry| format!("{:?}", entry.state))
            .collect()
    })
}

/// A pull or a push the user starts while a quiet auto-fetch is waiting on a
/// slow remote does not queue behind it: the auto-fetch is stopped and the user's operation
/// runs at once. (Through the actions of `ctrl-shift-down` and `ctrl-shift-up`, which the
/// tests above press, rather than the keys: the test platform runs until parked after a
/// keystroke, which would run the slow fetch before the pull is asked for.)
#[gpui::test]
fn a_pull_or_push_never_waits_behind_an_auto_fetch(cx: &mut TestAppContext) {
    let (origin, seed, repo) = remote_and_clones();
    add_slow_remote(&origin, &repo);
    let (app, cx) = TestApp::with(repo, cx);
    move_remote(&seed, "b.txt");
    let controller = controller(cx);
    let started = std::time::Instant::now();

    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| controller.fetch(true, cx));
        window.dispatch_action(Box::new(lycoris_app::sync::Pull), cx);
    });
    assert_eq!(
        cx.read(|cx| controller.read(cx).running(cx))
            .map(|running| running.op),
        Some(lycoris_app::sync::SyncOp::Pull),
        "the button shows the pull at once"
    );
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), origin.rev_parse("main"));

    app.repo().run("write c.txt mine\ncommit mine");
    cx.update(|window, cx| {
        controller.update(cx, |controller, cx| controller.fetch(true, cx));
        window.dispatch_action(Box::new(lycoris_app::sync::Push), cx);
    });
    cx.run_until_parked();
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));

    assert!(
        started.elapsed() < Duration::from_secs(20),
        "neither waited for the slow remote: {:?}",
        started.elapsed()
    );
    assert_eq!(endings("Fetching", cx), ["Cancelled", "Cancelled"]);
}

/// The remote and a clone on `feature`, made on the command line from `origin/main`
/// (`git switch -c feature origin/main`, so it tracks `origin/main`), one commit ahead.
fn feature_tracking_main() -> (TestRepo, TestRepo) {
    let (origin, _seed, repo) = remote_and_clones();
    repo.git(&["switch", "-q", "-c", "feature", "origin/main"]);
    repo.run("write f.txt feature\ncommit feature work");
    (origin, repo)
}

/// The branches on `origin`, by name.
fn remote_heads(origin: &TestRepo) -> String {
    origin.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
}

fn button_width(cx: &mut VisualTestContext) -> gpui::Pixels {
    cx.debug_bounds("sync-button")
        .expect("the sync button is drawn")
        .size
        .width
}

#[gpui::test]
fn a_branch_made_from_origin_main_asks_before_pushing_onto_main(cx: &mut TestAppContext) {
    let (origin, repo) = feature_tracking_main();
    let main_before = origin.rev_parse("main");
    let (app, cx) = TestApp::with(repo, cx);
    let renamed_width = button_width(cx);

    press(cx, "ctrl-shift-up");
    let guard = dialog::<PushGuardDialog>(&app, cx).expect("the push asks first");
    let route = guard.read_with(cx, |guard, _| guard.plan().route.clone());
    assert_eq!(
        (
            route.branch.as_str(),
            route.remote.as_str(),
            route.destination.as_str()
        ),
        ("feature", "origin", "main")
    );
    assert_eq!(origin.rev_parse("main"), main_before, "nothing pushed yet");
    assert_eq!(remote_heads(&origin), "main\n");

    // Cancel pushes nothing.
    press(cx, "escape");
    assert!(dialog::<PushGuardDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("main"), main_before);
    assert_eq!(remote_heads(&origin), "main\n");

    // "Push as new branch" publishes it under its own name and tracks it.
    press(cx, "ctrl-shift-up");
    click("push-guard-new-branch", cx);
    assert!(dialog::<PushGuardDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("main"), main_before, "main untouched");
    assert_eq!(origin.rev_parse("feature"), app.repo().rev_parse("HEAD"));
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
        "origin/feature\n"
    );
    assert_eq!(
        app.repo()
            .git_output(&["config", "branch.feature.lycorisConfirmedPush"])
            .status
            .code(),
        Some(1),
        "only Push to origin/main is remembered"
    );

    // Ahead of a same-named upstream the button says only "Push": narrower than
    // "Push to origin/main" with the same count.
    app.repo().run("write g.txt more\ncommit more work");
    refresh(cx);
    let plain_width = button_width(cx);
    assert!(
        renamed_width > plain_width,
        "the label names the destination: {renamed_width:?} vs {plain_width:?}"
    );
    press(cx, "ctrl-shift-up");
    assert!(dialog::<PushGuardDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("feature"), app.repo().rev_parse("HEAD"));
}

#[gpui::test]
fn pushing_onto_the_default_branch_when_told_is_remembered_for_the_branch(cx: &mut TestAppContext) {
    let (origin, repo) = feature_tracking_main();
    let (app, cx) = TestApp::with(repo, cx);

    press(cx, "ctrl-shift-up");
    click("push-guard-destination", cx);
    assert!(dialog::<PushGuardDialog>(&app, cx).is_none());
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
    assert_eq!(remote_heads(&origin), "main\n");
    assert_eq!(
        app.repo()
            .git(&["config", "branch.feature.lycorisConfirmedPush"]),
        "refs/heads/main\n"
    );

    app.repo().run("write g.txt more\ncommit more work");
    refresh(cx);
    press(cx, "ctrl-shift-up");
    assert!(
        dialog::<PushGuardDialog>(&app, cx).is_none(),
        "asked once per branch"
    );
    assert_eq!(origin.rev_parse("main"), app.repo().rev_parse("HEAD"));
}

/// A long branch name in the guard's question at the smallest window: the footer's buttons
/// stay inside the dialog, side by side, and the title and explanation give the name.
#[gpui::test]
fn the_push_question_fits_the_smallest_window_with_a_long_branch_name(cx: &mut TestAppContext) {
    let (_origin, _seed, repo) = remote_and_clones();
    let branch = "feature/teach-the-scheduler-to-back-off-when-the-remote-is-rate-limited";
    repo.git(&["switch", "-q", "-c", branch, "origin/main"]);
    repo.run("write f.txt feature\ncommit feature work");
    let (app, cx) = TestApp::with(repo, cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    cx.run_until_parked();

    press(cx, "ctrl-shift-up");
    assert!(
        dialog::<PushGuardDialog>(&app, cx).is_some(),
        "the push asks"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let body = cx.debug_bounds("push-guard-body").expect("drawn");
    let buttons = [
        "push-guard-cancel",
        "push-guard-destination",
        "push-guard-new-branch",
    ]
    .map(|id| {
        cx.debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} is drawn"))
    });
    for (id, button) in ["cancel", "destination", "new branch"].iter().zip(&buttons) {
        assert!(
            button.left() >= body.left() && button.right() <= body.right(),
            "{id}: {button:?} inside the dialog's width {body:?}"
        );
    }
    for pair in buttons.windows(2) {
        assert!(
            pair[0].right() <= pair[1].left(),
            "side by side without overlap: {pair:?}"
        );
    }
}

#[gpui::test]
fn the_renamed_push_label_fits_the_smallest_window(cx: &mut TestAppContext) {
    let (_origin, repo) = feature_tracking_main();
    let (_app, cx) = TestApp::with(repo, cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    cx.run_until_parked();

    let button = cx.debug_bounds("sync-button").expect("drawn");
    let titlebar = cx.debug_bounds("titlebar").expect("drawn");
    let branch = cx.debug_bounds("branch-switcher-button").expect("drawn");
    assert!(
        button.right() <= titlebar.right() && button.bottom() <= titlebar.bottom(),
        "inside the title bar: {button:?} in {titlebar:?}"
    );
    assert!(
        !button.intersects(&branch),
        "clear of the branch button: {button:?} and {branch:?}"
    );
}

#[gpui::test]
fn a_branch_made_beside_a_same_named_one_pushes_to_its_upstream_without_asking(
    cx: &mut TestAppContext,
) {
    use lycoris_app::branches::{SameNameDialog, switch_to};
    use lycoris_git::CheckoutTarget;

    let (origin, seed, repo) = remote_and_clones();
    seed.run(
        "branch review\nswitch review\nwrite r.txt r\ncommit review one\ngit push -q origin review",
    );
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["branch", "review", "origin/main"]);
    let (app, cx) = TestApp::with(repo, cx);
    let model = crate::support::active_model(cx).expect("a repository is open");
    cx.update(|_, cx| {
        switch_to(
            &model,
            CheckoutTarget::RemoteBranch {
                remote: "origin".into(),
                branch: "review".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let choice = dialog::<SameNameDialog>(&app, cx).expect("the same-name choice opens");
    choice.update_in(cx, SameNameDialog::create_new);
    cx.run_until_parked();
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "review-2@{upstream}"]),
        "origin/review\n"
    );

    app.repo().run("write r2.txt more\ncommit review fix");
    refresh(cx);
    press(cx, "ctrl-shift-up");

    assert!(
        dialog::<PushGuardDialog>(&app, cx).is_none(),
        "not the default branch: no question"
    );
    assert_eq!(origin.rev_parse("review"), app.repo().rev_parse("HEAD"));
    assert_eq!(remote_heads(&origin), "main\nreview\n");
}
