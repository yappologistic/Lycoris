//! Layouts that must hold at every window width:
//!
//! - **Narrow pages.** On a page too narrow for the metadata column beside the timeline (the
//!   smallest window, 800 × 500), the issue's column moves under the composer, inside the
//!   timeline's own scroll, and comes back beside it on a wide window.
//! - **Actions filters.** The Actions filters are one row of menu buttons at 1280 and at the
//!   smallest window, and each maps one to one onto a documented query parameter (`RunFilter`):
//!   typing in the Branch menu asks GitHub for that branch.
//!
//! - **Drafts.** The issue page's composer keeps its unsent comment as the issue's draft.
//!
//! GitHub answers come from the hand-written replay helpers of `issues.rs` and `actions.rs`
//! (shapes from docs.github.com). Nothing goes to the network.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Bounds, Entity, Focusable as _, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size,
};
use lycoris_app::Screen;
use lycoris_app::actions_screen::ActionsScreen;
use lycoris_app::conversation::Timeline;
use lycoris_app::issues::{IssueDetailView, IssuesScreen};
use lycoris_git::RemoteRepo;
use lycoris_github::{ReplayTransport, StatusFilter};
use lycoris_state::{Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey};
use lycoris_store::AccountKey;
use lycoris_testkit::TestRepo;
use lycoris_theme::metrics;
use serde_json::json;

use crate::actions::{API, repository_access, runs_on_main, workflows};
use crate::issues::{detail, detail_probe, open_page, probe, row, widgets};
use crate::pull_requests::get;
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

/// The Inbox's listing, asked for whenever an account signs in.
const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";
/// How long the Branch and Actor menus wait for typing to pause.
const TYPING_PAUSE: Duration = Duration::from_millis(400);

/// The app over `repo`, signed in to github.com, serving `exchanges` after the sign-in.
fn signed_in(
    repo: TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer(), get(NOTIFICATIONS, json!([]))];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
}

/// Where `selector` was drawn in the last frame.
fn bounds(selector: &str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    redraw(cx);
    let selector = selector.to_owned();
    cx.debug_bounds(Box::leak(selector.clone().into_boxed_str()))
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

fn click(selector: &str, cx: &mut VisualTestContext) {
    let at = bounds(selector, cx).center();
    cx.simulate_click(at, Modifiers::none());
    redraw(cx);
}

/// A window `width` × `height`, drawn twice: a page that finds its measured width calls for
/// the other layout draws once more on the next frame.
fn resize(width: f32, height: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(width), px(height)));
    redraw(cx);
    redraw(cx);
}

fn issue_detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<IssueDetailView> {
    app.shell.read_with(cx, |shell, cx| {
        shell
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .expect("an issue is shown")
    })
}

/// At 800 × 500 the issue's metadata column is the timeline's last row, under the composer
/// and inside the timeline's bounds (its scroll), not a column beside it; at 1280 it is
/// beside the timeline again.
#[gpui::test]
fn at_800_by_500_the_issue_sidebar_is_under_the_timeline_inside_its_scroll(
    cx: &mut TestAppContext,
) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail(12, "The widget stops spinning", "OPEN", None),
        ],
        cx,
    );
    resize(800., 500., cx);
    press("ctrl-4", cx);
    press("enter", cx);
    let detail = issue_detail(&app, cx);
    assert!(
        detail.read_with(cx, |detail, _| detail.is_stacked()),
        "the smallest window stacks the column"
    );
    let timeline = detail.read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, Timeline::scroll_to_end);
    redraw(cx);
    let list = bounds("issue-timeline", cx);
    let footer = bounds("timeline-footer", cx);
    let meta = bounds("issue-detail-meta", cx);
    let slack = px(1.);
    assert!(
        meta.left() >= list.left() - slack && meta.right() <= list.right() + slack,
        "the column is as wide as the timeline, inside it: {meta:?} in {list:?}"
    );
    assert!(
        meta.top() >= footer.top() && meta.bottom() <= footer.bottom() + slack,
        "the column is in the footer row, after the composer: {meta:?} in {footer:?}"
    );
    assert!(
        meta.top() > footer.top() + px(8.),
        "the composer comes first in the footer"
    );
    // The page measured itself and kept the layout it drew. Once finite animations are over
    // (the scrollbar's fade after the scroll), delivering frames by hand (the test platform
    // has no frame loop) finds nothing waiting for one and draws nothing.
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    crate::timeline_speed::deliver_frames(cx);
    let drawn = detail.read_with(cx, |detail, _| detail.frames_drawn());
    assert_eq!(
        crate::timeline_speed::deliver_frames(cx),
        0,
        "a settled narrow page asks for no frame"
    );
    assert_eq!(
        detail.read_with(cx, |detail, _| detail.frames_drawn()),
        drawn,
        "a settled narrow page draws no frame of its own"
    );

    resize(1280., 800., cx);
    assert!(
        !detail.read_with(cx, |detail, _| detail.is_stacked()),
        "a wide window puts the column back"
    );
    let list = bounds("issue-timeline", cx);
    let meta = bounds("issue-detail-meta", cx);
    assert!(
        meta.left() >= list.right() + metrics::CONVERSATION_SIDEBAR_GAP - slack,
        "beside the timeline again: {meta:?} after {list:?}"
    );
    assert!(
        timeline.read_with(cx, |timeline, _| timeline.footer_below().is_none()),
        "and out of its footer"
    );
}

fn actions_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ActionsScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Actions)
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
            .expect("the Actions screen was built")
    })
}

/// The filter row's controls, in order.
const FILTER_ROW: [&str; 6] = [
    "actions-filter-workflow",
    "actions-filter-status",
    "actions-filter-event",
    "actions-filter-branch",
    "actions-filter-actor",
    "actions-show-all",
];

#[gpui::test]
fn the_actions_filters_are_one_row_at_1280_and_at_the_smallest_window(cx: &mut TestAppContext) {
    // An empty list with workflows offers "Run workflow…", which reads the account's access.
    let (_app, _transport, cx) = signed_in(
        widgets(),
        vec![runs_on_main(&[]), workflows(), repository_access(true)],
        cx,
    );
    press("ctrl-5", cx);
    for (width, height) in [(1280., 800.), (800., 500.)] {
        resize(width, height, cx);
        let row = bounds("actions-filters", cx);
        let mut previous: Option<Bounds<Pixels>> = None;
        for control in FILTER_ROW {
            let bounds = bounds(control, cx);
            assert!(
                (bounds.center().y - row.center().y).abs() < px(1.),
                "at {width} px `{control}` is on the row: {bounds:?} in {row:?}"
            );
            assert!(
                bounds.left() >= row.left() && bounds.right() <= row.right() + px(0.5),
                "at {width} px `{control}` fits the row: {bounds:?} in {row:?}"
            );
            if let Some(previous) = previous {
                assert!(
                    bounds.left() >= previous.right(),
                    "at {width} px `{control}` does not overlap the one before"
                );
            }
            previous = Some(bounds);
        }
    }
}

fn queries(transport: &ReplayTransport, path: &str) -> Vec<BTreeMap<String, String>> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "GET")
        .filter(|request| {
            let url = request.url().as_str();
            url.split('?').next() == Some(path)
        })
        .map(|request| request.url().query_pairs().into_owned().collect())
        .collect()
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// `/` opens the Branch menu with its field focused; Enter there asks GitHub for that
/// branch. Actor applies once typing pauses, Status, Event and Workflow on a click, each into
/// its own parameter and keeping the others.
#[gpui::test]
fn each_filter_menu_sets_its_own_query_parameter(cx: &mut TestAppContext) {
    // Each filter asks for its page once; no run matches any of them.
    let mut exchanges = vec![runs_on_main(&[]), workflows(), repository_access(true)];
    let filtered = [
        "runs?branch=feature",
        "runs?branch=feature&actor=grace",
        "runs?branch=feature&status=failure&actor=grace",
        "runs?branch=feature&status=failure&event=pull_request&actor=grace",
        "workflows/6/runs?branch=feature&status=failure&event=pull_request&actor=grace",
    ];
    exchanges.extend(filtered.iter().map(|query| {
        get(
            &format!("{API}/actions/{query}&per_page=50&page=1"),
            json!({ "total_count": 0, "workflow_runs": [] }),
        )
    }));
    let (app, transport, cx) = signed_in(widgets(), exchanges, cx);
    press("ctrl-5", cx);
    press("/", cx);
    assert!(
        cx.debug_bounds("actions-filter-branch-field").is_some(),
        "`/` opened the Branch menu"
    );
    cx.simulate_input("feature");
    press("enter", cx);
    let runs = format!("{API}/actions/runs");
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );

    click("actions-filter-actor", cx);
    cx.simulate_input("grace");
    cx.executor().advance_clock(TYPING_PAUSE);
    redraw(cx);
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("actor", "grace"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );
    press("escape", cx);

    let failure = StatusFilter::ALL
        .iter()
        .position(|status| *status == StatusFilter::Failure)
        .expect("failure is a documented status");
    click("actions-filter-status", cx);
    click(&format!("actions-filter-status-choice-{}", failure + 1), cx);
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("actor", "grace"),
            ("status", "failure"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );

    // The Event menu sends the event picked, not its neighbour. Its choices are "Any
    // event", then push, then pull_request.
    click("actions-filter-event", cx);
    click("actions-filter-event-choice-2", cx);
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("actor", "grace"),
            ("status", "failure"),
            ("event", "pull_request"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );

    // Lint is the second workflow (id 6); its runs come from the workflow's own endpoint.
    click("actions-filter-workflow", cx);
    click("actions-filter-workflow-choice-2", cx);
    assert_eq!(
        queries(&transport, &format!("{API}/actions/workflows/6/runs")).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("actor", "grace"),
            ("status", "failure"),
            ("event", "pull_request"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );
    let list = actions_screen(&app, cx)
        .read_with(cx, |screen, _| screen.list().cloned())
        .expect("the list is shown");
    assert_eq!(
        list.read_with(cx, |list, _| list.filter().workflow),
        Some(6)
    );
}

/// At the issue page: the comment typed and left unsent is kept under the issue (and
/// so survives an issue switch or a restart; the draft store's own tests cover those).
#[gpui::test]
fn an_unsent_issue_comment_is_kept_as_the_issues_draft(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, "The widget stops spinning")], true),
            detail_probe(12),
            detail(12, "The widget stops spinning", "OPEN", None),
        ],
        cx,
    );
    press("ctrl-4", cx);
    press("enter", cx);
    let composer = issue_detail(&app, cx).read_with(cx, |detail, _| detail.composer().clone());
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.simulate_input("Spins forever on 2.1.");
    cx.run_until_parked();
    let key = DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "ada".into(),
        },
        repo: RemoteRepo {
            host: "github.com".into(),
            owner: "ada".into(),
            name: "widgets".into(),
        },
        item: DraftItem::Issue(12),
        slot: DraftSlot::Comment,
    });
    assert_eq!(
        app_state(cx, |state, cx| state.drafts.read(cx).get(&key).cloned()),
        Some(Draft::Text {
            body: "Spins forever on 2.1.".into()
        })
    );
}
