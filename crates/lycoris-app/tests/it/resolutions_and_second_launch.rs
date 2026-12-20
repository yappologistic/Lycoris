//! Regression tests for conflict resolutions, the second launch and related app behaviour:
//! each test states the behaviour that should hold, and each failed before its fix.

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Shell;
use lycoris_app::conflicts::ConflictEditor;
use lycoris_app::single_instance::{self, Claim, Handoffs, Primary, Raise};
use lycoris_app::undo::Undo;
use lycoris_git::{BlockChoice, ConflictText, Resolution};
use lycoris_store::Paths;
use lycoris_testkit::TestRepo;

use crate::operations::{conflict_panel, refresh};
use crate::support::{TestApp, test_services};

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

/// A merge stopped on `a.txt` with three conflict blocks (the conflict editor's fixture).
const THREE_BLOCKS: &str = r"printf a.txt 1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n
commit first
branch feature
switch feature
printf a.txt 1\nF2\n3\n4\n5\n6\nF7\n8\n9\n10\n11\nF12\n13\n
commit feature work
switch main
printf a.txt 1\nM2\n3\n4\n5\n6\nM7\n8\n9\n10\n11\nM12\n13\n
commit main work
git! merge --no-edit feature";

fn unmerged(repo: &TestRepo) -> String {
    repo.git(&["diff", "--name-only", "--diff-filter=U"])
}

/// Sleeps on the real clock (the single-instance listener is a real thread).
fn real_sleep(duration: Duration) {
    #[expect(
        clippy::disallowed_methods,
        reason = "waits for a real OS thread, which the test executor does not drive"
    )]
    std::thread::sleep(duration);
}

/// Takes the primary role for `paths`: its lock and the hand-overs its listener queues.
fn become_primary(paths: &Paths) -> (lycoris_store::PrimaryLock, Handoffs) {
    match single_instance::claim(paths, &Raise::default()) {
        Claim::Primary(Primary {
            lock,
            handoffs: Some(handoffs),
        }) => (lock, handoffs),
        other => panic!("expected to be the primary: {other:?}"),
    }
}

/// The message the primary's app takes within half a second, if one is queued (taking it
/// acknowledges it to the second launch).
fn receives(handoffs: &mut Handoffs) -> Option<Raise> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(500) {
        if let Ok(handoff) = handoffs.try_recv() {
            return Some(handoff.take());
        }
        real_sleep(Duration::from_millis(5));
    }
    None
}

// ---------------------------------------------------------------------------------------
// A resolution recorded before a restart is "undone" after its merge is gone.
// ---------------------------------------------------------------------------------------

/// Mid-merge "Use main", quit, start again, abort the merge: Ctrl+Z must not write the
/// conflict stages and the marker file back into a repository that has no merge in progress.
/// Today the resolution's entry is tracked only in memory (`UndoState::resolutions`), so
/// after a restart nothing drops it, and `plan_undo` allows any paths-only record whose
/// "after" state matches, whatever the operation.
#[gpui::test]
fn a_resolution_from_before_a_restart_is_not_undone_once_its_merge_is_gone(
    cx: &mut TestAppContext,
    restarted: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let panel = conflict_panel(cx);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    cx.run_until_parked();
    assert_eq!(unmerged(app.repo()), "");
    assert_eq!(app.repo().read("a.txt"), b"main\n");

    // Quit and start again on the same data directory: a fresh application state.
    let paths = app.dirs.paths.clone();
    let home = app.repo().home().to_owned();
    restarted.update(|cx| {
        let services = test_services(Some(paths), Some(&home), cx);
        lycoris_app::init(services, cx);
    });
    let (_shell, restarted) = restarted.add_window_view(Shell::new);
    restarted.run_until_parked();

    // The merge is aborted (the banner's Abort runs the same command).
    app.repo().git(&["merge", "--abort"]);
    refresh(restarted);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");

    restarted.dispatch_action(Undo);
    restarted.run_until_parked();
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(
        unmerged(app.repo()),
        "",
        "no merge is in progress: Undo must not bring a conflict back"
    );
    assert_eq!(app.repo().read("a.txt"), b"main\n");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

// ---------------------------------------------------------------------------------------
// A reworded MERGE_MSG drops the resolution and the hand edit it protects.
// ---------------------------------------------------------------------------------------

/// The confirmation before replacing hand edits is gone because Undo brings them back. The
/// record is dropped when "the operation changed", and `Operation::Merge` compares the first
/// line of `MERGE_MSG` too: rewording the message (any editor) mid-merge drops the record,
/// and with it the only copy of the hand edit.
#[gpui::test]
fn rewording_the_merge_message_keeps_the_undo_of_a_resolution(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    let panel = conflict_panel(cx);
    app.repo().write("a.txt", "merged by hand\n");
    refresh(cx);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"feature\n");

    std::fs::write(
        app.repo().path().join(".git/MERGE_MSG"),
        "Merge feature: reworded before continuing\n",
    )
    .unwrap();
    refresh(cx);
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(
        app.repo().read("a.txt"),
        b"merged by hand\n",
        "the same merge is still in progress: the hand edit comes back"
    );
}

// ---------------------------------------------------------------------------------------
// "Save and mark resolved" while a block is being edited drops the typed text.
// ---------------------------------------------------------------------------------------

/// Every block is resolved, the user reopens one to edit it by hand, types, and clicks "Save
/// and mark resolved" (the button stays enabled). The text in the field is saved, as
/// Ctrl+Enter would apply it; it used to be saved and staged without it.
#[gpui::test]
fn saving_while_a_block_is_edited_never_drops_the_typed_text(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let open = |cx: &mut VisualTestContext| {
        app.shell
            .read_with(cx, |shell, _| shell.dialog().cloned())
            .and_then(|view| view.downcast::<ConflictEditor>().ok())
    };
    let editor = open(cx).expect("the conflict editor is open");
    cx.simulate_keystrokes("alt-1 alt-1 alt-1");
    assert_eq!(editor.read_with(cx, |editor, _| editor.unresolved()), 0);
    cx.simulate_keystrokes("enter");
    assert!(editor.read_with(cx, |editor, _| editor.is_editing()));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("typed by hand");

    let save = cx
        .debug_bounds("conflict-editor-save")
        .expect("the save button is drawn");
    cx.simulate_click(save.center(), Modifiers::none());
    cx.run_until_parked();

    let saved = String::from_utf8_lossy(&app.repo().read("a.txt")).into_owned();
    assert!(
        open(cx).is_some() || saved.contains("typed by hand"),
        "the editor closed and saved without the text in the field: {saved:?}"
    );
}

// ---------------------------------------------------------------------------------------
// A side that holds a `=======` line resolves to something git never writes.
// ---------------------------------------------------------------------------------------

/// "The result equals git's": a setext heading whose title has seven letters is underlined
/// with seven `=`. When one side adds such a section inside a conflict, the parser took the
/// underline for the separator, so "use ours" kept one line of ours and "use theirs" kept
/// the rest of ours with theirs. Settled with the three versions (as `read_conflict` does
/// with the index stages), every resolution is git's.
#[test]
fn a_side_holding_a_separator_line_resolves_as_git_does() {
    let repo = TestRepo::new();
    repo.write("base.txt", "intro\n");
    repo.write("ours.txt", "intro\n\nChanges\n=======\n\nours text\n");
    repo.write("theirs.txt", "intro\n\nNotes\n-----\n\ntheirs text\n");
    let merge_file = |flags: &[&str]| -> Vec<u8> {
        let mut args = vec![
            "merge-file",
            "-p",
            "-L",
            "HEAD",
            "-L",
            "base",
            "-L",
            "topic",
        ];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["ours.txt", "base.txt", "theirs.txt"]);
        repo.git_output(&args).stdout
    };
    let conflicted = merge_file(&[]);
    let text = ConflictText::parse(conflicted, 7).with_sides(
        Some(b"intro\n"),
        Some(b"intro\n\nChanges\n=======\n\nours text\n"),
        Some(b"intro\n\nNotes\n-----\n\ntheirs text\n"),
    );
    assert!(text.blocks().iter().all(|block| !block.ambiguous));
    let all = |choice: BlockChoice| vec![choice; text.blocks().len()];
    for (choice, favor) in [
        (BlockChoice::Ours, "--ours"),
        (BlockChoice::Theirs, "--theirs"),
        (BlockChoice::OursThenTheirs, "--union"),
    ] {
        let rendered: Vec<u8> = text.render(&all(choice)).into();
        assert_eq!(
            String::from_utf8_lossy(&rendered),
            String::from_utf8_lossy(&merge_file(&[favor])),
            "{favor}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// A second launch while the primary is still starting opens a second instance.
// ---------------------------------------------------------------------------------------

/// The primary used to bind its socket in `claim` but accept only in `serve`, inside GPUI's
/// `run` (after logging, settings, the database and the platform start). A second launch in
/// that window (a double click, a cold start) waited 500 ms for the acknowledgement and then
/// started a second instance. Now the listener runs from `claim` on and the second launch
/// waits until the app takes its message.
#[test]
fn a_second_launch_while_the_primary_starts_still_hands_over() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    let second = { std::thread::spawn(move || single_instance::claim(&paths, &Raise::default())) };
    // The primary is still starting: 700 ms from the lock to `serve` (a cold start).
    real_sleep(Duration::from_millis(700));
    assert!(!second.is_finished(), "the second launch waits");
    assert!(receives(&mut handoffs).is_some(), "its message was queued");
    let claimed = second.join().unwrap();
    assert!(
        matches!(claimed, Claim::HandedOff),
        "a second instance starts: {claimed:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Arguments over 64 KiB make the second launch start a second instance.
// ---------------------------------------------------------------------------------------

/// `MAX_MESSAGE` says "arguments beyond it are dropped"; in fact the truncated message does
/// not decode, the primary sends no acknowledgement, and the second launch starts normally.
#[test]
fn a_second_launch_with_long_arguments_still_hands_over() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let (_lock, mut handoffs) = become_primary(&paths);
    let args: Vec<OsString> = (0..3_000)
        .map(|index| format!("/a/long/enough/path/number-{index:06}/file.txt").into())
        .collect();
    let second =
        { std::thread::spawn(move || single_instance::claim(&paths, &Raise::new(&args, None))) };
    assert!(receives(&mut handoffs).is_some(), "the primary was told");
    let claimed = second.join().unwrap();
    assert!(
        matches!(claimed, Claim::HandedOff),
        "a second instance starts: {claimed:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Another profile in the same session takes the primary's socket away.
// ---------------------------------------------------------------------------------------

/// The lock lives beside the app database, the socket in the runtime directory. Two
/// instances with different data directories and one runtime directory (a development or
/// portable profile started with `XDG_DATA_HOME` set, in the same desktop session) each hold
/// their own lock, but the second deletes the first one's socket and binds its own: second
/// launches of the first profile then raise the wrong instance.
#[test]
fn another_profile_does_not_take_the_primarys_socket() {
    let root = tempfile::tempdir().unwrap();
    let profile = |name: &str| -> Paths {
        let base: &Path = root.path();
        Paths {
            config: base.join(name).join("config"),
            data: base.join(name).join("data"),
            state: base.join(name).join("state"),
            cache: base.join(name).join("cache"),
            runtime: Some(base.join("runtime/lycoris")),
        }
    };
    let (_a_lock, mut a_raises) = become_primary(&profile("a"));
    let (_b_lock, mut b_raises) = become_primary(&profile("b"));

    let raise = Raise::new(&["for-a".into()], None);
    let second = {
        let raise = raise.clone();
        let profile = profile("a");
        std::thread::spawn(move || single_instance::claim(&profile, &raise))
    };
    assert_eq!(
        receives(&mut b_raises),
        None,
        "the other profile's instance was raised instead"
    );
    assert_eq!(receives(&mut a_raises), Some(raise));
    assert!(matches!(second.join().unwrap(), Claim::HandedOff));
}
