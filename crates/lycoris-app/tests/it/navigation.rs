//! Back and forward over the full app: Alt+← and Alt+→ and the mouse's back and
//! forward buttons return to the screen, the item and the selection shown before (History's
//! commit, Changes' file, a pull request's tab); a selection is an entry only once it has
//! rested; and a pull request gone back to is the kept one, drawn complete in its first
//! frame while GitHub has answered nothing.
//!
//! GitHub answers are the fixtures of `pull_request_detail`; nothing goes to the network.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Entity, Modifiers, MouseButton, NavigationDirection, TestAppContext, VisualTestContext, point,
    px,
};
use lycoris_app::changes::Changes;
use lycoris_app::history::HistoryScreen;
use lycoris_app::pull_request_list::{DetailTab, PullRequestDetail, PullRequestsScreen};
use lycoris_app::{SELECTION_REST, Screen, history_len};
use lycoris_git::Oid;

use crate::pull_request_detail::{conversation, gated, open};
use crate::pull_request_list::probe_unchanged;
use crate::support::TestApp;

/// Four commits and three changed files.
const SCRIPT: &str = "\
write a.txt one
write b.txt one
write c.txt one
commit c0
write a.txt two
commit c1
write b.txt two
commit c2
write c.txt two
commit c3
write a.txt three
write b.txt three
write c.txt three";

/// The commits of the pull request `open` shows (`lycoris-github`'s `pull_commits` fixture).
fn commits() -> Vec<String> {
    let scenario: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_commits.json"
    ))
    .unwrap();
    scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

/// Lets a selection rest long enough to become a history entry.
fn rest(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(SELECTION_REST);
    cx.run_until_parked();
}

fn screen_shown(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn view<V: 'static>(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) -> Entity<V> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(screen))
        .expect("the screen was built")
        .downcast::<V>()
        .expect("the screen's view")
}

/// The file whose diff the Changes screen shows: the cursor's.
fn changed_file(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    let changes = view::<Changes>(app, Screen::Changes, cx);
    changes.read_with(cx, |changes, cx| {
        changes
            .diff_pane()
            .read(cx)
            .file()
            .map(|file| file.path.to_string())
    })
}

fn selected_commit(app: &TestApp, cx: &mut VisualTestContext) -> Vec<Oid> {
    let history = view::<HistoryScreen>(app, Screen::History, cx);
    history.read_with(cx, HistoryScreen::selected_commits)
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().unwrap()
}

fn history_entries(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| history_len(cx))
}

/// Presses the mouse's back or forward button over the sheet.
fn mouse(direction: NavigationDirection, cx: &mut VisualTestContext) {
    cx.simulate_mouse_down(
        point(px(600.), px(300.)),
        MouseButton::Navigate(direction),
        Modifiers::none(),
    );
    cx.run_until_parked();
}

#[gpui::test]
fn alt_arrows_restore_the_screen_the_changed_file_and_the_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);
    assert_eq!(changed_file(&app, cx).as_deref(), Some("a.txt"));
    rest(cx);

    // A file that rests is a place of its own; one passed on the way is not.
    press("down", cx);
    press("down", cx);
    assert_eq!(changed_file(&app, cx).as_deref(), Some("c.txt"));
    rest(cx);
    assert_eq!(
        history_entries(cx),
        2,
        "a.txt, then c.txt; b.txt never rested"
    );

    press("ctrl-2", cx);
    assert_eq!(screen_shown(&app, cx), Screen::History);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD")]);
    rest(cx);
    press("down", cx);
    rest(cx);
    press("down", cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~2")]);
    // Not rested: leaving History now still records HEAD~2 as where it was left.
    press("ctrl-1", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);

    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::History);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~2")]);
    press("alt-left", cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~1")]);
    press("alt-left", cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD")]);
    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);
    assert_eq!(changed_file(&app, cx).as_deref(), Some("c.txt"));
    press("alt-left", cx);
    assert_eq!(changed_file(&app, cx).as_deref(), Some("a.txt"));
    let entries = history_entries(cx);
    press("alt-left", cx);
    assert_eq!(
        changed_file(&app, cx).as_deref(),
        Some("a.txt"),
        "the oldest"
    );

    press("alt-right", cx);
    assert_eq!(changed_file(&app, cx).as_deref(), Some("c.txt"));
    press("alt-right", cx);
    assert_eq!(screen_shown(&app, cx), Screen::History);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD")]);
    press("alt-right", cx);
    press("alt-right", cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~2")]);
    press("alt-right", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);
    rest(cx);
    assert_eq!(
        history_entries(cx),
        entries,
        "walking the history adds nothing to it"
    );
}

#[gpui::test]
fn the_mouse_buttons_go_back_and_forward(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(SCRIPT, cx);
    rest(cx);
    press("ctrl-2", cx);
    rest(cx);
    press("down", cx);
    rest(cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~1")]);

    mouse(NavigationDirection::Back, cx);
    assert_eq!(screen_shown(&app, cx), Screen::History);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD")]);
    mouse(NavigationDirection::Back, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);
    mouse(NavigationDirection::Forward, cx);
    assert_eq!(screen_shown(&app, cx), Screen::History);
    mouse(NavigationDirection::Forward, cx);
    assert_eq!(selected_commit(&app, cx), [oid(&app, "HEAD~1")]);

    // A new place after going back drops what was ahead.
    mouse(NavigationDirection::Back, cx);
    press("ctrl-1", cx);
    let entries = history_entries(cx);
    mouse(NavigationDirection::Forward, cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes, "nothing is ahead");
    assert_eq!(history_entries(cx), entries);
}

fn pulls(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestsScreen> {
    view::<PullRequestsScreen>(app, Screen::PullRequests, cx)
}

fn pull_shown(app: &TestApp, cx: &mut VisualTestContext) -> Option<Entity<PullRequestDetail>> {
    let screen = pulls(app, cx);
    screen.read_with(cx, |screen, _| screen.detail().cloned())
}

/// `(rows shown, rows)` of a timeline at each redraw.
type Frames = Rc<RefCell<Vec<(usize, usize)>>>;

/// `(rows shown, rows)` of the shown pull request's timeline at every redraw of the screen,
/// recorded from now on.
fn record_frames(app: &TestApp, cx: &mut VisualTestContext) -> (Frames, gpui::Subscription) {
    let screen = pulls(app, cx);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let record = seen.clone();
    let subscription = cx.update(|_, cx| {
        cx.observe(&screen, move |screen, cx| {
            if let Some(detail) = screen.read(cx).detail() {
                let timeline = detail.read(cx).timeline().read(cx);
                record
                    .borrow_mut()
                    .push((timeline.shown_row_count(), timeline.row_count()));
            }
        })
    });
    (seen, subscription)
}

/// The speed guard of back and forward: the pull request left for the Inbox is the kept
/// detail, on the tab it showed, with every row of its conversation in the first frame it is
/// back, while every request it makes is still waiting.
#[gpui::test]
fn back_draws_the_pull_request_and_its_tab_complete_before_any_answer(cx: &mut TestAppContext) {
    // The conversation, read on opening. Shown again within a minute (`DETAIL_POLL`), it is
    // still fresh and nothing is asked.
    let mut rest_of = conversation();
    // The Commits tab, read when first chosen; shown again within a minute
    // (`DETAIL_POLL`), its answer is still fresh and nothing is asked.
    rest_of.extend(commits());
    // The list of ada/widgets, revalidated each time its screen is current again (Ctrl+3,
    // then Back from the Inbox): unchanged.
    rest_of.push(probe_unchanged());
    rest_of.push(probe_unchanged());
    let (app, gate, cx) = gated(rest_of, cx);
    open(cx);
    let first = pull_shown(&app, cx).expect("the pull request shows");
    let rows = first.read_with(cx, |detail, cx| detail.timeline().read(cx).row_count());
    assert!(rows > 2, "the conversation has rows: {rows}");
    rest(cx);
    press("alt-2", cx);
    assert_eq!(
        first.read_with(cx, |detail, _| detail.tab()),
        DetailTab::Commits
    );
    rest(cx);
    press("alt-1", cx);
    // Left before the tab rested: Back still returns to the conversation.
    press("ctrl-6", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Inbox);
    assert!(pull_shown(&app, cx).is_some(), "its screen kept it");

    // Away and back by the keyboard: the list, then the Inbox.
    press("ctrl-3", cx);
    press("escape", cx);
    assert!(pull_shown(&app, cx).is_none(), "the list shows");
    press("ctrl-6", cx);

    gate.hold();
    let (seen, _recording) = record_frames(&app, cx);
    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::PullRequests);
    assert!(pull_shown(&app, cx).is_none(), "back to the list");
    press("alt-left", cx);
    let again = pull_shown(&app, cx).expect("the pull request is back");
    assert_eq!(again.entity_id(), first.entity_id(), "the kept detail");
    assert_eq!(
        seen.borrow().first().copied(),
        Some((rows, rows)),
        "every row shows in the first frame back"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("timeline-row-0").is_some());
    assert!(cx.debug_bounds("pull-detail-loading").is_none());
    assert!(gate.waiting() > 0, "GitHub is asked, and has not answered");

    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Inbox);
    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::PullRequests);
    let tab = |cx: &mut VisualTestContext| again.read_with(cx, |detail, _| detail.tab());
    assert_eq!(tab(cx), DetailTab::Conversation, "the tab it was left on");
    press("alt-left", cx);
    assert_eq!(tab(cx), DetailTab::Commits, "a tab that rested is a place");
    press("alt-left", cx);
    assert_eq!(tab(cx), DetailTab::Conversation);
    press("alt-right", cx);
    assert_eq!(tab(cx), DetailTab::Commits);
    gate.release();
    cx.run_until_parked();
}
