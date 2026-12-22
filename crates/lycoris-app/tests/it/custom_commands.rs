//! The user's own palette commands: what they run with, what a repository cannot do to them,
//! failures, cancelling, the question before one, and edits of the settings file.

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::custom_commands::RunCustomCommand;
use lycoris_app::{CommandRegistry, Shell};
use lycoris_state::{NoticeAction, Placement, SettingsModel, TaskEntry, TaskScope, TaskState};
use lycoris_store::UserCommand;

use crate::operations::{last_toast, press};
use crate::support::{TestApp, active_model, app_state, notices};

fn keys(cx: &mut VisualTestContext, keystrokes: &str) {
    cx.simulate_keystrokes(keystrokes);
    cx.run_until_parked();
}

/// Replaces settings.toml and applies it, as the file watcher does.
fn settings(app: &TestApp, text: &str, cx: &mut VisualTestContext) {
    app.dirs.write_settings(text);
    let model = app_state(cx, |state, _| state.settings.clone());
    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();
}

/// Picks `name` in the palette with the keyboard.
fn pick(name: &str, cx: &mut VisualTestContext) {
    keys(cx, "ctrl-k");
    cx.simulate_input(name);
    keys(cx, "enter");
}

fn tasks(cx: &mut VisualTestContext) -> Vec<TaskEntry> {
    app_state(cx, |state, cx| {
        state.tasks.read(cx).tasks().cloned().collect()
    })
}

/// The titles of the user's commands in the palette.
fn listed(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        cx.global::<CommandRegistry>()
            .commands()
            .iter()
            .filter(|command| !command.is_retired())
            .filter(|command| command.action.name() == "custom_commands::RunCustomCommand")
            .map(|command| command.title.to_string())
            .collect()
    })
}

/// The branch and the file are named so that a shell would run them if they were ever part of
/// the command line.
#[gpui::test]
fn a_command_runs_in_the_repository_with_hostile_names_as_plain_text(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    let repo = app.repo();
    repo.git(&["switch", "-qc", "$(touch${IFS}pwned)`touch${IFS}pwned`"]);
    repo.write("';touch pwned;'.txt", "new\n");
    settings(
        &app,
        r#"
        [[commands]]
        name = "Report"
        run = '''printf '%s\n' "$PWD" "$LYCORIS_REPOSITORY" "$LYCORIS_BRANCH" "$LYCORIS_COMMIT" "$LYCORIS_FILE" > made.txt'''
        "#,
        cx,
    );
    keys(cx, "f5");
    pick("Report", cx);

    let dir = std::fs::canonicalize(repo.path()).unwrap();
    let dir = dir.to_string_lossy();
    let head = repo.rev_parse("HEAD");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("made.txt")).unwrap(),
        format!(
            "{dir}\n{dir}\n$(touch${{IFS}}pwned)`touch${{IFS}}pwned`\n{head}\n';touch pwned;'.txt\n"
        )
    );
    assert!(!repo.path().join("pwned").exists());
    let ran = tasks(cx);
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0].state, TaskState::Succeeded);
    // Undo, commits and syncing wait for tasks of their repository; this is not one.
    assert_eq!(ran[0].repo, TaskScope::App);
    assert_eq!(last_toast(cx), None, "success is quiet");

    // The repository was read again without a watcher.
    let model = active_model(cx).unwrap();
    let changed = model.read_with(cx, |model, _| {
        let snapshot = model.snapshot().unwrap();
        snapshot
            .status
            .entries
            .iter()
            .any(|entry| entry.path == "made.txt")
    });
    assert!(changed, "the new file is listed");
}

#[gpui::test]
fn a_repository_cannot_add_a_command(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    let own = "[[commands]]\nname = \"Theirs\"\nrun = \"touch pwned\"\n";
    for file in [
        "settings.toml",
        ".lycoris/settings.toml",
        ".config/lycoris/settings.toml",
        "lycoris.toml",
    ] {
        app.repo().write(file, own);
    }
    settings(&app, "[[commands]]\nname = \"Mine\"\nrun = \"true\"\n", cx);
    assert_eq!(listed(cx), ["Mine"]);
}

#[gpui::test]
fn a_failure_shows_the_end_of_the_output_without_secrets_and_can_be_retried(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    settings(
        &app,
        r#"
        [[commands]]
        name = "Break"
        run = "echo starting; echo 'cannot reach https://ann:s3cret@host/x' >&2; [ -e ok ] || exit 3"
        "#,
        cx,
    );
    pick("Break", cx);

    let toast = last_toast(cx).expect("a failure is announced");
    assert_eq!(toast.title.as_ref(), "\u{201c}Break\u{201d} failed");
    let detail = toast.detail.clone().unwrap();
    assert!(detail.starts_with("Exited with code 3\n"), "{detail}");
    let ran = tasks(cx);
    let TaskState::Failed {
        message,
        output: Some(output),
    } = &ran[0].state
    else {
        panic!("{ran:?}");
    };
    assert_eq!(message.as_ref(), "Exited with code 3");
    for text in [&detail, output] {
        assert!(text.contains("starting"), "{text}");
        assert!(text.contains("https://***@host/x"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }

    app.repo().write("ok", "");
    press(&toast, &NoticeAction::Retry(ran[0].id), cx);
    assert_eq!(tasks(cx)[0].state, TaskState::Succeeded);
}

#[gpui::test]
fn a_command_cancelled_in_the_task_list_stops_and_says_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    settings(
        &app,
        "[[commands]]\nname = \"Forever\"\nrun = \"sleep 300\"\n",
        cx,
    );
    let list = app_state(cx, |state, _| state.tasks.clone());
    let cancelling = cx.update(|_, cx| {
        cx.observe(&list, |tasks, cx| {
            tasks.update(cx, |tasks, _| {
                let running = tasks.running().next().map(|task| task.id);
                if let Some(id) = running {
                    assert!(tasks.cancel(id));
                }
            });
        })
    });
    pick("Forever", cx);
    drop(cancelling);
    let ran = tasks(cx);
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0].state, TaskState::Cancelled);
    assert_eq!(last_toast(cx), None);
}

#[gpui::test]
fn a_command_that_asks_first_runs_only_after_the_answer(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    settings(
        &app,
        "[[commands]]\nname = \"Careful\"\nrun = \"touch done\"\nconfirm = true\n",
        cx,
    );
    let done = app.repo().path().join("done");
    pick("Careful", cx);
    assert!(cx.debug_bounds("confirm-dialog").is_some());
    keys(cx, "escape");
    assert!(cx.debug_bounds("confirm-dialog").is_none());
    assert!(!done.exists());
    assert_eq!(tasks(cx), []);

    pick("Careful", cx);
    keys(cx, "enter");
    assert!(done.exists());
}

/// The palette keeps the list it opened with; a command edited meanwhile must not run in its
/// old form, and no other command may run in its place.
#[gpui::test]
fn an_edit_of_the_file_applies_at_once_and_an_old_pick_does_not_run(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    let first = "[[commands]]\nname = \"One\"\nrun = \"touch old\"\n\
                 [[commands]]\nname = \"Two\"\nrun = \"touch two\"\n";
    settings(&app, first, cx);
    assert_eq!(listed(cx), ["One", "Two"]);

    keys(cx, "ctrl-k");
    cx.simulate_input("One");
    cx.run_until_parked();
    settings(
        &app,
        "[[commands]]\nname = \"Two\"\nrun = \"touch two\"\n\
         [[commands]]\nname = \"One\"\nrun = \"touch new\"\n",
        cx,
    );
    keys(cx, "enter");
    let made = |name: &str| app.repo().path().join(name).exists();
    assert!(!made("old") && !made("two") && !made("new"));
    let toast = last_toast(cx).expect("the refusal says why");
    assert_eq!(toast.title.as_ref(), "\u{201c}One\u{201d} was not run");

    assert_eq!(listed(cx), ["Two", "One"]);
    pick("One", cx);
    assert!(made("new") && !made("old"));

    settings(&app, "", cx);
    assert_eq!(listed(cx), Vec::<String>::new());
    let gone = RunCustomCommand {
        command: UserCommand {
            name: "Two".to_owned(),
            run: "touch two".to_owned(),
            confirm: false,
        },
    };
    cx.dispatch_action(gone);
    cx.run_until_parked();
    assert!(!made("two"), "a removed command no longer runs");
}

#[gpui::test]
fn a_bad_entry_is_named_in_the_banner_and_disables_nothing_else(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt a\ncommit base", cx);
    settings(
        &app,
        "[appearance]\nui_size = 15.0\n\
         [[commands]]\nname = \"Deploy\"\ncommand = \"make deploy\"\n\
         [[commands]]\nname = \"Good\"\nrun = \"true\"\n",
        cx,
    );
    assert_eq!(listed(cx), ["Good"]);
    let size = app_state(cx, |state, cx| {
        state.settings.read(cx).settings().appearance.ui_size
    });
    assert!((size - 15.0).abs() < f32::EPSILON);
    let banner = notices(cx).read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .find(|notice| notice.placement == Placement::Banner)
            .and_then(|notice| notice.detail.clone())
    });
    assert_eq!(
        banner.as_deref(),
        Some("commands \"Deploy\" is left out: unknown key `command`")
    );
}

/// What a running task prints shows under its name, and "Show output" opens all of it.
#[gpui::test]
fn a_running_tasks_last_line_and_output_show_in_the_task_list(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let list = app_state(cx, |state, _| state.tasks.clone());
    let id = list.update(cx, |tasks, cx| {
        let id = tasks.start_external("Tests".into(), lycoris_state::JobKind::Local, None, cx);
        tasks.external_output(id, "".into(), cx);
        id
    });
    let indicator = app
        .shell
        .read_with(cx, |shell: &Shell, _| shell.task_indicator().clone());
    indicator.update_in(cx, lycoris_app::task_center::TaskIndicator::toggle);
    cx.run_until_parked();
    assert!(cx.debug_bounds("task-status-0").is_some());
    assert!(
        cx.debug_bounds("task-show-output-0").is_none(),
        "nothing was printed yet"
    );

    list.update(cx, |tasks, cx| {
        tasks.external_output(id, "one\ntwo".into(), cx);
    });
    cx.run_until_parked();
    let button = cx.debug_bounds("task-show-output-0").expect("a button");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let two = cx.debug_bounds("task-output").expect("the output");
    list.update(cx, |tasks, cx| {
        tasks.external_output(id, "one\ntwo\nthree".into(), cx);
    });
    cx.run_until_parked();
    let three = cx.debug_bounds("task-output").expect("the output");
    assert!(
        three.size.height > two.size.height,
        "a new line shows while it runs"
    );
}
