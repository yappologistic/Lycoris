//! Renders of the Code and Releases screens.
//!
//! Golden, seen at the pinned clock, one size and theme each (the other theme of every part
//! is in the surveys): a file open beside the tree, the README with the About column, the
//! code search with its results, and the releases of a repository.
//!
//! Surveys (ignored; four window sizes, both themes): `survey_code_tree`,
//! `survey_file_viewer`, `survey_code_search`, `survey_image_compare` (an image in the file
//! viewer, drawn by the diff pane's media view; the comparison modes themselves are
//! `widths::survey_image_diff`) and `survey_releases`.

use bstr::BString;
use gpui::{App, Window};
use lycoris_app::browse::OpenCode;
use lycoris_app::code::CodeScreen;
use lycoris_app::{AppState, Screen};
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;
use serde_json::json;

use super::actions::sign_in_then;
use super::golden::{assert_golden, at_golden_now};
use super::{at_size, can_render, render_app, render_app_with, save};
use crate::code::{about, contributors, release, releases_page, releases_probe};
use crate::pull_requests::ORIGIN;
use crate::repositories::viewer;

const README: &str = "# Widgets

Small, fast widgets for terminal dashboards.

## Install

```sh
cargo add widgets
```

## Use

```rust
use widgets::Gauge;

fn main() {
    let gauge = Gauge::new(\"cpu\").range(0.0..=100.0);
    println!(\"{}\", gauge.render(42.0));
}
```

- Gauges, sparklines and tables
- No allocation while drawing
- Works on any terminal with 256 colours

See [the guide](docs/guide.md) for the layout rules.
";

const GAUGE: &str = "//! A gauge: one value on a scale.

use std::ops::RangeInclusive;

/// A labelled value drawn as a bar.
#[derive(Clone, Debug)]
pub struct Gauge {
    label: String,
    range: RangeInclusive<f64>,
    width: usize,
}

impl Gauge {
    /// A gauge called `label`, from 0 to 1, twenty cells wide.
    pub fn new(label: impl Into<String>) -> Gauge {
        Gauge {
            label: label.into(),
            range: 0.0..=1.0,
            width: 20,
        }
    }

    /// Sets the scale.
    #[must_use]
    pub fn range(mut self, range: RangeInclusive<f64>) -> Gauge {
        self.range = range;
        self
    }

    /// The gauge at `value`, clamped to its scale.
    pub fn render(&self, value: f64) -> String {
        let span = self.range.end() - self.range.start();
        let share = ((value - self.range.start()) / span).clamp(0.0, 1.0);
        let filled = (share * self.width as f64).round() as usize;
        let bar = \"#\".repeat(filled) + &\"-\".repeat(self.width - filled);
        format!(\"{} [{bar}] {value:.0}\", self.label)
    }
}
";

/// A small library on GitHub as ada/widgets: a README, sources two folders deep, a guide and
/// a logo.
fn project() -> TestRepo {
    let repo = TestRepo::script("write Cargo.toml [package]\ncommit Start the crate");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"widgets\"\nversion = \"2.0.0\"\nedition = \"2024\"\n",
    );
    repo.write("README.md", README);
    repo.write("LICENSE", "MIT License\n");
    repo.write(".gitignore", "/target\n");
    repo.write("src/lib.rs", "//! Widgets.\n\nmod gauge;\nmod spark;\n\npub use gauge::Gauge;\npub use spark::Sparkline;\n");
    repo.write("src/gauge.rs", GAUGE);
    repo.write(
        "src/spark.rs",
        "//! A sparkline.\n\n/// Values drawn as one row of bars.\npub struct Sparkline(pub Vec<f64>);\n",
    );
    repo.write(
        "src/layout/grid.rs",
        "//! The grid.\n\npub fn columns(width: usize) -> usize {\n    width / 12\n}\n",
    );
    repo.write(
        "docs/guide.md",
        "# Guide\n\nWidgets render into a grid of twelve columns.\n",
    );
    repo.write(
        "assets/logo.png",
        crate::image_diff::png(96, 48, [124, 92, 255, 255]),
    );
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Gauges and sparklines"]);
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo
}

/// Shows the Code screen on `path` (and `line`) of `repo`'s HEAD.
fn open(repo: &TestRepo, path: &str, line: Option<u32>, cx: &mut App) {
    cx.dispatch_action(&OpenCode {
        repo_path: repo.path().to_owned(),
        rev: None,
        path: BString::from(path),
        line,
    });
}

/// `src/gauge.rs` open at line 31, the tree open down to it.
fn render_file(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            open(repo, "src/gauge.rs", Some(31), cx);
        })
        .0
    })
}

/// The tree alone, two folders open, with the README beside it and no account.
fn render_tree(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            open(repo, "src/layout", None, cx);
        })
        .0
    })
}

/// The logo in the file viewer.
fn render_image(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            open(repo, "assets/logo.png", None, cx);
        })
        .0
    })
}

/// The code search for "gauge".
fn render_search(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |shell, window, cx| {
            shell.navigate(Screen::Code, window, cx);
            let screen = shell
                .screen_view(Screen::Code)
                .and_then(|view| view.downcast::<CodeScreen>().ok())
                .expect("the Code screen");
            screen.update(cx, |screen, cx| screen.search_for("gauge", window, cx));
        })
        .0
    })
}

fn no_notifications() -> String {
    crate::pull_requests::get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    )
}

/// Signed in: the README beside About (description, topics, facts, contributors).
fn render_overview(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    let exchanges = [viewer(), no_notifications(), about(), contributors()];
    at_golden_now(|| {
        render_app_with(theme, Some(repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, show(Screen::Code));
        })
        .0
    })
}

fn show(screen: Screen) -> impl FnOnce(&mut Window, &mut App) + 'static {
    move |window, cx| {
        if let Some(shell) = AppState::global(cx).shell() {
            shell.update(cx, |shell, cx| shell.navigate(screen, window, cx));
        }
    }
}

/// Three releases: a pre-release, the latest with notes and two assets, and an older one;
/// more wait behind "Show older releases".
fn render_releases(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    let asset = |name: &str, size: u64, downloads: u64| {
        json!({
            "name": name, "size": size, "downloadCount": downloads,
            "downloadUrl": format!("https://github.com/ada/widgets/releases/download/v2.0.0/{name}"),
            "contentType": "application/gzip"
        })
    };
    let none = || json!({ "totalCount": 0, "nodes": [] });
    let mut candidate = release(
        "v2.1.0-rc.1",
        "",
        Some("Release candidate: tables can scroll.\n"),
        none(),
    );
    candidate["isPrerelease"] = json!(true);
    candidate["publishedAt"] = json!("2026-11-28T09:00:00Z");
    let mut latest = release(
        "v2.0.0",
        "Widgets 2.0",
        Some(
            "## What's new\n\n- Gauges take any scale with `Gauge::range`\n- Sparklines draw \
             without allocating\n\n## Fixed\n\n- A gauge at its maximum no longer overflows \
             its bar\n\n**Full changelog**: `v1.4.0...v2.0.0`\n",
        ),
        json!({ "totalCount": 2, "nodes": [
            asset("widgets-2.0.0-x86_64-linux.tar.gz", 4_801_024, 1532),
            asset("widgets-2.0.0-aarch64-linux.tar.gz", 4_655_104, 318)
        ] }),
    );
    latest["isLatest"] = json!(true);
    let mut older = release("v1.4.0", "1.4", Some("Tables.\n"), none());
    older["publishedAt"] = json!("2026-08-14T16:20:00Z");
    let exchanges = [
        viewer(),
        no_notifications(),
        releases_probe(),
        releases_page(None, vec![candidate, latest, older], Some("CURSOR")),
    ];
    at_golden_now(|| {
        render_app_with(theme, Some(repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, show(Screen::Releases));
        })
        .0
    })
}

fn golden(name: &str, size: (u16, u16), render: impl FnOnce() -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    let image = at_size(size, render);
    save(name, &image);
    assert_golden(name, &image);
}

#[test]
fn a_file_beside_the_tree() {
    let repo = project();
    golden("code-file-dark", (1280, 800), || {
        render_file(ThemeSetting::Dark, &repo)
    });
}

#[test]
fn the_readme_beside_about() {
    let repo = project();
    golden("code-overview-light", (1440, 900), || {
        render_overview(ThemeSetting::Light, &repo)
    });
}

#[test]
fn the_code_search_with_results() {
    let repo = project();
    golden("code-search-light", (1280, 800), || {
        render_search(ThemeSetting::Light, &repo)
    });
}

#[test]
fn the_releases_of_a_repository() {
    let repo = project();
    golden("releases-dark", (1280, 800), || {
        render_releases(ThemeSetting::Dark, &repo)
    });
}

const SIZES: [(&str, (u16, u16)); 4] = [
    ("min", (800, 500)),
    ("1280", (1280, 800)),
    ("1920", (1920, 1080)),
    ("2560", (2560, 1440)),
];

const THEMES: [(&str, ThemeSetting); 2] =
    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)];

/// Renders `scene` at every size in both themes, saved as `survey-<name>-<size>-<theme>`.
fn survey(name: &str, scene: impl Fn(ThemeSetting, &TestRepo) -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    let repo = project();
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || scene(theme, &repo));
            save(&format!("survey-{name}-{size_name}-{theme_name}"), &image);
        }
    }
}

#[test]
#[ignore = "survey"]
fn survey_code_tree() {
    survey("code-tree", render_tree);
    survey("code-overview", render_overview);
}

#[test]
#[ignore = "survey"]
fn survey_file_viewer() {
    survey("code-file", render_file);
}

#[test]
#[ignore = "survey"]
fn survey_code_search() {
    survey("code-search", render_search);
}

#[test]
#[ignore = "survey"]
fn survey_image_compare() {
    survey("code-image", render_image);
}

#[test]
#[ignore = "survey"]
fn survey_releases() {
    survey("releases", render_releases);
}

/// A README in the patterns of real ones: a centred logo at its `width` and `height`, a
/// full-width hero, a banner in a `<picture>` per theme, a row of badges on another host, an
/// icon inside a line and an image that is not in the commit. All but the badges are read
/// from the clone; without an account the badges are cards.
const README_WITH_IMAGES: &str = r#"<p align="center">
  <img src="./assets/logo.png" width="80" height="80" alt="Widgets logo" />
</p>

<h1 align="center">Widgets</h1>

<p align="center">
  <a href="https://github.com/ada/widgets/actions"><img src="https://img.shields.io/badge/build-passing-brightgreen" alt="Build"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-yellow.svg" alt="License: MIT"></a>
  <a href="https://crates.io/crates/widgets"><img src="https://img.shields.io/crates/v/widgets.svg" alt="Crates.io"></a>
</p>

<p align="center">
  <img src="./.github/readme/hero.png" width="100%" alt="Widgets on a dashboard" />
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.png">
  <img src="docs/banner-light.png" alt="Banner">
</picture>

Each gauge draws <img src="assets/icon.png" height="16" alt="gauge"> in one line.

![A screenshot that was never committed](docs/missing.png)
"#;

/// [`project`] with [`README_WITH_IMAGES`], its images and a favicon.
fn images_project() -> TestRepo {
    let repo = project();
    repo.write("README.md", README_WITH_IMAGES);
    let png = |width, height, rgba| {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(width, height, image::Rgba(rgba))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    };
    repo.write("assets/logo.png", png(192, 192, [124, 92, 255, 255]));
    repo.write("assets/icon.png", png(32, 32, [40, 160, 120, 255]));
    repo.write(
        ".github/readme/hero.png",
        png(1200, 500, [60, 120, 200, 255]),
    );
    repo.write("docs/banner-dark.png", png(600, 80, [30, 30, 40, 255]));
    repo.write("docs/banner-light.png", png(600, 80, [230, 230, 220, 255]));
    let mut icon = Vec::new();
    image::RgbaImage::from_pixel(48, 48, image::Rgba([220, 90, 60, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut icon),
            image::ImageFormat::Ico,
        )
        .unwrap();
    repo.write("assets/favicon.ico", icon);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Images in the README"]);
    repo
}

/// The README of [`images_project`] beside the tree, no account.
fn render_readme_images(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            open(repo, "assets", None, cx);
        })
        .0
    })
}

/// The favicon of [`images_project`] in the file viewer.
fn render_favicon(theme: ThemeSetting, repo: &TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            open(repo, "assets/favicon.ico", None, cx);
        })
        .0
    })
}

/// A README's images at every size in both themes (`survey-readme-images-*`) and a
/// favicon opened from the tree (`survey-favicon-*`).
#[test]
#[ignore = "survey"]
fn survey_readme_images() {
    if !can_render() {
        return;
    }
    let repo = images_project();
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || render_readme_images(theme, &repo));
            save(
                &format!("survey-readme-images-{size_name}-{theme_name}"),
                &image,
            );
            let image = at_size(size, || render_favicon(theme, &repo));
            save(&format!("survey-favicon-{size_name}-{theme_name}"), &image);
        }
    }
}
