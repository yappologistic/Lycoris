//! The sidebar's GitHub group exists only for an active repository with a GitHub remote whose
//! host has an account: [`active_github_repository`] is what the sidebar and the
//! shell's navigation guard read.
//!
//! The account comes from a replayed `GET /user`; nothing goes to the network.

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::{Screen, active_github_repository};
use lycoris_git::RemoteRepo;
use lycoris_testkit::TestRepo;

use crate::issues::{open_page, probe};
use crate::pull_requests::ORIGIN;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

fn github_repository(cx: &mut VisualTestContext) -> Option<RemoteRepo> {
    cx.update(|_, cx| active_github_repository(cx))
}

fn repository(origin: Option<&str>) -> TestRepo {
    let repo = TestRepo::script("write a.txt one\ncommit First");
    if let Some(origin) = origin {
        repo.git(&["remote", "add", "origin", origin]);
    }
    repo
}

#[gpui::test]
fn a_github_remote_needs_an_account_for_its_host(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = open_app(Some(repository(Some(ORIGIN))), &[viewer()], None, cx);
    assert_eq!(
        github_repository(cx),
        None,
        "no account for github.com yet: no GitHub group"
    );

    sign_in(cx);
    cx.run_until_parked();
    let remote = github_repository(cx).map(|remote| (remote.host, remote.owner, remote.name));
    assert_eq!(
        remote,
        Some((
            "github.com".to_owned(),
            "ada".to_owned(),
            "widgets".to_owned()
        ))
    );

    let (session, key) = app_state(cx, |state, cx| {
        let key = state.session.read(cx).accounts()[0].key.clone();
        (state.session.clone(), key)
    });
    let task = session.update(cx, |session, cx| session.sign_out(&key, None, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    assert_eq!(
        github_repository(cx),
        None,
        "the account was removed: the group goes with it"
    );
}

#[gpui::test]
fn an_account_without_a_github_remote_shows_no_github_group(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = open_app(Some(repository(None)), &[viewer()], None, cx);
    sign_in(cx);
    cx.run_until_parked();
    assert_eq!(github_repository(cx), None, "no remote");
}

#[gpui::test]
fn a_remote_on_another_host_shows_no_github_group(cx: &mut TestAppContext) {
    let origin = "https://git.example.com/ada/widgets.git";
    let (_app, _transport, cx) = open_app(Some(repository(Some(origin))), &[viewer()], None, cx);
    sign_in(cx);
    cx.run_until_parked();
    assert_eq!(
        github_repository(cx),
        None,
        "not a GitHub host, or a host without an account"
    );
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

fn navigate(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) -> Screen {
    app.shell
        .update_in(cx, |shell, window, cx| shell.navigate(screen, window, cx));
    cx.run_until_parked();
    app.shell.read_with(cx, |shell, _| shell.screen())
}

#[gpui::test]
fn the_sidebar_and_navigation_follow_the_github_group(cx: &mut TestAppContext) {
    // Once signed in, the Issues screen is shown and reads its list: the probe, then the
    // first page (empty here).
    let exchanges = [viewer(), probe(), open_page(&[], true)];
    let (app, _transport, cx) = open_app(Some(repository(Some(ORIGIN))), &exchanges, None, cx);
    assert!(drawn("nav-Inbox", cx), "Inbox is global, on top");
    assert!(!drawn("sidebar-group-GitHub", cx), "no account yet");
    assert_eq!(
        navigate(&app, Screen::Issues, cx),
        Screen::Changes,
        "a GitHub screen is not shown without its group"
    );

    sign_in(cx);
    assert!(drawn("sidebar-group-GitHub", cx));
    assert!(drawn("nav-PullRequests", cx));
    assert_eq!(navigate(&app, Screen::Issues, cx), Screen::Issues);

    let (session, key) = app_state(cx, |state, cx| {
        let key = state.session.read(cx).accounts()[0].key.clone();
        (state.session.clone(), key)
    });
    let task = session.update(cx, |session, cx| session.sign_out(&key, None, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes,
        "the account went: back to the home screen"
    );
    assert!(!drawn("sidebar-group-GitHub", cx));
}
