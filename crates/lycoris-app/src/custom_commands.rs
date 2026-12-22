//! The user's own palette commands, `[[commands]]` in their `settings.toml`.
//!
//! `init` registers one palette command per usable entry and keeps them in step with the
//! file: [`lycoris_state::SettingsModel`] reads it again when it changes. An unusable entry is
//! named in the banner about the settings file and disables nothing else.
//!
//! # Running
//!
//! A command runs with `/bin/sh` in the active repository's folder, with the environment git's
//! hooks get. It has a thread to itself and never enters the repository's write queue, so
//! it holds up neither git work nor other background work, however long it runs. The task list
//! shows its last lines while it runs and stops it, with everything it started, on Cancel. Quitting
//! only sends it the signal of Ctrl+C. When it ends the repository is read again, as after any
//! change made outside the app.
//!
//! # Safety
//!
//! - Commands come from the user's settings file only. Nothing in a repository can add,
//!   change or start one.
//! - What a repository controls (branch, commit, file) reaches the command in environment
//!   variables ([`VARIABLES`]) and is never put into the command line, so a branch named
//!   `$(…)` is only text.
//! - A command runs when the user picks it, and only as the settings have it at that moment:
//!   one edited while the palette was open is not run in its old form.
//! - What it prints is redacted like all other output ([`OutputTail`]).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bstr::{BString, ByteSlice as _};
use futures::StreamExt as _;
use gpui::{Action, App, Global, SharedString};
use lycoris_git::{ExitCode, GitEnv, GitError, Head, Interrupt, Oid, OutputTail, ToolCommand};
use lycoris_state::{
    JobKind, NewNotice, NoticeAction, RefreshScope, RepoState, RepositoryModel, TaskId, TaskState,
};
use lycoris_store::{RepoId, UserCommand};
use parking_lot::Mutex;

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::operations::dialog::ConfirmDialog;
use crate::screens::Screen;
use crate::screens::changes::Changes;
use crate::screens::history::HistoryScreen;

/// Runs a command of the settings file.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = custom_commands, no_json)]
pub struct RunCustomCommand {
    /// The command, as the settings had it when the palette listed it.
    pub command: UserCommand,
}

/// The environment variables a command gets, all set, empty when there is no such thing.
pub const VARIABLES: [&str; 4] = [REPOSITORY, BRANCH, COMMIT, FILE];
/// The repository's folder, which is also the working directory.
const REPOSITORY: &str = "LYCORIS_REPOSITORY";
/// The current branch; empty with a detached `HEAD`.
const BRANCH: &str = "LYCORIS_BRANCH";
/// The commit shown in History while that screen is open, otherwise the one `HEAD` is at.
const COMMIT: &str = "LYCORIS_COMMIT";
/// The file whose diff Changes or History shows, relative to the repository.
const FILE: &str = "LYCORIS_FILE";

/// Lines of output kept for the task list.
const OUTPUT_LINES: usize = 200;
/// Lines of output shown in the notice about a failure.
const NOTICE_LINES: usize = 10;
/// The pause between two updates of the output shown while a command prints.
const OUTPUT_EVERY: Duration = Duration::from_millis(100);
/// How long quitting waits for the signal to reach the running commands.
const QUIT_WAIT: Duration = Duration::from_millis(100);

/// How to stop each running command.
#[derive(Default)]
struct Running(HashMap<TaskId, Interrupt>);

impl Global for Running {}

/// Registers the settings' commands now and whenever they change, and their handler.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Running::default());
    cx.on_action(|action: &RunCustomCommand, cx| request(action.command.clone(), cx));
    cx.on_app_quit(|cx| {
        let running: Vec<Interrupt> = std::mem::take(&mut cx.default_global::<Running>().0)
            .into_values()
            .collect();
        for interrupt in &running {
            interrupt.interrupt();
        }
        let wait = (!running.is_empty()).then(|| cx.background_executor().timer(QUIT_WAIT));
        async move {
            if let Some(wait) = wait {
                wait.await;
            }
        }
    })
    .detach();

    let settings = AppState::global(cx).settings.clone();
    let mut listed: Vec<UserCommand> = Vec::new();
    replace(
        &mut listed,
        settings.read(cx).settings().commands.usable().to_vec(),
        cx,
    );
    cx.observe(&settings, move |settings, cx| {
        let usable = settings.read(cx).settings().commands.usable();
        if usable != listed {
            let usable = usable.to_vec();
            replace(&mut listed, usable, cx);
        }
    })
    .detach();
}

/// Lists `commands` in the palette instead of `listed`, in the order of the file.
fn replace(listed: &mut Vec<UserCommand>, commands: Vec<UserCommand>, cx: &mut App) {
    for command in listed.drain(..) {
        CommandRegistry::retire(&RunCustomCommand { command }, cx);
    }
    for command in &commands {
        let title = command.name.clone();
        let action = RunCustomCommand {
            command: command.clone(),
        };
        CommandRegistry::register(
            Command::new(action, title, Category::Repository)
                .synonyms(&["run", "custom command", "script"])
                .available(Availability::When(Rc::new(|_, cx| {
                    active_open(cx).is_some()
                }))),
            cx,
        );
    }
    *listed = commands;
}

/// Where and with what a command runs, taken when it was picked.
#[derive(Clone)]
struct Target {
    repo: RepoId,
    /// The repository's name, for the question.
    name: SharedString,
    dir: PathBuf,
    env: GitEnv,
    vars: Vec<(&'static str, OsString)>,
}

/// The active repository, when it is open. The palette asks while it opens, inside an
/// update of the shell, so this must not read what the screens show.
fn active_open(cx: &App) -> Option<&RepositoryModel> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?.read(cx);
    matches!(model.state(), RepoState::Open).then_some(model)
}

/// The active repository with what the open screen shows.
fn target(cx: &App) -> Option<Target> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let model = active_open(cx)?;
    let repository = model.repository()?;
    let head = model.snapshot().map(|snapshot| &snapshot.head);
    let branch = match head {
        Some(Head::Branch { name, .. } | Head::Unborn { name }) => Some(name.clone()),
        Some(Head::Detached { .. }) | None => None,
    };
    let (shown_commit, file) = shown(cx);
    let commit = shown_commit.or_else(|| head.and_then(Head::oid));
    let dir = repository.work_dir().to_owned();
    let bytes = |value: Option<BString>| {
        value
            .and_then(|value| value.to_os_str().map(ToOwned::to_owned).ok())
            .unwrap_or_default()
    };
    Some(Target {
        repo: model.id,
        name: workspace.display_name(model),
        env: repository.env().clone(),
        vars: vec![
            (REPOSITORY, dir.clone().into_os_string()),
            (BRANCH, bytes(branch)),
            (COMMIT, commit.map_or_default(|oid| oid.to_string()).into()),
            (FILE, bytes(file)),
        ],
        dir,
    })
}

/// The commit and the file the open screen shows, if it shows any.
fn shown(cx: &App) -> (Option<Oid>, Option<BString>) {
    let Some(shell) = AppState::global(cx).shell() else {
        return (None, None);
    };
    let shell = shell.read(cx);
    let screen = shell.screen();
    let view = shell.screen_view(screen);
    match screen {
        Screen::Changes => {
            let file = view
                .and_then(|view| view.downcast::<Changes>().ok())
                .and_then(|changes| {
                    let pane = changes.read(cx).diff_pane().read(cx);
                    pane.file().map(|file| file.path.clone())
                });
            (None, file)
        }
        Screen::History => view
            .and_then(|view| view.downcast::<HistoryScreen>().ok())
            .map_or_default(|history| {
                let history = history.read(cx);
                (history.detail_commit(cx), history.detail_file(cx))
            }),
        _ => (None, None),
    }
}

/// Whether the settings still have `command` exactly as it is.
fn is_current(command: &UserCommand, cx: &App) -> bool {
    let settings = AppState::global(cx).settings.read(cx).settings();
    settings.commands.usable().contains(command)
}

/// Runs `command` on the active repository, after asking when it wants that.
fn request(command: UserCommand, cx: &mut App) {
    let Some(target) = target(cx) else {
        return;
    };
    if !command.confirm {
        start(command, target, cx);
        return;
    }
    crate::navigation::in_main_window(cx, move |window, cx| {
        ConfirmDialog::open(
            format!("Run \u{201c}{}\u{201d}?", command.name),
            format!("In {}: {}", target.name, command.run),
            "Run",
            move |_, cx| start(command.clone(), target.clone(), cx),
            window,
            cx,
        );
    });
}

/// Starts `command` as a task of its own.
fn start(command: UserCommand, target: Target, cx: &mut App) {
    if !is_current(&command, cx) {
        let title = format!("\u{201c}{}\u{201d} was not run", command.name);
        let notice = NewNotice::warning(title)
            .detail("It was changed or removed in settings.toml. Pick it again to run it.");
        crate::notices::post(notice, cx);
        return;
    }
    let tasks = AppState::global(cx).tasks.clone();
    let interrupt = Interrupt::new();
    let id = tasks.update(cx, |tasks, cx| {
        let label = SharedString::from(&command.name);
        let id = tasks.start_external(label, JobKind::Local, Some(interrupt.clone()), cx);
        tasks.external_output(id, SharedString::default(), cx);
        id
    });
    cx.default_global::<Running>()
        .0
        .insert(id, interrupt.clone());

    let output = Arc::new(Mutex::new(OutputTail::new(OUTPUT_LINES)));
    // Holds one wake-up: a burst of output is one update of the list.
    let (mut wake, mut printed) = futures::channel::mpsc::channel::<()>(1);
    let run = {
        let (line, target, output) = (command.run.clone(), target.clone(), output.clone());
        // A thread of its own: a command may run for hours, and the shared background
        // threads are for git.
        cx.background_executor()
            .scheduler_executor()
            .spawn_dedicated(move |_| async move {
                let mut tool = ToolCommand::new("/bin/sh")
                    .args(["-c", &line])
                    .current_dir(&target.dir)
                    .git_env(&target.env)
                    .ctrl_c_first();
                for (name, value) in target.vars {
                    tool = tool.var(name, value);
                }
                let result = tool
                    .on_output(|bytes| {
                        output.lock().push(bytes);
                        // Full means that an update is due already.
                        let _ = wake.try_send(());
                    })
                    .run(&interrupt);
                output.lock().finish();
                result.map(|output| match output.code() {
                    Some(0) => None,
                    Some(code) => Some(ExitCode::Code(code)),
                    None => Some(ExitCode::Signal),
                })
            })
    };
    let live = cx.spawn({
        let output = output.clone();
        async move |cx| {
            while printed.next().await.is_some() {
                let text = SharedString::from(output.lock().text());
                cx.update(|cx| {
                    let tasks = AppState::global(cx).tasks.clone();
                    tasks.update(cx, |tasks, cx| tasks.external_output(id, text, cx));
                });
                cx.background_executor().timer(OUTPUT_EVERY).await;
            }
        }
    });
    cx.spawn(async move |cx| {
        let result = run.await;
        drop(live);
        cx.update(|cx| ended(id, command, target, &result, &output.lock(), cx));
    })
    .detach();
}

/// The command ended: `Ok(None)` well, `Ok(Some(_))` with a failing exit status.
fn ended(
    id: TaskId,
    command: UserCommand,
    target: Target,
    result: &Result<Option<ExitCode>, GitError>,
    output: &OutputTail,
    cx: &mut App,
) {
    cx.default_global::<Running>().0.remove(&id);
    let printed = output.text();
    let failure = match result {
        Ok(None) | Err(GitError::Cancelled { .. }) => None,
        Ok(Some(ExitCode::Code(code))) => Some(format!("Exited with code {code}")),
        Ok(Some(ExitCode::Signal)) => Some("Ended by a signal".to_owned()),
        Err(error) => Some(error.to_string()),
    };
    let state = match &failure {
        Some(message) => TaskState::Failed {
            message: message.into(),
            output: (!printed.is_empty()).then(|| printed.clone().into()),
        },
        None if result.is_err() => TaskState::Cancelled,
        None => TaskState::Succeeded,
    };
    let (name, repo) = (command.name.clone(), target.repo);
    let state_model = AppState::global(cx);
    let (tasks, workspace) = (state_model.tasks.clone(), state_model.workspace.clone());
    tasks.update(cx, |tasks, cx| {
        tasks.external_output(id, printed.clone().into(), cx);
        let retry = Box::new(move |cx: &mut App| start(command, target, cx));
        tasks.finish_external(id, state, Some(retry), cx);
    });
    if let Some(message) = failure {
        let mut notice = NewNotice::error(format!("\u{201c}{name}\u{201d} failed"))
            .detail(failure_detail(&message, &printed))
            .action(NoticeAction::Retry(id));
        if !printed.is_empty() {
            notice = notice.action(NoticeAction::CopyDetails);
        }
        crate::notices::post(notice, cx);
    }
    // The watcher sees most of what a command changes; this also covers a repository that
    // is not watched, as coming back to the window does.
    if let Some(model) = workspace.read(cx).repository(repo, cx).cloned() {
        model.update(cx, |model, cx| {
            if matches!(model.state(), RepoState::Open) {
                model.refresh(RefreshScope::ALL, cx);
            }
        });
    }
}

/// What the notice about a failure says: `message`, then the last lines `printed`.
fn failure_detail(message: &str, printed: &str) -> String {
    let lines: Vec<&str> = printed.lines().collect();
    let last = lines
        .get(lines.len().saturating_sub(NOTICE_LINES)..)
        .unwrap_or_default();
    if last.is_empty() {
        message.to_owned()
    } else {
        format!("{message}\n{}", last.join("\n"))
    }
}
