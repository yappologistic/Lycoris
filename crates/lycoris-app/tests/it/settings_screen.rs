//! The Settings screen over the full app: choices apply live and are saved (theme, fonts,
//! colour-blind diffs), the git identity and pull behaviour go to git's configuration (git is
//! the oracle), the search filters rows across pages, and Advanced clears the undo history.
//! The accent follows a swatch or the desktop's colour (installed by hand, as the portal
//! watcher would), and the editor picker lists what a fixture `PATH` holds.
//! The desktop font lookups and the installed families are fixed answers, never the system's.

use std::os::unix::fs::PermissionsExt as _;

use gpui::WindowAppearance;
use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::settings_screen::{
    DesktopFonts, FontPicker, FontQueries, FontRole, GitPage, Page, Pull, SettingsScreen, Signing,
};
use lycoris_app::{AppState, DesktopAccent, Screen};
use lycoris_git::GitEnv;
use lycoris_store::{AccentSetting, FontChoice, ThemeSetting, load_settings};
use lycoris_testkit::TestRepo;
use lycoris_theme::{Accent, AccentColor, ActiveTheme as _, Appearance, Colors, Theme, ThemeId};

use crate::operations::last_toast;
use crate::repositories::{EnvFor, open_app};
use crate::support::{TestApp, active_model, app_state};

/// Fonts the fixed queries report as installed.
const INSTALLED: [&str; 3] = ["Cantarell", "Adwaita Mono", "Fira Code"];

/// Replaces the desktop font lookups with fixed answers and fixes the installed families.
fn fix_fonts(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.set_global(
            FontQueries::fixed(
                DesktopFonts {
                    interface: Some("Cantarell".to_owned()),
                    monospace: Some("Adwaita Mono".to_owned()),
                },
                vec!["Adwaita Mono".to_owned(), "Fira Code".to_owned()],
            )
            .with_installed(INSTALLED.map(str::to_owned).to_vec()),
        );
    });
}

/// Opens Settings with Ctrl+, and returns its view.
pub(crate) fn open_settings(app: &TestApp, cx: &mut VisualTestContext) -> Entity<SettingsScreen> {
    fix_fonts(cx);
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    app.shell.read_with(cx, |shell, _| {
        assert_eq!(shell.screen(), Screen::Settings);
        shell
            .screen_view(Screen::Settings)
            .and_then(|view| view.downcast::<SettingsScreen>().ok())
            .expect("the settings screen is shown")
    })
}

pub(crate) fn show_page(screen: &Entity<SettingsScreen>, page: Page, cx: &mut VisualTestContext) {
    screen.update_in(cx, |screen, window, cx| screen.show_page(page, window, cx));
    cx.run_until_parked();
}

fn saved_appearance(app: &TestApp) -> lycoris_store::AppearanceSettings {
    load_settings(&app.dirs.paths).0.appearance
}

#[gpui::test]
fn clicking_a_theme_applies_it_live_and_keeps_hand_written_comments(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    app.dirs
        .write_settings("# kept by hand\nversion = 1\n[appearance]\ntheme = \"light\"\n");
    // The file is read again when it changes on disk; reload it the way the watcher would.
    cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, lycoris_state::SettingsModel::reload);
    });
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    assert_eq!(cx.update(|_, cx| cx.theme().appearance), Appearance::Light);

    let dark = cx
        .debug_bounds("theme-Dark")
        .expect("the Dark thumbnail is drawn");
    cx.simulate_click(dark.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let (appearance, background) =
        cx.update(|_, cx| (cx.theme().appearance, cx.theme().colors.bg_app));
    assert_eq!(appearance, Appearance::Dark, "applied without a restart");
    assert_eq!(background, Colors::dark().bg_app);
    assert_eq!(saved_appearance(&app).theme, ThemeSetting::Dark);
    let text = std::fs::read_to_string(app.dirs.paths.settings_file()).unwrap();
    assert!(text.contains("# kept by hand"), "settings.toml:\n{text}");
}

#[gpui::test]
fn font_choices_apply_to_the_whole_app_at_once(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    let picker = screen.read_with(cx, |screen, _| {
        screen.font_picker(FontRole::Interface).clone()
    });
    let families = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let typography = &cx.theme().typography;
            (
                typography.ui_family.to_string(),
                typography.code_family.to_string(),
            )
        })
    };
    let (bundled_ui, bundled_code) = families(cx);

    // The desktop's interface font, read from the (fixed) portal answer.
    picker.update_in(cx, FontPicker::open);
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        picker.choose(FontChoice::Desktop, window, cx);
    });
    cx.run_until_parked();
    assert!(
        !picker.read_with(cx, |picker, _| picker.is_open()),
        "choosing closes the list"
    );
    assert_eq!(families(cx), ("Cantarell".to_owned(), bundled_code));
    assert_eq!(saved_appearance(&app).ui_font, FontChoice::Desktop);

    // Any installed family, for code.
    let code = screen.read_with(cx, |screen, _| screen.font_picker(FontRole::Code).clone());
    code.update_in(cx, |picker, window, cx| {
        picker.choose(FontChoice::Family("Fira Code".to_owned()), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        families(cx),
        ("Cantarell".to_owned(), "Fira Code".to_owned())
    );

    // A family that is not installed renders the bundled font but stays saved.
    picker.update_in(cx, |picker, window, cx| {
        picker.choose(
            FontChoice::Family("Not Installed Sans".to_owned()),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(families(cx).0, bundled_ui);
    assert_eq!(
        saved_appearance(&app).ui_font,
        FontChoice::Family("Not Installed Sans".to_owned())
    );
    let notice = last_toast(cx).expect("a notice says the font is missing");
    assert_eq!(
        notice.title.as_ref(),
        format!("The font “Not Installed Sans” isn't installed; showing {bundled_ui} until it is")
    );
}

#[gpui::test]
fn colorblind_diffs_change_the_diff_colours_live(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    let added = |cx: &mut VisualTestContext| cx.update(|_, cx| cx.theme().colors.diff_add_bg);
    let before = added(cx);
    // Found by search, so the row is on screen however tall the page above it grows.
    cx.simulate_keystrokes("ctrl-f");
    let field = screen.read_with(cx, |screen, _| screen.search_field().clone());
    field.update(cx, |field, cx| field.set_text("colour-blind", cx));
    cx.run_until_parked();
    // The toggle sits at the row's right end.
    let row = cx
        .debug_bounds("settings-row-appearance-colorblind")
        .expect("the row is drawn");
    cx.simulate_click(
        gpui::point(row.right() - gpui::px(12.), row.center().y),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(saved_appearance(&app).colorblind_diffs);
    assert_ne!(
        added(cx),
        before,
        "the diff colours changed without a restart"
    );
}

#[gpui::test]
fn the_identity_goes_to_the_global_git_configuration(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    app.repo()
        .git(&["config", "--global", "user.name", "Old Name"]);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    let git = screen.read_with(cx, |screen, _| screen.git_page().clone());
    let name = git.read_with(cx, |git, _| git.name_field().clone());
    assert_eq!(
        name.read_with(cx, |field, _| field.text().to_owned()),
        "Old Name"
    );

    name.update_in(cx, |field, window, cx| {
        field.set_text("Ada Lovelace", cx);
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["config", "--global", "user.name"]),
        "Ada Lovelace\n"
    );

    git.update(cx, |git, cx| git.set_pull(Pull::Rebase, cx));
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["config", "--global", "pull.rebase"]),
        "true\n"
    );
}

#[gpui::test]
fn a_repository_can_override_the_identity(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    app.repo().git(&["config", "--global", "user.name", "Ada"]);
    app.repo()
        .git(&["config", "--global", "user.email", "ada@example.com"]);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    let git = screen.read_with(cx, |screen, _| screen.git_page().clone());

    git.update(cx, |git, cx| git.set_identity_override(true, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().git(&["config", "--local", "user.name"]), "Ada\n");
    let local = git.read_with(cx, |git, _| git.local_name_field().clone());
    local.update_in(cx, |field, window, cx| {
        field.set_text("Ada at work", cx);
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["config", "--local", "user.name"]),
        "Ada at work\n"
    );
    assert_eq!(
        app.repo().git(&["config", "--global", "user.name"]),
        "Ada\n"
    );

    git.update(cx, |git, cx| git.set_identity_override(false, cx));
    cx.run_until_parked();
    assert!(
        !app.repo()
            .git_output(&["config", "--local", "user.name"])
            .status
            .success(),
        "turning the override off removes it"
    );
}

/// An identity typed for one repository and not confirmed yet is that repository's, also
/// when another one becomes active before the field is left.
#[gpui::test]
fn an_identity_typed_for_a_repository_is_saved_there_after_a_switch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    let other = TestRepo::script("write b.txt base\ncommit first");
    for repo in [app.repo(), &other] {
        repo.git(&["config", "--local", "user.name", "Ada"]);
        repo.git(&["config", "--local", "user.email", "ada@example.com"]);
    }
    let model = active_model(cx).unwrap();
    let here = model.read_with(cx, |model, _| model.id);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    let there = model.read_with(cx, |model, _| model.id);
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    workspace.update(cx, |workspace, cx| workspace.activate(here, cx));
    cx.run_until_parked();

    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    let git = screen.read_with(cx, |screen, _| screen.git_page().clone());
    let local = git.read_with(cx, |git, _| git.local_name_field().clone());
    local.update_in(cx, |field, window, cx| {
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Ada at work");
    workspace.update(cx, |workspace, cx| workspace.activate(there, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let name = |repo: &TestRepo| repo.git(&["config", "--local", "user.name"]);
    assert_eq!(name(app.repo()), "Ada at work\n");
    assert_eq!(name(&other), "Ada\n", "nothing was typed for this one");
}

#[gpui::test]
fn search_finds_rows_on_every_page(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    let field = screen.read_with(cx, |screen, _| screen.search_field().clone());
    assert!(
        cx.update(
            |window, cx| gpui::Focusable::focus_handle(field.read(cx), cx)
                .contains_focused(window, cx)
        ),
        "Ctrl+F focuses the search field"
    );
    field.update(cx, |field, cx| field.set_text("font", cx));
    cx.run_until_parked();
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert_eq!(rows, ["appearance-ui-font", "appearance-code-font"]);

    field.update(cx, |field, cx| field.set_text("keymap", cx));
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert_eq!(
        rows,
        ["advanced-keymap"],
        "rows match on their keywords too"
    );

    // Escape ends the search, back on the page.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert_eq!(rows.first().copied(), Some("general-switch"));
}

#[gpui::test]
fn clear_undo_history_deletes_the_recorded_states(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\ncommit first\nwrite a.txt changed\ngit stash push",
        cx,
    );
    // Something undoable: drop the stash from the Stashes screen.
    cx.simulate_keystrokes("ctrl-h");
    cx.run_until_parked();
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    let oplog = |app: &TestApp| app.repo().git(&["for-each-ref", "refs/lycoris/oplog"]);
    assert!(!oplog(&app).is_empty(), "the drop was recorded");

    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Advanced, cx);
    let row = cx
        .debug_bounds("settings-row-advanced-undo")
        .expect("the row shows with an active repository");
    assert!(row.size.width > gpui::Pixels::ZERO);
    // Clear asks first: what it deletes can hold the only copy of discarded work.
    let clear = cx.debug_bounds("advanced-clear-undo").unwrap();
    cx.simulate_click(clear.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("confirm-dialog").is_some(), "it asks first");
    assert!(
        !oplog(&app).is_empty(),
        "nothing is deleted before the answer"
    );
    let accept = cx.debug_bounds("confirm-accept").unwrap();
    cx.simulate_click(accept.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(oplog(&app), "", "no recorded state is left");
    assert_eq!(last_toast(cx).unwrap().title, "Cleared the undo history");
}

/// Settings › Advanced ends in one quiet line naming the version, under its last row.
#[gpui::test]
fn the_advanced_page_ends_with_the_version(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Advanced, cx);
    let version = cx
        .debug_bounds("advanced-version")
        .expect("the version line shows");
    let cache = cx
        .debug_bounds("settings-row-advanced-cache")
        .expect("the cache row shows");
    assert!(
        version.top() >= cache.bottom(),
        "{version:?} under {cache:?}"
    );
    assert!(version.size.height < cache.size.height, "one small line");
}

#[gpui::test]
fn ctrl_comma_and_ctrl_h_open_settings_and_stashes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    fix_fonts(cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes,
        "the keys work from the Changes screen"
    );
    let screen = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, _| shell.screen());
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    assert_eq!(screen(cx), Screen::Settings);
    cx.simulate_keystrokes("ctrl-h");
    cx.run_until_parked();
    assert_eq!(screen(cx), Screen::Stashes);
}

/// The theme's `accent.solid` now.
fn accent_solid(cx: &mut VisualTestContext) -> gpui::Hsla {
    cx.update(|_, cx| cx.theme().colors.accent_solid)
}

#[gpui::test]
fn an_accent_swatch_recolours_the_app_live_and_is_saved(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    let appearance = cx.update(|_, cx| cx.theme().appearance);
    assert_eq!(
        accent_solid(cx),
        Colors::for_appearance(appearance).accent_solid,
        "azure, the design's tokens, by default"
    );

    let teal = cx.debug_bounds("accent-Teal").expect("the swatch is drawn");
    cx.simulate_click(teal.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    assert_eq!(saved_appearance(&app).accent, AccentSetting::Teal);
    assert_eq!(
        accent_solid(cx),
        AccentColor::from(Accent::Teal).solid(appearance),
        "applied without a restart"
    );
}

#[gpui::test]
fn following_the_desktop_accent_tracks_its_changes_and_falls_back_to_azure(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    let appearance = cx.update(|_, cx| cx.theme().appearance);
    let azure = Colors::for_appearance(appearance).accent_solid;
    // What the portal would report: a green, then nothing (an out-of-range colour).
    let green = AccentColor::from_srgb(0.2, 0.6, 0.3).expect("in range");
    cx.update(|_, cx| DesktopAccent(Some(green)).install(cx));
    assert_eq!(accent_solid(cx), azure, "only followed once chosen");

    let row = cx
        .debug_bounds("settings-row-appearance-accent-desktop")
        .expect("the row is drawn");
    cx.simulate_click(
        gpui::point(row.right() - gpui::px(12.), row.center().y),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(saved_appearance(&app).accent, AccentSetting::Desktop);
    assert_eq!(accent_solid(cx), green.solid(appearance));

    let pink = AccentColor::from(Accent::Pink);
    cx.update(|_, cx| DesktopAccent(Some(pink)).install(cx));
    assert_eq!(
        accent_solid(cx),
        pink.solid(appearance),
        "a change on the desktop applies at once"
    );
    cx.update(|_, cx| DesktopAccent(None).install(cx));
    assert_eq!(accent_solid(cx), azure, "no desktop accent shows azure");
}

#[gpui::test]
fn the_editor_picker_lists_the_installed_editors_and_takes_a_custom_command(
    cx: &mut TestAppContext,
) {
    let bin = tempfile::tempdir().unwrap();
    for program in ["code", "kitty"] {
        let path = bin.path().join(program);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let dir = bin.path().to_owned();
    let env: EnvFor = Box::new(move |home| GitEnv::hermetic(home).with_var("PATH", dir));
    let (app, _transport, cx) = open_app(None, &[], Some(env), cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Integrations, cx);
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert_eq!(rows, ["integrations-editor", "integrations-terminal"]);
    let open_editor_picker = |cx: &mut VisualTestContext| {
        let row = cx
            .debug_bounds("settings-row-integrations-editor")
            .expect("the row is drawn");
        cx.simulate_click(
            gpui::point(row.right() - gpui::px(12.), row.center().y),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
    };

    // Automatic (Visual Studio Code), Visual Studio Code, Custom command.
    open_editor_picker(cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    let saved = || load_settings(&app.dirs.paths).0.integrations.editor;
    assert_eq!(saved(), "code");

    open_editor_picker(cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert!(
        rows.contains(&"integrations-editor-command"),
        "custom shows the command field: {rows:?}"
    );
    cx.simulate_input("my-editor {path}");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(saved(), "my-editor {path}");
}

/// A nested row (a notification event under "Show desktop notifications") is indented by
/// 24 px and keeps the same right edge, so its control lines up with its parent's.
#[gpui::test]
fn nested_rows_are_indented_under_their_parent_and_share_its_right_edge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Notifications, cx);
    let parent = cx
        .debug_bounds("settings-row-notifications-desktop")
        .expect("the parent row is drawn");
    for id in [
        "settings-row-notifications-review-requests",
        "settings-row-notifications-mentions",
    ] {
        let nested = cx.debug_bounds(id).expect("the nested row is drawn");
        assert_eq!(
            nested.left() - parent.left(),
            gpui::px(24.),
            "{id} is indented"
        );
        assert_eq!(nested.right(), parent.right(), "{id} shares the right edge");
    }
}

/// Every control on General and Advanced ends at one right edge, whatever its kind (select,
/// segmented, toggle, field, button), so the values read as one column.
#[gpui::test]
fn general_and_advanced_controls_share_one_right_edge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    let mut edges = Vec::new();
    for page in [Page::General, Page::Advanced] {
        show_page(&screen, page, cx);
        let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
        assert!(rows.len() >= 3, "{page:?} draws its rows: {rows:?}");
        for id in rows {
            // `debug_bounds` takes a `'static` selector; a few bytes per row in a test.
            let selector: &'static str = format!("settings-control-{id}").leak();
            let control = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{id}'s control is drawn"));
            edges.push((id, control.right()));
        }
    }
    let (first, edge) = edges.first().copied().expect("there are rows");
    for (id, right) in &edges {
        assert_eq!(*right, edge, "{id} ends where {first} does");
    }
}

#[gpui::test]
fn the_page_list_is_a_pane_that_arrows_move_through(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    let page = |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.page());
    let appearance = cx
        .debug_bounds("settings-nav-appearance")
        .expect("the page list is drawn");
    cx.simulate_click(appearance.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(page(cx), Page::Appearance);

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(page(cx), Page::Git, "↓ shows the next page");
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(page(cx), Page::Advanced);
    cx.simulate_keystrokes("down");
    assert_eq!(page(cx), Page::Advanced, "the last page stays");
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(page(cx), Page::General);
}

// Focus dead ends and a reload over typing.

/// The arrows choose a page as soon as Settings opens, and again after a search is closed
/// with Esc: the focus lands on the page list, not on a handle that only knows Ctrl+F.
#[gpui::test]
fn the_arrows_choose_a_page_on_open_and_after_a_search(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    let page = |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.page());
    let first = page(cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let second = page(cx);
    assert_ne!(second, first, "↓ right after opening");

    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("theme");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_ne!(page(cx), second, "↓ after Esc closed the search");
}

/// A global `gpgsign` written with no value (git signs every commit) and a bare `rebase`
/// (git rebases) show as on, not as unset.
#[gpui::test]
fn a_bare_gpgsign_or_rebase_in_the_global_configuration_shows_as_on(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    // Written by hand: `git config` cannot write a key with no value.
    let mut global = std::fs::OpenOptions::new()
        .append(true)
        .open(app.repo().home().join(".gitconfig"))
        .unwrap();
    std::io::Write::write_all(&mut global, b"[commit]\n\tgpgsign\n[pull]\n\trebase\n").unwrap();
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    cx.run_until_parked();
    let git = screen.read_with(cx, |screen, _| screen.git_page().clone());
    let config = git.read_with(cx, |git, _| git.config().cloned());
    let config = config.expect("the configuration was read");
    assert_eq!(config.signing, Signing::Gpg);
    assert_eq!(config.pull, Pull::Rebase);
}

/// A reload of the Git configuration (another field's save rewrites it) leaves a field the
/// user is typing in alone; Enter then saves what they typed.
#[gpui::test]
fn a_git_config_reload_keeps_what_is_being_typed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    app.repo()
        .git(&["config", "--global", "user.email", "old@example.com"]);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    let git = screen.read_with(cx, |screen, _| screen.git_page().clone());
    let email = git.read_with(cx, |git, _| git.email_field().clone());
    email.update_in(cx, |field, window, cx| {
        field.set_text("", cx);
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_input("new@example.com");

    git.update(cx, GitPage::load);
    cx.run_until_parked();
    assert_eq!(
        email.read_with(cx, |field, _| field.text().to_owned()),
        "new@example.com",
        "the reload did not overwrite the typing"
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["config", "--global", "user.email"]),
        "new@example.com\n"
    );
}

/// The Git page's "Merge tool" and "Diff tool" rows are found by git's own words for
/// them, and what is typed into each is in the settings file after Enter: `[merge] tool`
/// (offered for conflicted files) and `[integrations] diff_tool` ("Open in diff tool").
#[gpui::test]
fn the_merge_and_diff_tool_rows_save_what_is_typed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\ncommit first", cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Git, cx);
    let saved = || {
        let settings = load_settings(&app.dirs.paths).0;
        (settings.merge.tool, settings.integrations.diff_tool)
    };
    assert_eq!(saved(), (String::new(), String::new()), "no tool at first");

    cx.simulate_keystrokes("ctrl-f");
    let search = screen.read_with(cx, |screen, _| screen.search_field().clone());
    for (word, row, control, tool) in [
        (
            "mergetool",
            "git-merge-tool",
            "settings-control-git-merge-tool",
            "kdiff3",
        ),
        (
            "difftool",
            "git-diff-tool",
            "settings-control-git-diff-tool",
            "meld",
        ),
    ] {
        // Found by search, so the row is on screen however tall the page above it grows.
        search.update(cx, |field, cx| field.set_text(word, cx));
        cx.run_until_parked();
        assert_eq!(
            screen.update(cx, |screen, cx| screen.visible_rows(cx)),
            [row]
        );
        let field = cx.debug_bounds(control).expect("the row's field is drawn");
        cx.simulate_click(field.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_input(tool);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }

    assert_eq!(
        saved(),
        ("kdiff3".to_owned(), "meld".to_owned()),
        "each row wrote its own key of the settings file"
    );
    let file = std::fs::read_to_string(app.dirs.paths.settings_file()).unwrap();
    assert!(
        file.contains("tool = \"kdiff3\"") && file.contains("diff_tool = \"meld\""),
        "both are in settings.toml: {file}"
    );
}

// THEMES: the dark and light colour theme pickers.

/// Writes `toml` as the settings file and reloads it the way the file watcher would.
fn use_settings_file(app: &TestApp, toml: &str, cx: &mut VisualTestContext) {
    app.dirs.write_settings(toml);
    cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, lycoris_state::SettingsModel::reload);
    });
    cx.run_until_parked();
}

/// A click on a theme card applies the theme to the whole app in the same update, with one
/// theme change (one redraw), and saves it.
#[gpui::test]
fn a_theme_card_applies_the_theme_live_in_one_change_and_saves_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    use_settings_file(&app, "version = 1\n[appearance]\ntheme = \"dark\"\n", cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    assert_eq!(cx.update(|_, cx| cx.theme().id), ThemeId::LycorisDark);
    let changes = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = changes.clone();
    let _subscription =
        cx.update(|_, cx| cx.observe_global::<Theme>(move |_| counter.set(counter.get() + 1)));

    let card = cx
        .debug_bounds("theme-card-dracula-dark")
        .expect("the Dracula card is drawn");
    cx.simulate_click(card.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    let (id, panel, keyword) = cx.update(|_, cx| {
        let theme = cx.theme();
        (theme.id, theme.colors.bg_panel, theme.colors.syn_keyword)
    });
    assert_eq!(id, ThemeId::Dracula, "applied without a restart");
    assert_eq!(panel, ThemeId::Dracula.colors().bg_panel);
    assert_eq!(keyword, ThemeId::Dracula.colors().syn_keyword);
    assert_eq!(changes.get(), 1, "one theme change, so one redraw");
    cx.update(|window, cx| Theme::sync(window.appearance(), cx));
    cx.run_until_parked();
    assert_eq!(
        changes.get(),
        1,
        "a desktop event that changes nothing redraws nothing"
    );
    let saved = saved_appearance(&app);
    assert_eq!(saved.dark_theme, "dracula");
    assert_eq!(saved.light_theme, "lycoris", "the light pick is untouched");
}

/// The themes of an appearance fill whole lines of seven cards, column under column and no
/// wider than the page's rows: twenty-one themes are three full lines, with no card left
/// over on a fourth.
#[gpui::test]
fn the_themes_of_an_appearance_fill_three_lines_of_seven_cards(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Appearance, cx);
    for (themes, appearance) in [(ThemeId::DARK, "dark"), (ThemeId::LIGHT, "light")] {
        let cards: Vec<gpui::Bounds<gpui::Pixels>> = themes
            .iter()
            .map(|id| {
                let selector: &'static str =
                    Box::leak(format!("theme-card-{}-{appearance}", id.key()).into_boxed_str());
                cx.debug_bounds(selector)
                    .unwrap_or_else(|| panic!("the {} card is drawn", id.name()))
            })
            .collect();
        let lines: Vec<&[gpui::Bounds<gpui::Pixels>]> = cards.chunks(7).collect();
        assert_eq!(
            lines.iter().map(|line| line.len()).collect::<Vec<_>>(),
            [7, 7, 7],
            "{appearance}: twenty-one themes, three full lines"
        );
        for line in &lines {
            assert!(
                line.iter().all(|card| card.top() == line[0].top()),
                "{appearance}: seven cards share a line: {line:?}"
            );
            assert!(
                line.windows(2).all(|pair| pair[0].right() < pair[1].left()),
                "{appearance}: the cards of a line stand apart: {line:?}"
            );
            assert!(
                line[6].right() - line[0].left()
                    <= lycoris_theme::metrics::SETTINGS_CONTENT_MAX_WIDTH,
                "{appearance}: a line is no wider than the page's rows: {line:?}"
            );
        }
        for pair in lines.windows(2) {
            let (above, below) = (pair[0], pair[1]);
            assert!(
                above[0].top() < below[0].top(),
                "{appearance}: one line under another"
            );
            for (upper, lower) in above.iter().zip(below) {
                assert_eq!(
                    upper.left(),
                    lower.left(),
                    "{appearance}: column under column"
                );
            }
        }
    }
}

/// Following the desktop switches between the dark and the light pick as the desktop's
/// appearance changes (what the shell's appearance observer calls).
#[gpui::test]
fn following_the_desktop_switches_between_the_two_picks(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    use_settings_file(
        &app,
        "version = 1\n[appearance]\ntheme = \"system\"\ndark_theme = \"tokyo-night\"\n\
         light_theme = \"solarized-light\"\n",
        cx,
    );
    let id_after = |desktop: WindowAppearance, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            Theme::sync(desktop, cx);
            cx.theme().id
        })
    };
    assert_eq!(id_after(WindowAppearance::Dark, cx), ThemeId::TokyoNight);
    assert_eq!(
        id_after(WindowAppearance::Light, cx),
        ThemeId::SolarizedLight
    );
    assert_eq!(
        id_after(WindowAppearance::VibrantDark, cx),
        ThemeId::TokyoNight
    );
}

/// The default accent ("azure") is a named theme's own accent; a curated accent recolours
/// that theme's accent tokens. A key from a newer version shows Lycoris's theme.
#[gpui::test]
fn a_named_theme_brings_its_accent_and_an_unknown_key_falls_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    use_settings_file(
        &app,
        "version = 1\n[appearance]\ntheme = \"dark\"\ndark_theme = \"catppuccin-mocha\"\n",
        cx,
    );
    let mocha = ThemeId::CatppuccinMocha.colors();
    assert_eq!(
        accent_solid(cx),
        mocha.accent_solid,
        "mauve, the theme's own"
    );
    use_settings_file(
        &app,
        "version = 1\n[appearance]\ntheme = \"dark\"\ndark_theme = \"catppuccin-mocha\"\n\
         accent = \"teal\"\n",
        cx,
    );
    assert_eq!(
        accent_solid(cx),
        AccentColor::from(Accent::Teal).solid_on(mocha)
    );
    use_settings_file(
        &app,
        "version = 1\n[appearance]\ntheme = \"dark\"\ndark_theme = \"from-a-newer-version\"\n",
        cx,
    );
    assert_eq!(cx.update(|_, cx| cx.theme().id), ThemeId::LycorisDark);
}
