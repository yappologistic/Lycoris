//! The conflict panel over real conflicts: mid-rebase sides and Skip/Abort, Mark resolved and
//! leftover markers, delete conflicts; the index after each resolution is checked against git.
//! The conflicted file's diff on the Changes screen is checked against git's own diff of
//! "ours" and the working tree (merge, rebase, delete, binary), and staging keys on it stage
//! nothing.

use std::sync::Arc;

use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use lycoris_app::DiffSource;
use lycoris_app::changes::Changes;
use lycoris_app::conflicts::{choices, kind_text};
use lycoris_app::operations::{Abort, Continue, Skip};
use lycoris_app::undo::{Redo, Undo};
use lycoris_diff::{FileDiff, LineKind};
use lycoris_git::{ConflictKind, Resolution};
use lycoris_testkit::TestRepo;

use crate::operations::{banners, conflict_panel, refresh};
use crate::support::{TestApp, double_click, double_click_at};

/// `feature` has two commits changing `a.txt`, `main` changed it too; the rebase of `feature`
/// onto `main` has stopped at the first commit.
const REBASE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature one
commit feature one
write a.txt feature two
commit feature two
switch main
write a.txt main
commit main work
switch feature
git! rebase main";

/// A merge of `feature` into `main` stopped on `a.txt`, started outside the app.
const MERGE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature
commit feature work
switch main
write a.txt main
commit main work
git! merge --no-edit feature";

/// The unmerged paths git reports.
fn unmerged(app: &TestApp) -> String {
    app.repo().git(&["diff", "--name-only", "--diff-filter=U"])
}

#[gpui::test]
fn mid_rebase_the_sides_are_named_as_the_user_sees_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    let original = app.repo().rev_parse("feature");
    let panel = conflict_panel(cx);
    let (files, sides) = panel.read_with(cx, |panel, _| {
        (panel.files().to_vec(), panel.sides().cloned())
    });
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].kind, ConflictKind::BothModified);
    assert_eq!(files[0].markers, Some(true));
    let labels: Vec<String> = choices(files[0].kind, sides.as_ref())
        .into_iter()
        .map(|choice| choice.label)
        .collect();
    // git's "ours" is the branch being rebased onto; the user's commit is "theirs".
    assert_eq!(labels, ["Use main", "Use feature"]);
    assert_eq!(
        banners(cx)
            .pop()
            .map(|banner| banner.title.to_string())
            .as_deref(),
        Some("Rebasing feature onto main, commit 1 of 2: 1 file has conflicts")
    );

    cx.dispatch_action(Skip);
    cx.run_until_parked();
    assert_eq!(
        banners(cx)
            .pop()
            .map(|banner| banner.title.to_string())
            .as_deref(),
        Some("Rebasing feature onto main, commit 2 of 2: 1 file has conflicts"),
        "Skip dropped the first commit and stopped at the next conflict"
    );
    assert_eq!(unmerged(&app), "a.txt\n");

    cx.dispatch_action(Abort);
    cx.run_until_parked();
    assert_eq!(banners(cx), []);
    assert_eq!(
        app.repo().git(&["symbolic-ref", "--short", "HEAD"]).trim(),
        "feature"
    );
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        original,
        "Abort restored the branch"
    );
    assert!(panel.read_with(cx, |panel, _| !panel.is_visible()));
}

#[gpui::test]
fn using_a_side_mid_rebase_stages_what_git_would(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    let panel = conflict_panel(cx);
    let feature_blob = app.repo().git(&["rev-parse", "feature~1:a.txt"]);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "");
    assert_eq!(
        app.repo().git(&["rev-parse", ":a.txt"]),
        feature_blob,
        "\"Use feature\" stages the commit being replayed"
    );
    assert_eq!(app.repo().read("a.txt"), b"feature one\n");
}

#[gpui::test]
fn mark_resolved_waits_until_the_markers_are_gone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let panel = conflict_panel(cx);
    assert_eq!(
        banners(cx)
            .pop()
            .map(|banner| banner.title.to_string())
            .as_deref(),
        Some("Merging feature into main: 1 file has conflicts"),
        "a merge started in a terminal shows the banner too"
    );

    panel.update(cx, |panel, cx| panel.resolve(Resolution::MarkResolved, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "a.txt\n", "refused while markers remain");

    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    let markers = panel.read_with(cx, |panel, _| panel.files()[0].markers);
    assert_eq!(markers, Some(false), "the edit outside the app is noticed");

    panel.update(cx, |panel, cx| panel.resolve(Resolution::MarkResolved, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "");
    assert_eq!(app.repo().git(&["show", ":a.txt"]), "merged by hand\n");
    assert_eq!(
        banners(cx)
            .pop()
            .map(|banner| banner.title.to_string())
            .as_deref(),
        Some("Merging feature into main: ready to continue")
    );
}

#[gpui::test]
fn a_file_deleted_on_one_side_can_be_kept_or_deleted(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
         write b.txt base
         commit first
         branch feature
         switch feature
         write a.txt feature
         commit feature work
         switch main
         rm a.txt
         commit main deletes
         git! merge --no-edit feature",
        cx,
    );
    let panel = conflict_panel(cx);
    let (kind, sides) = panel.read_with(cx, |panel, _| {
        (panel.files()[0].kind, panel.sides().cloned())
    });
    assert_eq!(kind, ConflictKind::DeletedByUs);
    assert_eq!(
        kind_text(kind, sides.as_ref()),
        "Deleted by main, modified by feature"
    );
    let keep = &choices(kind, sides.as_ref())[0];
    assert_eq!(keep.label, "Keep feature's version");

    panel.update(cx, |panel, cx| panel.resolve(keep.resolution, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "");
    assert_eq!(app.repo().git(&["show", ":a.txt"]), "feature\n");
}

#[gpui::test]
fn mark_resolved_looks_at_the_file_again_before_staging(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let panel = conflict_panel(cx);
    let conflicted = app.repo().read("a.txt");
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.files()[0].markers),
        Some(false)
    );

    // The markers come back (an undo in the editor) before the panel reads the file again.
    std::fs::write(app.repo().path().join("a.txt"), &conflicted).unwrap();
    panel.update(cx, |panel, cx| panel.resolve(Resolution::MarkResolved, cx));
    cx.run_until_parked();
    assert_eq!(
        unmerged(&app),
        "a.txt\n",
        "a file with markers is not staged"
    );
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.files()[0].markers),
        Some(true),
        "the panel shows the markers it found"
    );
    assert!(
        crate::operations::all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref()
                == "a.txt still has conflict markers; edit them out first")
    );
}

#[gpui::test]
fn a_conflicted_file_staged_as_git_left_it_is_not_resolved(cx: &mut TestAppContext) {
    // `git add` on the file with its markers ends the conflict in the index, but the file is
    // exactly what git left (`AUTO_MERGE`): nothing was resolved, so no "all resolved".
    let (app, cx) = TestApp::with_repo(&format!("{MERGE_STOPPED}\nadd a.txt"), cx);
    let panel = conflict_panel(cx);
    assert_eq!(unmerged(&app), "");
    assert!(app.repo().read("a.txt").starts_with(b"<<<<<<<"));
    assert!(panel.read_with(cx, |panel, _| panel.files().is_empty()));
    assert!(
        !panel.read_with(cx, |panel, _| panel.is_visible()),
        "the panel does not claim the merge is resolved"
    );
}

#[gpui::test]
fn conflicts_resolved_before_the_app_started_still_read_as_resolved(cx: &mut TestAppContext) {
    // Resolved in a terminal before launch: the app never saw a conflict, but git's
    // `AUTO_MERGE` record shows the files were changed since the merge stopped.
    let (_app, cx) = TestApp::with_repo(
        &format!("{MERGE_STOPPED}\nwrite a.txt merged by hand\nadd a.txt"),
        cx,
    );
    let panel = conflict_panel(cx);
    assert!(panel.read_with(cx, |panel, _| panel.files().is_empty()));
    assert!(
        panel.read_with(cx, |panel, _| panel.is_visible()),
        "the panel offers Continue for the resolved merge"
    );
    assert_eq!(
        banners(cx)
            .pop()
            .map(|banner| banner.title.to_string())
            .as_deref(),
        Some("Merging feature into main: ready to continue")
    );
}

/// A merge of `feature` into `main` stopped on `a.txt` and `b.txt`.
const MERGE_STOPPED_TWICE: &str = "write a.txt base
write b.txt base
commit first
branch feature
switch feature
write a.txt feature
write b.txt feature
commit feature work
switch main
write a.txt main
write b.txt main
commit main work
git! merge --no-edit feature";

#[gpui::test]
fn resolve_buttons_act_on_the_file_they_sit_with(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED_TWICE, cx);
    cx.run_until_parked();
    assert_eq!(
        shown_diff(&app, cx).as_deref(),
        Some("a.txt"),
        "the first conflict's diff shows without a click"
    );
    let block = cx
        .debug_bounds("conflict-selected")
        .expect("the Changes screen shows the conflicts with the first file selected");
    let actions = cx.debug_bounds("conflict-actions").unwrap();
    assert!(
        inside(actions, block),
        "the resolutions sit inside the selected file's block"
    );

    // Click the second file's row, just under the first file's block.
    let second_row = gpui::point(
        block.center().x,
        block.bottom() + lycoris_theme::metrics::ROW_HEIGHT / 2.,
    );
    cx.simulate_click(second_row, gpui::Modifiers::none());
    cx.run_until_parked();
    let moved = cx.debug_bounds("conflict-selected").unwrap();
    assert!(moved.top() > block.top(), "the block follows the selection");
    let actions = cx.debug_bounds("conflict-actions").unwrap();
    assert!(inside(actions, moved));
    assert_eq!(shown_diff(&app, cx).as_deref(), Some("b.txt"));

    // Its first resolution, "Use main", resolves that file and leaves the other alone.
    let first_button = actions.origin + gpui::point(gpui::px(16.), gpui::px(12.));
    cx.simulate_click(first_button, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "a.txt\n");
    assert_eq!(app.repo().read("b.txt"), b"main\n");
    // The resolved file leaves the list; the one left is selected and its diff shown.
    assert_eq!(shown_diff(&app, cx).as_deref(), Some("a.txt"));
}

/// Whether `inner` lies within `outer`, edges included.
fn inside(inner: gpui::Bounds<gpui::Pixels>, outer: gpui::Bounds<gpui::Pixels>) -> bool {
    inner.left() >= outer.left()
        && inner.top() >= outer.top()
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

/// The path of the file the Changes screen's diff pane shows.
fn shown_diff(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    let changes = changes_screen(app, cx);
    changes.read_with(cx, |changes, cx| {
        Some(changes.diff_pane().read(cx).file()?.path.to_string())
    })
}

/// The Changes screen.
fn changes_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<Changes> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(lycoris_app::Screen::Changes)
            .and_then(|view| view.downcast::<Changes>().ok())
            .expect("the Changes screen is built")
    })
}

/// What the Changes screen shows for the selected conflict: the diff pane's source and
/// diff, the legend in its header, and the conflicts panel's guidance.
struct Shown {
    source: Option<DiffSource>,
    diff: Option<Arc<FileDiff>>,
    legend: String,
    guidance: String,
    line_selection: bool,
}

fn shown(app: &TestApp, cx: &mut VisualTestContext) -> Shown {
    let changes = changes_screen(app, cx);
    changes.read_with(cx, |changes, cx| {
        let pane = changes.diff_pane().read(cx);
        Shown {
            source: pane.file().map(|file| file.source.clone()),
            diff: pane.diff(cx),
            legend: changes.conflict_legend().read(cx).text().to_string(),
            guidance: changes.conflict_panel().read(cx).guidance(),
            line_selection: pane.line_selection_enabled(),
        }
    })
}

/// What git itself shows between index stage 2 ("ours") and the working-tree file.
fn ours_to_worktree(app: &TestApp, path: &str) -> lycoris_diff::Content {
    let ours = app
        .repo()
        .git_output(&["show", &format!(":2:{path}")])
        .stdout;
    let patch = lycoris_testkit::diff_no_index(&ours, &app.repo().read(path));
    lycoris_diff::parse(&patch).files.remove(0).content
}

/// Each line of a text diff as `+`, `-` or ` ` and its text.
fn lines(file: &FileDiff) -> Vec<String> {
    file.hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| {
            let marker = match line.kind {
                LineKind::Added => '+',
                LineKind::Removed => '-',
                LineKind::Context => ' ',
            };
            format!("{marker}{}", line.text)
        })
        .collect()
}

#[gpui::test]
fn a_merge_conflict_reads_as_the_markers_added_to_the_current_branch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    cx.run_until_parked();

    let shown = shown(&app, cx);
    assert_eq!(shown.source, Some(DiffSource::Conflict("a.txt".into())));
    let diff = shown.diff.expect("the conflict's diff is loaded");
    assert_eq!(
        diff.content,
        ours_to_worktree(&app, "a.txt"),
        "git's own diff"
    );
    assert_eq!(
        lines(&diff),
        [
            "+<<<<<<< HEAD",
            " main",
            "+=======",
            "+feature",
            "+>>>>>>> feature"
        ]
    );
    assert_eq!(
        shown.legend,
        "Against main · feature's lines added between markers"
    );
    assert!(
        cx.debug_bounds("conflict-legend").is_some(),
        "in the header"
    );
    assert!(
        !shown.line_selection,
        "no line gutter or hunk buttons on a conflict"
    );
}

#[gpui::test]
fn mid_rebase_the_conflict_diff_and_its_legend_follow_the_users_view(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    cx.run_until_parked();

    let shown = shown(&app, cx);
    let diff = shown.diff.expect("the conflict's diff is loaded");
    assert_eq!(
        diff.content,
        ours_to_worktree(&app, "a.txt"),
        "git's own diff"
    );
    // git's "ours" is main, the branch rebased onto: its line is the context, the user's
    // commit brings the added lines.
    let lines = lines(&diff);
    assert!(lines.contains(&" main".to_owned()), "{lines:?}");
    assert!(lines.contains(&"+feature one".to_owned()), "{lines:?}");
    assert_eq!(
        shown.legend, "Against main · feature's lines added between markers",
        "the same names as the panel's Use main / Use feature"
    );
}

#[gpui::test]
fn a_delete_conflict_shows_what_happened_instead_of_a_diff(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base
         write b.txt base
         commit first
         branch feature
         switch feature
         write a.txt feature
         commit feature work
         switch main
         rm a.txt
         commit main deletes
         git! merge --no-edit feature",
        cx,
    );
    cx.run_until_parked();

    let shown = shown(&app, cx);
    assert_eq!(shown.source, None, "no diff for a file one side deleted");
    assert!(cx.debug_bounds("conflict-summary").is_some());
    assert!(cx.debug_bounds("conflict-legend").is_none());
}

#[gpui::test]
fn a_binary_conflict_shows_as_a_binary_file(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write keep.txt x\ncommit base");
    repo.write("image.bin", b"base\0");
    repo.run("commit add image\nswitch -c feature");
    repo.write("image.bin", b"feature\0");
    repo.run("commit feature image\nswitch main");
    repo.write("image.bin", b"main\0");
    repo.run("commit main image\ngit! merge feature");
    let (app, cx) = TestApp::with(repo, cx);
    cx.run_until_parked();

    let shown = shown(&app, cx);
    assert_eq!(shown.source, Some(DiffSource::Conflict("image.bin".into())));
    let diff = shown.diff.expect("the conflict's entry is loaded");
    assert!(
        matches!(diff.content, lycoris_diff::Content::Binary { .. }),
        "{diff:?}"
    );
}

/// The conflicts panel's guidance after a staging key on a file with conflict markers.
const RESOLVE_FIRST: &str =
    "Resolve this file first: use one side, or edit out the markers and mark it resolved.";

#[gpui::test]
fn staging_keys_on_a_conflict_stage_nothing_and_say_to_resolve_first(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    cx.run_until_parked();
    let index = app.repo().git(&["ls-files", "--stage"]);
    let file = app.repo().read("a.txt");
    assert_eq!(
        shown(&app, cx).guidance,
        "Resolve each file, then continue the merge."
    );

    // On the panel's row.
    let row = cx.debug_bounds("conflict-selected").unwrap();
    cx.simulate_click(
        gpui::point(row.left() + gpui::px(40.), row.top() + gpui::px(10.)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    for key in ["space", "delete", "backspace"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(shown(&app, cx).guidance, RESOLVE_FIRST, "after {key}");
    }

    // In its diff, reached with F6.
    let changes = changes_screen(&app, cx);
    let diff_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            changes
                .read(cx)
                .diff_pane()
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        })
    };
    for _ in 0..6 {
        if diff_focused(cx) {
            break;
        }
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
    }
    assert!(diff_focused(cx), "F6 reaches the conflict's diff");
    // Selecting the file again clears the refusal; each key brings it back.
    for key in ["space", "enter", "shift-enter", "delete", "backspace"] {
        changes.update(cx, |changes, cx| {
            changes
                .conflict_panel()
                .update(cx, |panel, cx| panel.select(0, cx));
        });
        cx.run_until_parked();
        assert_ne!(shown(&app, cx).guidance, RESOLVE_FIRST);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(shown(&app, cx).guidance, RESOLVE_FIRST, "after {key}");
    }

    assert_eq!(
        app.repo().git(&["ls-files", "--stage"]),
        index,
        "nothing staged"
    );
    assert_eq!(app.repo().read("a.txt"), file, "nothing discarded");
    assert_eq!(unmerged(&app), "a.txt\n");
}

#[gpui::test]
fn the_resolve_first_guidance_ends_with_its_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED_TWICE, cx);
    cx.run_until_parked();
    let row = cx.debug_bounds("conflict-selected").unwrap();
    cx.simulate_click(
        gpui::point(row.left() + gpui::px(40.), row.top() + gpui::px(10.)),
        gpui::Modifiers::none(),
    );
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(
        shown(&app, cx)
            .guidance
            .starts_with("Resolve this file first")
    );

    let changes = changes_screen(&app, cx);
    changes.update(cx, |changes, cx| {
        changes
            .conflict_panel()
            .update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    });
    cx.run_until_parked();

    assert_eq!(unmerged(&app), "b.txt\n");
    assert_eq!(
        shown(&app, cx).guidance,
        "Resolve each file, then continue the merge.",
        "the refusal was about a.txt, not the file selected now"
    );
}

// Resolution undo: every resolution is recorded, mid-operation too, and the records go with
// the operation when it ends.

/// The newest toast's title.
fn last_toast_title(cx: &mut VisualTestContext) -> Option<String> {
    crate::operations::last_toast(cx).map(|toast| toast.title.to_string())
}

/// Takes the incoming side of `a.txt` through a conflict panel, after a hand edit.
fn use_theirs_after_a_hand_edit(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u8> {
    let panel = conflict_panel(cx);
    let mut edited = app.repo().read("a.txt");
    edited.extend_from_slice(b"my hand edit\n");
    app.repo().write("a.txt", &edited);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_none()),
        "nothing is asked first: Undo can bring the edit back"
    );
    assert_eq!(app.repo().read("a.txt"), b"feature\n");
    assert_eq!(unmerged(app), "");
    let toast = crate::operations::last_toast(cx).expect("the resolution reports itself");
    assert_eq!(toast.title.as_ref(), "Resolved a.txt");
    assert!(toast.undo.is_some(), "and offers Undo mid-merge");
    edited
}

#[gpui::test]
fn using_a_side_mid_merge_is_undone_with_the_hand_edits(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let edited = use_theirs_after_a_hand_edit(&app, cx);

    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), edited);
    assert_eq!(unmerged(&app), "a.txt\n", "the conflict is back");
    assert!(app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(
        last_toast_title(cx).as_deref(),
        Some("Undid the resolution")
    );
}

#[gpui::test]
fn after_continue_undo_takes_the_merge_and_the_resolutions_went_with_it(cx: &mut TestAppContext) {
    // Started in a terminal: Continue records the merge's entry itself.
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let before = app.repo().rev_parse("HEAD");
    use_theirs_after_a_hand_edit(&app, cx);
    cx.dispatch_action(Continue);
    cx.run_until_parked();
    assert_eq!(crate::operations::parents(&app).len(), 3, "merged");

    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), before, "the merge is undone");
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(
        last_toast_title(cx).as_deref(),
        Some("Nothing to undo"),
        "the resolution was part of the merge, not an entry of its own"
    );
}

#[gpui::test]
fn an_abort_takes_the_resolutions_and_their_undos_with_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED_TWICE, cx);
    let panel = conflict_panel(cx);
    // Resolve both, then undo the second: one resolution to undo, one to redo.
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "");
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "b.txt\n");

    // Aborted in a terminal: the next job notices.
    app.repo().git(&["merge", "--abort"]);
    refresh(cx);
    cx.dispatch_action(Redo);
    cx.run_until_parked();
    assert_eq!(last_toast_title(cx).as_deref(), Some("Nothing to redo"));
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(last_toast_title(cx).as_deref(), Some("Nothing to undo"));
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

#[gpui::test]
fn a_rebase_step_drops_the_resolutions_of_the_step_before(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    let panel = conflict_panel(cx);
    // Keeping `main`'s line makes the second commit conflict too.
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    cx.run_until_parked();
    // Continued in a terminal, so no entry of the app's stands between the steps.
    let output = app
        .repo()
        .git_output(&["-c", "core.editor=true", "rebase", "--continue"]);
    assert!(
        !output.status.success(),
        "stopped again at the second commit"
    );
    refresh(cx);
    assert_eq!(unmerged(&app), "a.txt\n");

    // The first step's resolution went with its step: undoing it now would only be refused
    // ("HEAD changed since") and stand in front of every older entry.
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(last_toast_title(cx).as_deref(), Some("Nothing to undo"));
    assert_eq!(unmerged(&app), "a.txt\n");
}

/// After a restart, a resolution made before it still belongs to its merge (the record names
/// it): once the merge is continued, Ctrl+Z takes the merge back, and the next Ctrl+Z goes past
/// the resolution to the entry before it, never writing conflict stages into a repository
/// with no merge in progress. "Use ours" leaves the file as the undone merge does, so only
/// the operation tells the two apart.
#[gpui::test]
fn after_a_restart_continue_then_undo_twice_skips_the_resolution_of_the_merge(
    cx: &mut TestAppContext,
    restarted: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let before = app.repo().rev_parse("HEAD");
    // An older entry the app recorded: a branch created while the merge is stopped.
    let model = crate::support::active_model(cx).expect("the repository is open");
    let branch = lycoris_state::Job::local("Creating side", |job| {
        job.repository().create_branch("side", None)
    })
    .destructive(
        lycoris_git::OpKind::BranchCreate,
        lycoris_git::CaptureScope::new().with_branch("side"),
    );
    let _task = model.update(cx, |model, cx| model.enqueue(branch, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("side"), before);
    let panel = conflict_panel(cx);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "");

    let restarted = restart(&app, restarted);
    restarted.dispatch_action(Continue);
    restarted.run_until_parked();
    assert_eq!(crate::operations::parents(&app).len(), 3, "merged");

    restarted.simulate_keystrokes("ctrl-z");
    restarted.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), before, "the merge is undone");
    restarted.simulate_keystrokes("ctrl-z");
    restarted.run_until_parked();
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(unmerged(&app), "", "no conflict without its merge");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(
        app.repo().git(&["branch", "--list", "side"]),
        "",
        "the entry before the resolution was undone: nothing stands in front of it"
    );
}

/// Starts the app again on `app`'s data directory: a fresh application state in `restarted`,
/// as after quitting and launching again.
fn restart<'a>(app: &TestApp, restarted: &'a mut TestAppContext) -> &'a mut VisualTestContext {
    let paths = app.dirs.paths.clone();
    let home = app.repo().home().to_owned();
    restarted.update(|cx| {
        let services = crate::support::test_services(Some(paths), Some(&home), cx);
        lycoris_app::init(services, cx);
    });
    let (_shell, restarted) = restarted.add_window_view(lycoris_app::Shell::new);
    restarted.run_until_parked();
    restarted
}

/// The annotations on the Changes screen's diff, as `Debug` text (line range and tone).
fn diff_annotations(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let changes = changes_screen(app, cx);
    changes.read_with(cx, |changes, cx| {
        let pane = changes.diff_pane().read(cx);
        pane.view()
            .read(cx)
            .annotations()
            .iter()
            .map(|annotation| format!("{annotation:?}"))
            .collect()
    })
}

#[gpui::test]
fn each_conflict_block_is_marked_in_the_diffs_gutter_until_it_is_resolved(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    cx.run_until_parked();
    let [marker] = &diff_annotations(&app, cx)[..] else {
        panic!("one marker expected: {:?}", diff_annotations(&app, cx));
    };
    // `<<<<<<< HEAD` is line 1 of the file, `>>>>>>> feature` line 5.
    assert!(
        marker.contains("at: LineRef { side: New, line: 5 }")
            && marker.contains("from: Some(LineRef { side: New, line: 1 })")
            && marker.contains("marker: Some(Danger)"),
        "{marker}"
    );

    let panel = conflict_panel(cx);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert_eq!(
        diff_annotations(&app, cx),
        [] as [String; 0],
        "a diff that is no longer a conflict's carries no markers"
    );
}

// The external merge tool.

/// Sets `[merge] tool` and defines tools in the test repository's config: `fake` writes a
/// resolution, `broken` fails.
fn set_up_merge_tools(app: &TestApp, tool: &str, cx: &mut VisualTestContext) {
    let repo = app.repo();
    repo.git(&[
        "config",
        "mergetool.fake.cmd",
        r#"printf 'by the tool\n' > "$MERGED""#,
    ]);
    repo.git(&["config", "mergetool.fake.trustExitCode", "true"]);
    repo.git(&[
        "config",
        "mergetool.broken.cmd",
        "echo the tool crashed >&2; exit 3",
    ]);
    repo.git(&["config", "mergetool.broken.trustExitCode", "true"]);
    let settings = crate::support::app_state(cx, |state, _| state.settings.clone());
    let tool = tool.to_owned();
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.merge.tool = tool, cx);
        });
    });
}

#[gpui::test]
fn the_merge_tool_resolves_the_file_and_undo_puts_the_conflict_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    set_up_merge_tools(&app, "fake", cx);
    let panel = conflict_panel(cx);
    panel.update(cx, lycoris_app::conflicts::ConflictPanel::open_merge_tool);
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"by the tool\n");
    assert_eq!(unmerged(&app), "");
    let toast = crate::operations::last_toast(cx).expect("the run reports itself");
    assert_eq!(toast.title.as_ref(), "Resolved a.txt in fake");
    assert!(toast.undo.is_some());

    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "a.txt\n", "the conflict is back");
}

#[gpui::test]
fn a_failing_merge_tool_leaves_the_conflict_and_says_what_it_reported(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    set_up_merge_tools(&app, "broken", cx);
    let before = app.repo().read("a.txt");
    let panel = conflict_panel(cx);
    panel.update(cx, lycoris_app::conflicts::ConflictPanel::open_merge_tool);
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), before);
    assert_eq!(unmerged(&app), "a.txt\n");
    let toast = crate::operations::last_toast(cx).expect("the failure is reported");
    assert_eq!(toast.title.as_ref(), "a.txt is still conflicted");
    assert!(
        toast
            .detail
            .as_ref()
            .is_some_and(|detail| !detail.is_empty()),
        "with what git said: {:?}",
        toast.detail
    );
    assert!(toast.undo.is_none(), "nothing changed, nothing to undo");
}

/// The next conflicted file moves up to where the resolved one was; it stays as it is.
#[gpui::test]
fn a_double_click_on_a_side_resolves_one_file(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED_TWICE, cx);
    cx.run_until_parked();
    let actions = cx.debug_bounds("conflict-actions").unwrap();
    let first_button = actions.origin + gpui::point(gpui::px(16.), gpui::px(12.));
    double_click_at(first_button, cx);
    assert_eq!(unmerged(&app), "b.txt\n");
}

/// The rebase stops again at the next commit, whose changes a second skip would drop too.
#[gpui::test]
fn a_double_click_on_skip_skips_one_commit(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    cx.run_until_parked();
    double_click("conflicts-skip", cx);
    assert_eq!(unmerged(&app), "a.txt\n", "two commits were skipped");
}
