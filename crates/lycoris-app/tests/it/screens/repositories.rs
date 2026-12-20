//! Renders of the repository flows: the first-run screen,
//! the repository switcher, the clone, create and publish dialogs, and a repository whose
//! folder is gone.

use gpui::{App, AppContext as _, Context, Entity, Focusable, Render, Window};
use lycoris_app::repositories::{CloneDialog, CreateDialog, PublishDialog, main_switcher};
use lycoris_app::{AppState, Shell};
use lycoris_git::{GitEnv, InitRequest, Repository};
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;
use tempfile::TempDir;

use super::{
    HEIGHT, WIDTH, assert_band, assert_color, can_render, render_app, render_app_with, save,
};
use crate::repositories::{TOKEN, identity, no_organisations, viewer};

#[test]
fn first_run_in_both_themes() {
    if !can_render() {
        return;
    }
    for (name, theme) in [
        ("firstrun-dark", ThemeSetting::Dark),
        ("firstrun-light", ThemeSetting::Light),
    ] {
        // The repository only lends its fixture home, with a commit identity in it; it is
        // removed again so the list is empty and the first-run screen shows.
        let repo = TestRepo::script("write a.txt one\ncommit first");
        identity(repo.home());
        let (image, colors) = render_app(theme, Some(&repo), |_, _, cx| {
            let workspace = AppState::global(cx).workspace.clone();
            workspace.update(cx, |workspace, cx| {
                let ids: Vec<_> = workspace
                    .repositories()
                    .iter()
                    .map(|model| model.read(cx).id)
                    .collect();
                for id in ids {
                    workspace.remove(id, cx).detach();
                }
            });
        });
        save(name, &image);
        // The column starts 72 px into the sheet; its step rows sit on the sheet's surface,
        // and the title bar holds "Add repository" where the switcher would be.
        assert_color(
            name,
            "sheet",
            &image,
            (WIDTH - 200, HEIGHT / 2),
            colors.bg_panel,
        );
        assert_color(name, "title bar", &image, (180, 6), colors.bg_app);
    }
}

#[test]
fn switcher_dark() {
    if !can_render() {
        return;
    }
    let folders = named_repositories();
    let paths: Vec<_> = ["analytical-engine", "notes", "website"]
        .iter()
        .map(|name| folders.path().join(name))
        .collect();
    let (image, colors) = render_app(ThemeSetting::Dark, None, move |_, window, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            // One after the other, so the list order and the active repository (the last
            // one added, `website`) do not depend on which open finishes first.
            for path in paths {
                let adding = cx
                    .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.add(path, cx)))
                    .unwrap();
                adding.await.unwrap();
            }
            cx.update(|window, cx| {
                let switcher = main_switcher(cx).expect("the switcher is installed");
                switcher.update(cx, |switcher, cx| switcher.toggle(window, cx));
            })
            .unwrap();
        })
        .detach();
    });
    save("switcher-dark", &image);

    // A column through the popover's list, right of every label and above its footer
    // (popover 360 wide from x 8; list rows from y 80): the raised surface, except for one
    // band, the highlighted row. Wherever the rows land, there is exactly one highlight.
    let column = 82..218;
    let (top, bottom) = assert_band(
        "switcher-dark",
        "highlighted row",
        &image,
        300,
        column.clone(),
        colors.accent_subtle_raised,
        20..=32,
    );
    // Everything else in the column, past a pixel of anti-aliasing at the band's edges, is
    // the popover's raised surface.
    for y in column {
        if (top.saturating_sub(1)..=bottom + 1).contains(&y) {
            continue;
        }
        assert_color(
            "switcher-dark",
            "popover",
            &image,
            (300, y),
            colors.bg_raised,
        );
    }
}

fn no_notifications() -> String {
    crate::pull_requests::get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        serde_json::json!([]),
    )
}

#[test]
fn clone_light() {
    if !can_render() {
        return;
    }
    let repos = [
        (
            "analytical-engine",
            "Notes on the engine",
            true,
            "2026-11-30T10:00:00Z",
        ),
        (
            "bernoulli",
            "The first published program",
            false,
            "2026-11-12T10:00:00Z",
        ),
        ("difference-engine", "", true, "2026-10-02T10:00:00Z"),
        (
            "notes",
            "Translations and notes",
            false,
            "2026-08-21T10:00:00Z",
        ),
    ]
    .iter()
    .map(|(name, description, private, pushed)| {
        format!(
            r#"{{ "name": "{name}", "owner": {{ "login": "ada" }}, "description": "{description}",
                  "private": {private}, "fork": false, "pushed_at": "{pushed}",
                  "clone_url": "https://github.com/ada/{name}.git",
                  "ssh_url": "git@github.com:ada/{name}.git" }}"#
        )
    })
    .collect::<Vec<_>>()
    .join(",");
    let list = format!(
        r#"{{ "request": {{ "method": "GET",
                          "url": "https://api.github.com/user/repos?per_page=100&sort=pushed" }},
              "response": {{ "status": 200, "body": [{repos}] }} }}"#
    );
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (image, colors) = render_app_with(
        ThemeSetting::Light,
        Some(&repo),
        &[viewer(), no_notifications(), list],
        |_, window, cx| {
            signed_in(window, cx, |shell, window, cx| {
                let dialog = cx.new(|cx| CloneDialog::new(None, window, cx));
                show(&dialog, &shell, window, cx);
            });
        },
    );
    save("clone-light", &image);
    assert_color(
        "clone-light",
        "dialog",
        &image,
        (WIDTH / 2, HEIGHT / 2),
        colors.bg_raised,
    );
}

/// The clone dialog asking whether to fork a repository the account can read but not push
/// to: the question, the remotes the clone will have, and the three answers.
#[test]
fn clone_fork_question_in_both_themes() {
    if !can_render() {
        return;
    }
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../lycoris-github/tests/fixtures/forks_clone_offer.json"
    ))
    .unwrap();
    let read = fixture["exchanges"][0].to_string();
    let list = r#"{ "request": { "method": "GET",
                                 "url": "https://api.github.com/user/repos?per_page=100&sort=pushed" },
                    "response": { "status": 200, "body": [] } }"#
        .to_owned();
    for (name, theme) in [
        ("clone-fork-dark", ThemeSetting::Dark),
        ("clone-fork-light", ThemeSetting::Light),
    ] {
        let repo = TestRepo::script("write a.txt one\ncommit first");
        let (image, colors) = render_app_with(
            theme,
            Some(&repo),
            &[viewer(), no_notifications(), list.clone(), read.clone()],
            |_, window, cx| {
                signed_in(window, cx, |shell, window, cx| {
                    let dialog =
                        cx.new(|cx| CloneDialog::new(Some("octocat/Hello-World"), window, cx));
                    show(&dialog, &shell, window, cx);
                    dialog.update(cx, CloneDialog::clone_repository);
                });
            },
        );
        save(name, &image);
        // The question's sheet is far shorter than the form's: its padding at mid-height is
        // the raised surface, and where the form's first field would be the scrim shows.
        assert_color(
            name,
            "dialog",
            &image,
            (WIDTH / 2 - 270, HEIGHT / 2),
            colors.bg_raised,
        );
        let form_row = image.get_pixel(u32::from(WIDTH / 2 - 270), u32::from(HEIGHT / 2 - 180));
        let sheet = image.get_pixel(u32::from(WIDTH / 2 - 270), u32::from(HEIGHT / 2));
        assert_ne!(form_row, sheet, "{name}: the form is not showing");
    }
}

#[test]
fn create_dark() {
    if !can_render() {
        return;
    }
    let exchanges = [
        viewer(),
        no_notifications(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/gitignore/templates" },
             "response": { "status": 200, "body": ["Node", "Python", "Rust"] } }"#
            .to_owned(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/licenses?per_page=100" },
             "response": { "status": 200, "body": [
                 { "key": "apache-2.0", "name": "Apache License 2.0", "spdx_id": "Apache-2.0" },
                 { "key": "mit", "name": "MIT License", "spdx_id": "MIT" } ] } }"#
            .to_owned(),
        viewer(),
        no_organisations(),
    ];
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &exchanges,
        |_, window, cx| {
            signed_in(window, cx, |shell, window, cx| {
                let dialog = cx.new(|cx| CreateDialog::new(None, window, cx));
                dialog.update(cx, |dialog, cx| {
                    dialog
                        .name_input()
                        .update(cx, |input, cx| input.set_text("analytical-engine", cx));
                });
                show(&dialog, &shell, window, cx);
            });
        },
    );
    save("create-dark", &image);
    assert_color(
        "create-dark",
        "dialog",
        &image,
        (WIDTH / 2, HEIGHT / 2),
        colors.bg_raised,
    );
}

#[test]
fn publish_light() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script("write README.md hello\ncommit First commit");
    let exchanges = [viewer(), no_notifications(), viewer(), no_organisations()];
    let (image, colors) = render_app_with(
        ThemeSetting::Light,
        Some(&repo),
        &exchanges,
        |_, window, cx| {
            signed_in(window, cx, |shell, window, cx| {
                let state = AppState::global(cx);
                let model = state
                    .workspace
                    .read(cx)
                    .active(cx)
                    .cloned()
                    .expect("the repository is active");
                let dialog = cx.new(|cx| PublishDialog::new(model, window, cx));
                dialog.update(cx, |dialog, cx| {
                    dialog.description_input().update(cx, |input, cx| {
                        input.set_text("Notes on the analytical engine", cx);
                    });
                });
                show(&dialog, &shell, window, cx);
            });
        },
    );
    save("publish-light", &image);
    assert_color(
        "publish-light",
        "dialog",
        &image,
        (WIDTH / 2, HEIGHT / 2),
        colors.bg_raised,
    );
}

#[test]
fn repo_missing_dark() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::remove_dir_all(repo.path()).unwrap();
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |_, _, _| {});
    save("repo-missing-dark", &image);
    assert_color(
        "repo-missing-dark",
        "sheet",
        &image,
        (WIDTH - 100, HEIGHT - 100),
        colors.bg_panel,
    );
}

/// Three repositories in folders with readable names, under one temporary directory:
/// `analytical-engine` (on GitHub as `ada/analytical-engine`), `notes` and `website`.
fn named_repositories() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let env = GitEnv::hermetic(home.path());
    let request = InitRequest {
        default_branch: "main".to_owned(),
        files: Vec::new(),
        first_commit: None,
    };
    for name in ["analytical-engine", "notes", "website"] {
        let path = root.path().join(name);
        std::fs::create_dir(&path).unwrap();
        let repository = Repository::init(&path, &request, &env).unwrap();
        if name == "analytical-engine" {
            repository
                .add_remote("origin", "https://github.com/ada/analytical-engine.git")
                .unwrap();
        }
    }
    root
}

/// Signs in to github.com with the fixture token (the transport serves `viewer` first), then
/// runs `then` with the main window's shell.
fn signed_in(
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
    then: impl FnOnce(Entity<Shell>, &mut Window, &mut App) + 'static,
) {
    let shell = cx.entity();
    let session = AppState::global(cx).session.clone();
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.spawn_in(window, async move |_, cx| {
        task.await.unwrap();
        cx.update(|window, cx| then(shell, window, cx)).unwrap();
    })
    .detach();
}

/// Shows `dialog` in the dialog layer and focuses it, as the app opens its dialogs.
fn show<V: Render + Focusable>(
    dialog: &Entity<V>,
    shell: &Entity<Shell>,
    window: &mut Window,
    cx: &mut App,
) {
    shell.update(cx, |shell, cx| {
        shell.show_dialog_view(dialog.clone().into(), window, cx);
    });
    dialog.read(cx).focus_handle(cx).focus(window, cx);
}
