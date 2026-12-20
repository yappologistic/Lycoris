//! Markdown in the app: links resolved against the repository, only web links opening on a
//! click, and empty bodies.

use gpui::{
    Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div, point, px,
};
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_git::RemoteRepo;

fn context() -> LinkContext {
    LinkContext::new("github.com", "acme", "widgets")
}

/// A window showing `rendered` from its top-left corner, with the theme of the real app.
struct Host {
    rendered: Rendered,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .debug_selector(|| "document".into())
                .child(MarkdownView::new("document", self.rendered.clone())),
        )
    }
}

async fn render(text: &str, cx: &mut TestAppContext) -> Rendered {
    let task = cx.update(|cx| markdown::render(text, context(), cx));
    task.await
}

fn show(rendered: Rendered, cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(|cx| crate::support::init_app(None, cx));
    let (_host, cx) = cx.add_window_view(|_, _| Host { rendered });
    cx.run_until_parked();
    cx
}

#[gpui::test]
async fn links_resolve_against_the_repository_and_only_web_urls_open(cx: &mut TestAppContext) {
    let rendered = render(
        "@octocat and @acme/core review #12, other/repo#3 and https://example.com/x.\n\n\
         [Docs](https://docs.example.com \"Docs\"), [a file](docs/a.md), \
         [script](javascript:alert(1)), mail@example.com, ![Screenshot](https://img.example.com/s.png) \
         and ![](https://img.example.com/u.png).\n\n\
         | Who |\n|---|\n| @hubot |\n\n> [!NOTE]\n> See #4[^1].\n\n[^1]: By @octocat.",
        cx,
    )
    .await;
    let links: Vec<(String, Option<String>)> = rendered
        .links()
        .into_iter()
        .map(|(text, url)| (text.to_string(), url.map(|url| url.to_string())))
        .collect();
    let web = |text: &str, url: &str| (text.to_owned(), Some(url.to_owned()));
    let inert = |text: &str| (text.to_owned(), None);
    assert_eq!(
        links,
        [
            web("@octocat", "https://github.com/octocat"),
            web("@acme/core", "https://github.com/orgs/acme/teams/core"),
            web("#12", "https://github.com/acme/widgets/issues/12"),
            web("other/repo#3", "https://github.com/other/repo/issues/3"),
            web("https://example.com/x", "https://example.com/x"),
            web("Docs", "https://docs.example.com"),
            inert("a file"),
            // `javascript:` is no link at all: GitHub's sanitizer leaves only its text.
            inert("mail@example.com"),
            web("Screenshot", "https://img.example.com/s.png"),
            web("Image", "https://img.example.com/u.png"),
            web("@hubot", "https://github.com/hubot"),
            web("#4", "https://github.com/acme/widgets/issues/4"),
            web("@octocat", "https://github.com/octocat"),
        ]
    );
}

#[gpui::test]
async fn clicking_a_web_link_opens_it_and_an_inert_link_does_nothing(cx: &mut TestAppContext) {
    // Each paragraph starts with its link, so a click near a paragraph's left edge lands on
    // the link's first character.
    let rendered = render(
        "[file](docs/a.md) here\n\n[docs](https://example.com/docs) here",
        cx,
    )
    .await;
    let cx = show(rendered, cx);
    let document = cx.debug_bounds("document").unwrap();
    let line = px(18.);
    let first = point(document.origin.x + px(2.), document.origin.y + line / 2.);
    // The second paragraph sits one line and the 8 px paragraph gap lower.
    let second = point(first.x, first.y + line + px(8.));

    cx.simulate_click(first, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None, "a relative link never opens");

    cx.simulate_click(second, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/docs"));
}

#[gpui::test]
async fn bodies_with_nothing_to_show_are_empty(cx: &mut TestAppContext) {
    for text in ["", "  \n\n", "<!-- Describe your change -->\n"] {
        assert!(render(text, cx).await.is_empty(), "{text:?}");
    }
    assert!(!render("Fixes #1", cx).await.is_empty());
}

#[test]
fn a_github_remote_is_a_link_context() {
    let remote = RemoteRepo {
        host: "ghe.example.com".to_owned(),
        owner: "acme".to_owned(),
        name: "widgets".to_owned(),
    };
    assert_eq!(
        LinkContext::from(&remote),
        LinkContext::new("ghe.example.com", "acme", "widgets")
    );
}
