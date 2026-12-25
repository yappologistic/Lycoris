//! What History rows and the commit page show beyond the commit itself: the pull request
//! badge of a row (read from the summary, no request).

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::history::{HistoryScreen, Show};
use lycoris_app::pull_requests::OpenPullRequest;

use crate::support::TestApp;

/// Three commits: a squash merge's title, a plain one, and a merge commit's title on top.
const TITLES: &str = "write a.txt 1\ncommit Fix the parser (#12)
write a.txt 2\ncommit A plain change
write b.txt 1\ncommit Merge pull request #7 from ada/topic";

fn history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// Takes every `OpenPullRequest` in place of the app's own handler (which would open the
/// pull request's screen, or the browser without an account) and returns what it took.
fn opened(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<(String, u64)>>> {
    let taken = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&taken);
    cx.update(|_, cx| {
        cx.on_action(move |action: &OpenPullRequest, _| {
            sink.borrow_mut().push((
                format!(
                    "{}/{}/{}",
                    action.repo.host, action.repo.owner, action.repo.name
                ),
                action.number,
            ));
        });
    });
    taken
}

#[gpui::test]
fn a_row_shows_the_pull_request_its_summary_names_and_opens_it(cx: &mut TestAppContext) {
    let script = format!("git remote add origin https://github.com/ada/widgets.git\n{TITLES}");
    let (app, cx) = TestApp::with_repo(&script, cx);
    let screen = history(&app, cx);
    let taken = opened(cx);

    // Both shapes of title show their number; the plain commit shows none.
    let squash = cx
        .debug_bounds("pull-badge #12")
        .expect("the squash merge's row shows #12");
    assert!(cx.debug_bounds("pull-badge #7").is_some());
    let head = screen.read_with(cx, HistoryScreen::detail_commit);
    assert_eq!(screen.read_with(cx, HistoryScreen::cursor_pull), Some(7));

    // A click on the badge opens the pull request and leaves the selection alone.
    cx.simulate_click(squash.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(*taken.borrow(), [("github.com/ada/widgets".to_owned(), 12)]);
    assert_eq!(screen.read_with(cx, HistoryScreen::detail_commit), head);

    // P opens the selected commit's.
    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    assert_eq!(
        taken.borrow().last(),
        Some(&("github.com/ada/widgets".to_owned(), 7))
    );

    // The commit without a number: no badge, and P does nothing.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(screen.read_with(cx, HistoryScreen::cursor_pull), None);
    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    assert_eq!(taken.borrow().len(), 2);
}

#[gpui::test]
fn without_a_github_remote_no_row_shows_a_badge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TITLES, cx);
    let screen = history(&app, cx);
    assert!(cx.debug_bounds("pull-badge #12").is_none());
    assert!(cx.debug_bounds("pull-badge #7").is_none());
    assert_eq!(screen.read_with(cx, HistoryScreen::cursor_pull), None);
}

// The commit page's extras.

/// Fifty commits on `main` of a GitHub repository, with the branch `topic` and the tag
/// `v1.0` at the eleventh newest.
fn fifty_commits() -> String {
    let mut script = String::from("git remote add origin https://github.com/ada/widgets.git\n");
    for index in 1..=50 {
        // Writing into a `String` cannot fail.
        let _ = writeln!(script, "write a.txt {index}\ncommit Change {index}");
    }
    script.push_str("git branch topic HEAD~10\ngit tag v1.0 HEAD~10");
    script
}

/// The `for-each-ref … --contains` runs since log position `since`.
fn containment_reads_since(since: u64) -> usize {
    lycoris_git::command_log()
        .entries()
        .into_iter()
        .filter(|entry| {
            entry.sequence > since
                && entry.line.contains("for-each-ref")
                && entry.line.contains("--contains")
        })
        .count()
}

#[gpui::test]
fn arrowing_reads_nothing_and_show_branches_and_tags_lists_what_git_lists(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&fifty_commits(), cx);
    let screen = history(&app, cx);
    let since = lycoris_git::command_log().recorded();

    // Over every commit, with the detail following: no containment read.
    for _ in 0..49 {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }
    assert_eq!(containment_reads_since(since), 0, "arrowing never asks");
    let loaded = screen.read_with(cx, HistoryScreen::loaded_commits);
    assert_eq!(loaded.len(), 50);
    assert_eq!(
        screen.read_with(cx, HistoryScreen::detail_commit),
        loaded.last().copied()
    );

    // The eleventh newest: asked for, it lists what git lists.
    let commit = loaded[10];
    screen.update_in(cx, |screen, window, cx| {
        screen.select_commit(commit, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(screen.read_with(cx, HistoryScreen::detail_branches), None);
    let button = cx
        .debug_bounds("commit-contained-show")
        .expect("the Branches row offers the button");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(containment_reads_since(since) > 0);
    let git = |args: &[&str]| -> Vec<String> {
        app.repo
            .as_ref()
            .expect("the app's repository")
            .git(args)
            .lines()
            .map(str::to_owned)
            .filter(|line| !line.is_empty())
            .collect()
    };
    let sha = commit.to_string();
    let branches = git(&[
        "branch",
        "-a",
        "--format=%(refname:short)",
        "--contains",
        &sha,
    ]);
    let tags = git(&["tag", "--contains", &sha]);
    assert_eq!(branches, ["main", "topic"]);
    assert_eq!(tags, ["v1.0"]);
    assert_eq!(
        screen.read_with(cx, HistoryScreen::detail_branches),
        Some(format!(
            "{} \u{b7} {}",
            branches.join(", "),
            tags.join(", ")
        ))
    );

    // Another commit forgets the answer and shows the button again.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(screen.read_with(cx, HistoryScreen::detail_branches), None);
    assert!(cx.debug_bounds("commit-contained-show").is_some());
}

#[gpui::test]
fn copy_link_copies_the_commits_page_on_github(cx: &mut TestAppContext) {
    let script = format!("git remote add origin https://github.com/ada/widgets.git\n{TITLES}");
    let (app, cx) = TestApp::with_repo(&script, cx);
    let screen = history(&app, cx);
    let head = screen
        .read_with(cx, HistoryScreen::detail_commit)
        .expect("the head commit is shown");
    let button = cx
        .debug_bounds("copy-link")
        .expect("Copy link beside Copy SHA");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(format!("https://github.com/ada/widgets/commit/{head}"))
    );
}

#[gpui::test]
fn without_a_github_remote_there_is_no_link_and_no_pull_request_row(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TITLES, cx);
    let _screen = history(&app, cx);
    assert!(cx.debug_bounds("copy-sha").is_some());
    assert!(cx.debug_bounds("copy-link").is_none());
    assert!(cx.debug_bounds("commit-checks-toggle").is_none());
    assert!(cx.debug_bounds("commit-contained-show").is_some());
}

// Shallow clones: "History is shallow. Fetch more".

/// A `--depth 5` clone of a twelve-commit repository, and that repository.
fn shallow_clone() -> (lycoris_testkit::TestRepo, lycoris_testkit::TestRepo) {
    let mut script = String::new();
    for index in 1..=12 {
        // Writing into a `String` cannot fail.
        let _ = writeln!(script, "write a.txt {index}\ncommit Change {index}");
    }
    let origin = lycoris_testkit::TestRepo::script(script.trim_end());
    // `--depth 5` as a fetch into a fresh repository: what `git clone --depth 5` sets up.
    let clone = lycoris_testkit::TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["remote", "add", "origin", &url]);
    clone.git(&["fetch", "-q", "--depth", "5", "origin"]);
    clone.git(&["checkout", "-q", "-B", "main", "--track", "origin/main"]);
    (origin, clone)
}

fn is_shallow(app: &TestApp) -> String {
    app.repo
        .as_ref()
        .expect("the app's repository")
        .git(&["rev-parse", "--is-shallow-repository"])
        .trim()
        .to_owned()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn fetch_more_deepens_a_shallow_clone_and_the_row_goes_once_it_is_whole(cx: &mut TestAppContext) {
    let (_origin, clone) = shallow_clone();
    let (app, cx) = TestApp::with(clone, cx);
    let screen = history(&app, cx);
    assert_eq!(is_shallow(&app), "true");
    assert_eq!(screen.read_with(cx, HistoryScreen::loaded_commits).len(), 5);
    assert!(cx.debug_bounds("history-shallow").is_some());

    click("history-fetch-more", cx);
    assert_eq!(is_shallow(&app), "false", "500 more reach the root");
    assert_eq!(
        screen.read_with(cx, HistoryScreen::loaded_commits).len(),
        12
    );
    assert!(cx.debug_bounds("history-shallow").is_none());
}

#[gpui::test]
fn fetch_all_asks_first_and_unshallows_the_clone(cx: &mut TestAppContext) {
    let (_origin, clone) = shallow_clone();
    let (app, cx) = TestApp::with(clone, cx);
    let screen = history(&app, cx);

    // Cancel leaves the clone as it was.
    click("history-fetch-all", cx);
    assert!(cx.debug_bounds("confirm-dialog").is_some());
    click("confirm-cancel", cx);
    assert_eq!(is_shallow(&app), "true");
    assert!(cx.debug_bounds("history-shallow").is_some());

    click("history-fetch-all", cx);
    click("confirm-accept", cx);
    assert_eq!(is_shallow(&app), "false");
    assert_eq!(
        screen.read_with(cx, HistoryScreen::loaded_commits).len(),
        12
    );
    assert!(cx.debug_bounds("history-shallow").is_none());
}

/// "Edit history from here…" on the oldest commit of a shallow clone says why it cannot be
/// edited and what to do, and no editor opens.
#[gpui::test]
fn editing_from_the_cut_of_a_shallow_clone_says_to_fetch_the_rest_first(cx: &mut TestAppContext) {
    let (_origin, clone) = shallow_clone();
    let (app, cx) = TestApp::with(clone, cx);
    let _screen = history(&app, cx);
    let oldest = app.repo().git(&["rev-parse", "--short=7", "HEAD~4"]);

    // What History dispatches for a row without parents.
    cx.dispatch_action(lycoris_app::rebase_editor::Open {
        base: lycoris_app::rebase_editor::EditBase::Root,
    });
    cx.run_until_parked();
    let titles: Vec<String> = crate::support::notices(cx).read_with(cx, |notices, _| {
        let titles = notices.notices().iter();
        titles.map(|notice| notice.title.to_string()).collect()
    });
    assert_eq!(
        titles,
        [format!(
            "This clone has only part of the history, and {} is the oldest commit it has. \
             Changing that commit would cut the branch off from the commits before it. Fetch the \
             rest of the history first (\u{201c}Fetch all\u{201d}, at the end of the History \
             list).",
            oldest.trim()
        )]
    );
    assert!(
        crate::operations::dialog::<lycoris_app::rebase_editor::RebaseEditor>(&app, cx).is_none()
    );
}

#[gpui::test]
fn a_whole_clone_shows_no_shallow_row(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TITLES, cx);
    let _screen = history(&app, cx);
    assert_eq!(is_shallow(&app), "false");
    assert!(cx.debug_bounds("history-shallow").is_none());
}

// The commit page's extra row at the smallest window.

/// At the smallest window and compact density a clamped body's "Show more" under a two-line
/// summary stays above
/// the commit's rows, now four with "Branches": the message gives way only down to its
/// summary and toggle.
#[gpui::test]
fn at_the_smallest_window_show_more_stays_above_the_commit_rows(cx: &mut TestAppContext) {
    let body = (1..=20).fold(String::new(), |mut body, line| {
        // Writing into a `String` cannot fail.
        let _ = write!(body, "\\nBody line {line} explains a little more.");
        body
    });
    let repo = lycoris_testkit::TestRepo::script(&format!(
        "write .git/LONG_MESSAGE Back off fetches when the remote is rate limited\\n{body}
         write a.txt zero
         git add -A
         git commit -q -F .git/LONG_MESSAGE"
    ));
    let (app, cx) = TestApp::with(repo, cx);
    // Shorter than the smallest window: the test platform's text is a little shorter than the
    // real one, which overlapped at the smallest window itself (and in the comparison sheet,
    // whose detail is shorter still).
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(400.)));
    // Compact density, where the window has the least room left for the message.
    cx.update(|_, cx| {
        let settings = lycoris_app::AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.appearance.density = lycoris_store::DensitySetting::Compact,
                cx,
            );
        });
    });
    history(&app, cx);
    // The detail measures the body against its clamp on one frame and offers "Show more"
    // on the next.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let toggle = cx
        .debug_bounds("commit-body-toggle")
        .expect("the long body offers Show more");
    let sha = cx.debug_bounds("commit-sha").expect("the commit row shows");
    // The author's row lies between the toggle and the commit's.
    let author_top = sha.top() - lycoris_theme::metrics::DETAIL_META_ROW_HEIGHT;
    assert!(
        toggle.bottom() <= author_top + gpui::px(0.5),
        "Show more ends at {:?}, under the author's row at {author_top:?}",
        toggle.bottom()
    );
}

// Lane hover.

/// `main` merges `topic` (two commits) after a commit of its own.
const MERGED_TOPIC: &str = "write a.txt 0
commit base
branch topic
switch topic
write t.txt 1
commit topic one
write t.txt 2
commit topic two
switch main
write a.txt 1
commit main one
git merge -q --no-ff topic -m \"Merge topic\"";

/// `git rev-list <revs>` as object ids, newest first.
fn rev_list(app: &TestApp, revs: &[&str]) -> Vec<lycoris_git::Oid> {
    app.repo()
        .git(&[&["rev-list", "--topo-order"], revs].concat())
        .lines()
        .map(|line| line.parse().expect("an object id"))
        .collect()
}

/// `selector` as the `'static` name `debug_bounds` takes (leaked: a test's few selectors).
fn selector_of(selector: &str) -> &'static str {
    Box::leak(selector.to_owned().into_boxed_str())
}

/// Moves the pointer to the middle of the hover target `selector`.
fn hover(selector: &str, cx: &mut VisualTestContext) {
    let target = cx
        .debug_bounds(selector_of(selector))
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_mouse_move(target.center(), None, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn hovering_a_graph_column_highlights_that_lane_and_reads_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGED_TOPIC, cx);
    let screen = history(&app, cx);
    let rows = screen.read_with(cx, HistoryScreen::loaded_commits);
    let topic = rev_list(&app, &["main^2", "^main^1"]);
    let first_parents = rev_list(&app, &["--first-parent", "main"]);
    let lane =
        |cx: &mut VisualTestContext| screen.read_with(cx, HistoryScreen::hovered_lane_commits);
    let since = lycoris_git::command_log().recorded();
    let laid_out = screen.read_with(cx, HistoryScreen::rows_laid_out);

    // The topic's own commit, in the second column: the topic's lane is its two commits.
    let row = rows
        .iter()
        .position(|oid| *oid == topic[0])
        .expect("topic two is listed");
    hover(&format!("lane-hover {row} 1"), cx);
    assert_eq!(lane(cx), Some(topic.clone()), "the topic's lane");
    // Its tip's chip is ringed, in its own row.
    let ring = cx
        .debug_bounds("lane-tip-chip topic")
        .expect("the topic's tip chip is ringed");
    let tip_row = cx.debug_bounds(selector_of(&format!("lane-hover {row} 0")));
    assert!(
        tip_row.is_some_and(|cell| (ring.center().y - cell.center().y).abs() < gpui::px(1.)),
        "the ring is on topic two's row"
    );
    // Moving within the column changes nothing.
    let target = cx
        .debug_bounds(selector_of(&format!("lane-hover {row} 1")))
        .expect("drawn");
    let nudged = target.center() + gpui::point(gpui::px(1.), gpui::px(2.));
    cx.simulate_mouse_move(nudged, None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(lane(cx), Some(topic));

    // The first column of the merge is main's lane: every first parent.
    hover("lane-hover 0 0", cx);
    assert_eq!(lane(cx), Some(first_parents), "main's lane");
    assert!(
        cx.debug_bounds("lane-tip-chip main").is_some(),
        "main's tip chip is ringed"
    );
    assert!(
        cx.debug_bounds("lane-tip-chip topic").is_none(),
        "one lane's tip at a time"
    );

    // Off the graph, nothing is highlighted.
    let summary = cx.debug_bounds("commit-summary").expect("the detail shows");
    cx.simulate_mouse_move(summary.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(lane(cx), None, "leaving the graph clears the lane");
    assert!(
        cx.debug_bounds("lane-tip-chip main").is_none(),
        "and its ring"
    );

    assert_eq!(
        lycoris_git::command_log().recorded(),
        since,
        "hovering ran no git"
    );
    assert_eq!(
        screen.read_with(cx, HistoryScreen::rows_laid_out),
        laid_out,
        "hovering laid no lane out again"
    );
}

/// The list draws again only when the highlighted lane changes. Moving within
/// a column, or between rows the same lane passes through, draws nothing; nor does entering
/// an empty column once the lane was cleared.
#[gpui::test]
fn moving_over_the_graph_redraws_only_when_the_lane_changes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGED_TOPIC, cx);
    let screen = history(&app, cx);
    let redraws = |cx: &mut VisualTestContext| screen.read_with(cx, HistoryScreen::lane_redraws);
    let lane =
        |cx: &mut VisualTestContext| screen.read_with(cx, HistoryScreen::hovered_lane_commits);
    let first_parents = rev_list(&app, &["--first-parent", "main"]);

    hover("lane-hover 0 0", cx);
    assert_eq!(lane(cx), Some(first_parents.clone()), "main's lane");
    let after_first = redraws(cx);
    assert_eq!(after_first, 1, "one change of lane, one redraw");

    // Main's lane runs down the first column: the next row's first column is the same lane.
    hover("lane-hover 1 0", cx);
    assert_eq!(lane(cx), Some(first_parents), "still main's lane");
    let target = cx.debug_bounds("lane-hover 1 0").expect("drawn");
    cx.simulate_mouse_move(
        target.center() + gpui::point(gpui::px(1.), gpui::px(1.)),
        None,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        redraws(cx),
        after_first,
        "the same lane: nothing drawn again"
    );

    // Off the graph the lane clears (one redraw); back onto nothing-lit, nothing more.
    let summary = cx.debug_bounds("commit-summary").expect("the detail shows");
    cx.simulate_mouse_move(summary.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(lane(cx), None);
    assert_eq!(redraws(cx), after_first + 1, "cleared once");
    cx.simulate_mouse_move(
        summary.center() + gpui::point(gpui::px(2.), gpui::px(0.)),
        None,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(redraws(cx), after_first + 1, "nothing to clear twice");
}

/// `count` feature branches forked from consecutive commits of main and merged into main
/// one after another, as work done in parallel lands: `count` branch lines run side by
/// side through the merges. The reported bug: only about seven of them were drawn.
fn parallel_features(count: usize) -> String {
    let mut script = String::from("write a.txt 0\ncommit base\n");
    for n in 1..=count {
        writeln!(
            script,
            "write m.txt {n}\ncommit main {n}\nbranch feature-{n:02}"
        )
        .unwrap();
    }
    for n in 1..=count {
        writeln!(
            script,
            "switch feature-{n:02}\nwrite f{n}.txt 1\ncommit feature {n}\nswitch main\n\
             git merge -q --no-ff feature-{n:02} -m \"Merge feature-{n:02}\""
        )
        .unwrap();
    }
    script
}

/// Sends a wheel movement of `delta` over `position`, with `modifiers` held.
fn wheel(
    position: gpui::Point<gpui::Pixels>,
    delta: (f32, f32),
    modifiers: Modifiers,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(delta.0), gpui::px(delta.1))),
                modifiers,
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
}

#[gpui::test]
fn every_lane_of_twenty_five_merged_branches_is_drawn_or_one_scroll_away(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&parallel_features(25), cx);
    let screen = history(&app, cx);
    let shown = |cx: &mut VisualTestContext| screen.read_with(cx, HistoryScreen::graph_shown_lanes);
    let scrolls = |cx: &mut VisualTestContext| screen.read_with(cx, HistoryScreen::graph_scrolls);
    let column = |cx: &mut VisualTestContext| {
        screen
            .read_with(cx, HistoryScreen::cursor_graph_column)
            .expect("a commit is selected")
    };
    let set_width = |width: f32, cx: &mut VisualTestContext| {
        screen.update(cx, |screen, cx| screen.set_list_width(gpui::px(width), cx));
        cx.run_until_parked();
        let gutter = screen.read_with(cx, HistoryScreen::graph_gutter_width);
        assert!(
            gutter <= gpui::px(width * 0.4),
            "the gutter leaves the text 60% of a {width} px list: {gutter:?}"
        );
    };
    let select = |oid: lycoris_git::Oid, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            screen.update(cx, |screen, cx| screen.select_commit(oid, window, cx));
        });
        cx.run_until_parked();
    };
    // The oldest branch's commit sits in the rightmost of the 26 columns.
    let oldest = rev_list(&app, &["-1", "feature-01"])[0];

    // The widest list shows all 26 lanes at once, the oldest branch's included.
    set_width(720., cx);
    select(oldest, cx);
    let far = column(cx);
    assert!(far >= 25, "the oldest branch is in column {far}");
    assert!(!scrolls(cx));
    assert_eq!(shown(cx), 0..far + 1);
    let rows = screen.read_with(cx, HistoryScreen::loaded_commits);
    let row = rows.iter().position(|oid| *oid == oldest).expect("loaded");
    assert!(
        cx.debug_bounds(selector_of(&format!("lane-hover {row} {far}")))
            .is_some(),
        "the far lane is drawn"
    );

    // The default list cannot fit them: the graph scrolls, and the selected commit's lane
    // stays in view as the list narrows.
    set_width(432., cx);
    assert!(scrolls(cx));
    assert!(shown(cx).contains(&far), "{:?}", shown(cx));
    assert!(
        shown(cx).len() >= 16,
        "most lanes fit at once: {:?}",
        shown(cx)
    );

    // A sideways swipe over the graph moves it by whole lanes; Shift and the wheel too.
    let before = shown(cx);
    let target = cx
        .debug_bounds(selector_of(&format!("lane-hover {row} {far}")))
        .expect("the selected commit's lane is drawn")
        .center();
    wheel(target, (40., 0.), Modifiers::none(), cx);
    let swiped = shown(cx);
    assert!(swiped.start < before.start, "{before:?} -> {swiped:?}");
    let target = cx
        .debug_bounds(selector_of(&format!("lane-hover {row} {}", swiped.start)))
        .expect("drawn")
        .center();
    wheel(target, (0., -40.), Modifiers::shift(), cx);
    assert!(
        shown(cx).start > swiped.start,
        "Shift and the wheel move it back"
    );

    // Swiped away from the selected commit's lane, the window stays where it was put when a
    // refresh keeps the same commit selected and when the list's width changes; only a new
    // selection brings the cursor's lane back into view.
    wheel(target, (4000., 0.), Modifiers::none(), cx);
    let away = shown(cx);
    assert!(
        !away.contains(&far),
        "swiped away from the selected lane: {away:?}"
    );
    cx.dispatch_action(lycoris_app::Refresh);
    cx.run_until_parked();
    assert_eq!(
        screen.read_with(cx, HistoryScreen::selected_commits),
        [oldest]
    );
    assert_eq!(shown(cx), away, "a refresh keeps the window");
    set_width(440., cx);
    assert_eq!(
        shown(cx).start,
        away.start,
        "a width change keeps a window scrolled away from the cursor"
    );
    select(oldest, cx);
    assert!(
        shown(cx).contains(&far),
        "selecting brings the lane back: {:?}",
        shown(cx)
    );

    // Every commit, stepped through with the keyboard, has its lane in view, at the default
    // width and at the narrowest.
    for width in [432., 320.] {
        set_width(width, cx);
        select(rows[0], cx);
        for step in 0..rows.len() {
            let at = column(cx);
            assert!(
                shown(cx).contains(&at),
                "{width} px, row {step}: column {at} not in {:?}",
                shown(cx)
            );
            cx.simulate_keystrokes("down");
        }
    }
}

/// A reload (here a change of scope; a fetch or a commit does the same) keeps the selected
/// commit when it lies beyond the first page the new walk reads: pages are read until it
/// arrives. Before, the row it had was selected again, clamped to the first page: another
/// commit.
#[gpui::test]
fn a_reload_keeps_a_selection_beyond_the_first_page(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(crate::history::large_repository(1_500), cx);
    let screen = history(&app, cx);
    let deep: lycoris_git::Oid = app
        .repo()
        .git(&["rev-list", "-n", "1", "HEAD~1200"])
        .trim()
        .parse()
        .unwrap();
    cx.update(|window, cx| {
        screen.update(cx, |screen, cx| screen.select_commit(deep, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        screen.read_with(cx, HistoryScreen::selected_commits),
        [deep]
    );

    screen.update(cx, |screen, cx| {
        screen.set_scope(lycoris_app::history::Scope::All, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        screen.read_with(cx, HistoryScreen::selected_commits),
        [deep],
        "the same commit is selected after the reload"
    );
}

/// A reload whose selected commit left the walk (here a narrower scope; an amend or a
/// rebase made in a terminal does the same) looks for it only two pages past its old row.
/// Before, the pages were read to the end of the history for a commit that was never
/// coming (every commit of a long history, on each such reload), and no row was selected
/// once it ended.
#[gpui::test]
fn a_reload_stops_looking_for_a_selected_commit_that_left_the_walk(cx: &mut TestAppContext) {
    let repo = crate::history::large_repository(3_000);
    // A commit on a branch of its own beside main: only "All branches" shows it.
    let tree = repo.rev_parse("HEAD^{tree}");
    let side = repo.git(&["commit-tree", &tree, "-p", "HEAD~2", "-m", "side"]);
    repo.git(&["update-ref", "refs/heads/side", side.trim()]);
    repo.git(&["commit-graph", "write", "--reachable"]);
    let side: lycoris_git::Oid = side.trim().parse().unwrap();
    let (app, cx) = TestApp::with(repo, cx);
    let screen = history(&app, cx);
    screen.update(cx, |screen, cx| {
        screen.set_scope(lycoris_app::history::Scope::All, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        screen.update(cx, |screen, cx| screen.select_commit(side, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        screen.read_with(cx, HistoryScreen::selected_commits),
        [side]
    );
    let row = screen
        .read_with(cx, HistoryScreen::loaded_commits)
        .iter()
        .position(|oid| *oid == side)
        .expect("the side commit is loaded");

    screen.update(cx, |screen, cx| {
        screen.set_scope(lycoris_app::history::Scope::Current, cx);
    });
    cx.run_until_parked();
    let loaded = screen.read_with(cx, HistoryScreen::loaded_commits);
    assert!(
        !loaded.contains(&side),
        "the current branch does not have it"
    );
    assert!(
        loaded.len() <= row + 1_500,
        "the search stops with the page that reaches two pages past the old row, not at the \
         end of the history: {} rows read",
        loaded.len()
    );
    assert_eq!(
        screen.read_with(cx, HistoryScreen::selected_commits),
        [loaded[row]],
        "the row selected before is selected again"
    );
}
