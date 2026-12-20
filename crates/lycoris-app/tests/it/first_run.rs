//! The first-run screen: the commit identity read from and written to the global
//! git configuration, signing in collapsing step 1, step 3 waiting for the identity, a dropped
//! folder being added, a missing git blocking the steps, and the sign-in wording naming the
//! browser, which github.com always offers.

use gpui::{ExternalPaths, FileDropEvent, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Shell;
use lycoris_app::repositories::CloneDialog;
use lycoris_git::{GitEnv, config_get_global};

use crate::operations::dialog;
use crate::repositories::{EnvFor, open_app, open_app_with, sign_in, viewer};
use crate::support::{Dirs, test_services};

/// Clicks the middle of the element with `selector`.
fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Types `text` into the identity field `selector` and confirms it with Enter.
fn fill(selector: &'static str, text: &str, cx: &mut VisualTestContext) {
    click(selector, cx);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(text);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[gpui::test]
fn the_identity_is_written_to_the_global_config_and_unlocks_step_three(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app_with(None, &[], None, false, cx);
    let env = GitEnv::hermetic(&app.dirs.home());

    click("first-run-clone", cx);
    assert!(
        dialog::<CloneDialog>(&app, cx).is_none(),
        "adding waits for the identity"
    );

    fill("first-run-name", "Grace Hopper", cx);
    fill("first-run-email", "grace@example.com", cx);

    assert_eq!(
        config_get_global("user.name", &env).unwrap().as_deref(),
        Some("Grace Hopper")
    );
    assert_eq!(
        config_get_global("user.email", &env).unwrap().as_deref(),
        Some("grace@example.com")
    );
    click("first-run-clone", cx);
    assert!(
        dialog::<CloneDialog>(&app, cx).is_some(),
        "step 3 is unlocked"
    );
}

#[gpui::test]
fn leaving_an_identity_field_writes_it(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app_with(None, &[], None, false, cx);
    let env = GitEnv::hermetic(&app.dirs.home());
    // Focus events are reported only for the active window, when it draws its next frame.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    click("first-run-name", cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_input("Grace Hopper");
    // Moving to the next field blurs the first, which saves it.
    click("first-run-email", cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    assert_eq!(
        config_get_global("user.name", &env).unwrap().as_deref(),
        Some("Grace Hopper")
    );
    assert_eq!(config_get_global("user.email", &env).unwrap(), None);
}

#[gpui::test]
fn signing_in_collapses_step_one_and_lists_your_repositories(cx: &mut TestAppContext) {
    let repos = r#"{
        "request": { "method": "GET", "url": "https://api.github.com/user/repos?per_page=100&sort=pushed" },
        "response": { "status": 200, "body": [
            { "name": "engine", "owner": { "login": "ada" }, "description": "Analytical",
              "private": true, "fork": false, "pushed_at": "2026-11-30T10:00:00Z",
              "clone_url": "https://github.com/ada/engine.git",
              "ssh_url": "git@github.com:ada/engine.git" }
        ] }
    }"#
    .to_owned();
    let (_app, transport, cx) = open_app(None, &[viewer(), repos], None, cx);
    assert!(cx.debug_bounds("first-run-signed-in").is_none());
    assert!(
        cx.debug_bounds("first-run-status").is_some(),
        "the status bar shows the account"
    );

    sign_in(cx);
    cx.run_until_parked();

    assert!(cx.debug_bounds("first-run-signed-in").is_some());
    assert!(cx.debug_bounds("first-run-your-repositories").is_some());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn a_dropped_folder_is_added(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = open_app(None, &[], None, cx);
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let position = cx
        .debug_bounds("first-run")
        .expect("the sheet is drawn")
        .center();

    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths(vec![repo.path().to_owned()].into()),
    });
    cx.simulate_event(FileDropEvent::Submit { position });
    cx.run_until_parked();

    let active = crate::support::active_model(cx)
        .map(|model| model.read_with(cx, |model, _| model.path().to_owned()));
    assert_eq!(active.as_deref(), Some(repo.path()));
}

#[gpui::test]
fn a_missing_git_blocks_the_steps(cx: &mut TestAppContext) {
    let empty = tempfile::tempdir().unwrap();
    let dir = empty.path().to_owned();
    let env: EnvFor = Box::new(move |home| GitEnv::hermetic(home).with_var("PATH", dir));
    let (_app, _transport, cx) = open_app(None, &[], Some(env), cx);

    assert!(cx.debug_bounds("first-run-git-missing").is_some());
    assert!(cx.debug_bounds("first-run-clone").is_none());
}

/// The first-run screen with `settings` written before the app starts.
fn open_with_settings<'a>(
    settings: &str,
    cx: &'a mut TestAppContext,
) -> (Dirs, &'a mut VisualTestContext) {
    let dirs = Dirs::new();
    dirs.write_settings(settings);
    let home = dirs.home();
    cx.update(|cx| {
        lycoris_app::init(test_services(Some(dirs.paths.clone()), Some(&home), cx), cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (dirs, cx)
}

/// The default settings sign in to github.com with the built-in client ID, so the step names
/// the browser.
#[gpui::test]
fn by_default_the_sign_in_step_names_the_browser(cx: &mut TestAppContext) {
    let (_dirs, cx) = open_with_settings("", cx);

    assert!(cx.debug_bounds("first-run-sign-in").is_some());
    assert!(cx.debug_bounds("first-run-sign-in-browser").is_some());
}
