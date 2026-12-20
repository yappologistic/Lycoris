//! A developer's daily loop, end to end through the real UI: the steps other suites test one
//! at a time, joined the way a working day joins them, so the state one step leaves behind is
//! the state the next one starts from.
//!
//! - **Commit loop:** edit, stage one line, commit, see it on top of History, amend, undo the
//!   amend, the staging and the commit, redo them; History follows each step without F5.
//! - **Branch loop:** create a branch, switch away with uncommitted changes (they go to a
//!   stash), come back (the stash is offered back and restored), switch with the changes
//!   brought along, delete the branch.
//! - **Sync loop:** fetch, fast-forward pull, a push refused because a teammate pushed first
//!   (the banner says what to do and its Pull button does it), the pull that conflicts,
//!   resolved in the three-way editor, the merge finished, and the push.
//! - **Review and merge:** a pending review approved by a click, squash-merged, its branch
//!   deleted.
//! - **An issue's day:** a typed comment, close, reopen, a new title.
//! - **The Inbox:** a review request opens its pull request in the app and is read; Done is
//!   undone before GitHub hears of it.
//! - **Window sizes:** the commit loop and the review-and-merge story again at the smallest
//!   window and a wide one, every step's controls inside the window and apart.
//!
//! The person presses keys and clicks drawn elements; git is the oracle after every step.
//! There is no file watcher in tests: an edit made in another program happens while the window
//! is inactive, and the app notices when it is activated again, as with Alt+Tab. The git
//! remotes are local bare repositories. GitHub answers are replay exchanges in the shapes of
//! docs.github.com (the fixtures of `pull_merge.rs`, `issues.rs` and `inbox.rs`), strictly
//! replayed: every request expected, every exchange used. Nothing goes to the network.

use gpui::{Entity, Modifiers, SharedString, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::branches::DeleteBranchDialog;
use lycoris_app::conflicts::ConflictEditor;
use lycoris_app::history::HistoryScreen;
use lycoris_state::{NoticeAction, Severity};
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, banners, dialog, last_toast};
use crate::support::TestApp;

// ---------------------------------------------------------------------------------------------
// The person's hands.

/// Presses `keystrokes` (space-separated) and lets everything they started finish.
fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

/// Types `text` into whatever has the focus.
fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// Clicks the middle of the element drawn with the debug selector `selector`.
fn click(cx: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

/// Runs the palette command titled `title`: Ctrl+K, the title typed, Enter. Fails when the
/// typed title does not put that command first, as a person would notice before pressing Enter.
fn command(app: &TestApp, cx: &mut VisualTestContext, title: &str) {
    keys(cx, "ctrl-k");
    type_text(cx, title);
    let first = app.shell.read_with(cx, |shell, cx| {
        shell
            .palette()
            .and_then(|palette| palette.read(cx).titles(cx).first().cloned())
    });
    assert_eq!(
        first.as_ref().map(SharedString::as_ref),
        Some(title),
        "typing the title puts the command first"
    );
    keys(cx, "enter");
}

/// Leaves the window for an editor or a terminal, does `work` there, and switches back.
fn elsewhere(cx: &mut VisualTestContext, work: impl FnOnce()) {
    cx.deactivate_window();
    work();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

/// Clicks the button of the newest toast, which must be `label`.
fn click_toast_button(cx: &mut VisualTestContext, label: &str) {
    let toast = last_toast(cx).unwrap_or_else(|| panic!("a toast offers {label}"));
    assert!(
        toast
            .actions
            .first()
            .is_some_and(|action| action_label(action) == label),
        "the toast's button is {label}: {toast:?}"
    );
    click(cx, &format!("toast-{:?}-action", toast.id));
}

fn action_label(action: &NoticeAction) -> String {
    match action {
        NoticeAction::Custom(name) => name.to_string(),
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// What the person sees.

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen was built")
}

/// The commits History lists, from the top, as full ids.
fn history_rows(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let screen = history(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen
            .shown_commits(cx)
            .iter()
            .map(ToString::to_string)
            .collect()
    })
}

/// The titles of the error and warning notices showing.
fn problems(cx: &mut VisualTestContext) -> Vec<String> {
    all_notices(cx)
        .into_iter()
        .filter(|notice| matches!(notice.severity, Severity::Error | Severity::Warning))
        .map(|notice| notice.title.to_string())
        .collect()
}

/// The key contexts from the window down to the focused element, `Workspace > … > TextArea`.
fn focus_path(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| {
        window
            .context_stack()
            .iter()
            .map(|context| format!("{context:?}"))
            .collect::<Vec<_>>()
            .join(" > ")
    })
}

fn toast_title(cx: &mut VisualTestContext) -> Option<String> {
    last_toast(cx).map(|toast| toast.title.to_string())
}

// ---------------------------------------------------------------------------------------------
// The oracle: what git says.

fn status(repo: &TestRepo) -> String {
    repo.git(&["status", "--porcelain"])
}

fn current_branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

fn subject(repo: &TestRepo, rev: &str) -> String {
    repo.git(&["log", "-1", "--format=%s", rev])
        .trim()
        .to_owned()
}

fn unmerged(repo: &TestRepo) -> String {
    repo.git(&["diff", "--name-only", "--diff-filter=U"])
}

// ---------------------------------------------------------------------------------------------
// Fixtures.

/// `notes.txt` as the team's `main` holds it: twelve numbered lines.
const NOTES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";

/// A bare remote whose `main` holds [`NOTES`], a teammate's clone that pushed it, and the
/// developer's clone (the one the app opens).
fn team() -> (TestRepo, TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let teammate = TestRepo::clone_of(&origin);
    teammate.write("notes.txt", NOTES);
    teammate.run("git add -A\ngit commit -qm 'Start the notes'\ngit push -q origin HEAD");
    let mine = TestRepo::clone_of(&origin);
    (origin, teammate, mine)
}

/// The teammate writes `contents` to `file`, commits it as `message` and pushes.
fn teammate_pushes(teammate: &TestRepo, file: &str, contents: &str, message: &str) {
    teammate.run("git pull -q --ff-only");
    teammate.write(file, contents);
    teammate.run(&format!(
        "git add -A\ngit commit -qm '{message}'\ngit push -q origin HEAD"
    ));
}

// ---------------------------------------------------------------------------------------------
// Flow 1: the commit loop.

/// "Two edits in my editor; I stage just the first line and commit it, and History shows it on
/// top. I stage the rest and amend. Then I change my mind: Ctrl+Z undoes the amend, the
/// staging and the commit, one step a press; Ctrl+Shift+Z brings each back. History follows
/// every step, and my file never loses a byte."
#[gpui::test]
fn commit_amend_undo_and_redo_each_show_in_history(cx: &mut TestAppContext) {
    commit_loop(Window::Default, cx);
}

/// The commit loop, its steps laid out in `window` (see [`Window`]).
fn commit_loop(window: Window, cx: &mut TestAppContext) {
    let (_origin, _teammate, mine) = team();
    let (app, cx) = TestApp::with(mine, cx);
    window.open(cx);
    let repo = app.repo();
    let base = repo.rev_parse("HEAD");
    assert!(
        drawn(cx, "changes-empty"),
        "a fresh clone has nothing to commit"
    );

    // In the editor: a line after line 1 (one hunk) and line 12 changed (a second hunk).
    let edited = "1\nalpha\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\ntwelve\n";
    let first_line_only = "1\nalpha\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
    elsewhere(cx, || repo.write("notes.txt", edited));
    assert!(
        drawn(cx, "changes-row-notes.txt"),
        "the edit shows without F5"
    );
    window.check(
        cx,
        &["changes-row-notes.txt", "commit-composer", "sync-button"],
    );

    // Into the diff; the first hunk reads " 1", "+alpha", " 2": select "+alpha", stage it.
    keys(cx, "enter down down space enter");
    assert_eq!(
        repo.git(&["show", ":notes.txt"]),
        first_line_only,
        "only the selected line is staged"
    );

    keys(cx, "ctrl-g");
    type_text(cx, "Name the first section");
    keys(cx, "ctrl-enter");
    let committed = repo.rev_parse("HEAD");
    assert_eq!(repo.rev_parse("HEAD~1"), base);
    assert_eq!(subject(repo, "HEAD"), "Name the first section");
    assert_eq!(
        status(repo),
        " M notes.txt\n",
        "the second hunk stays unstaged"
    );
    window.check(
        cx,
        &["changes-row-notes.txt", "commit-composer", "sync-button"],
    );

    // History: the commit is on top, above the one it was made on.
    keys(cx, "ctrl-2");
    assert_eq!(screen(&app, cx), Screen::History);
    assert_eq!(history_rows(&app, cx), [committed.clone(), base.clone()]);
    window.check(cx, &["history-rows-area", "commit-detail"]);
    window.check(cx, &["commit-summary", "commit-sha"]);

    // Back to Changes: stage the rest and amend.
    keys(cx, "ctrl-1 ctrl-alt-a");
    command(&app, cx, "Amend last commit");
    keys(cx, "ctrl-enter");
    let amended = repo.rev_parse("HEAD");
    assert_ne!(amended, committed, "the amend made a new commit");
    assert_eq!(repo.rev_parse("HEAD~1"), base, "in the old one's place");
    assert_eq!(subject(repo, "HEAD"), "Name the first section");
    assert_eq!(repo.git(&["show", "HEAD:notes.txt"]), edited);
    assert_eq!(status(repo), "");

    keys(cx, "ctrl-2");
    assert_eq!(
        history_rows(&app, cx),
        [amended.clone(), base.clone()],
        "History shows the amended commit, not the one it replaced"
    );

    // Ctrl+Z on History undoes the amend: the first commit is back, with the rest of the edit
    // staged as it was just before the amend.
    keys(cx, "ctrl-z");
    assert_eq!(toast_title(cx).as_deref(), Some("Undid the amend"));
    assert_eq!(repo.rev_parse("HEAD"), committed);
    assert_eq!(status(repo), "M  notes.txt\n");
    assert_eq!(repo.read("notes.txt"), edited.as_bytes());
    assert_eq!(history_rows(&app, cx), [committed.clone(), base.clone()]);

    // Ctrl+Z again undoes the step before it, "stage all" (each step is its own undo), and
    // once more the commit itself.
    keys(cx, "ctrl-z");
    assert_eq!(toast_title(cx).as_deref(), Some("Undid the staging change"));
    assert_eq!(status(repo), " M notes.txt\n");
    keys(cx, "ctrl-z");
    assert_eq!(toast_title(cx).as_deref(), Some("Undid the commit"));
    assert_eq!(repo.rev_parse("HEAD"), base);
    assert_eq!(
        status(repo),
        "MM notes.txt\n",
        "the committed line is staged again"
    );
    assert_eq!(repo.read("notes.txt"), edited.as_bytes());
    assert_eq!(history_rows(&app, cx), std::slice::from_ref(&base));

    // Ctrl+Shift+Z three times: the commit, the staging and the amend, exactly as they were.
    keys(cx, "ctrl-shift-z");
    assert_eq!(repo.rev_parse("HEAD"), committed);
    assert_eq!(history_rows(&app, cx), [committed, base.clone()]);
    keys(cx, "ctrl-shift-z");
    keys(cx, "ctrl-shift-z");
    assert_eq!(repo.rev_parse("HEAD"), amended);
    assert_eq!(history_rows(&app, cx), [amended, base]);
    assert_eq!(status(repo), "");
    assert_eq!(repo.read("notes.txt"), edited.as_bytes());
    assert_eq!(problems(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Flow 2: the branch loop.

/// "I start a branch for a fix, write half of it, and get asked to look at something on main:
/// the switch puts my half-done work in a stash. Back on my branch the app offers the stash
/// back and restores it. Then I take the work over to main after all, and delete the branch
/// I no longer need."
#[gpui::test]
fn a_branch_round_trip_with_uncommitted_work_then_delete_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt base\nwrite b.txt base\ncommit first", cx);
    let repo = app.repo();
    let main = repo.rev_parse("HEAD");

    // Ctrl+Shift+N, the name, Enter: on the new branch.
    keys(cx, "ctrl-shift-n");
    type_text(cx, "fix-typo");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "fix-typo");
    assert_eq!(repo.rev_parse("fix-typo"), main);

    // Half the fix, in the editor.
    elsewhere(cx, || repo.write("b.txt", "half done\n"));
    assert!(drawn(cx, "changes-row-b.txt"));

    // Ctrl+B, "main", Enter: the switcher asks in place; its Stash button stashes and switches.
    keys(cx, "ctrl-b");
    type_text(cx, "main");
    keys(cx, "enter");
    assert_eq!(
        current_branch(repo),
        "fix-typo",
        "nothing happens before the answer"
    );
    click(cx, "switcher-stash");
    assert_eq!(current_branch(repo), "main");
    assert_eq!(status(repo), "", "the work went into a stash");
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
    assert!(drawn(cx, "changes-empty"), "Changes shows a clean tree");

    // Back on the branch, the app offers the stash back; Restore stash brings the work back.
    keys(cx, "ctrl-b");
    type_text(cx, "fix-typo");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "fix-typo");
    assert_eq!(
        toast_title(cx).as_deref(),
        Some("Your changes on fix-typo are in a stash")
    );
    click_toast_button(cx, lycoris_app::branches::RESTORE_STASH);
    assert_eq!(status(repo), " M b.txt\n", "the half-done work is back");
    assert_eq!(repo.git(&["stash", "list"]), "", "and the stash is gone");
    assert!(drawn(cx, "changes-row-b.txt"));

    // Over to main with the work brought along: Enter takes the switcher's primary answer.
    keys(cx, "ctrl-b");
    type_text(cx, "main");
    keys(cx, "enter");
    keys(cx, "enter");
    assert_eq!(current_branch(repo), "main");
    assert_eq!(status(repo), " M b.txt\n", "the work came along");
    assert_eq!(repo.read("b.txt"), b"half done\n");

    // Branches: the list opens on main, the branch is the next row; Delete asks, Enter deletes.
    click(cx, "nav-Branches");
    keys(cx, "down delete");
    assert!(
        dialog::<DeleteBranchDialog>(&app, cx).is_some(),
        "Delete asks first"
    );
    keys(cx, "enter");
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_none());
    assert_eq!(repo.git(&["branch", "--list", "fix-typo"]), "", "deleted");
    assert_eq!(repo.rev_parse("main"), main);
    assert_eq!(status(repo), " M b.txt\n", "the work on main is untouched");
    assert_eq!(problems(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Flow 3: the sync loop.

/// "Morning: Ctrl+Shift+T fetches a teammate's commit and Pull fast-forwards to it. I commit a
/// change to the last line and push, but the teammate pushed their own version of that line
/// first: the push is refused, and the banner tells me to pull first. Its Pull button pulls;
/// the lines conflict; I keep both in the conflict editor, finish the merge and push."
#[gpui::test]
fn fetch_fast_forward_a_refused_push_a_conflicting_pull_resolved_and_pushed(
    cx: &mut TestAppContext,
) {
    let (origin, teammate, mine) = team();
    let (app, cx) = TestApp::with(mine, cx);
    let repo = app.repo();

    // A teammate's commit arrives with Fetch; nothing moves until Pull, which fast-forwards
    // without asking.
    teammate_pushes(
        &teammate,
        "notes.txt",
        "1\n2\n3\n4\n5\n6\nseven\n8\n9\n10\n11\n12\n",
        "Spell out seven",
    );
    let before = repo.rev_parse("HEAD");
    keys(cx, "ctrl-shift-t");
    assert_eq!(
        repo.rev_parse("origin/main"),
        origin.rev_parse("main"),
        "fetched"
    );
    assert_eq!(
        repo.rev_parse("HEAD"),
        before,
        "a fetch moves nothing of mine"
    );
    keys(cx, "ctrl-shift-down");
    assert!(
        !drawn(cx, "sync-ask-merge"),
        "a fast-forward needs no question"
    );
    assert_eq!(
        repo.rev_parse("HEAD"),
        origin.rev_parse("main"),
        "fast-forwarded"
    );
    assert_eq!(subject(repo, "HEAD"), "Spell out seven");
    assert_eq!(problems(cx), Vec::<String>::new());

    // My change to the last line, committed; the teammate changes the same line and pushes
    // before I do.
    let mine_text = "1\n2\n3\n4\n5\n6\nseven\n8\n9\n10\n11\ntwelve\n";
    elsewhere(cx, || repo.write("notes.txt", mine_text));
    keys(cx, "ctrl-alt-a ctrl-g");
    type_text(cx, "Spell out twelve");
    keys(cx, "ctrl-enter");
    let my_commit = repo.rev_parse("HEAD");
    teammate_pushes(
        &teammate,
        "notes.txt",
        "1\n2\n3\n4\n5\n6\nseven\n8\n9\n10\n11\nTWELVE\n",
        "Shout twelve",
    );
    let theirs = origin.rev_parse("main");

    // The push is refused; the banner says why and offers Pull as the next step.
    keys(cx, "ctrl-shift-up");
    assert_eq!(
        origin.rev_parse("main"),
        theirs,
        "nothing of mine reached the remote"
    );
    let refused = banners(cx)
        .into_iter()
        .find(|banner| banner.title.starts_with("Push rejected"))
        .unwrap_or_else(|| panic!("a banner explains the refusal: {:?}", problems(cx)));
    assert_eq!(
        refused.title.as_ref(),
        "Push rejected: origin has commits you don't have. Pull, then push again."
    );
    assert!(refused.primary, "Pull is the filled next step");
    assert!(drawn(cx, "banner-action:Pull"));

    // The banner's Pull: a diverged branch asks how to join; Merge; the line conflicts.
    click(cx, "banner-action:Pull");
    assert!(
        drawn(cx, "sync-ask-merge"),
        "a diverged pull asks how to join"
    );
    click(cx, "sync-ask-merge");
    assert_eq!(
        unmerged(repo),
        "notes.txt\n",
        "the same line changed on both sides"
    );
    assert!(
        !banners(cx)
            .iter()
            .any(|banner| banner.title.starts_with("Push rejected")),
        "the refusal's banner went once its advice was taken"
    );
    assert!(
        banners(cx)
            .iter()
            .any(|banner| banner.title.to_lowercase().contains("conflict")),
        "a banner says there are conflicts: {:?}",
        banners(cx)
            .iter()
            .map(|b| b.title.to_string())
            .collect::<Vec<_>>()
    );

    // Enter on the conflicts panel opens the three-way editor; Alt+3 keeps mine then theirs;
    // Ctrl+S saves and marks it resolved.
    keys(cx, "enter");
    assert!(
        dialog::<ConflictEditor>(&app, cx).is_some(),
        "Enter opens the conflict editor"
    );
    keys(cx, "alt-3 ctrl-s");
    assert!(
        dialog::<ConflictEditor>(&app, cx).is_none(),
        "the save closes it"
    );
    let resolved = "1\n2\n3\n4\n5\n6\nseven\n8\n9\n10\n11\ntwelve\nTWELVE\n";
    assert_eq!(repo.read("notes.txt"), resolved.as_bytes());
    assert_eq!(unmerged(repo), "");

    // Ctrl+Enter finishes the merge: a merge commit of mine and theirs.
    keys(cx, "ctrl-enter");
    let parents = repo.git(&["rev-list", "--parents", "-1", "HEAD"]);
    assert_eq!(
        parents.split_whitespace().skip(1).collect::<Vec<_>>(),
        [my_commit.as_str(), theirs.as_str()],
        "a merge commit of mine and theirs"
    );
    assert_eq!(status(repo), "");

    // And the push goes through now; no banner is left over.
    keys(cx, "ctrl-shift-up");
    assert_eq!(origin.rev_parse("main"), repo.rev_parse("HEAD"));
    assert_eq!(origin.git(&["show", "main:notes.txt"]), resolved);
    assert_eq!(problems(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Flow 4: reviewing and merging a pull request.

/// The review's id in `reviews_pending.json`.
const REVIEW_ID: &str = "PRR_kwDOAAABmc000009";

/// "My line comment and the suggestion I wrote on octocat/Hello-World#1347 wait in my pending
/// review (adding them by keys is `line_comments.rs`). Review changes, I click Approve and
/// submit: the merge box says it is ready. I merge with squash, and delete the branch once it
/// is merged."
#[gpui::test]
fn a_pending_review_is_approved_then_squash_merged_and_its_branch_deleted(cx: &mut TestAppContext) {
    review_and_merge(Window::Default, cx);
}

/// The review-and-merge story, laid out in `window` (see [`Window`]).
/// Scrolls #1347's conversation to its end, the composer's reveal: the merge box sits just above
/// the composer.
fn reveal_merge_box(app: &TestApp, cx: &mut VisualTestContext) {
    let timeline =
        crate::pull_merge::detail(app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, lycoris_app::conversation::Timeline::reveal_composer);
    // The reveal settles over two frames (it measures the footer first).
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// Whether `selector` is drawn whole inside the conversation's visible part (`pull-timeline`):
/// the list clips what lies beyond it, and a click there reaches nothing.
fn in_timeline(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let (Some(timeline), Some(part)) =
        (cx.debug_bounds("pull-timeline"), cx.debug_bounds(selector))
    else {
        return false;
    };
    part.top() >= timeline.top() - gpui::px(0.5)
        && part.bottom() <= timeline.bottom() + gpui::px(0.5)
}

/// Scrolls the conversation with the mouse wheel until `selector` is inside its visible part.
/// On the smallest window the merge box and the composer under it are taller than that part,
/// so the composer's reveal leaves the merge box under the page's header; a person scrolls up
/// to it.
fn scroll_into_timeline(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    for _ in 0..6 {
        if in_timeline(cx, selector) {
            return;
        }
        let (Some(timeline), Some(part)) =
            (cx.debug_bounds("pull-timeline"), cx.debug_bounds(selector))
        else {
            break;
        };
        // A positive delta scrolls up (the content moves down).
        let delta = if part.top() < timeline.top() {
            timeline.top() - part.top() + px(8.)
        } else {
            timeline.bottom() - part.bottom() - px(8.)
        };
        // The pointer goes over the conversation first, as a person's does: the list takes
        // the wheel only where the pointer is.
        let over = point(timeline.left() + px(4.), timeline.top() + px(4.));
        cx.simulate_mouse_move(over, None, Modifiers::none());
        cx.simulate_event(ScrollEvent {
            position: over,
            delta: ScrollDelta::Pixels(point(px(0.), delta)),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    }
    assert!(
        in_timeline(cx, selector),
        "`{selector}` scrolls into the conversation's view: {:?} in {:?}",
        cx.debug_bounds(selector),
        cx.debug_bounds("pull-timeline")
    );
}

/// What the merge box shows, for a failure message: its parts' bounds, the viewport and the
/// focus.
fn merge_box_state(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let parts = [
        "pull-merge-box",
        "pull-merge-button",
        "pull-merge-merging",
        "pull-merge-title",
        "pull-merge-confirm",
        "pull-merge-error",
    ]
    .map(|part| format!("{part}: {:?}", cx.debug_bounds(part)));
    let viewport = cx.update(|window, _| window.viewport_size());
    format!(
        "{}; viewport {viewport:?}; focus {}",
        parts.join("; "),
        focus_path(cx)
    )
}

fn review_and_merge(window: Window, cx: &mut TestAppContext) {
    use crate::pull_merge::{
        MERGE, PENDING, SHA, after_write, assert_all_served, bodies, headline, merge_put, merged,
        merged_answer, open_merge_box, opened, probe_pull, read, ready,
    };
    use lycoris_state::MergeTone;
    use serde_json::{Value, json};

    let refs = "https://api.github.com/repos/octocat/Hello-World/git/refs";
    let squash = json!({
        "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash",
        "commit_title": "Back off fetches when the remote is rate limited (#1347)",
        "commit_message": "* Honour retry-after\n\n* Show the wait",
    });
    let pending: Value = serde_json::from_str(PENDING).unwrap();
    let mut rest = opened(&|_| {});
    // Review changes reads the pending review (two comments); the review goes in approved.
    rest.push(pending["exchanges"][0].to_string());
    rest.push(crate::pull_requests::graphql(
        "SubmitPullRequestReview",
        json!({ "reviewId": REVIEW_ID, "event": "APPROVE" }),
        json!({ "submitPullRequestReview": { "pullRequestReview": {
            "id": REVIEW_ID, "state": "APPROVED", "submittedAt": "2026-12-05T10:00:00Z" } } }),
    ));
    // Read again at once: no pending review left; approved, clean, squash preferred.
    rest.push(pending["exchanges"][1].to_string());
    rest.push(probe_pull("W/\"p2\""));
    rest.extend(read(&ready("SQUASH")));
    // The squash merge, confirmed by a read; then the branch deleted, confirmed likewise.
    rest.push(merge_put(&squash, 200, &merged_answer()));
    rest.extend(after_write(&merged(false)));
    rest.push(
        json!({
            "request": { "method": "DELETE", "url": format!("{refs}/heads/fetch-scheduler") },
            "response": { "status": 204 }
        })
        .to_string(),
    );
    rest.extend(after_write(&merged(true)));
    let (app, gate, cx) = open_merge_box(rest, cx);
    window.open(cx);
    let ready_to_merge = (MergeTone::Success, "Ready to merge".to_owned());
    let before = headline(&app, cx).expect("the merge status is known once open");
    assert_ne!(before, ready_to_merge, "not approved yet");
    window.check(cx, &["pull-back", "pull-review", "pull-open-on-github"]);

    // Review changes: the panel lists the verdicts; a click picks Approve.
    click(cx, "pull-review");
    assert!(drawn(cx, "pull-review-count"), "two comments wait");
    window.check(
        cx,
        &[
            "review-verdict-COMMENT",
            "review-verdict-APPROVE",
            "review-verdict-REQUEST_CHANGES",
            "review-submit-button",
        ],
    );
    click(cx, "review-verdict-APPROVE");
    click(cx, "review-submit-button");
    assert!(
        !drawn(cx, "review-submit-button"),
        "submitted: the panel closed"
    );
    assert_eq!(
        headline(&app, cx),
        Some(ready_to_merge),
        "the merge box follows the approval at once"
    );

    // Merge: squash is the method offered; Confirm sends it with the head seen.
    // The merge box sits above the composer at the end of the conversation (on a narrow window
    // the metadata column comes under them, so the very end is not it): the composer's reveal
    // brings them near, and the wheel brings the merge box into the conversation's view where
    // the two are taller than it (the smallest window).
    reveal_merge_box(&app, cx);
    scroll_into_timeline(cx, "pull-merge-button");
    window.check(cx, &["pull-merge-button"]);
    // Nothing floats over the button where the click lands (a toast, the status bar).
    if let Window::Sized(..) = window {
        let button = cx
            .debug_bounds("pull-merge-button")
            .expect("the Merge button is drawn");
        for over in ["toast", "status-bar"] {
            if let Some(cover) = cx.debug_bounds(over) {
                assert!(
                    !cover.contains(&button.center()),
                    "{window:?}: `{over}` {cover:?} covers the Merge button {button:?}; toasts: {:?}",
                    crate::operations::toasts(cx)
                        .iter()
                        .map(|toast| toast.title.to_string())
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    click(cx, "pull-merge-button");
    // The confirmation (title, message, Confirm) unfolds in the box: it must come into view
    // with the click, not below the window or under the header where nothing seems to have
    // happened. The box is measured in the frame that draws the confirmation and brought into
    // view in the next one.
    assert!(
        drawn(cx, "pull-merge-confirm"),
        "{window:?}: Merge unfolds its confirmation; after the click: {}",
        merge_box_state(cx)
    );
    for _ in 0..2 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let confirm_in_view = in_timeline(cx, "pull-merge-confirm");
    scroll_into_timeline(cx, "pull-merge-confirm");
    window.check(cx, &["pull-merge-title", "pull-merge-confirm"]);
    click(cx, "pull-merge-confirm");
    assert_eq!(bodies(&gate, "PUT", MERGE), [squash]);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Merged, "Merged into main by ada".to_owned()))
    );

    // The merged branch can go now.
    assert!(drawn(cx, "pull-merge-delete-branch"));
    scroll_into_timeline(cx, "pull-merge-delete-branch");
    window.check(cx, &["pull-merge-delete-branch"]);
    click(cx, "pull-merge-delete-branch");
    assert_eq!(
        bodies(&gate, "DELETE", &format!("{refs}/heads/fetch-scheduler")).len(),
        1,
        "the head branch is deleted once"
    );
    assert!(
        drawn(cx, "pull-merge-restore-branch"),
        "deleted: restore offered"
    );
    assert_all_served(&gate);
    assert!(
        confirm_in_view,
        "{window:?}: Merge's confirmation was drawn in view at once, without scrolling"
    );
}

// ---------------------------------------------------------------------------------------------
// Flow 5: an issue's day.

/// "On ada/widgets#12 I press C and type that I can reproduce it, Ctrl+Enter sends it. Later
/// I close the issue, reopen it when it comes back, and give it a clearer title with F2."
/// (Filing an issue from the keyboard is `issues.rs`'s
/// `the_issue_form_serializes_like_github_and_ctrl_enter_creates_it`.)
#[gpui::test]
fn an_issue_is_commented_closed_reopened_and_renamed_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::issues::{detail, detail_probe, open_page, probe, row, widgets};
    use crate::pull_requests::{exchange, get};
    use crate::repositories::{open_app, sign_in, viewer};
    use lycoris_app::issues::IssuesScreen;
    use lycoris_github::{CloseReason, IssueState};
    use serde_json::{Value, json};

    const ISSUE: &str = "https://api.github.com/repos/ada/widgets/issues/12";
    const TITLE: &str = "The widget stops spinning";
    const RENAMED: &str = "The widget stops spinning after a restart";
    const COMMENT: &str = "Reproduced on 2.4: it stops after the second restart.";
    let answer = |title: &str, state: &str, reason: Option<&str>| {
        json!({
            "id": 3_500_000_012_u64, "node_id": "I_widgets12", "number": 12,
            "title": title, "state": state, "state_reason": reason,
            "html_url": "https://github.com/ada/widgets/issues/12",
            "updated_at": "2026-12-04T09:00:00Z", "user": { "login": "grace", "id": 2 },
            "labels": [], "assignees": []
        })
    };
    let patch = |body: Value, answered: Value| {
        exchange(
            json!({ "method": "PATCH", "url": ISSUE, "body": body }),
            200,
            answered,
        )
    };
    let exchanges = vec![
        viewer(),
        get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
        probe(),
        open_page(&[row(12, TITLE), row(11, "Document the spin rate")], true),
        detail_probe(12),
        detail(12, TITLE, "OPEN", None),
        // The comment, then the issue read again once GitHub has it.
        exchange(
            json!({ "method": "POST", "url": format!("{ISSUE}/comments"), "body": { "body": COMMENT } }),
            201,
            json!({ "id": 2_900_000_003_u64, "node_id": "IC_widgets3", "body": COMMENT }),
        ),
        detail_probe(12),
        detail(12, TITLE, "OPEN", None),
        // Closed as completed, reopened, renamed: each read again after.
        patch(
            json!({ "state": "closed", "state_reason": "completed" }),
            answer(TITLE, "closed", Some("completed")),
        ),
        detail_probe(12),
        detail(12, TITLE, "CLOSED", Some("COMPLETED")),
        patch(
            json!({ "state": "open", "state_reason": "reopened" }),
            answer(TITLE, "open", Some("reopened")),
        ),
        detail_probe(12),
        detail(12, TITLE, "OPEN", Some("REOPENED")),
        patch(json!({ "title": RENAMED }), answer(RENAMED, "open", None)),
        detail_probe(12),
        detail(12, RENAMED, "OPEN", None),
    ];
    let (app, transport, cx) = open_app(Some(widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let sent = |method: &str| -> Vec<Value> {
        transport
            .requests()
            .iter()
            .filter(|request| request.method().as_str() == method)
            .filter(|request| !request.url().path().ends_with("/graphql"))
            .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
            .collect()
    };
    let shown = |cx: &mut VisualTestContext| -> Option<(u64, String, IssueState)> {
        let screen = app
            .shell
            .read_with(cx, |shell, _| shell.screen_view(Screen::Issues))
            .and_then(|view| view.downcast::<IssuesScreen>().ok())?;
        screen.read_with(cx, |screen, cx| {
            let detail = screen.detail()?.read(cx);
            let summary = &detail.detail(cx)?.summary;
            Some((detail.number(), summary.title.clone(), summary.state))
        })
    };

    // Ctrl+4, Enter: the newest issue opens.
    keys(cx, "ctrl-4");
    keys(cx, "enter");
    assert_eq!(shown(cx), Some((12, TITLE.to_owned(), IssueState::Open)));

    // C puts the cursor in the composer; the comment is typed and sent with Ctrl+Enter.
    keys(cx, "c");
    type_text(cx, COMMENT);
    keys(cx, "ctrl-enter");
    assert_eq!(sent("POST"), [json!({ "body": COMMENT })]);
    // The keyboard stays in the emptied composer, ready for the next comment, as on GitHub.
    let after_sending = focus_path(cx);
    assert!(
        after_sending.contains("Composer"),
        "the keyboard stays in the composer after sending: {after_sending}"
    );
    assert!(
        toast_title(cx).is_none_or(|title| !title.to_lowercase().contains("couldn")),
        "no failure"
    );

    // Back from the composer to the issue (Shift+F6), then the palette closes it.
    keys(cx, "shift-f6");
    let focus = cx.update(|window, cx| {
        let screen = app
            .shell
            .read(cx)
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<IssuesScreen>().ok())?;
        let detail = screen.read(cx).detail()?.read(cx);
        let composer = gpui::Focusable::focus_handle(detail.composer().read(cx), cx);
        Some((
            gpui::Focusable::focus_handle(detail, cx).contains_focused(window, cx),
            composer.contains_focused(window, cx),
        ))
    });
    assert_eq!(
        focus,
        Some((true, false)),
        "Shift+F6 leaves the composer for the issue (in the issue, in the composer): {}",
        focus_path(cx)
    );
    command(&app, cx, "Close issue");
    assert_eq!(
        sent("PATCH"),
        [json!({ "state": "closed", "state_reason": "completed" })],
        "unmatched: {:?}",
        transport.unmatched()
    );
    assert_eq!(
        shown(cx),
        Some((
            12,
            TITLE.to_owned(),
            IssueState::Closed(Some(CloseReason::Completed))
        ))
    );
    command(&app, cx, "Reopen issue");
    assert_eq!(shown(cx).map(|(_, _, state)| state), Some(IssueState::Open));

    // F2 opens the title with the old one selected: typing replaces it, Enter saves.
    keys(cx, "f2");
    type_text(cx, RENAMED);
    keys(cx, "enter");
    assert_eq!(
        sent("PATCH"),
        [
            json!({ "state": "closed", "state_reason": "completed" }),
            json!({ "state": "open", "state_reason": "reopened" }),
            json!({ "title": RENAMED }),
        ],
        "exactly the documented bodies, in order"
    );
    assert_eq!(shown(cx), Some((12, RENAMED.to_owned(), IssueState::Open)));
    assert!(
        drawn(cx, "issue-detail-title"),
        "the title is back in place"
    );
    assert_eq!(problems(cx), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Flow 7: the Inbox.

/// "Working in ada/widgets, two notifications this morning: a review request on
/// octocat/Hello-World#1347 and a mention in an issue. Enter on the review request opens the
/// pull request here, and it is read now. Back in the Inbox, E marks the mention done, but I
/// wasn't finished with it: Undo brings it back and GitHub never hears of the Done."
#[gpui::test]
fn an_inbox_review_request_opens_its_pull_request_and_done_can_be_undone(cx: &mut TestAppContext) {
    use crate::inbox::listing;
    use crate::pull_merge::{list, opened};
    use crate::repositories::{open_app, sign_in, viewer};
    use lycoris_app::inbox::InboxScreen;
    use lycoris_app::pull_request_list::PullRequestsScreen;
    use serde_json::json;

    let thread = |id: &str, kind: &str, path: &str, title: &str, reason: &str, minute: u32| {
        json!({
            "id": id,
            "repository": { "name": "Hello-World", "full_name": "octocat/Hello-World" },
            "subject": {
                "title": title,
                "url": format!("https://api.github.com/repos/octocat/Hello-World/{path}"),
                "latest_comment_url": null,
                "type": kind
            },
            "reason": reason,
            "unread": true,
            "updated_at": format!("2026-12-04T15:{minute:02}:00Z"),
            "last_read_at": null
        })
    };
    let review = thread(
        "81",
        "PullRequest",
        "pulls/1347",
        "Back off fetches when the remote is rate limited",
        "review_requested",
        30,
    );
    let mention = thread("82", "Issue", "issues/7", "Fetch hangs", "mention", 20);
    let subjects = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects", "variables": {
                "owner0": "octocat", "name0": "Hello-World", "number0": 1347,
                "owner1": "octocat", "name1": "Hello-World", "number1": 7 } }
        },
        "response": { "status": 200, "body": { "data": {
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T16:00:00Z" },
            "subject0": { "issueOrPullRequest": { "__typename": "PullRequest",
                "pullState": "OPEN", "isDraft": false, "reviewDecision": null } },
            "subject1": { "issueOrPullRequest": { "__typename": "Issue",
                "issueState": "OPEN", "stateReason": null } }
        } } }
    })
    .to_string();
    let mut exchanges = vec![
        viewer(),
        listing(None, "W/\"m1\"", &[review, mention]),
        subjects,
        json!({
            "request": { "method": "PATCH",
                         "url": "https://api.github.com/notifications/threads/81" },
            "response": { "status": 205 }
        })
        .to_string(),
    ];
    // The write makes the Inbox ask for its listing again: unchanged.
    exchanges.push(
        json!({
            "request": { "method": "GET",
                "url": "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
                "headers": { "if-none-match": "W/\"m1\"" } },
            "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
        })
        .to_string(),
    );
    exchanges.extend(opened(&|_| {}));
    // Opening a pull request in the app needs a GitHub repository open (without one it opens
    // on GitHub): ada/widgets. Its Pull requests screen reads the repository, not its list:
    // the detail is shown first.
    exchanges.push(list().swap_remove(0));
    let (app, transport, cx) = open_app(
        Some(crate::pull_request_list::widgets()),
        &exchanges,
        None,
        cx,
    );
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    let writes = || -> Vec<String> {
        transport
            .requests()
            .iter()
            .filter(|request| request.method().as_str() != "GET")
            .filter(|request| !request.url().path().ends_with("/graphql"))
            .map(|request| format!("{} {}", request.method(), request.url().path()))
            .collect()
    };
    let rows = |cx: &mut VisualTestContext| -> Vec<String> {
        app.shell
            .read_with(cx, |shell, _| shell.screen_view(Screen::Inbox))
            .and_then(|view| view.downcast::<InboxScreen>().ok())
            .map_or_else(Vec::new, |screen| {
                screen.read_with(cx, |screen, cx| {
                    screen
                        .shown_keys(cx)
                        .into_iter()
                        .map(|key| key.id.to_string())
                        .collect()
                })
            })
    };

    // Ctrl+6: both, newest first.
    keys(cx, "ctrl-6");
    assert_eq!(screen(&app, cx), Screen::Inbox);
    assert_eq!(rows(cx), ["81", "82"]);

    // Enter on the review request: #1347 opens here, and the thread is read.
    keys(cx, "enter");
    assert_eq!(screen(&app, cx), Screen::PullRequests);
    let number = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::PullRequests))
        .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
        .and_then(|screen| {
            screen.read_with(cx, |screen, cx| {
                screen.detail().map(|detail| detail.read(cx).number())
            })
        });
    assert_eq!(
        number,
        Some(1347),
        "the pull request the notification is about"
    );
    assert_eq!(
        writes(),
        ["PATCH /notifications/threads/81"],
        "opening marks it read"
    );

    // Escape: back to the Inbox, where only the mention is unread now.
    keys(cx, "escape");
    assert_eq!(screen(&app, cx), Screen::Inbox);
    assert_eq!(rows(cx), ["82"]);

    // E marks it done; Undo on the toast takes it back, and nothing is ever sent.
    keys(cx, "e");
    assert_eq!(rows(cx), Vec::<String>::new());
    assert_eq!(toast_title(cx).as_deref(), Some("Marked as done"));
    click_toast_button(cx, "Undo");
    assert_eq!(rows(cx), ["82"], "Undo brings it back");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(
        writes(),
        ["PATCH /notifications/threads/81"],
        "GitHub never hears of the undone Done"
    );
}

// ---------------------------------------------------------------------------------------------
// Flow 8: the same stories at the smallest and a wide window.

/// Where a story runs. `Default` is the test platform's window with its stand-in text system,
/// where layout is not checked. `Sized` is a window of that size drawn with the bundled fonts
/// (as on screen), where [`Window::check`] asserts at each step that the named elements are
/// drawn, lie inside the window and do not overlap each other.
#[derive(Clone, Copy, Debug)]
enum Window {
    Default,
    Sized(f32, f32),
}

/// The smallest window the app allows (`metrics::WINDOW_MIN_SIZE`) and a wide desktop one.
const SIZES: [Window; 2] = [Window::Sized(800., 500.), Window::Sized(2560., 1440.)];

impl Window {
    /// Gives the window its size (twice drawn: a page that picks its layout from its measured
    /// width draws once more).
    fn open(self, cx: &mut VisualTestContext) {
        if let Window::Sized(width, height) = self {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
            for _ in 0..2 {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
            }
        }
    }

    /// In a sized window: each of `selectors` is drawn, inside the window, and apart from the
    /// others.
    fn check(self, cx: &mut VisualTestContext, selectors: &[&str]) {
        let Window::Sized(width, height) = self else {
            return;
        };
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let viewport = cx.update(|window, _| window.viewport_size());
        let slack = gpui::px(0.5);
        let boxes: Vec<(&str, gpui::Bounds<gpui::Pixels>)> = selectors
            .iter()
            .map(|&selector| {
                let leaked: &'static str = Box::leak(selector.to_owned().into_boxed_str());
                let bounds = cx
                    .debug_bounds(leaked)
                    .unwrap_or_else(|| panic!("at {width}×{height} `{selector}` is drawn"));
                (selector, bounds)
            })
            .collect();
        for (selector, bounds) in &boxes {
            assert!(
                bounds.left() >= -slack
                    && bounds.top() >= -slack
                    && bounds.right() <= viewport.width + slack
                    && bounds.bottom() <= viewport.height + slack,
                "at {width}×{height} `{selector}` is clipped by the window: {bounds:?}"
            );
            assert!(
                bounds.size.width > gpui::px(0.) && bounds.size.height > gpui::px(0.),
                "at {width}×{height} `{selector}` has room: {bounds:?}"
            );
        }
        for (index, (a, a_box)) in boxes.iter().enumerate() {
            for (b, b_box) in &boxes[index + 1..] {
                let apart = a_box.right() <= b_box.left() + slack
                    || b_box.right() <= a_box.left() + slack
                    || a_box.bottom() <= b_box.top() + slack
                    || b_box.bottom() <= a_box.top() + slack;
                assert!(
                    apart,
                    "at {width}×{height} `{a}` {a_box:?} overlaps `{b}` {b_box:?}"
                );
            }
        }
    }
}

/// A test app that draws text with the bundled fonts, as the app does on screen, and the
/// strict replay check for its end: a plain `#[test]` has its own dispatcher, which no
/// teardown drains, so the check is a guard held for the whole run.
fn real_text() -> (TestAppContext, crate::support::ReplayCheckOnDrop) {
    let text = std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let check = crate::support::ReplayCheckOnDrop;
    (
        TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, text),
        check,
    )
}

#[test]
fn the_commit_loop_fits_the_smallest_and_a_wide_window() {
    for window in SIZES {
        let (mut app, _check) = real_text();
        commit_loop(window, &mut app);
    }
}

// At 800×500 the merge box with the composer under it is taller than the conversation's view:
// the header is compact on a short window, the wheel brings the Merge button out from under
// it, and the confirmation is brought into view when it opens.
#[test]
fn reviewing_and_merging_fits_the_smallest_window() {
    let (mut app, _check) = real_text();
    review_and_merge(SIZES[0], &mut app);
}

#[test]
fn reviewing_and_merging_fits_a_wide_window() {
    let (mut app, _check) = real_text();
    review_and_merge(SIZES[1], &mut app);
}
