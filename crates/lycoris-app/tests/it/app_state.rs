//! The application state: startup over an empty and a populated data directory, routing,
//! following the active repository, network jobs, settings applied live and on focus.

use gpui::{
    AppContext as _, Context, Entity, TestAppContext, VisualContext as _, VisualTestContext,
    Window, px,
};
use lycoris_app::{ActiveRepository, AppState, Screen, git_jobs, home_screen};
use lycoris_git::FetchRequest;
use lycoris_state::{RefreshScope, RepoState};
use lycoris_testkit::TestRepo;
use lycoris_theme::ActiveTheme as _;

use crate::support::{TestApp, active_model, app_state};

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

#[gpui::test]
fn an_empty_data_directory_starts_on_first_run(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    assert_eq!(screen(&app, cx), Screen::FirstRun);
    assert!(active_model(cx).is_none());
    let (repositories, notices) = app_state(cx, |state, cx| {
        (
            state.workspace.read(cx).repositories().len(),
            state.notices.read(cx).notices().len(),
        )
    });
    assert_eq!(repositories, 0);
    assert_eq!(notices, 0, "a first run reports nothing");
    let main_window = app_state(cx, |state, _| state.main_window());
    assert_eq!(main_window, Some(cx.window_handle()));
}

#[gpui::test]
fn a_listed_repository_opens_and_routes_to_the_home_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let model = active_model(cx).expect("the listed repository is active");
    let (state, head) = model.read_with(cx, |model, _| {
        (
            model.state().clone(),
            model.snapshot().map(|snapshot| snapshot.head.oid()),
        )
    });
    assert_eq!(state, RepoState::Open);
    assert_eq!(
        head.flatten().map(|oid| oid.to_string()),
        Some(app.repo().rev_parse("HEAD"))
    );
    assert_eq!(screen(&app, cx), home_screen());
}

/// A view that counts how often its [`ActiveRepository`] fired.
struct Follower {
    active: ActiveRepository,
    fired: usize,
}

impl Follower {
    fn new(scope: RefreshScope, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        Self {
            active: ActiveRepository::new(scope, window, cx, |this: &mut Self, _, _| {
                this.fired += 1;
            }),
            fired: 0,
        }
    }
}

fn follower(scope: RefreshScope, cx: &mut VisualTestContext) -> Entity<Follower> {
    cx.update(|window, cx| cx.new(|cx| Follower::new(scope, window, cx)))
}

fn fired(follower: &Entity<Follower>, cx: &mut VisualTestContext) -> usize {
    follower.read_with(cx, |follower, _| follower.fired)
}

#[gpui::test]
async fn active_repository_fires_for_its_scope_and_on_activation(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let status = follower(RefreshScope::STATUS, cx);
    let tags = follower(RefreshScope::TAGS, cx);
    let snapshot = status.read_with(cx, |follower, cx| follower.active.snapshot(cx));
    assert!(
        snapshot.is_some(),
        "the current snapshot is readable at once"
    );

    app.repo().write("b.txt", "two");
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| model.refresh(RefreshScope::STATUS, cx));
    cx.run_until_parked();
    assert_eq!(
        fired(&status, cx),
        1,
        "a status refresh reaches a status follower"
    );
    assert_eq!(fired(&tags, cx), 0, "but not a tags follower");
    let untracked = status.read_with(cx, |follower, cx| {
        follower
            .active
            .snapshot(cx)
            .unwrap()
            .status
            .entries
            .iter()
            .any(|entry| entry.path == "b.txt")
    });
    assert!(untracked, "the follower reads the new snapshot");

    // Another repository becomes active: both fire, then follow the new one.
    let other = TestRepo::script("write c.txt three\ncommit first");
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    let add = workspace.update(cx, |workspace, cx| {
        workspace.add(other.path().to_owned(), cx)
    });
    cx.run_until_parked();
    add.await.unwrap();
    assert!(fired(&status, cx) >= 2 && fired(&tags, cx) >= 1);
    let (status_before, tags_before) = (fired(&status, cx), fired(&tags, cx));
    model.update(cx, |model, cx| model.refresh(RefreshScope::STATUS, cx));
    cx.run_until_parked();
    assert_eq!(
        (fired(&status, cx), fired(&tags, cx)),
        (status_before, tags_before),
        "the previously active repository no longer reaches the followers"
    );
    let new_model = active_model(cx).unwrap();
    assert_ne!(new_model, model);
    new_model.update(cx, |model, cx| model.refresh(RefreshScope::TAGS, cx));
    cx.run_until_parked();
    assert_eq!(fired(&tags, cx), tags_before + 1);
    assert_eq!(fired(&status, cx), status_before);
}

#[gpui::test]
async fn a_network_job_fetches_from_a_local_remote(cx: &mut TestAppContext) {
    let upstream = TestRepo::script("write a.txt one\ncommit first");
    let local = TestRepo::clone_of(&upstream);
    upstream.run("write b.txt two\ncommit second");
    let (app, cx) = TestApp::with(local, cx);

    let model = active_model(cx).unwrap();
    let job = cx.update(|_, cx| {
        let state = AppState::global(cx);
        let access = state.session.read(cx).git_access();
        let runtime = state.runtime_dir().map(std::path::Path::to_path_buf);
        git_jobs::network_job("Fetching", access, runtime, |job, net| {
            job.repository()
                .fetch(&FetchRequest::all(), net, |_| {}, job.interrupt())
        })
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.run_until_parked();
    let outcome = task.await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        upstream.rev_parse("HEAD")
    );
}

#[gpui::test]
fn refresh_rereads_the_active_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    app.repo().write("new.txt", "hello");
    // There is no file watcher in tests: only F5 (or focus) notices the change.
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    let listed = model.read_with(cx, |model, _| {
        model
            .snapshot()
            .unwrap()
            .status
            .entries
            .iter()
            .any(|entry| entry.path == "new.txt")
    });
    assert!(listed);
}

fn md_size(cx: &mut VisualTestContext) -> gpui::Pixels {
    cx.update(|_, cx| cx.theme().typography.md().size)
}

#[gpui::test]
fn a_hand_edit_of_the_settings_applies_on_the_next_focus(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    assert_eq!(md_size(cx), px(13.));
    app.dirs
        .write_settings("version = 1\n[appearance]\ntheme = \"dark\"\nui_size = 15\n");
    cx.run_until_parked();
    assert_eq!(
        md_size(cx),
        px(13.),
        "nothing changes until the window is focused"
    );

    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(md_size(cx), px(15.));
    let (appearance, saved) = cx.update(|_, cx| {
        (
            cx.theme().appearance,
            AppState::global(cx)
                .settings
                .read(cx)
                .settings()
                .appearance
                .ui_size,
        )
    });
    assert_eq!(appearance, lycoris_theme::Appearance::Dark);
    #[expect(clippy::float_cmp, reason = "a whole number read from the file")]
    let fifteen = saved == 15.0;
    assert!(fifteen);
}
