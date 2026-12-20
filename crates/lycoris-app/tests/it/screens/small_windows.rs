//! Every screen at the smallest window (800 × 500) and the widths between it and a laptop
//! (900, 1024, 1100), in both themes: the sizes where sidebars squeeze content, header rows
//! wrap and tab bars overflow.
//!
//! An ignored survey for design reviews, saved as `small-<scene>-<width>-<theme>.png`:
//! `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/small_windows::/)'`.
//! The layout rules it reviews are asserted without a GPU in `ui_layout.rs`.

use lycoris_app::actions_screen::OpenRun;
use lycoris_app::pull_request_list::DetailTab;
use lycoris_app::settings_screen::{Page, SettingsScreen};
use lycoris_app::{AppState, Screen};
use lycoris_git::RemoteRepo;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::golden::{GOLDEN_NOW, at_golden_now};
use super::{at_size, can_render, render_app, render_app_with, save};

/// The smallest window, then the widths between it and a laptop window.
const SIZES: [(&str, (u16, u16)); 4] = [
    ("800", (800, 500)),
    ("900", (900, 600)),
    ("1024", (1024, 700)),
    ("1100", (1100, 720)),
];

const THEMES: [(&str, ThemeSetting); 2] =
    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)];

/// Renders `scene` at every size in both themes, saved as `small-<name>-<width>-<theme>`.
fn survey(name: &str, scene: impl Fn(ThemeSetting) -> image::RgbaImage) {
    if !can_render() {
        return;
    }
    for (size_name, size) in SIZES {
        for (theme_name, theme) in THEMES {
            let image = at_size(size, || scene(theme));
            save(&format!("small-{name}-{size_name}-{theme_name}"), &image);
        }
    }
}

#[test]
#[ignore = "survey"]
fn pull_requests() {
    survey("pr-list", super::pull_request_list::render_list);
    survey("pr-detail", |theme| {
        super::pull_request_detail::render(theme, |_, _, _| {})
    });
    survey("pr-commits", |theme| {
        super::pull_request_detail::render_commits(theme, |screen, window, cx| {
            if let Some(detail) = screen.read(cx).detail().cloned() {
                detail.update(cx, |detail, cx| {
                    detail.show_tab(DetailTab::Commits, window, cx);
                });
            }
        })
    });
    survey("pr-checks", |theme| {
        super::pull_request_detail::render(theme, |screen, window, cx| {
            if let Some(detail) = screen.read(cx).detail().cloned() {
                detail.update(cx, |detail, cx| {
                    detail.show_tab(DetailTab::Checks, window, cx);
                });
            }
        })
    });
    survey("pr-files", super::widths::render_pull_files);
    survey(
        "pr-threads",
        super::pull_request_detail::render_with_threads,
    );
    survey("merge-box", |theme| {
        super::merge_box::render(theme, super::merge_box::MergeScene::Ready)
    });
}

#[test]
#[ignore = "survey"]
fn create_pull_request() {
    let (repo, _bare) = crate::pull_requests::fixture(false);
    survey("create-pr", |theme| {
        render_app_with(
            theme,
            Some(&repo),
            &super::pull_requests::create_exchanges(),
            |_, window, cx| {
                super::pull_requests::sign_in_then(
                    cx,
                    window,
                    super::pull_requests::dispatch(vec![Box::new(
                        lycoris_app::pull_requests::Create,
                    )]),
                );
            },
        )
        .0
    });
}

#[test]
#[ignore = "survey"]
fn issues() {
    survey("issues", super::issues::render_list);
    survey("issue-detail", super::issues::render_issue);
    survey("issue-create", super::issues::render_new_issue);
}

#[test]
#[ignore = "survey"]
fn actions() {
    survey("actions", super::actions::render_list);
    survey("run-detail", |theme| {
        let repo = crate::issues::widgets();
        let runs = vec![crate::actions::run(32, 5, "in_progress", None)];
        let mut exchanges = vec![
            crate::repositories::viewer(),
            crate::actions::runs_on_main(&runs),
            crate::actions::runs_on_main(&runs),
            crate::actions::workflows(),
        ];
        exchanges.extend(crate::actions::running_run("in_progress", None));
        exchanges.push(crate::actions::step_log());
        at_golden_now(|| {
            render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
                super::actions::sign_in_then(cx, window, |window, cx| {
                    let repo = RemoteRepo {
                        host: "github.com".to_owned(),
                        owner: "ada".to_owned(),
                        name: "widgets".to_owned(),
                    };
                    window.dispatch_action(
                        Box::new(OpenRun {
                            repo,
                            run_id: 32,
                            job_id: Some(50),
                        }),
                        cx,
                    );
                });
            })
            .0
        })
    });
}

#[test]
#[ignore = "survey"]
fn inbox() {
    survey("inbox", |theme| {
        at_golden_now(|| {
            render_app_with(
                theme,
                None,
                &super::inbox::inbox_exchanges(),
                |_, window, cx| {
                    super::inbox::sign_in_to_inbox(cx, window, |_, _, _| {});
                },
            )
            .0
        })
    });
}

#[test]
#[ignore = "survey"]
fn local_screens() {
    let history = super::history::fixture_at(GOLDEN_NOW);
    survey("history", |theme| {
        at_golden_now(|| {
            render_app(theme, Some(&history), |shell, window, cx| {
                super::history::show(shell, window, cx);
            })
            .0
        })
    });
    let (changes, _origin) = super::changes::fixture(true);
    survey("changes", |theme| {
        at_golden_now(|| {
            render_app(theme, Some(&changes), |shell, window, cx| {
                shell.navigate(Screen::Changes, window, cx);
            })
            .0
        })
    });
    let stashes = TestRepo::script(super::stashes::STASHES);
    survey("stashes", |theme| {
        at_golden_now(|| {
            render_app(theme, Some(&stashes), |shell, window, cx| {
                shell.navigate(Screen::Stashes, window, cx);
            })
            .0
        })
    });
    let (_origin, branches) = super::branches::project();
    survey("branches", |theme| {
        at_golden_now(|| {
            render_app(theme, Some(&branches), |shell, window, cx| {
                shell.navigate(Screen::Branches, window, cx);
            })
            .0
        })
    });
}

#[test]
#[ignore = "survey"]
fn settings() {
    for page in Page::ALL {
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
    survey("sign-in", |theme| {
        render_app(theme, None, |shell, window, cx| {
            shell.navigate(Screen::Settings, window, cx);
            let _ = AppState::global(cx);
            window.dispatch_action(Box::new(lycoris_app::accounts::SignIn), cx);
        })
        .0
    });
}
