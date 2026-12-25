//! The undo history dialog: it opens from memory in the frame it is asked for,
//! "Restore to before this" takes several operations back as one entry that `Ctrl+Z`
//! reverses, an operation that cannot be undone refuses the whole restore by name, and a
//! span holding pushed commits asks first.

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::undo::history_panel::{self, RESTORE_LABEL};
use lycoris_app::undo::{ShowUndoHistory, UndoHistoryPanel};
use lycoris_git::{CaptureScope, CommitRequest, OpKind};
use lycoris_state::{Job, RepositoryModel, Severity};
use lycoris_testkit::TestRepo;

use crate::operations::{dialog, last_toast};
use crate::support::{TestApp, active_model};

fn model(cx: &mut VisualTestContext) -> Entity<RepositoryModel> {
    active_model(cx).expect("a repository is active")
}

/// Commits what is staged, as the app's own commit does: one recorded job.
fn commit(message: &str, cx: &mut VisualTestContext) {
    let message = message.to_owned();
    let job = Job::local("Committing", move |job| {
        job.repository().create_commit(&CommitRequest {
            message: message.clone(),
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Commit, CaptureScope::new());
    model(cx)
        .update(cx, |model, cx| model.enqueue(job, cx))
        .detach();
    cx.run_until_parked();
}

fn create_branch(name: &'static str, cx: &mut VisualTestContext) {
    let job = Job::local("Creating a branch", move |job| {
        job.repository().create_branch(name, None)
    })
    .destructive(OpKind::BranchCreate, CaptureScope::new().with_branch(name));
    model(cx)
        .update(cx, |model, cx| model.enqueue(job, cx))
        .detach();
    cx.run_until_parked();
}

/// `HEAD` and every ref the user has.
fn refs(repo: &TestRepo) -> String {
    let head = repo.git(&["rev-parse", "--symbolic-full-name", "HEAD"]);
    let refs: String = repo
        .git(&["for-each-ref", "--format=%(refname) %(objectname)"])
        .lines()
        .filter(|line| !line.starts_with("refs/lycoris/"))
        .flat_map(|line| [line, "\n"])
        .collect();
    format!("{head}\n{refs}")
}

fn state(repo: &TestRepo) -> String {
    format!(
        "{}\n{}\n{}",
        refs(repo),
        repo.git(&["ls-files", "-s"]),
        repo.git(&["status", "--porcelain"]),
    )
}

/// Five recorded operations (commit, branch, commit, branch, commit); returns the ref state
/// before each, oldest first.
fn five_operations(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let mut before = Vec::new();
    for (step, branch) in [
        (1, None),
        (2, Some("one")),
        (3, None),
        (4, Some("two")),
        (5, None),
    ] {
        before.push(refs(app.repo()));
        if let Some(name) = branch {
            create_branch(name, cx);
        } else {
            app.repo().write("a.txt", format!("step {step}\n"));
            app.repo().git(&["add", "-A"]);
            commit(&format!("step {step}"), cx);
        }
    }
    before
}

fn reads(cx: &mut VisualTestContext) -> usize {
    model(cx).read_with(cx, |model, _| model.undo_history_reads())
}

fn open(app: &TestApp, cx: &mut VisualTestContext) -> Entity<UndoHistoryPanel> {
    cx.dispatch_action(ShowUndoHistory);
    cx.run_until_parked();
    dialog::<UndoHistoryPanel>(app, cx).expect("the undo history opens")
}

fn press_keys(app: &TestApp, keys: &str, cx: &mut VisualTestContext) {
    let root = app.shell.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| root.focus(window, cx));
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

#[gpui::test]
fn the_history_is_drawn_from_memory_in_the_frame_it_is_asked_for(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt zero\ncommit c0", cx);
    five_operations(&app, cx);
    let before = reads(cx);
    let model = model(cx);

    // Inside one update nothing in the background can run: what the dialog holds when it
    // returns is what its first frame draws.
    let (shown, read) = cx.update(|window, cx| {
        UndoHistoryPanel::open(&model, window, cx);
        let panel = app
            .shell
            .read(cx)
            .dialog()
            .cloned()
            .and_then(|view| view.downcast::<UndoHistoryPanel>().ok())
            .expect("the dialog is open in the same frame");
        let shown: Vec<String> = panel
            .read(cx)
            .entries()
            .iter()
            .map(history_panel::describe)
            .collect();
        (shown, model.read(cx).undo_history_reads())
    });
    assert_eq!(
        shown,
        [
            "Commit",
            "Create branch",
            "Commit",
            "Create branch",
            "Commit"
        ]
    );
    assert_eq!(read, before, "opening reads nothing");

    // The "pushed" marks no job paid for are read once, behind the frame (they cost
    // about 10 ms of git per job on a large repository, so only an open panel wants them).
    cx.run_until_parked();
    assert_eq!(
        reads(cx),
        before + 1,
        "the marks, once, after the first frame"
    );
    cx.dispatch_action(lycoris_ui::dialog::Cancel);
    cx.run_until_parked();

    // The palette command opens the same dialog; nothing changed, so nothing is read.
    let panel = open(&app, cx);
    assert_eq!(panel.read_with(cx, |panel, _| panel.entries().len()), 5);
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_index()),
        Some(0)
    );
    assert_eq!(reads(cx), before + 1);
}

#[gpui::test]
fn restoring_to_before_the_fourth_entry_is_one_jump_that_ctrl_z_takes_back(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo("write a.txt zero\ncommit c0", cx);
    let before = five_operations(&app, cx);
    let end = state(app.repo());

    let panel = open(&app, cx);
    // ↓ three times: the fourth entry from the top, the first branch.
    cx.simulate_keystrokes("down down down");
    cx.run_until_parked();
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_index()),
        Some(3)
    );
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.note()).as_deref(),
        Some("Takes back this and the 3 operations after it. You can undo the restore.")
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        dialog::<UndoHistoryPanel>(&app, cx).is_none(),
        "the dialog closes"
    );
    assert_eq!(
        refs(app.repo()),
        before[1],
        "every ref is as before the fourth entry"
    );
    let toast = last_toast(cx).expect("the restore is reported");
    assert_eq!(toast.title.as_ref(), "Undid 4 operations");
    assert!(toast.undo.is_some(), "with Undo");
    let listed: Vec<String> = model(cx).read_with(cx, |model, _| {
        model
            .undo_history()
            .iter()
            .map(history_panel::describe)
            .collect()
    });
    assert_eq!(listed, ["Restored past 4 operations", "Commit"]);

    press_keys(&app, "ctrl-z", cx);
    assert_eq!(
        state(app.repo()),
        end,
        "Ctrl+Z gives the state before the restore"
    );
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Undid the restore")
    );
    press_keys(&app, "ctrl-shift-z", cx);
    assert_eq!(refs(app.repo()), before[1], "Ctrl+Shift+Z jumps again");
}

#[gpui::test]
fn an_operation_that_cannot_be_undone_refuses_the_restore_by_name(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt zero\ncommit c0", cx);
    let first = app.repo().rev_parse("HEAD");
    five_operations(&app, cx);
    // Another tool moves the branch the fourth entry created.
    app.repo().git(&["branch", "-f", "two", &first]);
    let before = state(app.repo());

    let panel = open(&app, cx);
    panel.update(cx, |panel, cx| panel.select(4, cx));
    cx.update(|window, cx| panel.update(cx, |panel, cx| panel.restore(window, cx)));
    cx.run_until_parked();

    assert_eq!(state(app.repo()), before, "nothing changed");
    let toast = last_toast(cx).expect("the refusal is reported");
    assert_eq!(
        toast.title.as_ref(),
        "Can't restore: creating the branch can't be undone"
    );
    assert_eq!(
        toast.detail.as_deref(),
        Some("Refs/heads/two changed since. Nothing was changed.")
    );
    assert_eq!(toast.severity, Severity::Warning);
    assert_eq!(
        model(cx).read_with(cx, |model, _| model.undo_history().len()),
        5,
        "the history is as it was"
    );
}

#[gpui::test]
fn a_span_holding_pushed_commits_asks_first_and_cancel_changes_nothing(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write("a.txt", "zero\n");
    repo.run("git add -A\ngit commit -qm c0\ngit push -q -u origin HEAD");
    let (app, cx) = TestApp::with(repo, cx);
    let first = app.repo().rev_parse("HEAD");
    app.repo().write("a.txt", "one\n");
    app.repo().git(&["add", "-A"]);
    commit("pushed", cx);
    app.repo().git(&["push", "-q", "origin", "HEAD"]);
    app.repo().write("a.txt", "two\n");
    app.repo().git(&["add", "-A"]);
    commit("local", cx);
    let before = state(app.repo());

    let panel = open(&app, cx);
    let pushed: Vec<bool> = panel.read_with(cx, |panel, _| {
        panel.entries().iter().map(|entry| entry.pushed).collect()
    });
    assert_eq!(pushed, [false, true], "the pushed commit is marked");
    panel.update(cx, |panel, cx| panel.select(1, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the pushed-commits question is asked"
    );
    assert!(dialog::<UndoHistoryPanel>(&app, cx).is_none());
    assert_eq!(
        state(app.repo()),
        before,
        "nothing changes before the answer"
    );
    cx.dispatch_action(lycoris_ui::dialog::Cancel);
    cx.run_until_parked();
    assert_eq!(state(app.repo()), before, "Cancel changes nothing");
    assert_eq!(
        model(cx).read_with(cx, |model, _| model.undo_history().len()),
        2
    );

    let panel = open(&app, cx);
    panel.update(cx, |panel, cx| panel.select(1, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), first);
    let toast = last_toast(cx).expect("the restore is reported");
    assert_eq!(toast.title.as_ref(), "Undid 2 operations");
    assert!(toast.undo.is_some());
}

#[gpui::test]
fn an_empty_history_says_so_and_offers_nothing_to_restore(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt zero\ncommit c0", cx);
    let before = state(app.repo());
    let panel = open(&app, cx);
    assert!(panel.read_with(cx, |panel, _| panel.entries().is_empty()));
    assert_eq!(panel.read_with(cx, |panel, _| panel.note()), None);
    assert!(RESTORE_LABEL.starts_with("Restore"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(state(app.repo()), before);
    assert!(last_toast(cx).is_none());
}

/// The list follows the selection from the keyboard: an operation below the fold is seen
/// before Enter restores the repository to before it.
#[gpui::test]
fn the_list_scrolls_to_the_selected_operation(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt zero\ncommit c0", cx);
    for step in 0..16 {
        create_branch(Box::leak(format!("topic-{step}").into_boxed_str()), cx);
    }
    let panel = open(&app, cx);
    let in_view = |row: &'static str, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let list = cx
            .debug_bounds("undo-history-list")
            .expect("the list is drawn");
        let row = cx.debug_bounds(row).expect("the row is laid out");
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(!in_view("undo-history-row-15", cx));
    for _ in 0..15 {
        cx.simulate_keystrokes("down");
    }
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_index()),
        Some(15)
    );
    assert!(in_view("undo-history-row-15", cx));
}
