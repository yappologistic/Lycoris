//! The task centre: the status bar's background-work indicator and the
//! popover that lists every task.
//!
//! [`TaskCenter`] holds the tasks (write-queue jobs and external work such as a clone); this
//! module only shows them. While anything runs, [`StatusSlot::BackgroundWork`] shows a
//! spinner and the running task's label ("Fetching origin", "Cloning lycoris 46%"). A click
//! on it, or "Show tasks" ([`Show`]) in the palette, opens the popover above the status bar:
//!
//! - running and queued tasks, with their progress and Cancel for network work;
//! - the last [`FINISHED_KEPT`](lycoris_state::FINISHED_KEPT) finished ones, newest first,
//!   with their result and duration, Retry for failed or cancelled ones, and "Show output"
//!   for git's output. The engine redacts that output before it leaves git (passwords in
//!   URLs and authorization headers become `***`), so nothing here handles secrets;
//! - "Recent commands" ("Show git commands"): the last commands Lycoris ran, from the
//!   engine's [`CommandLog`](lycoris_git::CommandLog), each with how long it took and its
//!   exit code, with Show/Hide and Copy. The lines are redacted by the engine as well. The
//!   list is a copy taken from memory when the popover opens (and when a task changes while
//!   it is open), so the first frame has it and drawing never waits on anything.
//!
//! Escape, a click outside or the indicator again closes it and gives focus back.
//!
//! A command may print for hours. While the popover is closed only the running task's label is
//! on screen, so the indicator keeps that text and redraws when it changes, not on every
//! line printed: no view is cached, so a redraw is a frame of the whole window.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    actions, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{LoggedCommand, command_log};
use lycoris_state::{TaskCenter, TaskEntry, TaskId, TaskState};
use lycoris_theme::{ActiveTheme as _, Theme, metrics};
use lycoris_ui::{
    Button, ButtonSize, Icon, ListHeader, PopoverAnchor, PopoverPlacement, PopoverSurface,
    ProgressBar, Spinner, StyledExt as _, menu_actions,
};

use crate::commands::{Category, Command, CommandRegistry};
use crate::repositories::clone_dialog::progress_text;
use crate::{AppState, Shell, StatusSlot, notices};

actions!(
    task_center,
    [
        /// Opens the task centre's popover, or closes it when it is open ("Show tasks").
        Show,
    ]
);

/// Registers the palette command.
pub(crate) fn init(cx: &mut App) {
    CommandRegistry::register(
        Command::new(Show, "Show tasks", Category::View).synonyms(&[
            "task center",
            "background work",
            "jobs",
            "progress",
            "git output",
        ]),
        cx,
    );
}

/// Creates the indicator for `shell` and keeps it in the status bar while a task runs or its
/// popover is open.
pub(crate) fn install(window: &mut Window, cx: &mut Context<'_, Shell>) -> Entity<TaskIndicator> {
    let indicator = cx.new(|cx| TaskIndicator::new(window, cx));
    // The indicator notifies when the tasks change what it shows.
    let mut in_status_bar = false;
    cx.observe(&indicator, move |shell, indicator, cx| {
        let shown = {
            let indicator = indicator.read(cx);
            indicator.open || indicator.running.is_some()
        };
        if shown != in_status_bar {
            in_status_bar = shown;
            let view = shown.then(|| indicator.into());
            shell.set_status_slot(StatusSlot::BackgroundWork, view, cx);
        }
    })
    .detach();
    // Tasks may already run when the window is made anew: said once, as nothing changes then.
    if indicator.read(cx).running.is_some() {
        indicator.update(cx, |_, cx| cx.notify());
    }
    indicator
}

/// The status-bar indicator and its popover.
pub struct TaskIndicator {
    tasks: Entity<TaskCenter>,
    /// What the status bar says about the running tasks; `None` while none runs.
    running: Option<SharedString>,
    open: bool,
    focus: FocusHandle,
    /// What had focus before the popover opened.
    restore_focus: Option<FocusHandle>,
    /// The finished task whose output is expanded.
    output: Option<TaskId>,
    output_scroll: ScrollHandle,
    scroll: ScrollHandle,
    /// The engine's command log as it was when the popover opened or a task last changed.
    commands: Vec<LoggedCommand>,
    /// Whether "Recent commands" is expanded.
    commands_shown: bool,
    commands_scroll: ScrollHandle,
    _subscription: Subscription,
}

impl std::fmt::Debug for TaskIndicator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskIndicator")
            .field("open", &self.open)
            .field("output", &self.output)
            .finish_non_exhaustive()
    }
}

impl TaskIndicator {
    fn new(_: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let tasks = AppState::global(cx).tasks.clone();
        let subscription = cx.observe(&tasks, |indicator, tasks, cx| {
            let running = running_text(tasks.read(cx));
            let changed = indicator.running != running;
            indicator.running = running;
            if indicator.open {
                indicator.read_commands();
            }
            if changed || indicator.open {
                cx.notify();
            }
        });
        let running = running_text(tasks.read(cx));
        TaskIndicator {
            tasks,
            running,
            open: false,
            focus: cx.focus_handle(),
            restore_focus: None,
            output: None,
            output_scroll: ScrollHandle::new(),
            scroll: ScrollHandle::new(),
            commands: Vec::new(),
            commands_shown: false,
            commands_scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    /// Copies the engine's command log: memory only, a couple of hundred short lines.
    fn read_commands(&mut self) {
        let log = command_log();
        if self.commands.last().map(|command| command.sequence) != Some(log.recorded()) {
            self.commands = log.entries();
        }
    }

    /// The commands the popover lists, oldest first (tests).
    pub fn recent_commands(&self) -> &[LoggedCommand] {
        &self.commands
    }

    /// Shows or hides the lines of "Recent commands".
    fn toggle_commands(&mut self, cx: &mut Context<'_, Self>) {
        self.commands_shown = !self.commands_shown;
        cx.notify();
    }

    /// Puts the listed commands on the clipboard, one per line, oldest first.
    fn copy_commands(&self, cx: &mut Context<'_, Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(commands_text(&self.commands)));
    }

    /// Whether the popover is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the popover with focus in it, or closes it and gives focus back.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open {
            self.close(window, cx);
            return;
        }
        self.restore_focus = window.focused(cx);
        self.read_commands();
        self.open = true;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Closes the popover and gives focus back to what had it.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.output = None;
        self.commands_shown = false;
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Shows or hides a finished task's output.
    fn toggle_output(&mut self, id: TaskId, cx: &mut Context<'_, Self>) {
        self.output = if self.output == Some(id) {
            None
        } else {
            Some(id)
        };
        self.output_scroll = ScrollHandle::new();
        if self
            .tasks
            .read(cx)
            .get(id)
            .is_some_and(|task| task.output.is_some())
        {
            self.output_scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn render_trigger(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        // Not from the task centre: GPUI redraws a window for every change of an entity its
        // last frame read.
        let busy = self.running.is_some();
        let text = self.running.clone().unwrap_or_else(|| "Tasks".into());
        let theme = cx.theme();
        // Toggles on press, like a menu trigger: the open popover closes itself on a press
        // outside it only after this handler stopped the event.
        let on_press = cx.listener(|indicator, _: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            indicator.toggle(window, cx);
        });
        div()
            .id("task-indicator")
            .debug_selector(|| "task-indicator".into())
            .flex()
            .items_center()
            .gap_1p5()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_secondary)
            .cursor_pointer()
            .hover(|style| style.text_color(theme.colors.text_primary))
            .when(busy, |trigger| {
                trigger.child(Spinner::new("task-indicator-spinner").size(metrics::ICON_XS))
            })
            .child(text)
            .on_mouse_down(MouseButton::Left, on_press)
            .into_any_element()
    }

    fn render_popover(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let (unfinished, finished): (Vec<TaskEntry>, Vec<TaskEntry>) = self
            .tasks
            .read(cx)
            .tasks()
            .cloned()
            .partition(|task| !task.state.is_finished());
        let now = Instant::now();
        let mut rows: Vec<AnyElement> = Vec::new();
        if !unfinished.is_empty() {
            rows.push(ListHeader::new("Running").into_any_element());
            rows.extend(
                unfinished
                    .iter()
                    .enumerate()
                    .map(|(index, task)| self.running_row(index, task, cx)),
            );
        }
        if !finished.is_empty() {
            rows.push(ListHeader::new("Finished").into_any_element());
            rows.extend(
                finished
                    .iter()
                    .enumerate()
                    .map(|(index, task)| self.finished_row(index, task, now, cx)),
            );
        }
        if rows.is_empty() {
            let theme = cx.theme();
            rows.push(
                div()
                    .p_3()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child("No background tasks yet")
                    .into_any_element(),
            );
        }
        rows.extend(self.commands_section(cx));
        PopoverSurface::new()
            .w(metrics::TASK_POPOVER_WIDTH)
            .child(
                div()
                    .id("task-center")
                    .debug_selector(|| "task-center".into())
                    .key_context("Menu")
                    .track_focus(&self.focus)
                    .on_action(
                        cx.listener(|indicator, _: &menu_actions::Cancel, window, cx| {
                            indicator.close(window, cx);
                        }),
                    )
                    // Deferred: this runs before the indicator's own press, which would
                    // otherwise reopen what this closed.
                    .on_mouse_down_out(cx.listener(|_, _, window, cx| {
                        cx.defer_in(window, TaskIndicator::close);
                    }))
                    .max_h(metrics::TASK_LIST_HEIGHT)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .into_any_element()
    }

    fn running_row(
        &self,
        index: usize,
        task: &TaskEntry,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let tasks = self.tasks.read(cx);
        let can_cancel = tasks.can_cancel(task.id);
        let expanded = self.output == Some(task.id);
        let printed = task.output.clone().filter(|output| !output.is_empty());
        let has_output = printed.is_some();
        // New lines stay in view unless the user scrolled up to read earlier ones.
        let scroll = &self.output_scroll;
        if expanded && scroll.offset().y <= -scroll.max_offset().y {
            scroll.scroll_to_bottom();
        }
        let theme = cx.theme();
        let (fraction, status) = match &task.state {
            TaskState::Queued => (None, "Queued".to_owned()),
            // What it printed last says more than a progress bar without a measure.
            TaskState::Running { .. } if let Some(output) = &task.output => {
                let last = output.lines().next_back().map(str::trim);
                let last = last.filter(|line| !line.is_empty()).unwrap_or("Running");
                (None, last.to_owned())
            }
            TaskState::Running { progress } => {
                let (fraction, text) = progress_text(progress.as_ref());
                (Some(fraction), text)
            }
            TaskState::Succeeded | TaskState::Failed { .. } | TaskState::Cancelled => {
                (None, String::new())
            }
        };
        let id = task.id;
        div()
            .id(("task-running", index))
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(theme.typography.md())
                            .text_color(theme.colors.text_primary)
                            .child(task.label.clone()),
                    )
                    .when(has_output, |row| {
                        row.child(Self::output_button(index, id, expanded, cx))
                    })
                    .when(can_cancel, |row| {
                        row.child(
                            div()
                                .debug_selector(move || format!("task-cancel-{index}"))
                                .child(
                                    Button::new(("task-cancel", index), "Cancel")
                                        .ghost()
                                        .size(ButtonSize::Sm)
                                        .on_click(cx.listener(move |indicator, _, _, cx| {
                                            indicator.tasks.update(cx, |tasks, _| tasks.cancel(id));
                                        })),
                                ),
                        )
                    }),
            )
            .children(fraction.map(|fraction| {
                // The bar belongs to the task: the row above may leave before it.
                ProgressBar::new(format!("task-progress-{id:?}"), fraction).label(status.clone())
            }))
            .when(fraction.is_none(), |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("task-status-{index}"))
                        .truncate()
                        .type_style(theme.typography.sm())
                        .text_color(theme.colors.text_tertiary)
                        .child(status),
                )
            })
            .children(
                printed
                    .filter(|_| expanded)
                    .map(|output| output_text(index, output, &self.output_scroll, theme)),
            )
            .into_any_element()
    }

    fn finished_row(
        &self,
        index: usize,
        task: &TaskEntry,
        now: Instant,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let tasks = self.tasks.read(cx);
        let can_retry = tasks.can_retry(task.id);
        let theme = cx.theme();
        let colors = theme.colors;
        let (icon, color, result) = match &task.state {
            TaskState::Succeeded => (IconName::CircleCheck, colors.success, None),
            // git's advice to set a name and email in a terminal becomes where to set them
            // here; its own words stay in the output below.
            TaskState::Failed { message, .. } if notices::needs_identity(message) => (
                IconName::CircleX,
                colors.danger,
                Some(notices::IDENTITY_NEEDED.into()),
            ),
            TaskState::Failed { message, .. } => {
                (IconName::CircleX, colors.danger, Some(message.clone()))
            }
            TaskState::Cancelled => (
                IconName::CircleSlash,
                colors.text_tertiary,
                Some("Cancelled".into()),
            ),
            TaskState::Queued | TaskState::Running { .. } => {
                (IconName::CircleDot, colors.text_tertiary, None)
            }
        };
        let output = match &task.state {
            TaskState::Failed {
                output: Some(output),
                ..
            } => Some(output.clone()),
            _ => task.output.clone().filter(|output| !output.is_empty()),
        };
        let expanded = self.output == Some(task.id);
        let ran = task
            .finished_at
            .unwrap_or(now)
            .saturating_duration_since(task.started_at.unwrap_or(task.queued_at));
        let id = task.id;
        div()
            .id(("task-finished", index))
            .debug_selector(move || format!("task-finished-{index}"))
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_primary)
                            .child(task.label.clone()),
                    )
                    .child(
                        div()
                            .type_style(theme.typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(duration(ran)),
                    ),
            )
            .children(result.map(|result| {
                div()
                    .type_style(theme.typography.sm())
                    .text_color(colors.text_secondary)
                    .child(result)
            }))
            .when(output.is_some() || can_retry, |row| {
                row.child(
                    div()
                        .flex()
                        .gap_1()
                        .when(output.is_some(), |actions| {
                            actions.child(Self::output_button(index, id, expanded, cx))
                        })
                        .when(can_retry, |actions| {
                            actions.child(
                                div()
                                    .debug_selector(move || format!("task-retry-{index}"))
                                    .child(
                                        Button::new(("task-retry", index), "Retry")
                                            .ghost()
                                            .size(ButtonSize::Sm)
                                            .icon(IconName::RefreshCw)
                                            .on_click(cx.listener(move |indicator, _, _, cx| {
                                                indicator
                                                    .tasks
                                                    .update(cx, |tasks, cx| tasks.retry(id, cx));
                                            })),
                                    ),
                            )
                        }),
                )
            })
            .children(
                output
                    .filter(|_| expanded)
                    .map(|output| output_text(index, output, &self.output_scroll, theme)),
            )
            .into_any_element()
    }

    /// Shows or hides the output of the task `id`.
    fn output_button(
        index: usize,
        id: TaskId,
        expanded: bool,
        cx: &Context<'_, Self>,
    ) -> impl IntoElement + use<> {
        let label = if expanded {
            "Hide output"
        } else {
            "Show output"
        };
        div()
            .debug_selector(move || format!("task-show-output-{index}"))
            .child(
                Button::new(("task-output", index), label)
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(move |indicator, _, _, cx| {
                        indicator.toggle_output(id, cx);
                    })),
            )
    }
}

/// The output of a task under its row.
fn output_text(
    index: usize,
    output: SharedString,
    scroll: &ScrollHandle,
    theme: &Theme,
) -> impl IntoElement + use<> {
    div()
        .id(("task-output-text", index))
        .debug_selector(|| "task-output".into())
        .max_h(metrics::TASK_OUTPUT_HEIGHT)
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p_2()
        .rounded(metrics::RADIUS_SM)
        .bg(theme.colors.bg_inset)
        .type_style(theme.typography.code_sm())
        .text_color(theme.colors.text_secondary)
        .child(output)
}

impl TaskIndicator {
    /// "Recent commands": its heading with Show/Hide and Copy, and the lines while expanded.
    /// Nothing while the log is empty.
    fn commands_section(&self, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        if self.commands.is_empty() {
            return Vec::new();
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let shown = self.commands_shown;
        let heading = div()
            .id("task-commands")
            .debug_selector(|| "task-commands".into())
            .flex()
            .items_center()
            .gap_1()
            .pr_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ListHeader::new(COMMANDS_TITLE)),
            )
            .child(
                Button::new("task-commands-toggle", if shown { "Hide" } else { "Show" })
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|indicator, _, _, cx| indicator.toggle_commands(cx))),
            )
            .child(
                Button::new("task-commands-copy", "Copy")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::Copy)
                    .on_click(cx.listener(|indicator, _, _, cx| indicator.copy_commands(cx))),
            )
            .into_any_element();
        if !shown {
            return vec![heading];
        }
        // Newest first, like the finished tasks above.
        let lines = self.commands.iter().rev().map(|command| {
            let failed = command.exit_code != Some(0);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(command.line.clone())),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(if failed {
                            colors.danger
                        } else {
                            colors.text_tertiary
                        })
                        .child(command_result(command)),
                )
        });
        let list = div()
            .id("task-commands-list")
            .debug_selector(|| "task-commands-list".into())
            .max_h(metrics::TASK_OUTPUT_HEIGHT)
            .overflow_y_scroll()
            .track_scroll(&self.commands_scroll)
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .mx_2()
            .mb_2()
            .p_2()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.bg_inset)
            .type_style(typography.code_sm())
            .children(lines)
            .into_any_element();
        vec![heading, list]
    }
}

impl Focusable for TaskIndicator {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TaskIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let trigger = self.render_trigger(cx);
        let popover = self.open.then(|| self.render_popover(cx));
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowStart)
            .popover(popover)
    }
}

/// "Fetching origin 46% and 2 more" for the tasks running now, or `None` without any.
fn running_text(tasks: &TaskCenter) -> Option<SharedString> {
    let mut running = tasks.running();
    let task = running.next()?;
    let percent = percent(task).map(|percent| format!(" {percent}%"));
    let more = running.count();
    let more = (more > 0).then(|| format!(" and {more} more"));
    let (percent, more) = (percent.unwrap_or_default(), more.unwrap_or_default());
    Some(format!("{}{percent}{more}", task.label).into())
}

/// How far a running task has got, when git reports a total.
fn percent(task: &TaskEntry) -> Option<u64> {
    let TaskState::Running {
        progress: Some(progress),
    } = &task.state
    else {
        return None;
    };
    progress
        .total
        .filter(|total| *total > 0)
        .map(|total| progress.done.saturating_mul(100) / total)
}

/// The heading of the command log in the popover.
const COMMANDS_TITLE: &str = "Recent commands";

/// How a command ended, beside its line: "0.4 s" for a success, "exit 128 · 0.4 s" for a
/// failure, "stopped · 0.4 s" when it never exited by itself.
fn command_result(command: &LoggedCommand) -> String {
    let ran = duration(command.duration);
    match command.exit_code {
        Some(0) => ran,
        Some(code) => format!("exit {code} · {ran}"),
        None => format!("stopped · {ran}"),
    }
}

/// The commands as text for the clipboard, oldest first: one line each, the command, a tab,
/// then its exit code and duration (`exit 0, 0.4 s`; `stopped` without a code).
fn commands_text(commands: &[LoggedCommand]) -> String {
    let mut text = String::new();
    for command in commands {
        let ran = duration(command.duration);
        let exit = match command.exit_code {
            Some(code) => format!("exit {code}"),
            None => "stopped".to_owned(),
        };
        text.push_str(&command.line);
        text.push('\t');
        text.push_str(&exit);
        text.push_str(", ");
        text.push_str(&ran);
        text.push('\n');
    }
    text
}

/// How long a task ran, in the units a person reads: "0.4 s", "12 s", "2 min 5 s".
fn duration(ran: Duration) -> String {
    let seconds = ran.as_secs();
    if seconds < 10 {
        format!("{:.1} s", ran.as_secs_f32())
    } else if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_in_their_largest_unit() {
        assert_eq!(duration(Duration::from_millis(420)), "0.4 s");
        assert_eq!(duration(Duration::from_secs(12)), "12 s");
        assert_eq!(duration(Duration::from_secs(125)), "2 min 5 s");
    }

    #[test]
    fn commands_copy_one_per_line_with_how_they_ended() {
        let command = |sequence, line: &str, millis, exit_code| LoggedCommand {
            sequence,
            line: line.to_owned(),
            duration: Duration::from_millis(millis),
            exit_code,
        };
        let commands = [
            command(1, "git status", 420, Some(0)),
            command(
                2,
                "git fetch https://ada:***@example.com/r.git",
                1500,
                Some(128),
            ),
            command(3, "git gc", 12_000, None),
        ];
        assert_eq!(
            commands_text(&commands),
            "git status\texit 0, 0.4 s\n\
             git fetch https://ada:***@example.com/r.git\texit 128, 1.5 s\n\
             git gc\tstopped, 12 s\n"
        );
        assert_eq!(command_result(&commands[0]), "0.4 s");
        assert_eq!(command_result(&commands[1]), "exit 128 · 1.5 s");
        assert_eq!(command_result(&commands[2]), "stopped · 12 s");
    }
}
