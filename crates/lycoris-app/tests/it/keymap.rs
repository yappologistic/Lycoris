//! The keymap: the default file is complete and valid, and user files override it.

use gpui::{App, TestAppContext};
use lycoris_app::{SidebarMode, keymap};

use crate::support::{Dirs, open_shell};

fn mode(shell: &gpui::Entity<lycoris_app::Shell>, cx: &mut gpui::VisualTestContext) -> SidebarMode {
    shell.read_with(cx, |shell, _| shell.sidebar_mode())
}

#[gpui::test]
fn every_default_binding_names_a_registered_action(cx: &mut TestAppContext) {
    cx.update(|cx: &mut App| {
        let (bindings, issues) = keymap::build_bindings(lycoris_assets::default_keymap(), None, cx);
        assert_eq!(issues, [], "the default keymap must load without problems");
        let entries = lycoris_assets::default_keymap()
            .matches("[[binding]]")
            .count();
        assert_eq!(bindings.len(), entries, "every entry became a binding");
    });
}

#[gpui::test]
fn user_rebinding_replaces_the_default_after_reload(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    assert_eq!(mode(&shell, cx), SidebarMode::Expanded);

    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(
        mode(&shell, cx),
        SidebarMode::Rail,
        "the default binding works"
    );
    cx.simulate_keystrokes("ctrl-\\");

    dirs.write_keymap(
        r#"
        [[binding]]
        keys = "ctrl-shift-b"
        action = "workspace::ToggleSidebar"
        context = "Workspace"
        "#,
    );
    cx.update(|_, cx| keymap::reload_user_keymap(cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(
        mode(&shell, cx),
        SidebarMode::Expanded,
        "the default was replaced"
    );
    cx.simulate_keystrokes("ctrl-shift-b");
    assert_eq!(
        mode(&shell, cx),
        SidebarMode::Rail,
        "the user binding works"
    );
}

#[gpui::test]
fn window_activation_reloads_the_user_keymap(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    dirs.write_keymap(
        "[[binding]]\nkeys = \"f9\"\naction = \"workspace::ToggleSidebar\"\ncontext = \"Workspace\"\n",
    );
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    cx.simulate_keystrokes("f9");
    assert_eq!(mode(&shell, cx), SidebarMode::Rail);
}

#[gpui::test]
fn broken_entries_are_reported_and_skipped(cx: &mut TestAppContext) {
    let user = r#"
        [[binding]]
        keys = "ctrl-shift-b"
        action = "nope::DoesNotExist"

        [[binding]]
        keys = "ctrl-shift-b"
        action = "workspace::ToggleSidebar"
        context = "Workspace"
        mystery = 1

        [[binding]]
        keys = "ctrl-shift-x"
        action = "workspace::ToggleSidebar"
        context = "Workspace &&& ("

        [[binding]]
        keys = "f8"
        action = "workspace::ToggleSidebar"
        context = "Workspace"
    "#;
    cx.update(|cx: &mut App| {
        let issues = keymap::apply(Some(user), cx);
        let described: Vec<String> = issues.iter().map(ToString::to_string).collect();
        assert_eq!(described.len(), 3, "{described:#?}");
        assert!(
            described[0]
                .starts_with("keymap.toml binding 1: unknown action \"nope::DoesNotExist\"")
        );
        assert!(described[1].starts_with("keymap.toml binding 2: malformed entry"));
        assert!(described[2].starts_with("keymap.toml binding 3: invalid context"));
    });
    let dirs = Dirs::new();
    dirs.write_keymap(user);
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    cx.simulate_keystrokes("f8");
    assert_eq!(
        mode(&shell, cx),
        SidebarMode::Rail,
        "the valid entry still loads"
    );
}

#[gpui::test]
fn invalid_toml_keeps_the_defaults(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_keymap("[[binding]\nkeys = ");
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    cx.update(|_, cx| {
        let issues = keymap::apply(Some("[[binding]\nkeys = "), cx);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].entry, None);
    });
    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(mode(&shell, cx), SidebarMode::Rail);
}

#[gpui::test]
fn none_disables_a_default_binding(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_keymap(
        "[[binding]]\nkeys = \"ctrl-\\\\\"\naction = \"none\"\ncontext = \"Workspace\"\n",
    );
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(mode(&shell, cx), SidebarMode::Expanded);
}

/// The notices about the keymap, as (title, details).
fn keymap_notices(cx: &mut gpui::VisualTestContext) -> Vec<(String, String)> {
    let notices = crate::support::notices(cx);
    notices.read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .filter(|notice| notice.title.contains("keymap"))
            .map(|notice| {
                (
                    notice.title.to_string(),
                    notice
                        .detail
                        .as_ref()
                        .map_or_else(String::new, ToString::to_string),
                )
            })
            .collect()
    })
}

#[gpui::test]
fn skipped_entries_show_as_one_warning_that_goes_once_the_file_is_fixed(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_keymap(
        "[[binding]]\nkeys = \"f8\"\naction = \"nope::DoesNotExist\"\n\n\
         [[binding]]\nkeys = \"f9\"\naction = \"workspace::ToggleSidebar\"\ncontext = \"(\"\n",
    );
    let (_shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    let shown = keymap_notices(cx);
    assert_eq!(
        shown.len(),
        1,
        "one notice for every skipped entry: {shown:#?}"
    );
    assert_eq!(
        shown[0].0,
        "2 keymap entries couldn't be loaded and were skipped"
    );
    let lines: Vec<&str> = shown[0].1.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert!(lines[0].starts_with("keymap.toml binding 1: unknown action \"nope::DoesNotExist\""));
    assert!(lines[1].starts_with("keymap.toml binding 2: invalid context"));

    let reload = |cx: &mut gpui::VisualTestContext| {
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
    };
    dirs.write_keymap(
        "[[binding]]\nkeys = \"f9\"\naction = \"workspace::ToggleSidebar\"\ncontext = \"Workspace\"\n",
    );
    reload(cx);
    assert_eq!(
        keymap_notices(cx),
        [],
        "the fixed file has nothing to report"
    );

    dirs.write_keymap("[[binding]]\nkeys = \"f9\"\naction = \"nope::Gone\"\n");
    reload(cx);
    let shown = keymap_notices(cx);
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].0,
        "1 keymap entry couldn't be loaded and was skipped"
    );
}
