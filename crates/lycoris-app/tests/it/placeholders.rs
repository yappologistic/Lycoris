//! Where loading, empty and problem states sit, measured from the drawn bounds at the
//! smallest window, a laptop and a very wide window:
//!
//! - **Messages are centred** in the region they stand in for, on both axes
//!   (`lycoris_ui::Placeholder`): the message's centre is the region's centre, and on the
//!   GitHub lists, whose rows sit in a centred band, it is the sheet's centre too, never near
//!   the sheet's left edge.
//! - **Skeletons stand in the content's own column**: a list's skeleton fills the list's band,
//!   a pull request's fills its page column and the Releases skeleton the releases' column, so
//!   the rows that replace it start where it did and nothing moves when they arrive.
//! - **One component.** A source check fails when a screen draws a spinner or an empty state
//!   for a region without `Placeholder`, or pads one by hand.
//!
//! GitHub answers are held at the transport ([`Gate`]) to keep a screen loading, then
//! released to show its empty state. Nothing goes to the network.

use std::path::{Path, PathBuf};

use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, px, size};
use lycoris_theme::{metrics, motion};
use lycoris_ui::placeholder_content_selector;

use crate::code::{release, releases_page, releases_probe};
use crate::pull_request_detail::gated_over;
use crate::pull_request_list::{REVIEW_SEARCH, node, open_page, probe, search};
use crate::pull_requests::repository;
use crate::support::TestApp;

/// The smallest window, a small laptop and a very wide window.
const SIZES: [(f32, f32); 3] = [(800., 500.), (1280., 800.), (2560., 1440.)];

/// How far a centre may sit from where it belongs: rounding of the layout, no more.
const TOLERANCE: Pixels = px(1.);

/// The side padding of a pull request's page column (`px_6`).
const PAGE_PADDING: Pixels = px(24.);

/// The most a list body is inset in its area (the rows' `px_2`).
const LIST_INSET: Pixels = px(8.);

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// A window `width` × `height`, drawn twice (a page that picks its layout from its measured
/// width draws once more).
fn resize((width, height): (f32, f32), cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(width), px(height)));
    redraw(cx);
    redraw(cx);
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
}

/// Where `selector` was drawn in the last frame.
fn bounds(selector: &str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

fn near(a: Pixels, b: Pixels) -> bool {
    (a - b).abs() <= TOLERANCE
}

/// Asserts that placeholder `selector`'s message is centred in it on both axes, and returns
/// the placeholder's bounds.
pub(crate) fn assert_centred(
    selector: &str,
    window: impl std::fmt::Debug,
    cx: &mut VisualTestContext,
) -> Bounds<Pixels> {
    let region = bounds(selector, cx);
    let message = bounds(&placeholder_content_selector(selector), cx);
    assert!(
        near(message.center().x, region.center().x) && near(message.center().y, region.center().y),
        "at {window:?} `{selector}`'s message {message:?} is centred in its region {region:?}"
    );
    region
}

/// Asserts that `element` is centred on the sheet's middle, as a list's band and a page's
/// column are, and no wider than `max`; at the very wide window it is exactly `max` wide.
fn assert_in_column(
    what: &str,
    element: Bounds<Pixels>,
    max: Pixels,
    window: (f32, f32),
    cx: &mut VisualTestContext,
) {
    let sheet = bounds("sheet", cx);
    assert!(
        near(element.center().x, sheet.center().x),
        "at {window:?} {what} {element:?} is centred in the sheet {sheet:?}"
    );
    assert!(
        element.size.width <= max + TOLERANCE,
        "at {window:?} {what} is at most {max:?} wide: {element:?}"
    );
    if sheet.size.width > max + px(64.) {
        // A list keeps its rows' inset inside the band.
        assert!(
            element.size.width >= max - LIST_INSET * 2. - TOLERANCE,
            "at {window:?} {what} takes its column's full {max:?}: {element:?}"
        );
    }
}

// ---- GitHub screens ----

/// While GitHub has not answered, the Pull requests, Issues, Actions and Releases screens
/// show their skeleton or spinner in the content's column at every window size: the lists'
/// skeletons in their centred band, the Actions spinner centred in its list, the Releases
/// skeleton under the title in the releases' column. Never along the sheet's left edge.
#[gpui::test]
fn loading_states_stand_where_the_content_will_be(cx: &mut TestAppContext) {
    let (_app, gate, cx) = gated_over(Vec::new(), cx);
    // Nothing past the sign-in is answered.
    gate.hold();
    let band = metrics::CONVERSATION_PAGE_MAX_WIDTH;

    press("ctrl-3", cx);
    cx.executor().advance_clock(motion::LOADING_DELAY);
    for window in SIZES {
        resize(window, cx);
        let (skeleton, area) = (
            bounds("pull-list-loading", cx),
            bounds("pull-list-area", cx),
        );
        // In the rows' inset, from the top, and never below the list's area.
        assert!(
            near(
                skeleton.left() - area.left(),
                area.right() - skeleton.right()
            ) && skeleton.left() - area.left() <= LIST_INSET
                && skeleton.top() - area.top() <= LIST_INSET
                && skeleton.bottom() <= area.bottom() + TOLERANCE,
            "at {window:?} the skeleton fills the list's band from its top: {skeleton:?} in {area:?}"
        );
        assert_in_column("the pull request skeleton", skeleton, band, window, cx);
    }

    press("ctrl-4", cx);
    cx.executor().advance_clock(motion::LOADING_DELAY);
    for window in SIZES {
        resize(window, cx);
        let skeleton = bounds("issues-loading", cx);
        assert_in_column("the issue skeleton", skeleton, band, window, cx);
    }

    press("ctrl-5", cx);
    cx.executor().advance_clock(motion::LOADING_DELAY);
    for window in SIZES {
        resize(window, cx);
        assert_centred("actions-loading", window, cx);
    }

    cx.dispatch_action(lycoris_app::releases::Show);
    redraw(cx);
    cx.executor().advance_clock(motion::LOADING_DELAY);
    for window in SIZES {
        resize(window, cx);
        let (skeleton, title) = (
            bounds("releases-skeleton", cx),
            bounds("releases-title", cx),
        );
        assert!(
            near(skeleton.left(), title.left()) && near(skeleton.right(), title.right()),
            "at {window:?} the skeleton sits in the title's column: {skeleton:?}, {title:?}"
        );
        assert_in_column(
            "the releases skeleton",
            skeleton,
            metrics::CONVERSATION_WIDTH,
            window,
            cx,
        );
    }
}

/// A pull request opened before GitHub answers shows its skeleton in the page column, under
/// the header, centred with it on a wide window (it once sat at the left edge while the
/// page around it was centred).
#[gpui::test]
fn a_pull_request_skeleton_sits_in_the_page_column(cx: &mut TestAppContext) {
    let rows = vec![
        repository(),
        probe(),
        open_page(vec![node(12, "Speed up the widget loader")], 1, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    let (_app, gate, cx) = gated_over(rows, cx);
    press("ctrl-3", cx);
    gate.hold();
    press("down", cx);
    press("enter", cx);
    cx.executor().advance_clock(motion::LOADING_DELAY);
    for window in SIZES {
        resize(window, cx);
        let skeleton = bounds("pull-detail-loading", cx);
        // Inside the page column's side padding (24 px a side), as the header is.
        assert_in_column(
            "the pull request's skeleton",
            skeleton,
            metrics::CONVERSATION_PAGE_MAX_WIDTH - PAGE_PADDING * 2.,
            window,
            cx,
        );
    }
}

/// Empty answers: the Pull requests, Issues and Releases screens say so in the middle of
/// the region their rows would fill, at every window size.
#[gpui::test]
fn empty_github_lists_say_so_in_the_middle(cx: &mut TestAppContext) {
    let (_app, _gate, cx) = gated_over(
        vec![
            repository(),
            probe(),
            open_page(Vec::new(), 0, None, None),
            search(REVIEW_SEARCH, Vec::new()),
            crate::issues::probe(),
            crate::issues::open_page(&[], true),
            releases_probe(),
            releases_page(None, Vec::new(), None),
        ],
        cx,
    );
    let band = metrics::CONVERSATION_PAGE_MAX_WIDTH;

    press("ctrl-3", cx);
    for window in SIZES {
        resize(window, cx);
        let region = assert_centred("pull-list-empty", window, cx);
        let area = bounds("pull-list-area", cx);
        // The list's rows keep a small inset inside its area; the empty state keeps it too.
        assert!(
            near(region.left() - area.left(), area.right() - region.right())
                && region.left() - area.left() <= LIST_INSET
                && near(region.top() - area.top(), area.bottom() - region.bottom())
                && region.top() - area.top() <= LIST_INSET,
            "at {window:?} the empty state fills the list's area: {region:?} in {area:?}"
        );
        assert_in_column("the empty pull request list", region, band, window, cx);
    }

    press("ctrl-4", cx);
    for window in SIZES {
        resize(window, cx);
        let region = assert_centred("issues-empty", window, cx);
        assert_in_column("the empty issue list", region, band, window, cx);
    }

    cx.dispatch_action(lycoris_app::releases::Show);
    redraw(cx);
    for window in SIZES {
        resize(window, cx);
        let region = assert_centred("releases-empty", window, cx);
        let sheet = bounds("sheet", cx);
        assert!(
            near(region.center().x, sheet.center().x),
            "at {window:?} the releases' empty state is centred in the sheet: {region:?}"
        );
    }
}

/// Releases sit in one reading column with the title, centred in the sheet: on a very wide
/// window they no longer hug its left edge.
#[gpui::test]
fn releases_sit_in_one_centred_column(cx: &mut TestAppContext) {
    let notes = Some("Faster widgets.");
    let (_app, _gate, cx) = gated_over(
        vec![
            releases_probe(),
            releases_page(
                None,
                vec![release(
                    "v2.0.0",
                    "Widgets 2",
                    notes,
                    serde_json::json!({ "totalCount": 0, "nodes": [] }),
                )],
                None,
            ),
        ],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::Show);
    redraw(cx);
    for window in SIZES {
        resize(window, cx);
        let (first, title) = (bounds("release-0", cx), bounds("releases-title", cx));
        assert!(
            near(first.left(), title.left()) && near(first.right(), title.right()),
            "at {window:?} the release lines up with the title: {first:?}, {title:?}"
        );
        assert_in_column(
            "the first release",
            first,
            metrics::CONVERSATION_WIDTH,
            window,
            cx,
        );
    }
}

/// The Inbox's list keeps the pull request lists' band: at most that wide, centred in what
/// the filter column leaves, with its empty state centred in it, at every window size.
#[gpui::test]
fn the_inbox_list_sits_in_a_centred_band(cx: &mut TestAppContext) {
    let (_app, _gate, cx) = gated_over(Vec::new(), cx);
    press("ctrl-6", cx);
    let band = metrics::CONVERSATION_PAGE_MAX_WIDTH;
    for window in SIZES {
        resize(window, cx);
        let (body, sheet) = (bounds("inbox-body", cx), bounds("sheet", cx));
        let filters = sheet.left() + metrics::INBOX_FILTERS_WIDTH;
        assert!(
            body.size.width <= band + TOLERANCE,
            "at {window:?} the list is at most the band wide: {body:?}"
        );
        assert!(
            (body.left() - filters - (sheet.right() - body.right())).abs() <= px(2.),
            "at {window:?} the list is centred beside the filters: {body:?} in {sheet:?}"
        );
        let region = assert_centred("inbox-empty", window, cx);
        assert!(
            near(region.left(), body.left()) && near(region.right(), body.right()),
            "at {window:?} the empty state fills the list: {region:?} in {body:?}"
        );
    }
}

// ---- Local screens ----

/// A clean repository: "No local changes" is centred in the file column and the next step
/// in the detail, and "No stashes" in the Stashes sheet, at every window size.
#[gpui::test]
fn local_empty_states_are_centred(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    for window in SIZES {
        resize(window, cx);
        assert_centred("changes-empty", window, cx);
        assert_centred("changes-next-step", window, cx);
    }
    cx.simulate_keystrokes("ctrl-h");
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        lycoris_app::Screen::Stashes
    );
    for window in SIZES {
        resize(window, cx);
        let region = assert_centred("stashes-empty", window, cx);
        let sheet = bounds("sheet", cx);
        assert!(
            near(region.center().x, sheet.center().x),
            "at {window:?} \"No stashes\" fills the sheet: {region:?} in {sheet:?}"
        );
    }
}

// ---- One component ----

/// The app's sources, every `.rs` file under `src/`.
fn sources() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                out.push((path, text));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    walk(&root, &mut out);
    out.into_iter()
        .map(|(path, text)| (path.strip_prefix(&root).unwrap().to_owned(), text))
        .collect()
}

/// Spinners that are not a region's placeholder, by file and the spinner's id, with why: a
/// spinner in a row, a button, a status bar or a line of text keeps its place in the content.
const INLINE_SPINNERS: &[(&str, &str, &str)] = &[
    (
        "accounts/sign_in.rs",
        "device-wait",
        "a step's line in the sign-in dialog",
    ),
    (
        "checks/view.rs",
        "Spinner::new((id.0, id.1))",
        "a check row's status icon",
    ),
    (
        "pull_requests/checks.rs",
        "checks-loading",
        "the checks popover, sized by its rows",
    ),
    (
        "repositories/gate.rs",
        "repository-opening",
        "the opening line inside the gate's placeholder",
    ),
    (
        "screens/actions/deployments.rs",
        "actions-deploy-spinner",
        "a deployment row",
    ),
    (
        "screens/actions/detail.rs",
        "actions-job-spinner",
        "a job row",
    ),
    (
        "screens/actions/dispatch.rs",
        "actions-dispatch-spinner",
        "a line in the run dialog",
    ),
    (
        "screens/actions/list.rs",
        "actions-row-spinner",
        "a run row",
    ),
    (
        "screens/changes/pending.rs",
        "changes-reading",
        "the reading line inside the column's placeholder",
    ),
    (
        "screens/history/detail.rs",
        "commit-files",
        "the file section's line, under the message",
    ),
    (
        "screens/history/list.rs",
        "history-loading",
        "inside the list's placeholder",
    ),
    (
        "screens/issues/create.rs",
        "issue-create-spinner",
        "a line above the form",
    ),
    (
        "screens/stashes.rs",
        "stash-files",
        "the file section's line, under the actions",
    ),
    ("sync/button.rs", "sync-spinner", "the sync button"),
    (
        "task_center.rs",
        "task-indicator-spinner",
        "the status-bar indicator",
    ),
];

/// Files that build an `EmptyState` outside a region, with why.
const INLINE_EMPTY_STATES: &[(&str, &str)] = &[(
    "pull_requests/checks.rs",
    "the checks popover, sized by its rows",
)];

/// Every loading, empty and problem state of a region goes through `lycoris_ui::Placeholder`:
/// a spinner is a placeholder's or on the inline list above; a file that builds an
/// `EmptyState` also uses `Placeholder` (or is listed); and nothing pads a state by hand with
/// the placeholder's inset. A new screen that draws its own "Loading…" region fails here.
#[test]
fn region_states_go_through_the_shared_placeholder() {
    let mut problems = Vec::new();
    for (path, text) in sources() {
        let file = path.to_string_lossy().replace('\\', "/");
        for (number, line) in text.lines().enumerate() {
            let at = format!("{file}:{}", number + 1);
            if line.contains("EMPTY_STATE_INSET") {
                problems.push(format!("{at} pads a state by hand; use Placeholder"));
            }
            if line.contains("Spinner::new(")
                && !INLINE_SPINNERS
                    .iter()
                    .any(|(listed, id, _)| *listed == file && line.contains(id))
            {
                problems.push(format!(
                    "{at} draws a spinner of its own; use Placeholder::spinner, or list it in \
                     INLINE_SPINNERS with why it is inline"
                ));
            }
        }
        if text.contains("EmptyState::new(")
            && !text.contains("Placeholder")
            && !INLINE_EMPTY_STATES
                .iter()
                .any(|(listed, _)| *listed == file)
        {
            problems.push(format!("{file} builds an EmptyState outside a Placeholder"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    // The lists name files and spinners that exist, so they cannot go stale.
    let sources = sources();
    for (listed, id, _) in INLINE_SPINNERS {
        assert!(
            sources.iter().any(|(path, text)| {
                path.to_string_lossy().replace('\\', "/") == *listed && text.contains(id)
            }),
            "INLINE_SPINNERS lists {listed} / {id}, which no longer exists"
        );
    }
    for (listed, _) in INLINE_EMPTY_STATES {
        assert!(
            sources.iter().any(|(path, text)| {
                path.to_string_lossy().replace('\\', "/") == *listed
                    && text.contains("EmptyState::new(")
                    && !text.contains("Placeholder")
            }),
            "INLINE_EMPTY_STATES lists {listed}, which no longer builds an EmptyState outside a \
             Placeholder"
        );
    }
}
