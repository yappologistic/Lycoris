//! The task centre: the status bar's indicator, the popover opened by a click or "Show
//! tasks", finished tasks with their output (credentials redacted) and Retry, and Escape
//! giving focus back. A failing clone is the task: it reports to the task centre as an
//! external task.

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::repositories::{CloneRequest, Clones};
use lycoris_git::CloneOptions;
use lycoris_state::TaskState;

use crate::support::{TestApp, app_state};

/// A URL with a password that nothing answers: the clone fails at once.
const SECRET_URL: &str = "https://ada:s3cret-token@127.0.0.1:9/demo.git";

/// Starts a clone of `url` into the home's `demo` folder and lets it end.
fn clone_and_wait(app: &TestApp, url: &str, cx: &mut VisualTestContext) {
    let dest = app.dirs.home().join("demo");
    let clones = cx.update(|_, cx| Clones::global(cx));
    clones.update(cx, |clones, cx| {
        clones.start(
            CloneRequest {
                name: "demo".into(),
                url: url.to_owned(),
                dest,
                options: CloneOptions::default(),
            },
            cx,
        );
        clones.send_to_background(cx);
    });
    cx.run_until_parked();
}

fn is_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    let indicator = app
        .shell
        .read_with(cx, |shell, _| shell.task_indicator().clone());
    indicator.read_with(cx, |indicator, _| indicator.is_open())
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn show_tasks_lists_a_failed_task_with_redacted_output(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    clone_and_wait(&app, SECRET_URL, cx);
    let before = cx.update(|window, cx| window.focused(cx));

    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("Show tasks");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(is_open(&app, cx));
    assert!(cx.debug_bounds("task-center").is_some());
    assert!(cx.debug_bounds("task-finished-0").is_some());

    let (state, can_retry) = app_state(cx, |state, cx| {
        let tasks = state.tasks.read(cx);
        let task = tasks.tasks().next().cloned();
        let retry = task.as_ref().is_some_and(|task| tasks.can_retry(task.id));
        (task.map(|task| task.state), retry)
    });
    let Some(TaskState::Failed { output, .. }) = state else {
        panic!("the clone failed: {state:?}");
    };
    let output = output.expect("git's output is kept");
    assert!(!output.contains("s3cret-token"), "{output}");
    assert!(can_retry);

    click("task-show-output-0", cx);
    assert!(cx.debug_bounds("task-output").is_some());

    // Escape closes the popover and gives focus back.
    cx.simulate_keystrokes("escape");
    assert!(!is_open(&app, cx));
    assert_eq!(cx.update(|window, cx| window.focused(cx)), before);
}

#[gpui::test]
fn retry_runs_the_task_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    clone_and_wait(&app, SECRET_URL, cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("Show tasks");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    click("task-retry-0", cx);

    let labels: Vec<(String, bool)> = app_state(cx, |state, cx| {
        state
            .tasks
            .read(cx)
            .tasks()
            .map(|task| {
                (
                    task.label.to_string(),
                    matches!(task.state, TaskState::Failed { .. }),
                )
            })
            .collect()
    });
    assert_eq!(
        labels,
        [
            ("Cloning demo".to_owned(), true),
            ("Cloning demo".to_owned(), true)
        ],
        "the retry ran as a new task and failed the same way"
    );
}

#[gpui::test]
fn the_indicator_toggles_the_popover(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    // Nothing runs: no indicator until "Show tasks" opens the popover.
    assert!(cx.debug_bounds("task-indicator").is_none());
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("Show tasks");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(is_open(&app, cx));

    // A press on the indicator closes it rather than reopening it.
    click("task-indicator", cx);
    assert!(!is_open(&app, cx));
    assert!(cx.debug_bounds("task-indicator").is_none());
}

/// "Show git commands": the popover lists what the engine ran, with the secret hidden,
/// in the frame it opens (the list is a copy from memory, never a read), and Copy puts the
/// lines on the clipboard.
#[gpui::test]
fn recent_commands_are_listed_redacted_in_the_first_frame_and_copied(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    clone_and_wait(&app, SECRET_URL, cx);
    let indicator = app
        .shell
        .read_with(cx, |shell, _| shell.task_indicator().clone());
    assert!(
        indicator.read_with(cx, |indicator, _| indicator.recent_commands().is_empty()),
        "nothing is copied from the log while the popover is closed"
    );

    // Opened and drawn once, with nothing else allowed to run in between.
    indicator.update_in(cx, lycoris_app::task_center::TaskIndicator::toggle);
    let lines: Vec<String> = indicator.read_with(cx, |indicator, _| {
        indicator
            .recent_commands()
            .iter()
            .map(|command| command.line.clone())
            .collect()
    });
    let clone = lines
        .iter()
        .find(|line| line.starts_with("git clone"))
        .unwrap_or_else(|| panic!("the clone is listed: {lines:?}"));
    assert!(
        clone.contains("https://***@127.0.0.1:9/demo.git"),
        "{clone}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("s3cret-token")),
        "{lines:?}"
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("task-commands").is_some());
    assert!(
        cx.debug_bounds("task-commands-list").is_none(),
        "the lines stay folded until asked for"
    );

    click("task-commands-toggle", cx);
    assert!(cx.debug_bounds("task-commands-list").is_some());

    click("task-commands-copy", cx);
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("the commands are on the clipboard");
    let copied_clone = copied
        .lines()
        .find(|line| line.starts_with("git clone"))
        .unwrap_or_else(|| panic!("the clone was copied: {copied}"));
    assert!(copied_clone.contains("://***@127.0.0.1"), "{copied_clone}");
    assert!(copied_clone.contains("\texit 128, "), "{copied_clone}");
    assert!(!copied.contains("s3cret-token"), "{copied}");
    assert_eq!(copied.lines().count(), lines.len());

    // Closing folds the list again.
    cx.simulate_keystrokes("escape");
    assert!(!is_open(&app, cx));
    indicator.update_in(cx, lycoris_app::task_center::TaskIndicator::toggle);
    cx.run_until_parked();
    assert!(cx.debug_bounds("task-commands-list").is_none());
}
