//! The shell's renders: the first-run frame, the rail, the command palette, and the notice
//! and dialog layers.

use gpui::{
    AppContext as _, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Window, div,
};
use lycoris_app::{AppState, Shell, ToggleSidebar};
use lycoris_state::{NewNotice, NoticeAction, Placement};
use lycoris_store::ThemeSetting;
use lycoris_theme::Colors;
use lycoris_ui::{Button, Dialog};

use super::{
    HEIGHT, WIDTH, assert_band, assert_color, can_render, matches, pixel, render_app,
    rows_matching, save,
};

/// A palette query that matches no command.
const NO_MATCH: &str = "xyz";

/// What to show on top of the plain shell.
#[derive(Clone, Copy)]
enum Scene {
    /// The first-run frame (`firstrun-*.png` without the setup column).
    Frame,
    /// The sidebar collapsed to the icon rail.
    Rail,
    /// The command palette with this query.
    Palette(&'static str),
    /// An app-wide error banner at the top of the sheet and a toast with an action.
    Notices,
    /// A confirmation dialog over the window.
    Dialog,
}

#[test]
fn shell_and_palette_in_both_themes() {
    if !can_render() {
        return;
    }
    for (name, theme, scene) in [
        ("shell-dark", ThemeSetting::Dark, Scene::Frame),
        ("shell-light", ThemeSetting::Light, Scene::Frame),
        ("shell-rail-dark", ThemeSetting::Dark, Scene::Rail),
        ("palette-dark", ThemeSetting::Dark, Scene::Palette("")),
        ("palette-light", ThemeSetting::Light, Scene::Palette("")),
        (
            "palette-query-dark",
            ThemeSetting::Dark,
            Scene::Palette("zo"),
        ),
        (
            "palette-no-match-light",
            ThemeSetting::Light,
            Scene::Palette(NO_MATCH),
        ),
    ] {
        let (image, colors) = render_app(theme, None, |shell, window, cx| {
            set_up(shell, scene, window, cx);
        });
        save(name, &image);
        check_frame(name, &image, &colors, scene);
    }
}

#[test]
fn notices_and_dialog_in_both_themes() {
    if !can_render() {
        return;
    }
    for (name, theme, scene) in [
        ("notices-dark", ThemeSetting::Dark, Scene::Notices),
        ("notices-light", ThemeSetting::Light, Scene::Notices),
        ("dialog-dark", ThemeSetting::Dark, Scene::Dialog),
        ("dialog-light", ThemeSetting::Light, Scene::Dialog),
    ] {
        let (image, colors) = render_app(theme, None, |shell, window, cx| {
            set_up(shell, scene, window, cx);
        });
        save(name, &image);
        match scene {
            Scene::Notices => {
                // The banner spans the sheet's top, 40 px high, tinted by its tone.
                assert_color(
                    name,
                    "banner",
                    &image,
                    (WIDTH / 2 + 200, 40 + 20),
                    colors.danger_subtle,
                );
                // The toast sits 16 px from the sheet's left edge and 16 px above the status
                // bar: its raised body is just inside that corner.
                assert_color(
                    name,
                    "toast",
                    &image,
                    (224 + 16 + 4, HEIGHT - 28 - 16 - 20),
                    colors.bg_raised,
                );
                assert_color(
                    name,
                    "beside the toast",
                    &image,
                    (WIDTH - 100, HEIGHT - 28 - 16 - 20),
                    colors.bg_panel,
                );
            }
            Scene::Dialog => {
                // The dialog is centred and raised; the scrim dims everything else.
                assert_color(
                    name,
                    "dialog",
                    &image,
                    (WIDTH / 2, HEIGHT / 2),
                    colors.bg_raised,
                );
                let corner = pixel(&image, WIDTH - 60, HEIGHT - 60);
                assert!(
                    !matches(corner, colors.bg_panel),
                    "{name}: the scrim does not cover the sheet ({corner:?})"
                );
            }
            Scene::Frame | Scene::Rail | Scene::Palette(_) => {
                check_frame(name, &image, &colors, scene);
            }
        }
    }
}

/// Puts `scene` on top of the shell.
fn set_up(shell: &mut Shell, scene: Scene, window: &mut Window, cx: &mut Context<'_, Shell>) {
    match scene {
        Scene::Frame => {}
        Scene::Rail => window.dispatch_action(Box::new(ToggleSidebar), cx),
        Scene::Palette(query) => {
            shell.toggle_palette(window, cx);
            let palette = shell.palette().cloned().unwrap();
            palette.update(cx, |palette, cx| palette.set_query(query, window, cx));
        }
        Scene::Notices => {
            let notices = AppState::global(cx).notices.clone();
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::error(
                        "Couldn't open the app database; repositories added now won't be kept",
                    )
                    .placement(Placement::Banner)
                    .action(NoticeAction::OpenLogs),
                    cx,
                );
                notices.post(
                    NewNotice::success("Created pull request #12").action(NoticeAction::Open(
                        "https://github.com/octo/lycoris/pull/12".into(),
                    )),
                    cx,
                );
            });
        }
        Scene::Dialog => {
            let dialog = cx.new(ConfirmDialog::new);
            dialog.focus_handle(cx).focus(window, cx);
            shell.show_dialog_view(dialog.into(), window, cx);
        }
    }
}

/// A confirmation like the ones features open.
struct ConfirmDialog {
    focus_handle: FocusHandle,
}

impl ConfirmDialog {
    fn new(cx: &mut Context<'_, Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Focusable for ConfirmDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        // The dialog is the root element; focus is held inside it, as a first field would.
        Dialog::new("confirm", "Discard changes to 3 files?")
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .child("You can undo this right after."),
            )
            .footer(Button::new("cancel", "Cancel").ghost())
            .footer(Button::new("discard", "Discard").danger())
    }
}

/// Pixel facts every frame shares: the surfaces are where the design puts them, and text
/// and icons really rasterized.
fn check_frame(name: &str, image: &image::RgbaImage, colors: &Colors, scene: Scene) {
    assert_color(
        name,
        "sheet",
        image,
        (WIDTH / 5 * 4, HEIGHT / 4 * 3),
        colors.bg_panel,
    );
    assert_color(
        name,
        "status bar",
        image,
        (WIDTH / 5 * 2, HEIGHT - 14),
        colors.bg_app,
    );
    match scene {
        Scene::Rail => {
            assert_color(name, "rail", image, (24, HEIGHT / 2), colors.bg_app);
            assert_color(
                name,
                "sheet after the rail",
                image,
                (80, HEIGHT / 2),
                colors.bg_panel,
            );
        }
        Scene::Frame | Scene::Palette(_) | Scene::Notices | Scene::Dialog => {
            assert_color(name, "sidebar", image, (112, HEIGHT / 2), colors.bg_app);
        }
    }
    if let Scene::Palette(query) = scene {
        // The palette is 640 wide, centred, 88 px from the top: its body is raised.
        assert_color(
            name,
            "palette",
            image,
            (WIDTH / 2 + 300, 88 + 24),
            colors.bg_raised,
        );
        // Under the query, the first result has the keyboard highlight (sampled right of
        // its title, left of its keycaps); a query that matches nothing highlights nothing.
        let (column, rows) = (900, 140..300);
        if query == NO_MATCH {
            let highlighted = rows_matching(image, column, rows, colors.accent_subtle_raised);
            assert!(
                highlighted.is_empty(),
                "{name}: a row is highlighted without results ({highlighted:?})"
            );
        } else {
            assert_band(
                name,
                "highlighted result",
                image,
                column,
                rows,
                colors.accent_subtle_raised,
                28..=40,
            );
        }
    }

    // The palette trigger's icon, label and keycaps ink a good share of the pixels inside its
    // 340 × 28 box (centred, 6 px from the top), which would be all background if the fonts
    // or the SVGs failed to load.
    let left = WIDTH / 2 - 160;
    let inked = (left..left + 320)
        .flat_map(|x| (12..28).map(move |y| (x, y)))
        .filter(|&(x, y)| !matches(pixel(image, x, y), colors.bg_app))
        .count();
    assert!(
        inked > 400,
        "{name}: only {inked} inked pixels in the palette trigger"
    );
}
