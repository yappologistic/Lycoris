//! Opening a repository in the window: content shows as soon as the
//! branch and refs are read, the file column of Changes waits calmly for the working tree,
//! and a repository with an unreadable ref or a failing part is shown, not refused.

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Shell;
use lycoris_state::{Placement, RepoState};
use lycoris_testkit::{TestRepo, porcelain_status};

use crate::support::{Dirs, TestApp, active_model, app_state, notices, test_services};

/// The main window over `repo`, listed as the most recently opened, with nothing run yet:
/// the test decides how far opening gets.
fn start(dirs: Dirs, repo: TestRepo, cx: &mut TestAppContext) -> (TestApp, &mut VisualTestContext) {
    let paths = dirs.paths.clone();
    cx.update(|cx| {
        let services = test_services(Some(paths), Some(repo.home()), cx);
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    (app, cx)
}

/// The main window with `repo` listed but not opened: another repository is the active one,
/// so opening `repo` is a step the test takes itself ([`activate`]) and can follow one task
/// at a time. (Building the window runs every task that is ready, so a repository that is
/// active from the start is fully read before the test sees it.) Keep the second value alive.
fn start_beside_another(
    repo: TestRepo,
    cx: &mut TestAppContext,
) -> (TestApp, TestRepo, &mut VisualTestContext) {
    let dirs = Dirs::new();
    let other = TestRepo::script("write o.txt one\ncommit first");
    let paths = dirs.paths.clone();
    cx.update(|cx| {
        let services = test_services(Some(paths), Some(repo.home()), cx);
        let now = chrono::Utc::now();
        let active = services.data.add_repo(other.path(), now).unwrap();
        services.data.mark_opened(active, now).unwrap();
        services.data.add_repo(repo.path(), now).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    (app, other, cx)
}

/// Makes the fixture repository active, which starts opening it, and runs nothing after.
fn activate(app: &TestApp, cx: &mut VisualTestContext) {
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    let path = app.repo().path().to_owned();
    cx.update(|_, cx| {
        workspace.update(cx, |workspace, cx| {
            let id = workspace
                .repositories()
                .iter()
                .map(|model| model.read(cx))
                .find(|model| model.path() == path)
                .map(|model| model.id)
                .expect("the fixture repository is listed");
            workspace.activate(id, cx);
        });
    });
}

/// Whether the active repository has published a snapshot.
fn has_snapshot(cx: &mut VisualTestContext) -> bool {
    active_model(cx).is_some_and(|model| model.read_with(cx, |model, _| model.snapshot().is_some()))
}

fn status_pending(cx: &mut VisualTestContext) -> bool {
    let model = active_model(cx).unwrap();
    model.read_with(cx, |model, _| model.snapshot().unwrap().status_pending)
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.debug_bounds(selector).is_some()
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

/// `XY` of `path` in `git status --porcelain=v2`.
fn xy(repo: &TestRepo, path: &str) -> String {
    porcelain_status(repo.path())
        .into_iter()
        .find(|entry| entry.path == path)
        .map_or_else(String::new, |entry| entry.xy)
}

/// With the working tree read still outstanding, the window shows
/// the repository: no gate, the branch in the title bar, the composer, and a file column
/// that waits instead of claiming "No local changes". When the status arrives the column
/// becomes the list.
#[gpui::test]
fn content_shows_while_the_working_tree_is_still_being_read(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let (app, _other, cx) = start_beside_another(repo, cx);
    assert!(drawn(cx, "changes-empty"), "the other repository is clean");
    activate(&app, cx);

    // One task at a time, up to the first snapshot: the working tree is merged by a later
    // task, so this is the state a cold working tree leaves on screen for seconds.
    while !has_snapshot(cx) {
        assert!(cx.executor().tick(), "the repository never opened");
    }

    assert!(status_pending(cx), "published before the status");
    assert!(!drawn(cx, "repository-gate"), "the gate shows the content");
    assert!(!drawn(cx, "repository-opening"));
    assert!(drawn(cx, "branch-switcher-button"));
    assert!(drawn(cx, "changes-pending"), "the file column waits");
    assert!(drawn(cx, "changes-reading"));
    assert!(!drawn(cx, "changes-empty"), "unknown is not clean");
    assert!(!drawn(cx, "changes-row-a.txt"));
    assert!(!drawn(cx, "changes-unread"));
    let summary = cx.debug_bounds("changes-summary").unwrap();
    assert!(
        summary.size.width == gpui::px(0.),
        "the status bar does not say \"No local changes\" either"
    );

    cx.run_until_parked();
    assert!(!status_pending(cx));
    assert!(!drawn(cx, "changes-pending"));
    assert!(drawn(cx, "changes-row-a.txt"));
    assert_eq!(notice_titles(cx), Vec::<String>::new());
}

/// Until `HEAD` is read the gate shows a quiet line centred where its other states are, not
/// a spinner over the screen.
#[gpui::test]
fn the_gate_waits_with_a_quiet_line_until_head_is_read(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (app, _other, cx) = start_beside_another(repo, cx);
    assert!(!drawn(cx, "repository-gate"));
    activate(&app, cx);

    while !drawn(cx, "repository-opening") {
        assert!(!has_snapshot(cx), "the opening state was never drawn");
        assert!(cx.executor().tick(), "the repository never started opening");
    }
    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Opening
    );
    // Centred, like every other gate state and every placeholder.
    crate::placeholders::assert_centred("repository-gate", "the test window", cx);

    cx.run_until_parked();
    assert!(!drawn(cx, "repository-gate"));
}

/// A working tree that cannot be read (here: a garbage index) leaves the repository open
/// and the file column saying so, with Try again. The status that finally arrives is the
/// repository's first: with "stage new changes" on it is recorded, not staged as new work.
#[gpui::test]
fn a_first_status_that_arrives_late_is_recorded_not_staged(cx: &mut TestAppContext) {
    // The change differs in size from what is committed: the index is written back below,
    // which makes it newer than the file, and git then trusts size and whole-second times.
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt changed");
    let index = repo.path().join(".git/index");
    let good = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"not an index").unwrap();
    let dirs = Dirs::new();
    dirs.write_settings("[behaviour]\nstage_new_changes = true\n");
    let (app, cx) = start(dirs, repo, cx);
    cx.run_until_parked();

    assert!(status_pending(cx));
    assert!(!drawn(cx, "repository-gate"), "the repository is open");
    assert!(
        drawn(cx, "changes-unread"),
        "the column says it could not read"
    );
    assert!(!drawn(cx, "changes-reading"));
    assert!(!drawn(cx, "changes-empty"));
    assert_eq!(
        notice_titles(cx),
        ["Couldn't read the changes of repo"],
        "said once"
    );

    std::fs::write(&index, good).unwrap();
    let again = cx.debug_bounds("changes-read-again").unwrap();
    cx.simulate_click(again.center(), Modifiers::none());
    cx.run_until_parked();

    assert!(!status_pending(cx));
    assert!(drawn(cx, "changes-row-a.txt"));
    assert!(!drawn(cx, "changes-pending"));
    assert_eq!(
        xy(app.repo(), "a.txt"),
        ".M",
        "what was already changed when the repository opened is not new work"
    );
    assert_eq!(
        notice_titles(cx),
        Vec::<String>::new(),
        "readable again: taken down"
    );
}

/// In the window: a repository with a zero-length branch file opens on its
/// content, with one banner naming the branch, instead of "Couldn't open".
#[gpui::test]
fn a_repository_with_an_unreadable_branch_shows_its_content(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nbranch topic");
    repo.write(".git/refs/heads/x", "");
    let (_app, cx) = start(Dirs::new(), repo, cx);
    cx.run_until_parked();

    assert!(!drawn(cx, "repository-gate"));
    assert!(drawn(cx, "changes-empty"));
    let banners: Vec<String> = notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .filter(|notice| notice.placement == Placement::Banner)
            .map(|notice| notice.title.to_string())
            .collect()
    });
    assert_eq!(banners, ["Couldn't read 1 branch in repo"]);
}
