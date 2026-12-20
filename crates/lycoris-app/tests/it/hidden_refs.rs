//! The editable hidden ref namespaces, over the full app: a namespace typed in
//! Settings → Git leaves Branches and History at once and is saved, git still has the ref
//! (git is the oracle), text that names no namespace is refused, Remove brings the refs
//! back, and a settings change that leaves the list alone reads no ref again.

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::branches::BranchesScreen;
use lycoris_app::history::{HistoryScreen, Scope, Show};
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_git::Oid;
use lycoris_store::{GitSettings, load_settings};

use crate::support::{TestApp, active_model};

/// `main` and `topic` at the first commit; `scratch/one` one commit ahead, reached by no
/// other ref.
const SCRATCH: &str = "write a.txt one\ncommit first\nbranch topic\nbranch scratch/one\n\
                       switch scratch/one\nwrite b.txt two\ncommit only on scratch\nswitch main";

fn show<V: 'static>(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) -> Entity<V> {
    cx.update(|window, cx| {
        app.shell
            .update(cx, |shell, cx| shell.navigate(screen, window, cx));
    });
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(screen))
        .and_then(|view| view.downcast().ok())
        .expect("the screen is shown")
}

fn branches(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let screen: Entity<BranchesScreen> = show(app, Screen::Branches, cx);
    screen.read_with(cx, |screen, _| screen.outline())
}

/// Every commit History lists with all branches shown.
fn history(app: &TestApp, cx: &mut VisualTestContext) -> Vec<Oid> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    let screen: Entity<HistoryScreen> = show(app, Screen::History, cx);
    cx.update(|_, cx| screen.update(cx, |history, cx| history.set_scope(Scope::All, cx)));
    cx.run_until_parked();
    screen.read_with(cx, HistoryScreen::loaded_commits)
}

/// Types `text` into the "Hide refs under" field of Settings → Git and presses Enter.
fn hide(app: &TestApp, text: &str, cx: &mut VisualTestContext) -> Entity<SettingsScreen> {
    let settings: Entity<SettingsScreen> = show(app, Screen::Settings, cx);
    settings.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Git, window, cx);
    });
    cx.run_until_parked();
    let field = settings.read_with(cx, |screen, cx| {
        screen.git_page().read(cx).hidden_ref_field().clone()
    });
    field.update_in(cx, |field, window, cx| {
        field.set_text(text, cx);
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settings
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is shown"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn refs_generation(cx: &mut VisualTestContext) -> u64 {
    let model = active_model(cx).expect("a repository is open");
    model.read_with(cx, |model, _| model.snapshot().unwrap().refs_generation)
}

#[gpui::test]
fn a_namespace_added_in_settings_leaves_branches_and_history_and_git_keeps_the_ref(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(SCRATCH, cx);
    let scratch: Oid = app.repo().rev_parse("scratch/one").parse().unwrap();
    assert!(branches(&app, cx).contains(&"scratch/one".to_owned()));
    assert!(history(&app, cx).contains(&scratch));

    // Text that names no namespace changes nothing and stays in the field to be fixed.
    let settings = hide(&app, "scratch", cx);
    let field = settings.read_with(cx, |screen, cx| {
        screen.git_page().read(cx).hidden_ref_field().clone()
    });
    // (The test window types Enter's own character after the binding ran, hence the trim.)
    assert_eq!(
        field.read_with(cx, |field, _| field.text().trim().to_owned()),
        "scratch"
    );
    assert_eq!(
        load_settings(&app.dirs.paths).0.git.hidden_refs,
        GitSettings::DEFAULT_HIDDEN_REFS
    );
    assert!(branches(&app, cx).contains(&"scratch/one".to_owned()));

    hide(&app, "refs/heads/scratch", cx);
    assert_eq!(
        field.read_with(cx, |field, _| field.text().trim().to_owned()),
        ""
    );
    let saved = load_settings(&app.dirs.paths).0.git.hidden_refs;
    assert_eq!(
        saved.last().map(String::as_str),
        Some("refs/heads/scratch/")
    );
    assert_eq!(saved.len(), GitSettings::DEFAULT_HIDDEN_REFS.len() + 1);
    let shown = branches(&app, cx);
    assert!(!shown.contains(&"scratch/one".to_owned()), "{shown:?}");
    assert!(shown.contains(&"topic".to_owned()), "{shown:?}");
    assert!(
        !history(&app, cx).contains(&scratch),
        "a commit only the hidden branch reaches is not in History"
    );
    // Hidden, never deleted.
    assert!(
        app.repo()
            .git(&["for-each-ref", "--format=%(refname)"])
            .contains("refs/heads/scratch/one")
    );

    // The same namespace again is not listed twice.
    hide(&app, "refs/heads/scratch/", cx);
    assert_eq!(load_settings(&app.dirs.paths).0.git.hidden_refs, saved);

    // A settings change that leaves the list alone reads no ref again.
    let generation = refs_generation(cx);
    cx.update(|_, cx| {
        let settings = lycoris_app::AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.git.default_branch = "trunk".to_owned(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(refs_generation(cx), generation);

    // Remove brings the refs back; the default namespaces stay.
    let settings: Entity<SettingsScreen> = show(&app, Screen::Settings, cx);
    settings.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Git, window, cx);
    });
    cx.run_until_parked();
    click("git-hidden-ref-remove-5", cx);
    assert_eq!(
        load_settings(&app.dirs.paths).0.git.hidden_refs,
        GitSettings::DEFAULT_HIDDEN_REFS
    );
    assert!(branches(&app, cx).contains(&"scratch/one".to_owned()));
    assert!(history(&app, cx).contains(&scratch));
}
