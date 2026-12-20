//! The GitHub screens at the window widths people use.
//!
//! - Goldens: the pull request list, a pull request and an issue at 1280 (dark) and 1920
//!   (light) wide, so a layout that only breaks on a wide or a laptop window shows in review
//!   (the centred page column, the metadata column's width, the list's right-hand columns).
//! - An ignored survey of every GitHub screen, the History commit detail and Settings at
//!   the smallest window, 1280, 1920 and 2560 wide in both themes, for design reviews:
//!   `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/widths::survey/)'`.

use lycoris_app::Screen;
use lycoris_app::pull_request_list::DetailTab;
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_store::ThemeSetting;

use super::golden::{GOLDEN_NOW, assert_golden, at_golden_now};
use super::{
    assert_inked, assert_sheet_corners, at_size, can_render, count_matching, render_app, save,
};

/// Every survey size: the minimum window, then 1280, 1920 and 2560 wide.
const SIZES: [(&str, (u16, u16)); 4] = [
    ("min", (800, 500)),
    ("1280", (1280, 800)),
    ("1920", (1920, 1080)),
    ("2560", (2560, 1440)),
];

const THEMES: [(&str, ThemeSetting); 2] =
    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)];

/// The two golden sizes: a laptop window in dark, a desktop one in light.
const GOLDEN_SIZES: [(&str, (u16, u16), ThemeSetting); 2] = [
    ("1280-dark", (1280, 800), ThemeSetting::Dark),
    ("1920-light", (1920, 1080), ThemeSetting::Light),
];

/// Renders `scene` at both golden sizes, saved and compared as `<name>-<size>-<theme>`.
fn at_two_widths(name: &str, scene: impl Fn(ThemeSetting) -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    for (suffix, size, theme) in GOLDEN_SIZES {
        let image = at_size(size, || scene(theme));
        let file = format!("{name}-{suffix}");
        save(&file, &image);
        assert_golden(&file, &image);
    }
}

#[test]
fn the_pull_request_list_at_two_widths() {
    at_two_widths("pull-requests", super::pull_request_list::render_list);
}

#[test]
fn a_pull_request_at_two_widths() {
    at_two_widths("pr-detail", |theme| {
        super::pull_request_detail::render(theme, |_, _, _| {})
    });
}

#[test]
fn an_issue_at_two_widths() {
    at_two_widths("issue-detail", super::issues::render_issue);
}

/// The colours `theme` draws with, for checks on a survey render.
fn colors(theme: ThemeSetting) -> lycoris_theme::Colors {
    match theme {
        ThemeSetting::Light => lycoris_theme::Colors::light(),
        ThemeSetting::Dark | ThemeSetting::System => lycoris_theme::Colors::dark(),
    }
}

/// Renders `scene` at every size in both themes, saved as `survey-<name>-<size>-<theme>`,
/// and checks the sheet's corners are round in each.
fn survey(name: &str, scene: impl Fn(ThemeSetting) -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || scene(theme));
            let file = format!("survey-{name}-{size_name}-{theme_name}");
            save(&file, &image);
            assert_sheet_corners(&file, &image, &colors(theme));
        }
    }
}

#[test]
#[ignore = "survey"]
fn survey_pull_request_list() {
    survey("pr-list", super::pull_request_list::render_list);
}

#[test]
#[ignore = "survey"]
fn survey_pull_request_detail() {
    survey("pr-detail", |theme| {
        super::pull_request_detail::render(theme, |_, _, _| {})
    });
}

#[test]
#[ignore = "survey"]
fn survey_pull_request_commits() {
    survey("pr-commits", |theme| {
        super::pull_request_detail::render_commits(theme, |screen, window, cx| {
            let detail = screen.read(cx).detail().cloned();
            if let Some(detail) = detail {
                detail.update(cx, |detail, cx| {
                    detail.show_tab(DetailTab::Commits, window, cx);
                });
            }
        })
    });
}

#[test]
#[ignore = "survey"]
fn survey_issues() {
    survey("issues", super::issues::render_list);
    survey("issue-detail", super::issues::render_issue);
    survey("issue-create", super::issues::render_new_issue);
}

#[test]
#[ignore = "survey"]
fn survey_actions() {
    survey("actions", super::actions::render_list);
}

// The "Run workflow" form and a run waiting for a deployment review.
#[test]
#[ignore = "survey"]
fn survey_dispatch_form() {
    survey_dialog("dispatch-form", super::actions::render_dispatch_form);
}

#[test]
#[ignore = "survey"]
fn survey_run_deployments() {
    survey("run-deployments", super::actions::render_deployments);
}

#[test]
#[ignore = "survey"]
fn survey_history() {
    let repo = super::history::fixture_at(GOLDEN_NOW);
    survey("history", |theme| {
        at_golden_now(|| {
            render_app(theme, Some(&repo), |shell, window, cx| {
                super::history::show(shell, window, cx);
            })
            .0
        })
    });
}

#[test]
#[ignore = "survey"]
fn survey_settings() {
    for page in [Page::Notifications, Page::Advanced, Page::General] {
        survey(&format!("settings-{page:?}").to_lowercase(), |theme| {
            render_app(theme, None, |shell, window, cx| {
                shell.navigate(Screen::Settings, window, cx);
                let screen = shell
                    .screen_view(Screen::Settings)
                    .and_then(|view| view.downcast::<SettingsScreen>().ok())
                    .expect("the settings screen is shown");
                screen.update(cx, |screen, cx| screen.show_page(page, window, cx));
            })
            .0
        });
    }
}

#[test]
#[ignore = "survey"]
fn survey_merge_box() {
    use super::merge_box::{MergeScene, render};
    survey("merge-box-ready", |theme| render(theme, MergeScene::Ready));
    survey("merge-box-auto-merge", |theme| {
        render(theme, MergeScene::AutoMerge)
    });
}

// The pull request Files tab.

/// #1347's Files tab (`pull_files.json`, `pull_files_viewed.json`) with README.md's diff
/// shown, over the conversation the detail renders open with.
pub(super) fn render_pull_files(theme: ThemeSetting) -> image::RgbaImage {
    render_files_tab(theme, false)
}

/// [`render_pull_files`]; with `review`, the panel that finishes the viewer's pending review
/// (`reviews_pending.json`) is open under the Review button.
fn render_files_tab(theme: ThemeSetting, review: bool) -> image::RgbaImage {
    use gpui::AppContext as _;
    use lycoris_app::pull_request_list::PullRequestsScreen;
    use lycoris_app::pull_requests::OpenPullRequest;
    use lycoris_app::{AppState, Shell};
    use lycoris_github::{Host, Secret};
    use serde_json::{Value, json};

    use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
    use crate::pull_requests::{get, repository};
    use crate::repositories::{TOKEN, viewer};

    let pull = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";
    let mut exchanges = vec![
        viewer(),
        get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    for file in [
        include_str!("../../../../lycoris-github/tests/fixtures/pull_conversation.json"),
        include_str!("../../../../lycoris-github/tests/fixtures/pull_files.json"),
        include_str!("../../../../lycoris-github/tests/fixtures/pull_files_viewed.json"),
    ] {
        // Each scope probes the pull request before its first read.
        exchanges.push(get(pull, json!({ "number": 1347, "state": "open" })));
        let scenario: Value = serde_json::from_str(file).unwrap();
        exchanges.extend(
            scenario["exchanges"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::to_string),
        );
    }
    exchanges.push(super::pull_request_detail::no_review_threads());
    if review {
        let pending: Value = serde_json::from_str(include_str!(
            "../../../../lycoris-github/tests/fixtures/reviews_pending.json"
        ))
        .unwrap();
        exchanges.push(pending["exchanges"][0].to_string());
    }
    let repo = widgets();
    at_golden_now(|| {
        super::render_app_with(
            theme,
            Some(&repo),
            &exchanges,
            move |_, window, cx: &mut gpui::Context<'_, Shell>| {
                let session = AppState::global(cx).session.clone();
                let task = session.update(cx, |session, cx| {
                    session.sign_in_with_token(
                        Host::new("github.com").unwrap(),
                        Secret::new(TOKEN.to_owned()),
                        cx,
                    )
                });
                let handle = window.window_handle();
                cx.spawn(async move |_, cx| {
                    task.await.unwrap();
                    cx.update_window(handle, |_, window, cx| {
                        window.dispatch_action(
                            Box::new(OpenPullRequest {
                                repo: lycoris_git::RemoteRepo {
                                    host: "github.com".to_owned(),
                                    owner: "octocat".to_owned(),
                                    name: "Hello-World".to_owned(),
                                },
                                number: 1347,
                            }),
                            cx,
                        );
                        let Some(shell) = AppState::global(cx).shell() else {
                            return;
                        };
                        let shown = std::cell::Cell::new(false);
                        cx.observe(&shell, move |shell, cx| {
                            let detail = shell
                                .read(cx)
                                .screen_view(Screen::PullRequests)
                                .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
                                .and_then(|screen| screen.read(cx).detail().cloned());
                            let Some(detail) = detail.filter(|_| !shown.replace(true)) else {
                                return;
                            };
                            handle
                                .update(cx, |_, window, cx| {
                                    detail.update(cx, |detail, cx| {
                                        detail.show_tab(DetailTab::Files, window, cx);
                                        if review {
                                            detail.toggle_review_panel(window, cx);
                                        }
                                    });
                                })
                                .ok();
                            // README.md once the listing is in.
                            let files = detail.read(cx).files().clone();
                            cx.observe(&files, |files, cx| {
                                let listed = files
                                    .read(cx)
                                    .entries()
                                    .iter()
                                    .any(|entry| entry.path == "README.md");
                                if listed && files.read(cx).selected() != Some("README.md") {
                                    files.update(cx, |files, cx| files.select("README.md", cx));
                                }
                            })
                            .detach();
                        })
                        .detach();
                    })
                    .unwrap();
                })
                .detach();
            },
        )
        .0
    })
}

fn check_pull_files(name: &str, theme: ThemeSetting, image: &image::RgbaImage) {
    let c = colors(theme);
    assert_sheet_corners(name, image, &c);
    assert_inked(
        name,
        "pull request file tree",
        image,
        230..500,
        120..740,
        c.text_primary,
        c.bg_panel,
        150,
    );
    let diff_rows = count_matching(image, 500..1250, 120..740, c.diff_add_bg)
        + count_matching(image, 500..1250, 120..740, c.diff_del_bg);
    assert!(
        diff_rows >= 2_000,
        "{name}: expected diff add/del lines in right pane, found {diff_rows} px"
    );
}

#[test]
fn the_files_tab_dark() {
    if !can_render() {
        return;
    }
    let image = render_pull_files(ThemeSetting::Dark);
    save("pr-files-dark", &image);
    check_pull_files("pr-files-dark", ThemeSetting::Dark, &image);
}

#[test]
fn the_files_tab_light() {
    if !can_render() {
        return;
    }
    let image = render_pull_files(ThemeSetting::Light);
    save("pr-files-light", &image);
    check_pull_files("pr-files-light", ThemeSetting::Light, &image);
}

#[test]
#[ignore = "survey"]
fn survey_pull_files() {
    survey("pr-files", render_pull_files);
}

// The panel that finishes a review (its summary is a kept draft), over the Files tab.
#[test]
#[ignore = "survey"]
fn survey_review_submit() {
    survey("pr-review-submit", |theme| render_files_tab(theme, true));
}

// Review threads in the conversation timeline.
#[test]
#[ignore = "survey"]
fn survey_review_threads() {
    survey(
        "pr-threads",
        super::pull_request_detail::render_with_threads,
    );
}

// The conflict editor.

/// A merge of `feature` into `main` stopped on two conflicts in `src/parser.rs`.
const PARSER_CONFLICT: &str = r#"printf src/parser.rs pub fn parse(input: &str) -> Vec<Token> {\n    let mut tokens = Vec::new();\n    for word in input.split_whitespace() {\n        tokens.push(Token::Word(word.to_owned()));\n    }\n    tokens\n}\n\npub fn describe(token: &Token) -> String {\n    format!("{token:?}")\n}\n\nfn helper() {}\n\nfn other() {}\n\nfn last() -> usize {\n    0\n}\n
commit Initial commit
branch feature
switch feature
printf src/parser.rs pub fn parse(input: &str) -> Vec<Token> {\n    let mut tokens = Vec::new();\n    for word in input.split(',') {\n        tokens.push(Token::Quoted(word.trim().to_owned()));\n    }\n    tokens\n}\n\npub fn describe(token: &Token) -> String {\n    format!("{token:?}")\n}\n\nfn helper() {}\n\nfn other() {}\n\nfn last() -> usize {\n    1\n}\n
commit Parse quoted strings
switch main
printf src/parser.rs pub fn parse(input: &str) -> Vec<Token> {\n    let mut tokens = Vec::new();\n    if input.is_empty() {\n        return tokens;\n    }\n    tokens\n}\n\npub fn describe(token: &Token) -> String {\n    format!("{token:?}")\n}\n\nfn helper() {}\n\nfn other() {}\n\nfn last() -> usize {\n    2\n}\n
commit Handle empty input
git! merge --no-edit feature"#;

#[test]
#[ignore = "survey"]
fn survey_conflict_editor() {
    if !can_render() {
        return;
    }
    let repo = lycoris_testkit::TestRepo::script(PARSER_CONFLICT);
    // Saved without `survey`'s corner check: the editor is a dialog over the sheet's edges.
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || {
                render_app(theme, Some(&repo), |_, _, cx| {
                    lycoris_app::conflicts::ConflictEditor::open("src/parser.rs", cx);
                })
                .0
            });
            save(
                &format!("survey-conflict-editor-{size_name}-{theme_name}"),
                &image,
            );
        }
    }
}

// THEMES: the colour themes of Settings → Appearance.

/// Renders `scene` with `id` as the theme of its appearance, picked through the settings
/// model the way a click on its card does, and checks every colour drawn is that theme's.
fn in_theme(
    id: lycoris_theme::ThemeId,
    scene: impl FnOnce(
        &mut lycoris_app::Shell,
        &mut gpui::Window,
        &mut gpui::Context<'_, lycoris_app::Shell>,
    ),
    repo: Option<&lycoris_testkit::TestRepo>,
) -> image::RgbaImage {
    let theme = match id.appearance() {
        lycoris_theme::Appearance::Dark => ThemeSetting::Dark,
        lycoris_theme::Appearance::Light => ThemeSetting::Light,
    };
    let (image, colors) = at_golden_now(|| {
        render_app(theme, repo, move |shell, window, cx| {
            let settings = lycoris_app::AppState::global(cx).settings.clone();
            settings.update(cx, |settings, cx| {
                settings.update(
                    |settings| {
                        let slot = match id.appearance() {
                            lycoris_theme::Appearance::Dark => &mut settings.appearance.dark_theme,
                            lycoris_theme::Appearance::Light => {
                                &mut settings.appearance.light_theme
                            }
                        };
                        id.key().clone_into(slot);
                    },
                    cx,
                );
            });
            scene(shell, window, cx);
        })
    });
    assert_eq!(&colors, id.colors(), "{} is applied", id.name());
    image
}

/// The file name part for `id`: its key, with its appearance where the key does not say it
/// (`one-dark`, `light-owl`, `lycoris-dark`, `rose-pine-dawn-light`).
fn theme_file(id: lycoris_theme::ThemeId) -> String {
    let appearance = match id.appearance() {
        lycoris_theme::Appearance::Dark => "dark",
        lycoris_theme::Appearance::Light => "light",
    };
    if id.key().contains(appearance) {
        id.key().to_owned()
    } else {
        format!("{}-{appearance}", id.key())
    }
}

/// Every colour theme draws the Changes screen with `fetch.rs`'s diff open and a line
/// selected, saved as `theme-<theme>-changes`: the sheet on its desk with round corners, in
/// that theme's colours.
#[test]
fn every_colour_theme_draws_changes_with_a_diff() {
    use super::changes::{Then, fixture, open_fetch_and_type};
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    for id in lycoris_theme::ThemeId::ALL {
        let image = in_theme(
            id,
            |shell, window, cx| open_fetch_and_type(shell, Then::Stay, window, cx),
            Some(&repo),
        );
        let file = format!("theme-{}-changes", theme_file(id));
        save(&file, &image);
        assert_sheet_corners(&file, &image, id.colors());
    }
}

/// An ignored survey of every colour theme on a pull request's conversation and on Changes
/// at the smallest window, saved as `survey-theme-<theme>-<scene>`:
/// `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/widths::survey_themes/)'`.
#[test]
#[ignore = "survey"]
fn survey_themes() {
    use super::changes::{Then, fixture, open_fetch_and_type};
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    for id in lycoris_theme::ThemeId::ALL {
        let theme = match id.appearance() {
            lycoris_theme::Appearance::Dark => ThemeSetting::Dark,
            lycoris_theme::Appearance::Light => ThemeSetting::Light,
        };
        let detail = super::pull_request_detail::render(theme, move |_, _, cx| {
            let settings = lycoris_app::AppState::global(cx).settings.clone();
            settings.update(cx, |settings, cx| {
                settings.update(
                    |settings| match id.appearance() {
                        lycoris_theme::Appearance::Dark => {
                            id.key().clone_into(&mut settings.appearance.dark_theme);
                        }
                        lycoris_theme::Appearance::Light => {
                            id.key().clone_into(&mut settings.appearance.light_theme);
                        }
                    },
                    cx,
                );
            });
        });
        save(
            &format!("survey-theme-{}-pr-detail", theme_file(id)),
            &detail,
        );
        let small = at_size(SIZES[0].1, || {
            in_theme(
                id,
                |shell, window, cx| open_fetch_and_type(shell, Then::Stay, window, cx),
                Some(&repo),
            )
        });
        save(
            &format!("survey-theme-{}-changes-min", theme_file(id)),
            &small,
        );
    }
    // The pickers themselves, with Dracula and Solarized Light chosen, tall enough to show
    // the whole Appearance page and at the smallest window.
    let picker_sizes = [("full", (1440, 1400)), SIZES[0]];
    for ((size_name, size), (theme_name, theme)) in picker_sizes
        .into_iter()
        .flat_map(|size| THEMES.into_iter().map(move |theme| (size, theme)))
    {
        let image = at_size(size, || {
            render_app(theme, None, |shell, window, cx| {
                let settings = lycoris_app::AppState::global(cx).settings.clone();
                settings.update(cx, |settings, cx| {
                    settings.update(
                        |settings| {
                            "dracula".clone_into(&mut settings.appearance.dark_theme);
                            "solarized-light".clone_into(&mut settings.appearance.light_theme);
                        },
                        cx,
                    );
                });
                shell.navigate(Screen::Settings, window, cx);
                let screen = shell
                    .screen_view(Screen::Settings)
                    .and_then(|view| view.downcast::<SettingsScreen>().ok())
                    .expect("the settings screen is shown");
                screen.update(cx, |screen, cx| {
                    screen.show_page(Page::Appearance, window, cx);
                });
            })
            .0
        });
        save(
            &format!("survey-theme-picker-{size_name}-{theme_name}"),
            &image,
        );
    }
}

// The sidebar's account menu, open over a pull request (`Ctrl+Alt+U`).

/// A pull request with the account menu open.
fn render_account_menu(theme: ThemeSetting) -> image::RgbaImage {
    super::pull_request_detail::render(theme, |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::accounts::ToggleAccountMenu), cx);
    })
}

#[test]
fn the_account_menu_in_both_themes() {
    if !can_render() {
        return;
    }
    for (theme_name, theme) in THEMES {
        let name = format!("account-popover-{theme_name}");
        let image = render_account_menu(theme);
        save(&name, &image);
        let c = colors(theme);
        assert_sheet_corners(&name, &image, &c);
        let popover_px = count_matching(&image, 0..420, 300..780, c.bg_raised);
        assert!(
            popover_px >= 5_000,
            "{name}: expected raised account menu popover over sidebar, found {popover_px} px"
        );
        assert_inked(
            &name,
            "account menu items",
            &image,
            0..420,
            300..780,
            c.text_primary,
            c.bg_raised,
            120,
        );
    }
}

#[test]
#[ignore = "survey"]
fn survey_account_popover() {
    survey("account-popover", render_account_menu);
}

// Binary files in a diff, from History's diff pane.

#[test]
#[ignore = "survey"]
fn survey_image_diff() {
    for scene in super::image_diff::Scene::ALL {
        survey(&format!("image-diff-{}", scene.name()), |theme| {
            super::image_diff::render_scene(scene, theme).0
        });
    }
}

// The user's arrangement. The repository switcher with a pinned repository and an
// alias; the Branches screen with a pinned branch and the order by date.

/// Repositories in folders with readable names under one temporary directory, the first on
/// GitHub as `ada/<name>`.
fn readable_repositories(names: &[&str]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let env = lycoris_git::GitEnv::hermetic(home.path());
    let request = lycoris_git::InitRequest {
        default_branch: "main".to_owned(),
        files: Vec::new(),
        first_commit: None,
    };
    for (index, name) in names.iter().enumerate() {
        let path = root.path().join(name);
        std::fs::create_dir(&path).unwrap();
        let repository = lycoris_git::Repository::init(&path, &request, &env).unwrap();
        if index == 0 {
            repository
                .add_remote("origin", &format!("https://github.com/ada/{name}.git"))
                .unwrap();
        }
    }
    root
}

/// The switcher open over four repositories: `notes` pinned, `website` called "Company
/// site".
fn render_switcher_pins(theme: ThemeSetting) -> image::RgbaImage {
    let names = ["analytical-engine", "notes", "website", "dotfiles"];
    let folders = readable_repositories(&names);
    let paths: Vec<_> = names.iter().map(|name| folders.path().join(name)).collect();
    let image = render_app(theme, None, move |_, window, cx| {
        let workspace = lycoris_app::AppState::global(cx).workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let mut ids = Vec::new();
            for path in paths {
                let adding = cx
                    .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.add(path, cx)))
                    .unwrap();
                ids.push(adding.await.unwrap().id);
            }
            cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.set_pinned(ids[1], true, cx).detach();
                    workspace.set_alias(ids[2], "Company site", cx).detach();
                });
                let switcher = lycoris_app::repositories::main_switcher(cx)
                    .expect("the switcher is installed");
                switcher.update(cx, |switcher, cx| switcher.toggle(window, cx));
            })
            .unwrap();
        })
        .detach();
    })
    .0;
    drop(folders);
    image
}

#[test]
#[ignore = "survey"]
fn survey_repo_switcher_pins() {
    // The popover hangs over the sheet's top-left corner, so the sheet-edge check of
    // `survey` cannot see it; every size and theme is still drawn and saved.
    if !can_render() {
        return;
    }
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || render_switcher_pins(theme));
            save(
                &format!("survey-repo-switcher-pins-{size_name}-{theme_name}"),
                &image,
            );
        }
    }
}

/// The Branches screen over a repository with four branches: `release` pinned, the rest by
/// date.
fn render_branch_pins(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one\ncommit first\nbranch archive\nwrite b.txt two\ncommit second\n\
         branch release\nwrite c.txt three\ncommit third\nbranch feature/search",
    );
    render_app(theme, Some(&repo), |shell, window, cx| {
        let workspace = lycoris_app::AppState::global(cx).workspace.clone();
        workspace.update(cx, |workspace, cx| {
            let id = workspace.active(cx).map(|model| model.read(cx).id);
            if let Some(id) = id {
                workspace
                    .set_branch_pinned(id, "refs/heads/release", true, cx)
                    .detach();
                workspace
                    .set_branch_sort(id, lycoris_state::BranchSort::Date, cx)
                    .detach();
            }
        });
        shell.navigate(Screen::Branches, window, cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_branch_pins() {
    survey("branch-pins", render_branch_pins);
}

// The lists' filter bars. The pull request list filtered by a label with its
// Label menu open; the issue list filtered and ordered with its Sort menu open.

#[test]
#[ignore = "survey"]
fn survey_filters() {
    survey("filters-pulls", super::pull_request_list::filters::render);
    survey("filters-issues", super::issues::filters::render);
}

// The composer's writing aids, saved replies and upload hint; Settings → Notifications
// with the "Background" rows.

/// The pull request's composer at the end of the conversation, scrolled into view,
/// holding what the writing aids produce, after `then` acted on it.
fn render_composer(
    theme: ThemeSetting,
    with_saved_replies: bool,
    then: impl FnOnce(
        &gpui::Entity<lycoris_app::conversation::Composer>,
        &mut gpui::Window,
        &mut gpui::App,
    ) + 'static,
) -> image::RgbaImage {
    const WRITTEN: &str = "**Thanks** for the fix, _almost_ there:\n\n\
        - [x] cap `retry_after` at 15 minutes\n\
        - [ ] say so in the [status bar](https://example.com/status)\n\
        \x20\x20- only while a fetch waits\n\n\
        ```\nlet wait = retry_after.min(CAP);\n```\n";
    let mut exchanges = super::pull_request_detail::exchanges();
    if with_saved_replies {
        let replies: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../lycoris-github/tests/fixtures/saved_replies.json"
        ))
        .unwrap();
        exchanges.push(replies["exchanges"][0].to_string());
    }
    super::pull_request_detail::render_scene(theme, &exchanges, move |screen, window, cx| {
        let Some(detail) = screen.read(cx).detail().cloned() else {
            return;
        };
        let (composer, timeline) = {
            let detail = detail.read(cx);
            (detail.composer().clone(), detail.timeline().clone())
        };
        // Into view at every size: on a narrow page the metadata column is under the
        // composer, so the end of the timeline is not the composer (`reveal_composer`).
        timeline.update(cx, lycoris_app::conversation::Timeline::reveal_composer);
        composer.update(cx, |composer, cx| composer.restore(WRITTEN, cx));
        gpui::Focusable::focus_handle(composer.read(cx), cx).focus(window, cx);
        then(&composer, window, cx);
    })
}

/// What the aids write (bold, italic, a task list with a nested item, a link, a code
/// block), in the focused composer.
fn render_composer_aids(theme: ThemeSetting) -> image::RgbaImage {
    render_composer(theme, false, |_, _, _| {})
}

/// Ctrl+. over it: the saved replies, read from the fixture.
fn render_composer_replies(theme: ThemeSetting) -> image::RgbaImage {
    // Called, not dispatched: the scene is set up before the composer's first frame, so no
    // key or action can reach it yet.
    render_composer(theme, true, |composer, window, cx| {
        composer.update(cx, |composer, cx| {
            composer.on_insert_saved_reply(
                &lycoris_app::conversation::InsertSavedReply,
                window,
                cx,
            );
        });
    })
}

/// An image pasted while uploads are off (the default): the hint under the text.
fn render_composer_upload_hint(theme: ThemeSetting) -> image::RgbaImage {
    render_composer(theme, false, |composer, window, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image {
            format: gpui::ImageFormat::Png,
            bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            id: 1,
        }));
        composer.update(cx, |composer, cx| {
            composer.on_paste(&lycoris_ui::text_actions::Paste, window, cx);
        });
    })
}

/// Pixels that differ between two same-size captures.
fn differing_pixels(a: &image::RgbaImage, b: &image::RgbaImage) -> usize {
    assert_eq!(a.dimensions(), b.dimensions());
    a.pixels().zip(b.pixels()).filter(|(p, q)| p != q).count()
}

#[test]
fn the_composer_aids_and_the_background_rows_in_both_themes() {
    if !can_render() {
        return;
    }
    for (theme_name, theme) in THEMES {
        let c = colors(theme);

        // 1. Focused composer with writing aids content.
        let aids_name = format!("composer-aids-{theme_name}");
        let aids = render_composer_aids(theme);
        save(&aids_name, &aids);
        assert_sheet_corners(&aids_name, &aids, &c);
        assert_inked(
            &aids_name,
            "composer content",
            &aids,
            240..940,
            180..750,
            c.text_primary,
            c.bg_panel,
            250,
        );
        let submit_px = count_matching(&aids, 240..960, 400..760, c.primary_bg);
        assert!(
            submit_px >= 500,
            "{aids_name}: expected composer primary action button, found {submit_px} px"
        );

        // 2. Saved replies popover open over the composer.
        let replies_name = format!("composer-replies-{theme_name}");
        let replies = render_composer_replies(theme);
        save(&replies_name, &replies);
        assert_sheet_corners(&replies_name, &replies, &c);
        let popover_px = count_matching(&replies, 240..960, 100..760, c.bg_raised);
        assert!(
            popover_px >= 2_000,
            "{replies_name}: expected saved-replies raised popover, found {popover_px} px"
        );
        let replies_diff = differing_pixels(&aids, &replies);
        assert!(
            replies_diff >= 2_000,
            "{replies_name}: saved-replies popover barely changed the composer ({replies_diff} px)"
        );

        // 3. Pasting an image with uploads off renders the hint under the composer.
        let hint_name = format!("composer-upload-hint-{theme_name}");
        let hint = render_composer_upload_hint(theme);
        save(&hint_name, &hint);
        assert_sheet_corners(&hint_name, &hint, &c);
        let hint_diff = differing_pixels(&aids, &hint);
        assert!(
            hint_diff >= 200,
            "{hint_name}: expected upload-disabled hint to change the rendered composer ({hint_diff} px)"
        );

        // 4. Settings -> Notifications with background toggles off.
        let bg_off_name = format!("settings-background-{theme_name}");
        let bg_off = render_background(theme, false, false);
        save(&bg_off_name, &bg_off);
        assert_sheet_corners(&bg_off_name, &bg_off, &c);
        assert_inked(
            &bg_off_name,
            "background settings rows",
            &bg_off,
            420..1240,
            80..750,
            c.text_primary,
            c.bg_panel,
            250,
        );

        // 5. Settings -> Notifications with background toggles on.
        let bg_on_name = format!("settings-background-on-{theme_name}");
        let bg_on = render_background(theme, true, true);
        save(&bg_on_name, &bg_on);
        assert_sheet_corners(&bg_on_name, &bg_on, &c);
        let toggle_px = count_matching(&bg_on, 420..1240, 80..750, c.primary_bg);
        assert!(
            toggle_px >= 200,
            "{bg_on_name}: expected active background switches in primary accent, found {toggle_px} px"
        );
        let toggle_diff = differing_pixels(&bg_off, &bg_on);
        assert!(
            toggle_diff >= 200,
            "{bg_on_name}: enabling background toggles barely changed settings ({toggle_diff} px)"
        );
    }
}

#[test]
#[ignore = "survey"]
fn survey_composer_aids() {
    survey("composer-aids", render_composer_aids);
    survey("composer-replies", render_composer_replies);
    survey("composer-upload-hint", render_composer_upload_hint);
}

/// Settings → Notifications with `background` set as given, scrolled to that section.
fn render_background(
    theme: ThemeSetting,
    keep_running: bool,
    start_at_login: bool,
) -> image::RgbaImage {
    render_app(theme, None, move |shell, window, cx| {
        let settings = lycoris_app::AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| {
                    settings.background.keep_running = keep_running;
                    settings.background.start_at_login = start_at_login;
                },
                cx,
            );
        });
        shell.navigate(Screen::Settings, window, cx);
        let screen = shell
            .screen_view(Screen::Settings)
            .and_then(|view| view.downcast::<SettingsScreen>().ok())
            .expect("the settings screen is shown");
        // The section is the page's last: at the smallest window it is below the fold.
        screen.update(cx, |screen, cx| {
            screen.show_page(Page::Notifications, window, cx);
            screen.scroll_to_end(cx);
        });
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_settings_background() {
    // The defaults: both off, "Start in the background at login" waiting for the first.
    survey("settings-background", |theme| {
        render_background(theme, false, false)
    });
    // Both on (the autostart entry goes to the render's temporary directory).
    survey("settings-background-on", |theme| {
        render_background(theme, true, true)
    });
}

// The blame sheet and the file and line history sheets.

/// `src/scheduler.rs` as four people left it over six commits (it began as `src/poll.rs`),
/// dated before `now` so the gutter reads "3w", "9d", "2h".
fn blamed_file(now: i64) -> lycoris_testkit::TestRepo {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    let commit = |message: &str, author: &str, ago: i64| {
        format!(
            "git add -A\ngit commit -q -m \"{message}\" --author=\"{author} <{}@example.invalid>\" --date=@{}\n",
            author.split(' ').next().unwrap_or("dev").to_lowercase(),
            now - ago
        )
    };
    let first = [
        "use std::time::Duration;",
        "",
        "/// Decides when a remote is fetched next.",
        "pub struct Scheduler {",
        "    failures: u32,",
        "    base: Duration,",
        "}",
        "",
        "impl Scheduler {",
        "    pub fn new() -> Self {",
        "        Self { failures: 0, base: Duration::from_secs(60) }",
        "    }",
        "",
        "    pub fn next_delay(&self) -> Duration {",
        "        self.base",
        "    }",
        "",
        "    pub fn record_failure(&mut self) {",
        "        self.failures += 1;",
        "    }",
        "",
        "    pub fn reset(&mut self) {",
        "        self.failures = 0;",
        "    }",
        "}",
    ];
    let write = |path: &str, lines: &[&str]| format!("write {path} {}\n", lines.join("\\n"));
    let mut lines: Vec<&str> = first.to_vec();
    let mut script = write("src/poll.rs", &lines);
    script.push_str("write README.md Fetch scheduling.\n");
    script.push_str(&commit(
        "Poll remotes on a fixed delay",
        "Mira Okafor",
        160 * DAY,
    ));

    // Back off after failures.
    lines.splice(
        14..15,
        [
            "        if self.failures == 0 {",
            "            return self.base;",
            "        }",
            "        self.base * 2u32.pow(self.failures.min(6))",
        ],
    );
    script.push_str(&write("src/poll.rs", &lines));
    script.push_str(&commit(
        "Back off after failed fetches",
        "Jonas Weber",
        75 * DAY,
    ));

    // A cap, by a third author.
    lines.splice(
        4..6,
        [
            "    failures: u32,",
            "    base: Duration,",
            "    /// The longest wait between two fetches.",
            "    cap: Duration,",
        ],
    );
    script.push_str(&write("src/poll.rs", &lines));
    script.push_str(&commit(
        "Cap the backoff at an hour",
        "Aiko Tanaka",
        22 * DAY,
    ));

    script.push_str("mv src/poll.rs src/scheduler.rs\n");
    script.push_str(&commit("Rename poll to scheduler", "Mira Okafor", 9 * DAY));

    let cap = lines
        .iter()
        .position(|line| line.contains("2u32.pow"))
        .unwrap_or(0);
    lines.splice(
        cap..=cap,
        ["        (self.base * 2u32.pow(self.failures.min(6))).min(self.cap)"],
    );
    let new = lines
        .iter()
        .position(|line| line.contains("Self { failures: 0"))
        .unwrap_or(0);
    lines.splice(
        new..=new,
        [
            "        Self {",
            "            failures: 0,",
            "            base: Duration::from_secs(60),",
            "            cap: Duration::from_secs(3600),",
            "        }",
        ],
    );
    script.push_str(&write("src/scheduler.rs", &lines));
    script.push_str(&commit(
        "Apply the cap when computing the delay",
        "Aiko Tanaka",
        3 * DAY,
    ));

    let doc = lines
        .iter()
        .position(|line| line.contains("pub fn reset"))
        .unwrap_or(0);
    lines.splice(doc..doc, ["    /// Call after a fetch that worked."]);
    script.push_str(&write("src/scheduler.rs", &lines));
    script.push_str(&commit("Document reset", "Sam Rivera", 2 * HOUR));
    lycoris_testkit::TestRepo::script(&script)
}

/// The blame sheet over `src/scheduler.rs`, the cursor on line 20.
fn render_blame(theme: ThemeSetting, repo: &lycoris_testkit::TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            lycoris_app::blame::open("src/scheduler.rs", None, Some(20), cx);
        })
        .0
    })
}

/// The file history sheet over `src/scheduler.rs`: six commits across the rename.
fn render_file_history(theme: ThemeSetting, repo: &lycoris_testkit::TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            lycoris_app::file_history::open("src/scheduler.rs", None, cx);
        })
        .0
    })
}

/// The history of lines 20 to 24 of `src/scheduler.rs` (the delay computation).
fn render_line_history(theme: ThemeSetting, repo: &lycoris_testkit::TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            lycoris_app::file_history::open_lines("src/scheduler.rs", None, 20..=24, cx);
        })
        .0
    })
}

#[test]
fn the_blame_sheet_in_both_themes() {
    if !can_render() {
        return;
    }
    let repo = blamed_file(GOLDEN_NOW);
    for (name, theme) in [
        ("blame-dark", ThemeSetting::Dark),
        ("blame-light", ThemeSetting::Light),
    ] {
        let image = render_blame(theme, &repo);
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn the_file_history_sheet_in_both_themes() {
    if !can_render() {
        return;
    }
    let repo = blamed_file(GOLDEN_NOW);
    for (name, theme) in [
        ("file-history-dark", ThemeSetting::Dark),
        ("file-history-light", ThemeSetting::Light),
    ] {
        let image = render_file_history(theme, &repo);
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn the_line_history_sheet() {
    if !can_render() {
        return;
    }
    let repo = blamed_file(GOLDEN_NOW);
    let image = render_line_history(ThemeSetting::Dark, &repo);
    save("line-history-dark", &image);
    assert_golden("line-history-dark", &image);
}

/// Saves `scene` at every survey size in both themes, without `survey`'s corner check: the
/// sheets are dialogs over the main sheet's edges.
fn survey_dialog(name: &str, scene: impl Fn(ThemeSetting) -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || scene(theme));
            save(&format!("survey-{name}-{size_name}-{theme_name}"), &image);
        }
    }
}

#[test]
#[ignore = "survey"]
fn survey_blame() {
    let repo = blamed_file(GOLDEN_NOW);
    survey_dialog("blame", |theme| render_blame(theme, &repo));
}

#[test]
#[ignore = "survey"]
fn survey_file_history() {
    let repo = blamed_file(GOLDEN_NOW);
    survey_dialog("file-history", |theme| render_file_history(theme, &repo));
    survey_dialog("line-history", |theme| render_line_history(theme, &repo));
}

/// The undo history dialog over five recorded operations (the oldest one's commit
/// reachable from the branch's upstream, so it carries the "Pushed" mark), with the third
/// row selected.
fn render_undo_history(theme: ThemeSetting) -> image::RgbaImage {
    use lycoris_app::AppState;
    use lycoris_app::undo::UndoHistoryPanel;
    use lycoris_git::{CaptureScope, CommitRequest, Discard, OpKind};
    use lycoris_state::Job;

    let repo = lycoris_testkit::TestRepo::script(
        "write src/fetch.rs one
         write notes.md draft
         commit Initial import
         write src/fetch.rs two
         add src/fetch.rs
         write notes.md scratch",
    );
    // `main` tracks a local branch the scene creates after the commit: what "pushed" means
    // without a network.
    repo.git(&["config", "branch.main.remote", "."]);
    repo.git(&["config", "branch.main.merge", "refs/heads/release"]);
    let branch = |name: &'static str| {
        Job::local("Creating a branch", move |job| {
            job.repository().create_branch(name, None)
        })
        .destructive(OpKind::BranchCreate, CaptureScope::new().with_branch(name))
    };
    render_app(theme, Some(&repo), |_, window, cx| {
        let Some(model) = AppState::global(cx).workspace.read(cx).active(cx).cloned() else {
            return;
        };
        let commit = Job::local("Committing", |job| {
            job.repository().create_commit(&CommitRequest {
                message: "Back off between fetch retries".to_owned(),
                ..CommitRequest::default()
            })
        })
        .destructive(OpKind::Commit, CaptureScope::new());
        let what = Discard::All;
        let discard = Job::local("Discarding changes", {
            let what = what.clone();
            move |job| job.repository().discard(&what)
        })
        .destructive(OpKind::Discard, CaptureScope::discard(&what));
        let delete = Job::local("Deleting retry-jitter", |job| {
            job.repository()
                .delete_branch("retry-jitter", lycoris_git::Unmerged::Delete)
        })
        .destructive(
            OpKind::BranchDelete,
            CaptureScope::new().with_branch("retry-jitter"),
        );
        let last = model.update(cx, |model, cx| {
            model.enqueue(commit, cx).detach();
            model.enqueue(branch("release"), cx).detach();
            model.enqueue(branch("retry-jitter"), cx).detach();
            model.enqueue(discard, cx).detach();
            model.enqueue(delete, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let _ = last.await;
            let _ = cx.update(|window, cx| {
                UndoHistoryPanel::open(&model, window, cx);
                let panel = AppState::global(cx)
                    .shell()
                    .and_then(|shell| shell.read(cx).dialog().cloned())
                    .and_then(|view| view.downcast::<UndoHistoryPanel>().ok());
                if let Some(panel) = panel {
                    panel.update(cx, |panel, cx| panel.select(2, cx));
                }
            });
        })
        .detach();
    })
    .0
}

/// The merge picker in its squash form, a two-commit branch selected and previewed.
fn render_squash_merge(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one
         commit first
         branch retry-jitter
         switch retry-jitter
         write f.txt f1
         commit Add jitter to the retry delay
         write g.txt g1
         commit Cap the delay at five minutes
         switch main
         write m.txt m
         commit main work",
    );
    render_app(theme, Some(&repo), |_, window, cx| {
        window.dispatch_action(
            Box::new(lycoris_app::operations::SquashMerge {
                branch: Some("retry-jitter".to_owned()),
            }),
            cx,
        );
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_undo_panel() {
    survey_dialog("undo-history", render_undo_history);
}

#[test]
#[ignore = "survey"]
fn survey_squash_merge() {
    survey_dialog("squash-merge", render_squash_merge);
}

/// "Clean up branches…" over three merged branches and one whose work `main` lacks.
fn render_branch_cleanup(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one
         commit first
         branch retry-jitter
         branch fix-typo-in-the-readme
         branch old-experiment
         write m.txt m
         commit main work",
    );
    render_app(theme, Some(&repo), |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::branches::CleanUp), cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_branch_cleanup() {
    survey_dialog("branch-cleanup", render_branch_cleanup);
}

/// "Push to…" for the current branch with two remotes to choose from, showing the
/// exact command before it runs.
fn render_push_to(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one
         commit first
         switch -c retry-jitter
         write f.txt f1
         commit Add jitter to the retry delay",
    );
    repo.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/widgets.git",
    ]);
    repo.git(&[
        "remote",
        "add",
        "backup",
        "https://git.example.com/ada/widgets.git",
    ]);
    render_app(theme, Some(&repo), |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::sync::PushTo), cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_push_to() {
    survey_dialog("push-to", render_push_to);
}

// A History search with its footer (survey only), and the comparison
// sheet.

/// History over its golden fixture with the search "fetch" typed: the matching rows and the
/// footer while the scan runs (the test clock stands still).
fn render_history_search(
    theme: ThemeSetting,
    repo: &lycoris_testkit::TestRepo,
) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |shell, window, cx| {
            let history = super::history::show(shell, window, cx);
            history.update(cx, |history, cx| history.search("fetch", cx));
        })
        .0
    })
}

/// The comparison of the fixture's `fetch-scheduler` (checked out) with `main`: two ahead,
/// on the "Ahead" tab with the first commit's detail.
fn render_compare(theme: ThemeSetting, repo: &lycoris_testkit::TestRepo) -> image::RgbaImage {
    at_golden_now(|| {
        render_app(theme, Some(repo), |_, _, cx| {
            lycoris_app::compare::compare_with("main", cx);
        })
        .0
    })
}

/// One theme only: the goldens are over their byte budget, and the light theme of the sheet's
/// parts is covered by History's and the detail's goldens.
#[test]
fn the_compare_sheet() {
    if !can_render() {
        return;
    }
    let repo = super::history::fixture_at(GOLDEN_NOW);
    let image = render_compare(ThemeSetting::Dark, &repo);
    save("compare-dark", &image);
    assert_golden("compare-dark", &image);
}

#[test]
#[ignore = "survey"]
fn survey_history_search() {
    let repo = super::history::fixture_at(GOLDEN_NOW);
    survey("history-search", |theme| {
        render_history_search(theme, &repo)
    });
}

#[test]
#[ignore = "survey"]
fn survey_compare() {
    let repo = super::history::fixture_at(GOLDEN_NOW);
    survey_dialog("compare", |theme| render_compare(theme, &repo));
}

// Watch dialog and "Open GitHub URL…" dialog at all four widths in both themes.

fn render_watch_menu(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    // A watch setting is an account's: ada signs in, then the dialog opens over her setting,
    // already read this run.
    let exchanges = [
        crate::repositories::viewer(),
        crate::repositories::quiet_inbox(),
    ];
    super::render_app_with(theme, Some(&repo), &exchanges, |_, _, cx| {
        let remote = lycoris_git::RemoteRepo {
            host: "github.com".into(),
            owner: "ada".into(),
            name: "widgets".into(),
        };
        let session = lycoris_app::AppState::global(cx).session.clone();
        let signing_in = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                lycoris_github::Host::new("github.com").unwrap(),
                lycoris_github::Secret::new(crate::repositories::TOKEN.to_owned()),
                cx,
            )
        });
        cx.spawn(async move |_, cx| {
            signing_in.await.unwrap();
            cx.update(|cx| {
                lycoris_app::watch::cache_put(
                    &lycoris_store::AccountKey::new("github.com", "ada"),
                    &remote,
                    lycoris_github::RepositorySubscription {
                        id: "R_kgDOAAABmc".into(),
                        state: lycoris_github::Subscription::Subscribed,
                    },
                    cx,
                );
                lycoris_app::watch::open_for_repo(remote, cx);
            });
        })
        .detach();
    })
    .0
}

fn render_open_url(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit init\n");
    render_app(theme, Some(&repo), |_, _, cx| {
        lycoris_app::cli::open_github_url_dialog(cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_watch_menu() {
    survey_dialog("watch-menu", render_watch_menu);
}

#[test]
#[ignore = "survey"]
fn survey_open_url() {
    survey_dialog("open-url", render_open_url);
}

// Issue types and pinned issues, the sidebar's extras, and a
// comment's edit history.

#[test]
#[ignore = "survey"]
fn survey_issue_extras() {
    survey("issue-extras-list", super::issues::render_list_extras);
    survey("issue-extras-detail", super::issues::render_issue_extras);
}

#[test]
#[ignore = "survey"]
fn survey_edit_history() {
    survey("edit-history", super::issues::render_edit_history);
}

// The worktree switcher, the repository settings sheet and the folder scan at all
// four widths in both themes.

fn render_worktree_switcher(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one
         commit first
         branch other
         branch topic
         git worktree add ../wt-other other
         git worktree add ../wt-topic topic",
    );
    render_app(theme, Some(&repo), |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::worktrees::Switch), cx);
    })
    .0
}

fn render_repository_settings(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    for (name, url) in [
        ("origin", "https://github.com/ada/widgets.git"),
        ("backup", "https://git.example.com/ada/widgets.git"),
    ] {
        repo.git(&["remote", "add", name, url]);
    }
    render_app(theme, Some(&repo), |_, window, cx| {
        window.dispatch_action(Box::new(lycoris_app::repositories::Settings), cx);
    })
    .0
}

fn render_scan_folder(theme: ThemeSetting) -> image::RgbaImage {
    let folder = tempfile::tempdir().unwrap();
    for name in ["api", "web", "tools/release", "tools/lint", "notes"] {
        std::fs::create_dir_all(folder.path().join(name).join(".git")).unwrap();
    }
    let root = folder.path().to_owned();
    render_app(theme, None, move |_, _, cx| {
        lycoris_app::repositories::scan::open(root, cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_worktree_switcher() {
    survey_dialog("worktree-switcher", render_worktree_switcher);
}

#[test]
#[ignore = "survey"]
fn survey_repository_settings() {
    survey_dialog("repository-settings", render_repository_settings);
}

#[test]
#[ignore = "survey"]
fn survey_scan_folder() {
    survey_dialog("scan-folder", render_scan_folder);
}

// The note above the commit box (a staged file over GitHub's 100 MB limit) and
// the Apply patch preview of a two-commit mailbox.

fn render_commit_notes(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one\ncommit init\ngit remote add origin https://github.com/ada/widgets.git\n",
    );
    let file = std::fs::File::create(repo.path().join("recording.wav")).unwrap();
    // Sparse: 101 MiB on paper, a few blocks on disk.
    file.set_len(101 * 1024 * 1024).unwrap();
    drop(file);
    repo.git(&["add", "recording.wav"]);
    render_app(theme, Some(&repo), |_, _, _| {}).0
}

fn render_apply_patch(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt one\ncommit init\nwrite a.txt two\nwrite b.txt bee\ncommit Spin the widget faster\nwrite c.txt sea\ncommit Add the sea file\n",
    );
    let patch = repo.git(&["format-patch", "--stdout", "HEAD~2"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("widget-speed.patch");
    std::fs::write(&path, patch).unwrap();
    render_app(theme, Some(&repo), move |_, _, cx| {
        lycoris_app::preview_patch_file(path, cx);
    })
    .0
}

#[test]
#[ignore = "survey"]
fn survey_commit_notes() {
    survey_dialog("commit-notes", render_commit_notes);
}

#[test]
#[ignore = "survey"]
fn survey_apply_patch() {
    survey_dialog("apply-patch", render_apply_patch);
}
