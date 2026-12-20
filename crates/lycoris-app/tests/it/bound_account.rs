//! A repository bound to the host's second account uses that account everywhere its
//! requests go, not the host's default: the composer's drafts, the images of
//! its texts, and the pull request list's next page (`pull_request_list.rs`). ada signs in
//! first and stays github.com's default; hubot signs in second and the active repository
//! (ada/widgets) is bound to hubot.
//!
//! GitHub answers come from replays; each test reads the `Authorization` header of the
//! requests sent, or the account a draft is kept under.

use gpui::{AppContext as _, Entity, IntoElement, Render, Styled as _, VisualTestContext, div};
use gpui::{ParentElement as _, TestAppContext};
use lycoris_app::AppState;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_state::{DraftItem, DraftKey, DraftSlot, GitHubDraftKey};
use lycoris_store::AccountKey;

use crate::support::{Dirs, active_model, app_state};

/// hubot's token: the second account, the one ada/widgets is bound to.
pub(crate) const BOUND_TOKEN: &str = "ghp_FAKEboundaccounttoken";

/// `GET /user` for [`BOUND_TOKEN`], answering as hubot.
pub(crate) fn bound_viewer() -> String {
    format!(
        r#"{{
            "request": {{ "method": "GET", "url": "https://api.github.com/user",
                          "headers": {{ "authorization": "Bearer {BOUND_TOKEN}" }} }},
            "response": {{ "status": 200, "headers": {{ "x-oauth-scopes": "repo, read:org" }},
                           "body": {{ "login": "hubot", "id": 2, "name": null,
                                      "avatar_url": "https://avatars.example.com/u/2" }} }}
        }}"#
    )
}

fn hubot() -> AccountKey {
    AccountKey::new("github.com", "hubot")
}

fn ada_widgets() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    }
}

/// Signs hubot in (the transport must serve [`bound_viewer`]) and binds the active
/// repository, whose `origin` is ada/widgets, to hubot. ada stays the host's default.
pub(crate) fn bind_active_to_second_account(cx: &mut VisualTestContext) {
    let session = app_state(cx, |state, _| state.session.clone());
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(BOUND_TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    let id = active_model(cx)
        .expect("a repository is active")
        .read_with(cx, |model, _| model.id);
    cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        workspace
            .update(cx, |workspace, cx| {
                workspace.bind_account(id, Some(hubot()), cx)
            })
            .detach();
    });
    cx.run_until_parked();
    // The setup holds: the host's default is someone else, the repository is hubot's.
    let (default, bound) = app_state(cx, |state, cx| {
        let session = state.session.read(cx);
        (
            session
                .account_for_host("github.com")
                .map(|account| account.key.clone()),
            session
                .account_for_repo(&ada_widgets())
                .map(|account| account.key.clone()),
        )
    });
    assert_ne!(default, Some(hubot()), "ada stays the host's default");
    assert_eq!(bound, Some(hubot()), "ada/widgets is bound to hubot");
}

/// The `Authorization` headers of the requests whose URL `matches`, in order.
pub(crate) fn tokens(transport: &ReplayTransport, matches: impl Fn(&str) -> bool) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| matches(request.url().as_str()))
        .filter_map(|request| {
            request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .collect()
}

/// The composer of a bound repository keeps its draft under the bound account, the one its
/// requests and uploads use, so the draft is found again under that account.
#[gpui::test]
fn the_composer_keeps_a_bound_repositorys_draft_under_the_bound_account(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = crate::pull_request_list::widgets();
    let (_shell, _transport, cx) =
        crate::drafts::launch_serving(&dirs, Some(&repo), true, &[bound_viewer()], cx);
    bind_active_to_second_account(cx);
    let (_composer, _, cx) = crate::drafts::open_composer(cx);
    cx.simulate_input("Should this back off longer?");
    cx.run_until_parked();
    crate::drafts::stop_typing(cx);

    let key = |account: AccountKey| {
        DraftKey::GitHub(GitHubDraftKey {
            account,
            repo: ada_widgets(),
            item: DraftItem::Pull(12),
            slot: DraftSlot::Comment,
        })
    };
    assert_eq!(
        crate::drafts::kept(&key(hubot()), cx),
        Some(lycoris_state::Draft::text("Should this back off longer?")),
        "kept under hubot, the bound account"
    );
    assert_eq!(crate::drafts::kept(&crate::drafts::comment_key(), cx), None);
}

/// Texts drawn in a window, once rendered.
struct Texts {
    rendered: Option<Rendered>,
}

impl Render for Texts {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl IntoElement {
        div().size_full().children(
            self.rendered
                .clone()
                .map(|rendered| MarkdownView::new("text", rendered)),
        )
    }
}

/// A file attached to a comment in a bound repository is fetched with the bound account's
/// token: private repositories need the token of an account that can see them.
#[gpui::test]
fn a_bound_repositorys_attached_image_is_fetched_with_the_bound_token(cx: &mut TestAppContext) {
    const ATTACHMENT: &str =
        "https://github.com/user-attachments/assets/2916b0ee-3be3-4c5f-a51c-499a2ac09d1d";
    let missing = format!(
        r#"{{ "request": {{ "method": "GET", "url": "{ATTACHMENT}" }},
              "response": {{ "status": 404 }} }}"#
    );
    let repo = crate::pull_request_list::widgets();
    let (_app, transport, cx) = crate::repositories::open_app(
        Some(repo),
        &[
            crate::repositories::viewer(),
            crate::repositories::quiet_inbox(),
            bound_viewer(),
            missing,
        ],
        None,
        cx,
    );
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    bind_active_to_second_account(cx);

    let task = cx.update(|_, cx| {
        markdown::render(
            format!("A screenshot:\n\n![shot]({ATTACHMENT})"),
            LinkContext::new("github.com", "ada", "widgets"),
            cx,
        )
    });
    let view: Entity<Texts> = cx.update(|_, cx| cx.new(|_| Texts { rendered: None }));
    cx.run_until_parked();
    let rendered = cx.foreground_executor().block_test(task);
    let window = cx.update(|_, cx| {
        cx.open_window(gpui::WindowOptions::default(), |_, _| view.clone())
            .unwrap()
    });
    view.update(cx, |texts, cx| {
        texts.rendered = Some(rendered);
        cx.notify();
    });
    for _ in 0..3 {
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
    }
    assert_eq!(
        tokens(&transport, |url| url == ATTACHMENT),
        [format!("Bearer {BOUND_TOKEN}")]
    );
}
