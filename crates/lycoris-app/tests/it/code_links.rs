//! Links in the Code screen's Markdown stay in the app as github.com keeps them in the
//! repository: a path opens that file at the same revision, `#heading` scrolls to the
//! heading. And a README GitHub serves because the clone cannot read its own gets the
//! clone's images and the image proxy like a local one.

use gpui::{Bounds, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px, size};
use lycoris_app::Screen;
use lycoris_app::browse::{OpenCode, ReadmeState};
use lycoris_app::code::CodeScreen;
use lycoris_testkit::TestRepo;
use serde_json::json;

use crate::blame::settle;
use crate::code::{about, contributors};
use crate::image_diff::png;
use crate::pull_requests::ORIGIN;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::TestApp;

const RED: [u8; 4] = [200, 40, 40, 255];

fn code(app: &TestApp, cx: &mut VisualTestContext) -> gpui::Entity<CodeScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Code))
        .and_then(|view| view.downcast::<CodeScreen>().ok())
        .expect("the Code screen was built")
}

fn show_code(app: &TestApp, cx: &mut VisualTestContext) -> gpui::Entity<CodeScreen> {
    cx.simulate_keystrokes("ctrl-7");
    settle(cx);
    code(app, cx)
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector)
}

/// Clicks the first character of the document `selector` names (`<view id>-document`):
/// the start of its first paragraph, where the tests put the link.
fn click_first_link(selector: &'static str, cx: &mut VisualTestContext) {
    let document = drawn(selector, cx).unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(document.origin + point(px(3.), px(8.)), Modifiers::none());
    settle(cx);
}

#[gpui::test]
fn a_link_to_a_file_opens_it_in_the_code_screen_at_the_same_revision(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.write("docs/index.md", "[Guide](guide.md#L2) is next.\n");
    repo.write("docs/guide.md", "# Guide\n\nOld steps.\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Docs"]);
    repo.git(&["tag", "v1"]);
    repo.write("docs/guide.md", "# Guide\n\nNew steps.\n");
    repo.git(&["commit", "-q", "-am", "Newer guide"]);
    let v1 = repo.rev_parse("v1");
    let (app, cx) = TestApp::with(repo, cx);
    cx.dispatch_action(OpenCode {
        repo_path: app.repo().path().to_owned(),
        rev: Some("v1".to_owned()),
        path: "docs/index.md".into(),
        line: None,
    });
    settle(cx);
    let screen = code(&app, cx);
    assert_eq!(
        screen.read_with(cx, |screen, _| screen.open_file().map(ToString::to_string)),
        Some("docs/index.md".to_owned())
    );

    click_first_link("code-markdown-document", cx);
    let (file, commit) = screen.read_with(cx, |screen, _| {
        (
            screen.open_file().map(ToString::to_string),
            screen.commit().map(|commit| commit.to_string()),
        )
    });
    assert_eq!(
        (file.as_deref(), commit),
        (Some("docs/guide.md"), Some(v1)),
        "the file the link names, relative to the page, at the page's revision (not HEAD)"
    );
}

#[gpui::test]
fn a_link_to_a_heading_scrolls_the_readme_to_it(cx: &mut TestAppContext) {
    let introduction = "A paragraph of the introduction.\n\n".repeat(80);
    let after_steps = "A paragraph after the steps.\n\n".repeat(40);
    let readme = format!(
        "[Install](#install) first.\n\n{introduction}## Install\n\nRun it.\n\n{after_steps}"
    );
    let repo = TestRepo::new();
    repo.write("README.md", &readme);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Readme"]);
    let (app, cx) = TestApp::with(repo, cx);
    show_code(&app, cx);
    let window = cx.update(|window, _| window.viewport_size());
    let heading = "code-readme-markdown-heading-install";
    let before = drawn(heading, cx).expect("the heading is laid out");
    assert!(
        before.top() > window.height,
        "the heading starts below the window"
    );

    click_first_link("code-readme-markdown-document", cx);
    let after = drawn(heading, cx).expect("the heading is laid out");
    assert!(
        after.top() >= px(0.) && after.top() < window.height / 3.,
        "the heading is at the top of the column: {after:?} in {window:?}"
    );
}

#[gpui::test]
fn a_readme_github_serves_for_the_clone_gets_its_images_and_the_proxy(cx: &mut TestAppContext) {
    // The clone names README.md but cannot read it (over the size the app reads), so GitHub
    // serves it; its image written as a path is the clone's file, its badge goes through
    // GitHub's proxy, asked with the clone's path.
    let badge = "https://img.shields.io/badge/License-MIT-yellow.svg";
    let proxied = "https://camo.githubusercontent.com/2fd0/68747470";
    let repo = TestRepo::new();
    let mut big = String::from("# Widgets\n\n");
    while big.len() <= usize::try_from(lycoris_github::MAX_README_BYTES).unwrap_or(usize::MAX) {
        big.push_str("A line of a very long README.\n");
    }
    repo.write("README.md", &big);
    repo.write("docs/logo.png", png(30, 10, RED));
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Big readme"]);
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let head = repo.rev_parse("HEAD");
    let mut served = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.raw+json; charset=utf-8" },
        "body_text": format!("# Widgets\n\n![Logo](docs/logo.png)\n\n![License: MIT]({badge})\n")
    } });
    served["request"] = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/readme?ref={head}"),
        "headers": { "accept": "application/vnd.github.raw+json" }
    });
    let html = format!(
        r#"<article class="markdown-body"><p><img src="{proxied}" alt="License: MIT" data-canonical-src="{badge}"></p></article>"#
    );
    let mut rendered = json!({ "response": {
        "status": 200,
        "headers": { "content-type": "application/vnd.github.html+json; charset=utf-8" },
        "body_text": html
    } });
    rendered["request"] = json!({
        "method": "GET",
        "url": format!("https://api.github.com/repos/ada/widgets/contents/README.md?ref={head}"),
        "headers": { "accept": "application/vnd.github.html+json" }
    });
    let download = json!({
        "request": { "method": "GET", "url": proxied, "headers": { "range": "bytes=0-10485760" } },
        "response": { "status": 200, "body_bytes": png(90, 20, RED) }
    });
    let exchanges = [
        viewer(),
        served.to_string(),
        rendered.to_string(),
        download.to_string(),
        about(),
        contributors(),
    ];
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let screen = show_code(&app, cx);
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.overview().read(cx).readme().clone()),
        ReadmeState::FromGitHub
    );
    let logo = drawn("code-readme-markdown-image-0 loaded", cx).expect("the clone's logo");
    assert_eq!(logo.size, size(px(30.), px(10.)));
    let shown = drawn("code-readme-markdown-image-1 loaded", cx).expect("the proxied badge");
    assert_eq!(shown.size, size(px(90.), px(20.)));
    assert!(
        transport
            .requests()
            .iter()
            .all(|request| request.url().host_str() != Some("img.shields.io")),
        "the badge's own host is never contacted"
    );
}
