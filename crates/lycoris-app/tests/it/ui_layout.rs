//! Layout rules that hold at the smallest window (800 × 500) as well as on a laptop, measured
//! from the drawn elements' bounds with the real text system (the bundled fonts, so text
//! is as wide as on screen):
//!
//! - **Back links.** The visible chevron of "‹ Pull requests" and "‹ Issues" sits on the
//!   title's left edge (the flush ghost button), and a `#number` that wraps under the title
//!   starts on that edge too, not indented.
//! - **The pull request header** fits the window: its buttons stay in the sheet, and the
//!   state pill and the checks summary stay on the first line of the byline when it wraps.
//!   A phrase that wraps starts on the page column, under the pill.
//! - **The pull request's tabs.** A message on the Checks tab is centred in the page column, and
//!   the Files tab's tree narrows on a small window so the diff keeps most of the width,
//!   under a toolbar one panel header high.
//! - **Squeezed headers.** A stash's actions and a workflow run's buttons wrap under the
//!   title on a narrow detail instead of covering it, and the run's log keeps its room.
//! - **Scrollbars.** The pull request, issue and run lists, the stash list, the changes list
//!   and Settings show a scrollbar while they overflow.
//! - **The title bar.** A branch name wider than the window shortens in its button; the
//!   palette trigger and the window controls stay in the bar.
//!
//! GitHub answers come from the replay helpers of the screens' own tests (shapes from
//! docs.github.com). Nothing goes to the network.

use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, px, size};
use lycoris_app::Screen;
use lycoris_app::actions_screen::OpenRun;
use lycoris_git::RemoteRepo;
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use lycoris_theme::metrics;
use serde_json::json;

use crate::actions::{
    failed_job_log, failed_run, finished_run_without_jobs, run, runs_on_main, workflows,
};
use crate::issues::{detail, detail_probe, open_page, probe, row, widgets};
use crate::pull_requests::{get, repository};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{ReplayCheckOnDrop, TestApp};

/// The Inbox's listing, asked for whenever an account signs in.
const NOTIFICATIONS: &str =
    "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// The smallest window and a laptop window.
const SIZES: [(f32, f32); 2] = [(800., 500.), (1280., 800.)];

/// The smallest width at the lowest height that keeps the full page header (below
/// `metrics::COMPACT_HEADER_BELOW` the back link moves beside a one-line title), and a laptop
/// window.
const FULL_HEADER: [(f32, f32); 2] = [(800., 640.), (1280., 800.)];

/// A test app drawing text with the bundled fonts, as the app does on screen, and the strict
/// replay check for its end. These are plain `#[test]`s with their own dispatcher, which no
/// teardown drains, so the check is a guard: hold it for the whole test
/// (`let (mut app, _check) = real_text();`).
fn real_text() -> (TestAppContext, ReplayCheckOnDrop) {
    let text = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let check = ReplayCheckOnDrop;
    (
        TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, text),
        check,
    )
}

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

/// A window `width` × `height`, drawn twice (a page that picks its layout from its measured
/// width draws once more).
fn resize((width, height): (f32, f32), cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(width), px(height)));
    redraw(cx);
    redraw(cx);
}

/// Where `selector` was drawn in the last frame.
fn bounds(selector: &str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

fn drawn(selector: &str, cx: &mut VisualTestContext) -> bool {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

/// Whether two boxes share any area.
fn overlap(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    a.left() < b.right() && b.left() < a.right() && a.top() < b.bottom() && b.top() < a.bottom()
}

/// The right edge of the sheet: the window less the sheet's margin.
fn sheet_right(cx: &mut VisualTestContext) -> Pixels {
    cx.update(|window, _| window.viewport_size().width) - metrics::SHEET_MARGIN
}

fn window_height(cx: &mut VisualTestContext) -> Pixels {
    cx.update(|window, _| window.viewport_size().height)
}

/// Where a flush small back link's chevron starts its ink: the button's padding, border and
/// the blank grid Lucide leaves left of a chevron.
fn chevron_ink(back: Bounds<Pixels>) -> Pixels {
    back.left() + metrics::BUTTON_PADDING_SM + metrics::HAIRLINE + metrics::CHEVRON_INK_INSET
}

/// Asserts the compact header of a short window: the back link sits beside the title, on its
/// line, the `#number` stays on that line, and the title takes fewer lines than `full_title`
/// (the same title in the full header) did.
fn assert_compact_header(
    (back, title, number): (&str, &str, &str),
    full_title: Bounds<Pixels>,
    cx: &mut VisualTestContext,
) {
    let (link, heading, number_box) = (bounds(back, cx), bounds(title, cx), bounds(number, cx));
    assert!(
        link.right() <= heading.left()
            && link.center().y > heading.top()
            && link.center().y < heading.bottom(),
        "the back link sits beside the title: {link:?}, the title {heading:?}"
    );
    assert!(
        number_box.top() < heading.bottom() && number_box.right() <= heading.right() + px(0.5),
        "the number stays on the title's line: {number_box:?} in {heading:?}"
    );
    assert!(
        heading.size.height < full_title.size.height,
        "the title takes one line: {heading:?}, {full_title:?} in the full header"
    );
}

/// Asserts the back link's chevron and a wrapped `#number` start on the title's edge.
fn assert_back_link_and_number(back: &str, title: &str, number: &str, cx: &mut VisualTestContext) {
    let (link, heading, number_box) = (bounds(back, cx), bounds(title, cx), bounds(number, cx));
    let ink = chevron_ink(link);
    assert!(
        (ink - heading.left()).abs() < px(0.5),
        "the chevron's ink starts at {ink:?}, the title at {:?}",
        heading.left()
    );
    if number_box.top() > heading.top() + px(1.) {
        assert!(
            (number_box.left() - heading.left()).abs() < px(0.5),
            "a wrapped number starts on the title's edge: {number_box:?} in {heading:?}"
        );
    }
}

#[test]
fn the_pull_request_back_link_and_number_line_up_with_the_title_and_the_header_fits() {
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) =
        crate::pull_request_detail::signed_in(crate::pull_request_detail::conversation(), &mut app);
    crate::pull_request_detail::open(cx);
    for window in FULL_HEADER.into_iter().chain([SIZES[0]]) {
        resize(window, cx);
        if window.1 < 640. {
            resize(FULL_HEADER[0], cx);
            let full_title = bounds("pull-detail-title", cx);
            resize(window, cx);
            assert_compact_header(
                ("pull-back", "pull-detail-title", "pull-detail-number"),
                full_title,
                cx,
            );
        } else {
            assert_back_link_and_number("pull-back", "pull-detail-title", "pull-detail-number", cx);
        }
        // #1347's title is too long for one line with its number at 800 px.
        if window.0 < 900. && window.1 >= 640. {
            let (title, number) = (
                bounds("pull-detail-title", cx),
                bounds("pull-detail-number", cx),
            );
            assert!(
                number.top() > title.top() + px(1.),
                "at 800 px the number wraps under the title: {number:?} in {title:?}"
            );
        }
        let right = sheet_right(cx);
        for control in [
            "pull-back",
            "pull-review",
            "pull-copy-link",
            "pull-open-on-github",
            "pull-detail-checks-line",
            "pull-detail-diffstat",
        ] {
            let control_box = bounds(control, cx);
            assert!(
                control_box.right() <= right + px(0.5),
                "at {window:?} `{control}` stays in the sheet: {control_box:?}"
            );
        }
    }
}

#[test]
fn the_pull_request_state_and_checks_stay_on_the_bylines_first_line_when_it_wraps() {
    // A long head branch wraps the byline's phrases onto two lines at the smallest window.
    let exchanges = crate::pull_request_detail::conversation_with(|pull| {
        pull["headRefName"] = json!("fetch-scheduler-backs-off-after-rate-limits");
    });
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = crate::pull_request_detail::signed_in(exchanges, &mut app);
    crate::pull_request_detail::open(cx);
    resize(SIZES[0], cx);
    let (author, head) = (
        bounds("pull-detail-author", cx),
        bounds("pull-detail-head", cx),
    );
    assert!(
        head.top() >= author.bottom(),
        "at 800 px the byline wraps: {head:?} under {author:?}"
    );
    for beside in ["pull-detail-state", "pull-detail-checks-line"] {
        let centre = bounds(beside, cx).center().y;
        assert!(
            (centre - author.center().y).abs() < px(1.),
            "`{beside}` stays on the byline's first line ({centre:?} vs {author:?})"
        );
    }
}

/// The byline's second line ("from <branch>", the diffstat) starts where the first does: on
/// the page column, under the state pill, not indented by the pill's width.
#[test]
fn a_wrapped_byline_phrase_starts_on_the_page_column() {
    let exchanges = crate::pull_request_detail::conversation_with(|pull| {
        pull["headRefName"] = json!("fetch-scheduler-backs-off-after-rate-limits");
    });
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = crate::pull_request_detail::signed_in(exchanges, &mut app);
    crate::pull_request_detail::open(cx);
    resize(FULL_HEADER[0], cx);
    let (title, state, author, head) = (
        bounds("pull-detail-title", cx),
        bounds("pull-detail-state", cx),
        bounds("pull-detail-author", cx),
        bounds("pull-detail-head", cx),
    );
    assert!(
        head.top() >= author.bottom(),
        "at 800 px the byline wraps: {head:?} under {author:?}"
    );
    assert!(
        (state.left() - title.left()).abs() < px(0.5),
        "the pill starts on the page column: {state:?}, the title {title:?}"
    );
    assert!(
        (head.left() - title.left()).abs() < px(0.5),
        "the wrapped phrase starts on the page column: {head:?}, the title {title:?}"
    );
    assert!(
        author.left() > state.right(),
        "the first phrase stays beside the pill: {author:?} after {state:?}"
    );
}

/// GitHub keeps failing on the commit's checks: once the quiet retries are spent, the Checks
/// tab's message and its Retry button are centred in the page column, under the title, as
/// every placeholder is in the region it stands in for.
#[test]
fn a_message_on_the_checks_tab_is_centred_in_the_page_column() {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let mut exchanges = crate::pull_request_detail::conversation();
    let failing = crate::pull_requests::exchange(
        json!({
            "method": "GET",
            "url": format!(
                "https://api.github.com/repos/octocat/Hello-World/commits/{head}/check-runs?filter=latest&per_page=100"
            ),
        }),
        500,
        json!({ "message": "Server Error" }),
    );
    exchanges.extend(vec![failing; 3]);
    // Each try asks for the commit's statuses beside its check runs.
    let statuses = crate::pull_requests::commit_statuses(
        &format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}"),
        json!([]),
    );
    exchanges.extend(vec![statuses; 3]);
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = crate::pull_request_detail::signed_in(exchanges, &mut app);
    crate::pull_request_detail::open(cx);
    cx.simulate_keystrokes("alt-3");
    // Asked again after 2 s and 8 s without a word; the third failure is said.
    for wait in [2, 8] {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(wait));
        cx.run_until_parked();
    }
    for window in SIZES {
        resize(window, cx);
        let region = crate::placeholders::assert_centred("checks-problem", window, cx);
        let (title, retry) = (bounds("pull-detail-title", cx), bounds("checks-retry", cx));
        // The page column is centred in the sheet, so its middle is the sheet's.
        let sheet = bounds("sheet", cx);
        assert!(
            (region.center().x - sheet.center().x).abs() < px(1.),
            "at {window:?} the message is centred in the page column: {region:?} in {sheet:?}"
        );
        assert!(
            retry.top() > title.bottom(),
            "at {window:?} the message is under the title: {retry:?}, {title:?}"
        );
    }
}

/// The Files tab's tree gives way to the diff. Beside the sidebar's rail (what a small window
/// starts with) both fit and the tree has its full width; with the sidebar opened on the
/// smallest window they no longer do, and the tree narrows, no further than its minimum, so
/// the diff keeps the room it needs. The toolbar is one panel header high throughout.
#[test]
fn the_files_tab_gives_the_diff_the_room_on_a_small_window() {
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = crate::pull_files::signed_in(
        crate::pull_request_list::widgets(),
        crate::pull_files::github_files_tab(),
        &mut app,
    );
    crate::pull_files::open(cx);
    cx.simulate_keystrokes("alt-4");
    let measure = |cx: &mut VisualTestContext| {
        let toolbar = bounds("pull-files-toolbar", cx);
        assert_eq!(
            toolbar.size.height,
            metrics::PANEL_HEADER_HEIGHT,
            "the toolbar is one panel header high"
        );
        let (tab, tree, diff) = (
            bounds("pull-files", cx).size.width,
            bounds("pull-files-tree-column", cx).size.width,
            bounds("pull-files-diff", cx).size.width,
        );
        assert!(
            (tree + diff - tab).abs() < px(0.5),
            "the tree and the diff share the tab: {tree:?} + {diff:?} in {tab:?}"
        );
        (tab, tree, diff)
    };
    let both_fit = metrics::PULL_FILES_TREE_WIDTH + metrics::PULL_FILES_DIFF_MIN_WIDTH;
    for window in SIZES {
        resize(window, cx);
        let (tab, tree, _diff) = measure(cx);
        assert!(tab >= both_fit, "at {window:?} both fit: {tab:?}");
        assert_eq!(
            tree,
            metrics::PULL_FILES_TREE_WIDTH,
            "at {window:?} the tree has its full width"
        );
    }

    // The smallest window with the sidebar opened: the tab is too narrow for both.
    resize(SIZES[0], cx);
    cx.dispatch_action(lycoris_app::ToggleSidebar);
    redraw(cx);
    redraw(cx);
    let (tab, tree, diff) = measure(cx);
    assert!(
        tab < both_fit,
        "the opened sidebar squeezes the tab: {tab:?}"
    );
    assert!(
        tree < metrics::PULL_FILES_TREE_WIDTH && tree >= metrics::PULL_FILES_TREE_MIN_WIDTH,
        "the tree narrows, no further than its minimum: {tree:?}"
    );
    assert!(
        diff >= metrics::PULL_FILES_DIFF_MIN_WIDTH || tree == metrics::PULL_FILES_TREE_MIN_WIDTH,
        "the diff keeps its room until the tree is at its minimum: {diff:?} beside {tree:?}"
    );
    assert!(
        diff > tree,
        "the diff is the wider of the two: {diff:?} vs {tree:?}"
    );
}

#[test]
fn the_issue_back_link_and_number_line_up_with_the_title() {
    let title = "Fetch scheduler stalls after the laptop sleeps and never wakes up until a restart";
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&[row(12, title)], true),
            detail_probe(12),
            detail(12, title, "OPEN", None),
        ],
        &mut app,
    );
    cx.simulate_keystrokes("ctrl-4");
    redraw(cx);
    cx.simulate_keystrokes("enter");
    redraw(cx);
    for window in FULL_HEADER {
        resize(window, cx);
        assert_back_link_and_number(
            "issue-back",
            "issue-detail-title",
            "issue-detail-number",
            cx,
        );
    }
    resize(FULL_HEADER[0], cx);
    let (heading, number) = (
        bounds("issue-detail-title", cx),
        bounds("issue-detail-number", cx),
    );
    assert!(
        number.top() > heading.top() + px(1.),
        "at 800 px the number wraps under the title: {number:?} in {heading:?}"
    );
    resize(SIZES[0], cx);
    assert_compact_header(
        ("issue-back", "issue-detail-title", "issue-detail-number"),
        heading,
        cx,
    );
}

/// Three stashes; the newest has a long title.
fn stashes() -> TestRepo {
    TestRepo::script(
        "write README.md base
         commit Initial commit
         write README.md one
         git stash push -m 'half-done parser'
         write README.md two
         git stash push -m 'Token kinds'
         write README.md three
         git stash push",
    )
}

#[test]
fn a_stash_keeps_its_title_beside_or_above_its_actions_at_every_width() {
    let (mut app, _check) = real_text();
    let (app, _transport, cx) = open_app(Some(stashes()), &[], None, &mut app);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Stashes, window, cx);
    });
    redraw(cx);
    for window in SIZES {
        resize(window, cx);
        let (title, actions) = (bounds("stash-title", cx), bounds("stash-actions", cx));
        assert!(
            !overlap(title, actions),
            "at {window:?} the actions leave the title alone: {title:?} and {actions:?}"
        );
        assert!(
            title.size.width >= metrics::STASH_TITLE_MIN_WIDTH - px(0.5),
            "at {window:?} the title keeps its room: {title:?}"
        );
        assert!(
            actions.right() <= sheet_right(cx) + px(0.5),
            "at {window:?} the actions stay in the sheet: {actions:?}"
        );
        // At the smallest window the actions wrap under the title, the first label on its
        // edge.
        if window.0 < 900. {
            assert!(
                actions.top() >= title.bottom(),
                "at {window:?} the actions wrap under the title: {actions:?} under {title:?}"
            );
            // "Compare with working tree" leads the actions.
            let label =
                bounds("stash-compare", cx).left() + metrics::BUTTON_PADDING_MD + metrics::HAIRLINE;
            assert!(
                (label - title.left()).abs() < px(0.5),
                "the first action's label starts at {label:?}, the title at {:?}",
                title.left()
            );
        }
    }
    // On the laptop window the actions sit beside the title, in the 44 px header.
    let header = bounds("stash-header", cx);
    assert_eq!(header.size.height, metrics::PANEL_HEADER_HEIGHT);
}

#[test]
fn a_run_keeps_its_title_and_its_log_room_at_the_smallest_window() {
    let runs = [run(30, 5, "completed", Some("failure"))];
    // The screen reads the repository (what the account may do there), and its list and the
    // sidebar badge share one read of `main`'s runs (as `images_prompts_and_runs::open_run_30`).
    let mut exchanges = vec![repository(), runs_on_main(&runs), workflows()];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = signed_in(widgets(), exchanges, &mut app);
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenRun {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "ada".to_owned(),
                    name: "widgets".to_owned(),
                },
                run_id: 30,
                job_id: Some(40),
            }),
            cx,
        );
    });
    redraw(cx);
    for window in SIZES {
        resize(window, cx);
        let (title, actions) = (
            bounds("actions-detail-title", cx),
            bounds("actions-detail-actions", cx),
        );
        assert!(
            !overlap(title, actions),
            "at {window:?} the buttons leave the title alone: {title:?} and {actions:?}"
        );
        assert!(
            title.size.width >= metrics::RUN_TITLE_MIN_WIDTH - px(0.5),
            "at {window:?} the title keeps its room: {title:?}"
        );
        let right = sheet_right(cx);
        for part in ["actions-detail-actions", "actions-log-pane"] {
            let part_box = bounds(part, cx);
            assert!(
                part_box.right() <= right + px(0.5),
                "at {window:?} `{part}` stays in the sheet: {part_box:?}"
            );
        }
        let log = bounds("actions-log-pane", cx);
        assert!(
            log.size.width >= metrics::RUN_LOG_MIN_WIDTH - px(0.5),
            "at {window:?} the log keeps its room: {log:?}"
        );
        for button in ["actions-rerun-job", "actions-copy-log", "actions-save-log"] {
            let button_box = bounds(button, cx);
            assert!(
                button_box.right() <= log.right() + px(0.5),
                "at {window:?} `{button}` stands whole in the log: {button_box:?} in {log:?}"
            );
        }
    }
}

/// A window too short for the rows each list shows, so every one overflows.
const SHORT: (f32, f32) = (800., 380.);

#[test]
fn the_issue_and_pull_request_lists_show_a_scrollbar_while_they_overflow() {
    let issues: Vec<_> = (1..=8).map(|number| row(number, "A widget bug")).collect();
    let pulls: Vec<_> = (1..=8)
        .map(|number| crate::pull_request_list::node(number, "Spin the widget"))
        .collect();
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = signed_in(
        widgets(),
        vec![
            probe(),
            open_page(&issues, true),
            repository(),
            crate::pull_request_list::probe(),
            crate::pull_request_list::open_page(pulls, 8, None, None),
            crate::pull_request_list::search(crate::pull_request_list::REVIEW_SEARCH, Vec::new()),
        ],
        &mut app,
    );
    resize(SHORT, cx);
    cx.simulate_keystrokes("ctrl-4");
    redraw(cx);
    assert!(
        drawn("issue-rows-scrollbar", cx),
        "the issue list shows a scrollbar"
    );
    cx.simulate_keystrokes("ctrl-3");
    redraw(cx);
    assert!(
        drawn("pull-list-scrollbar", cx),
        "the pull request list shows a scrollbar"
    );
}

#[test]
fn the_runs_list_shows_a_scrollbar_while_it_overflows() {
    // Ten workflows, each with its newest run (the list's default view).
    let runs: Vec<_> = (21..=30)
        .map(|id| run(id, id, "completed", Some("success")))
        .collect();
    let (mut app, _check) = real_text();
    let (_app, _transport, cx) = signed_in(
        widgets(),
        // The list and the sidebar badge share one read of `main`'s runs; the screen reads
        // the repository for what the account may do there, and the detail of the run the
        // list selects (21, its first row).
        [
            vec![repository(), runs_on_main(&runs), workflows()],
            finished_run_without_jobs(21, 21, "success"),
        ]
        .concat(),
        &mut app,
    );
    resize(SHORT, cx);
    cx.simulate_keystrokes("ctrl-5");
    redraw(cx);
    assert!(
        drawn("actions-rows-scrollbar", cx),
        "the runs list shows a scrollbar"
    );
}

#[test]
fn the_stash_list_changes_list_and_settings_show_a_scrollbar_while_they_overflow() {
    let mut script = String::from("write README.md base\ncommit Initial commit\n");
    for index in 0..10 {
        let _ = writeln!(
            script,
            "write README.md change {index}\ngit stash push -m 'stash {index}'"
        );
    }
    for index in 0..20 {
        let _ = writeln!(script, "write file-{index}.txt new");
    }
    let (mut app, _check) = real_text();
    let (app, _transport, cx) = open_app(Some(TestRepo::script(&script)), &[], None, &mut app);
    resize(SHORT, cx);
    for (screen, scrollbar) in [
        (Screen::Stashes, "stash-list-scrollbar"),
        (Screen::Changes, "changes-list-scrollbar"),
        (Screen::Settings, "settings-scrollbar"),
    ] {
        app.shell.update_in(cx, |shell, window, cx| {
            shell.navigate(screen, window, cx);
        });
        redraw(cx);
        redraw(cx);
        assert!(drawn(scrollbar, cx), "{screen:?} shows `{scrollbar}`");
        assert!(
            bounds(scrollbar, cx).bottom() <= window_height(cx),
            "`{scrollbar}` is inside the window"
        );
    }
}

/// A branch name far wider than the smallest window: the branch button shortens its label,
/// so the palette trigger and the window controls stay in the title bar.
#[test]
fn a_long_branch_name_leaves_the_title_bar_controls_in_the_window() {
    let branch = "feature/teach-the-scheduler-to-back-off-when-the-remote-is-rate-limited-\
                  and-to-retry-the-request-later-with-a-jittered-delay-instead-of-at-once";
    let repo = TestRepo::script(&format!(
        "write README.md base\ncommit Initial commit\ngit switch -q -c {branch}"
    ));
    let (mut app, _check) = real_text();
    app.update(|cx| cx.set_global(lycoris_app::ForceClientDecorations(true)));
    let (_app, _transport, cx) = open_app(Some(repo), &[], None, &mut app);
    resize(SIZES[0], cx);
    let titlebar = bounds("titlebar", cx);
    let button = bounds("branch-switcher-button", cx);
    let trigger = bounds("palette-trigger", cx);
    assert!(
        button.right() <= trigger.left(),
        "the branch button ends before the palette trigger: {button:?} and {trigger:?}"
    );
    for control in ["palette-trigger", "close"] {
        let control_bounds = bounds(control, cx);
        assert!(
            control_bounds.right() <= titlebar.right() + px(0.5),
            "`{control}` is inside the title bar: {control_bounds:?} in {titlebar:?}"
        );
    }
}
