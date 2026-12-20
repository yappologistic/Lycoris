//! Binary files in a diff, drawn in History's diff pane for the last commit: a
//! modified PNG in 2-up, swipe and onion skin, an added and a deleted PNG, a video's card and
//! another binary file's card, in both themes at 1280 × 800 (and at the 800 × 500 minimum in
//! an ignored row). Each row checks the pixels its state draws: which image's colour shows,
//! and the checkerboard behind the transparent quarter of each image.

use gpui::{Hsla, Rgba};
use lycoris_app::CompareMode;
use lycoris_app::history::HistoryScreen;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;
use lycoris_theme::Colors;

use super::{at_size, can_render, count_matching, render_app, save};
use crate::image_diff::{mp4, pdf, png};

/// The old image's opaque colour and the new one's.
const OLD: [u8; 4] = [226, 104, 86, 255];
const NEW: [u8; 4] = [92, 110, 230, 255];

/// What the last commit changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scene {
    TwoUp,
    Swipe,
    Onion,
    Added,
    Deleted,
    Video,
    Binary,
}

impl Scene {
    pub(super) const ALL: [Scene; 7] = [
        Scene::TwoUp,
        Scene::Swipe,
        Scene::Onion,
        Scene::Added,
        Scene::Deleted,
        Scene::Video,
        Scene::Binary,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Scene::TwoUp => "2up",
            Scene::Swipe => "swipe",
            Scene::Onion => "onion",
            Scene::Added => "added",
            Scene::Deleted => "deleted",
            Scene::Video => "video",
            Scene::Binary => "binary",
        }
    }

    fn mode(self) -> CompareMode {
        match self {
            Scene::Swipe => CompareMode::Swipe,
            Scene::Onion => CompareMode::OnionSkin,
            _ => CompareMode::TwoUp,
        }
    }
}

/// A repository whose last commit makes `scene`'s change, and nothing else.
fn scene_repo(scene: Scene) -> TestRepo {
    let repo = TestRepo::script("write README.md Brand assets\ncommit Start the brand kit");
    let hero = "assets/hero.png";
    match scene {
        Scene::TwoUp | Scene::Swipe | Scene::Onion | Scene::Deleted => {
            repo.write(hero, png(360, 220, OLD));
        }
        Scene::Binary => repo.write("docs/brand-guide.pdf", pdf(184_320, b'a')),
        Scene::Added | Scene::Video => repo.write("assets/NOTES.md", "Hero art goes here.\n"),
    }
    repo.run("commit Add the hero image");
    match scene {
        Scene::TwoUp | Scene::Swipe | Scene::Onion | Scene::Added => {
            repo.write(hero, png(440, 220, NEW));
        }
        Scene::Deleted => std::fs::remove_file(repo.path().join(hero)).unwrap(),
        Scene::Video => repo.write("media/launch-demo.mp4", mp4(12 * 1024 * 1024 + 400_000)),
        Scene::Binary => repo.write("docs/brand-guide.pdf", pdf(201_216, b'b')),
    }
    repo.run("commit Refresh the hero image");
    repo
}

/// History over `scene`'s repository, its diff pane in the scene's compare mode.
pub(super) fn render_scene(scene: Scene, theme: ThemeSetting) -> (image::RgbaImage, Colors) {
    let repo = scene_repo(scene);
    render_app(theme, Some(&repo), |shell, window, cx| {
        let history: gpui::Entity<HistoryScreen> = super::history::show(shell, window, cx);
        let pane = history.read(cx).diff_pane(cx);
        let media = pane.read(cx).media_view().clone();
        media.update(cx, |media, cx| media.set_mode(scene.mode(), cx));
    })
}

fn color(rgba: [u8; 4]) -> Hsla {
    Rgba {
        r: f32::from(rgba[0]) / 255.,
        g: f32::from(rgba[1]) / 255.,
        b: f32::from(rgba[2]) / 255.,
        a: 1.,
    }
    .into()
}

/// Asserts what `scene` draws in `image`: which image colours show, and the checkerboard.
fn assert_scene(name: &str, scene: Scene, image: &image::RgbaImage, colors: &Colors) {
    let width = u16::try_from(image.width()).unwrap();
    let height = u16::try_from(image.height()).unwrap();
    let count = |want| count_matching(image, 0..width, 0..height, want);
    let (old, new) = (count(color(OLD)), count(color(NEW)));
    let (old_shown, new_shown) = match scene {
        Scene::TwoUp | Scene::Swipe => (true, true),
        Scene::Added => (false, true),
        Scene::Deleted => (true, false),
        // Onion skin: the new image at half opacity over the old, so neither is pure (the new
        // one is wider: its transparent quarter lies over the old one's); their blend shows.
        Scene::Onion | Scene::Video | Scene::Binary => (false, false),
    };
    assert_eq!(old > 500, old_shown, "{name}: old image pixels {old}");
    assert_eq!(new > 500, new_shown, "{name}: new image pixels {new}");
    if scene == Scene::Onion {
        let blend = |at: usize| {
            u8::try_from(u16::midpoint(u16::from(OLD[at]), u16::from(NEW[at]))).unwrap()
        };
        let mixed = count(color([blend(0), blend(1), blend(2), 255]));
        assert!(mixed > 500, "{name}: blended pixels {mixed}");
    }
    let squares = count(colors.hover_panel);
    if old_shown || new_shown || scene == Scene::Onion {
        assert!(squares > 500, "{name}: checkerboard squares {squares}");
    }
}

#[test]
fn image_diff_scenes() {
    if !can_render() {
        return;
    }
    for scene in Scene::ALL {
        for (theme_name, theme) in [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)] {
            let name = format!("image-diff-{}-{theme_name}", scene.name());
            let (image, colors) = at_size((1280, 800), || render_scene(scene, theme));
            save(&name, &image);
            assert_scene(&name, scene, &image, &colors);
        }
    }
}

#[test]
#[ignore = "minimum-window survey"]
fn image_diff_scenes_at_the_minimum_window() {
    if !can_render() {
        return;
    }
    for scene in Scene::ALL {
        for (theme_name, theme) in [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)] {
            let name = format!("image-diff-{}-min-{theme_name}", scene.name());
            let (image, colors) = at_size((800, 500), || render_scene(scene, theme));
            save(&name, &image);
            assert_scene(&name, scene, &image, &colors);
        }
    }
}
