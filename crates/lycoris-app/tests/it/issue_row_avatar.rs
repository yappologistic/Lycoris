//! An issue row shows its author's avatar beside the login, as a pull request row does, loaded
//! through the app's avatar client (the image transport and its disk cache), and keeps the
//! assignees' avatars in its people slot.

use std::sync::Arc;

use chrono::{TimeZone as _, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderMap, StatusCode};
use gpui::{
    Context, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window, div,
};
use lycoris_app::issues::IssueRow;
use lycoris_github::{
    Actor, IssueState, IssueSummary, Request, Response, Transport, TransportError,
};
use lycoris_store::Paths;
use parking_lot::Mutex;

use crate::support::test_services;

const AUTHOR: &str = "https://avatars.githubusercontent.com/u/1?v=4";
const ASSIGNEE: &str = "https://avatars.githubusercontent.com/u/2?v=4";
/// What a row asks the avatar service for: its 16-pixel avatars at the size they are drawn on
/// the test window's display (scale 2).
const AUTHOR_ASKED: &str = "https://avatars.githubusercontent.com/u/1?v=4&s=32";
const ASSIGNEE_ASKED: &str = "https://avatars.githubusercontent.com/u/2?v=4&s=32";

/// Answers every image request with a 1 × 1 PNG, recording the URLs asked for.
#[derive(Default)]
struct Images {
    asked: Mutex<Vec<String>>,
}

impl Transport for Images {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        self.asked.lock().push(request.url().to_string());
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([90, 90, 200, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        futures::future::ready(Ok(Response {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: png.into_inner().into(),
        }))
        .boxed()
    }
}

fn actor(login: &str, avatar_url: &str) -> Actor {
    Actor {
        login: login.to_owned(),
        avatar_url: avatar_url.to_owned(),
        is_bot: false,
    }
}

struct OneRow {
    issue: IssueSummary,
}

impl Render for OneRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .w(gpui::px(900.))
            .child(IssueRow::new("issue-231", &self.issue))
    }
}

#[gpui::test]
fn an_issue_row_shows_its_authors_avatar_and_keeps_its_assignees(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let images = Arc::new(Images::default());
    cx.update(|cx| {
        let mut services = test_services(Some(Paths::under(root.path())), None, cx);
        services.images = images.clone();
        lycoris_app::init(services, cx);
    });
    let at = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let issue = IssueSummary {
        number: 231,
        database_id: None,
        title: "Fetch scheduler stalls after the laptop sleeps".to_owned(),
        url: "https://github.com/ada/widgets/issues/231".to_owned(),
        state: IssueState::Open,
        author: Some(actor("grace", AUTHOR)),
        labels: Vec::new(),
        assignees: vec![actor("ada", ASSIGNEE)],
        comments: 0,
        milestone: None,
        sub_issues: None,
        issue_type: None,
        created_at: at,
        updated_at: at,
    };
    let (_row, cx) = cx.add_window_view(move |_, _| OneRow { issue });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let mut asked = images.asked.lock().clone();
    asked.sort();
    assert_eq!(
        asked,
        [AUTHOR_ASKED, ASSIGNEE_ASKED],
        "the author's avatar loads beside the login; the assignee's stays in the people slot"
    );
}
