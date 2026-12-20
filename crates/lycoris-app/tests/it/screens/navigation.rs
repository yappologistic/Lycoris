//! Renders of navigation and the task centre: go to
//! anything, the palette's secondary actions, the task popover, the shortcut sheet, the
//! application menu, and the clone dialog's options.

use gpui::{Context, Window};
use lycoris_app::palette::Mode;
use lycoris_app::{AppState, ApplicationMenu, Palette, Shell};
use lycoris_git::{Interrupt, Progress};
use lycoris_state::{JobKind, TaskState};
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::{HEIGHT, WIDTH, assert_color, can_render, matches, pixel, render_app, save};

/// A repository with branches, a tag and files to find.
fn repository() -> TestRepo {
    TestRepo::script(
        "write README.md hello
         write src/feature_flags.rs flags
         write src/features/login.rs login
         commit First commit
         tag v1.0
         branch feature-login
         branch feature-search
         write docs/features.md features
         commit Document the features",
    )
}

/// Opens the palette in `mode` with `query` typed.
fn palette(
    shell: &mut Shell,
    mode: Mode,
    query: &str,
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
) {
    shell.toggle_palette_mode(mode, window, cx);
    let palette = shell.palette().cloned().unwrap();
    palette.update(cx, |palette, cx| palette.set_query(query, window, cx));
}

#[test]
fn go_to_anything_and_secondary_actions() {
    if !can_render() {
        return;
    }
    let repo = repository();
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
        palette(shell, Mode::GoTo, "feat", window, cx);
    });
    save("goto-dark", &image);
    // The overlay is raised and centred over the sheet.
    assert_color(
        "goto-dark",
        "palette",
        &image,
        (WIDTH / 2, 120),
        colors.bg_raised,
    );

    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |shell, window, cx| {
        palette(shell, Mode::Commands, "@feature-login", window, cx);
        // Tab, waiting for the search: the branch's actions replace the results. (Called
        // directly: the palette is not drawn yet, so a dispatched action would miss it.)
        let palette = shell.palette().cloned().unwrap();
        palette.update(cx, Palette::secondary_actions);
    });
    save("palette-secondary-light", &image);
    assert_color(
        "palette-secondary-light",
        "palette",
        &image,
        (WIDTH / 2, 120),
        colors.bg_raised,
    );
}

/// Fills the task centre: a fetch running with progress, a clone that failed, and one that
/// finished; then opens the popover.
fn tasks(shell: &mut Shell, window: &mut Window, cx: &mut Context<'_, Shell>) {
    let tasks = AppState::global(cx).tasks.clone();
    tasks.update(cx, |tasks, cx| {
        let fetch = tasks.start_external(
            "Fetching origin".into(),
            JobKind::Network,
            Some(Interrupt::new()),
            cx,
        );
        tasks.external_progress(
            fetch,
            Progress {
                phase: "Receiving objects".to_owned(),
                done: 1204,
                total: Some(3118),
                bytes: None,
                finished: false,
            },
            cx,
        );
        let failed =
            tasks.start_external("Cloning octo/website".into(), JobKind::Network, None, cx);
        tasks.finish_external(
            failed,
            TaskState::Failed {
                message: "Authentication failed. Check that your account can access octo/website."
                    .into(),
                output: Some(
                    "remote: Repository not found.\nfatal: Authentication failed for \
                     'https://github.com/octo/website.git/'"
                        .into(),
                ),
            },
            Some(Box::new(|_| {})),
            cx,
        );
        let done = tasks.start_external("Cloning octo/lycoris".into(), JobKind::Network, None, cx);
        tasks.finish_external(done, TaskState::Succeeded, None, cx);
    });
    let indicator = shell.task_indicator().clone();
    indicator.update(cx, |indicator, cx| indicator.toggle(window, cx));
}

#[test]
fn task_centre_in_both_themes() {
    if !can_render() {
        return;
    }
    for (name, theme) in [
        ("task-center-dark", ThemeSetting::Dark),
        ("task-center-light", ThemeSetting::Light),
    ] {
        let (image, colors) = render_app(theme, None, tasks);
        save(name, &image);
        // The popover rises from the status bar on the left of the sheet (sampled beside
        // the "Finished" heading, clear of text).
        assert_color(
            name,
            "popover",
            &image,
            (224 + 300, HEIGHT - 28 - 140),
            colors.bg_raised,
        );
        // In the dark theme the sheet is darker than raised surfaces, so the popover's
        // width shows; in the light theme both are white.
        if theme == ThemeSetting::Dark {
            let right = pixel(&image, WIDTH - 100, HEIGHT - 28 - 140);
            assert!(
                !matches(right, colors.bg_raised),
                "{name}: the popover stays narrow ({right:?})"
            );
        }
    }
}

#[test]
fn shortcut_sheet_and_application_menu() {
    if !can_render() {
        return;
    }
    let (image, colors) = render_app(ThemeSetting::Dark, None, |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::shortcuts::Show), cx);
    });
    save("shortcuts-dark", &image);
    assert_color(
        "shortcuts-dark",
        "dialog",
        &image,
        (WIDTH / 2, HEIGHT / 2),
        colors.bg_raised,
    );

    let (image, colors) = render_app(ThemeSetting::Light, None, |_, window, cx| {
        window.dispatch_action(Box::new(ApplicationMenu), cx);
    });
    save("app-menu-light", &image);
    // The menu hangs under the palette trigger, at the top centre of the window.
    assert_color(
        "app-menu-light",
        "menu",
        &image,
        (WIDTH / 2 - 60, 70),
        colors.bg_raised,
    );
}

#[test]
fn clone_options() {
    if !can_render() {
        return;
    }
    let (image, colors) = render_app(ThemeSetting::Dark, None, |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::repositories::Clone), cx);
    });
    save("clone-options-dark", &image);
    assert_color(
        "clone-options-dark",
        "dialog",
        &image,
        // Between the source switch and the first label: the dialog's own fill (its fields
        // are set into it, a different fill).
        (WIDTH / 2, HEIGHT / 2 - 105),
        colors.bg_raised,
    );
}
