//! "Run workflow": the form that starts a workflow run by hand.
//!
//! The form asks which workflow, on which branch or tag (the repository's default branch to
//! start with), and for the inputs the workflow's `workflow_dispatch` trigger declares: a
//! text field, a checkbox or a select per input, with its description, its default and
//! whether it is required. Sending is one request through the write queue.
//!
//! # The workflow file
//!
//! Only the workflow's file says whether it can be started by hand and with which inputs.
//! It is read from the default branch once per workflow and default-branch head for the rest
//! of the run and kept in memory (`lycoris_state::load_dispatch_trigger`), so a workflow
//! opened before shows its inputs in the form's first frame with nothing sent. A file with no
//! `workflow_dispatch` trigger says so; inputs written in YAML this app does not read say so
//! too; both offer the workflow's page on GitHub, which has its own form.
//!
//! # After sending
//!
//! GitHub's current API names the run it started: the form closes and the run opens. An
//! older server only accepts the event: the form closes and the runs list refreshes once
//! after [`super::list::DISPATCH_REFRESH_AFTER`], when the new run is listed.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{BranchKind, RemoteRepo};
use lycoris_github::{DispatchTrigger, InputKind, Workflow, WorkflowDispatch, WorkflowInput};
use lycoris_state::{
    DispatchFormKey, cached_dispatch_trigger, load_dispatch_trigger, submit_workflow_dispatch,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, ButtonSize, CheckState, Checkbox, Dialog, Select, Spinner, StyledExt as _, Surface,
    TextInput, TextInputEvent,
};

use super::access::{DefaultBranch, RepoAccess, repo_access};
use super::commands::OpenRun;
use super::list::RunListView;
use crate::shell::{Shell, close_dialog, dialog_handler};
use crate::{AppState, active_github_repository, github_status};

/// What the form says about a workflow without a `workflow_dispatch` trigger.
pub(crate) const NO_TRIGGER: &str = "This workflow can't be started by hand: its file has no \
                                     workflow_dispatch trigger on the default branch.";

/// What the form says about inputs it cannot read.
pub(crate) const UNREADABLE: &str = "This workflow's inputs use YAML Lycoris can't read";

/// The workflow's page on GitHub, which has GitHub's own "Run workflow" form.
pub(crate) fn workflow_page(repo: &RemoteRepo, workflow: &Workflow) -> String {
    let file = workflow.path.rsplit('/').next().unwrap_or_default();
    format!(
        "https://{}/{}/{}/actions/workflows/{file}",
        repo.host, repo.owner, repo.name
    )
}

/// The commit the default branch of `repo` is at, as last fetched: the remote-tracking
/// branch of the active repository (`origin` first). `None` for another repository, or
/// before the branch was fetched.
fn default_branch_head(repo: &RemoteRepo, default_branch: &str, cx: &App) -> Option<String> {
    if active_github_repository(cx).as_ref() != Some(repo) {
        return None;
    }
    let model = AppState::global(cx).workspace.read(cx).active(cx)?;
    let snapshot = model.read(cx).snapshot()?;
    let suffix = format!("/{default_branch}");
    let mut tracking = snapshot.branches.iter().filter(|branch| {
        branch.kind == BranchKind::Remote && branch.name.ends_with(suffix.as_bytes())
    });
    let origin = format!("origin/{default_branch}");
    let branch = tracking
        .clone()
        .find(|branch| branch.name == origin.as_bytes())
        .or_else(|| tracking.next())?;
    Some(branch.oid.to_string())
}

/// What is known of the chosen workflow's trigger.
enum Trigger {
    /// The workflow file is being read.
    Reading,
    /// Read (or kept from before).
    Ready(Arc<DispatchTrigger>),
    /// The file could not be read.
    Failed(SharedString),
}

/// One input's control and its value.
enum Field {
    /// A text field (`string`, `number` and `environment` inputs).
    Text(Entity<TextInput>),
    /// A checkbox.
    Boolean(bool),
    /// A select over the input's options.
    Choice(Option<usize>),
}

/// The "Run workflow" form. See the module docs.
pub struct DispatchDialog {
    repo: RemoteRepo,
    /// The workflows that can run, in GitHub's order.
    workflows: Vec<Workflow>,
    /// The chosen workflow's position in `workflows`.
    chosen: usize,
    git_ref: Entity<TextInput>,
    /// Whether the user typed in the branch field (a default arriving late leaves it alone).
    ref_edited: bool,
    trigger: Trigger,
    /// One per input of a ready trigger, in the file's order.
    fields: Vec<Field>,
    /// What stops each input from being sent, after a send was tried.
    problems: Vec<Option<&'static str>>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
    read: Option<Task<()>>,
    /// The list to refresh when GitHub does not name the new run.
    list: WeakEntity<RunListView>,
    access: Entity<RepoAccess>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for DispatchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DispatchDialog")
            .field("repo", &self.repo)
            .field("chosen", &self.chosen)
            .finish_non_exhaustive()
    }
}

impl DispatchDialog {
    /// Opens the form for `repo` over its `workflows`, starting on workflow `preferred` when
    /// it is among them. Nothing opens for a repository without a workflow that can run.
    pub(crate) fn open(
        repo: RemoteRepo,
        workflows: &[Workflow],
        preferred: Option<u64>,
        list: WeakEntity<RunListView>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let workflows: Vec<Workflow> = workflows
            .iter()
            .filter(|workflow| workflow.active)
            .cloned()
            .collect();
        if workflows.is_empty() {
            return;
        }
        let chosen = preferred
            .and_then(|id| workflows.iter().position(|workflow| workflow.id == id))
            .unwrap_or(0);
        Shell::open_dialog(window, cx, move |window, cx| {
            Self::new(repo, workflows, chosen, list, window, cx)
        });
    }

    fn new(
        repo: RemoteRepo,
        workflows: Vec<Workflow>,
        chosen: usize,
        list: WeakEntity<RunListView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let git_ref = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Branch or tag")
        });
        let access = repo_access(cx);
        let subscriptions = vec![
            cx.subscribe(&git_ref, |this, _, event, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    this.ref_edited = true;
                    if this.error.take().is_some() {
                        cx.notify();
                    }
                }
            }),
            cx.observe_in(&access, window, |this, _, window, cx| {
                this.follow_default_branch(window, cx);
            }),
        ];
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut dialog = Self {
            repo,
            workflows,
            chosen,
            git_ref,
            ref_edited: false,
            trigger: Trigger::Reading,
            fields: Vec::new(),
            problems: Vec::new(),
            error: None,
            sending: None,
            read: None,
            list,
            access,
            focus,
            _subscriptions: subscriptions,
        };
        dialog.follow_default_branch(window, cx);
        dialog
    }

    /// The workflow chosen.
    pub fn workflow(&self) -> Option<&Workflow> {
        self.workflows.get(self.chosen)
    }

    /// The branch or tag field.
    pub fn ref_field(&self) -> &Entity<TextInput> {
        &self.git_ref
    }

    /// The text field of input `index`, when that input has one.
    pub fn text_field(&self, index: usize) -> Option<&Entity<TextInput>> {
        match self.fields.get(index)? {
            Field::Text(field) => Some(field),
            Field::Boolean(_) | Field::Choice(_) => None,
        }
    }

    /// The inputs of the chosen workflow once its file is read, with what each would send.
    pub fn values(&self, cx: &App) -> Option<Vec<(String, String)>> {
        let inputs = self.inputs()?;
        Some(
            inputs
                .iter()
                .zip(self.field_values(inputs, cx))
                .map(|(input, value)| (input.name.clone(), value))
                .collect(),
        )
    }

    /// What the form shows instead of inputs, if anything: the file is being read, has no
    /// trigger, cannot be read, or its read failed.
    pub fn notice(&self) -> Option<SharedString> {
        match &self.trigger {
            Trigger::Reading => Some("Reading the workflow file…".into()),
            Trigger::Failed(error) => Some(error.clone()),
            Trigger::Ready(trigger) => match &**trigger {
                DispatchTrigger::Absent => Some(NO_TRIGGER.into()),
                DispatchTrigger::Unreadable { .. } => Some(UNREADABLE.into()),
                DispatchTrigger::Inputs(_) => None,
            },
        }
    }

    /// The problems a tried send found, by input (`None`: nothing wrong with it).
    pub fn problems(&self) -> &[Option<&'static str>] {
        &self.problems
    }

    /// The error of a refused send, in GitHub's words.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    fn inputs(&self) -> Option<&[WorkflowInput]> {
        match &self.trigger {
            Trigger::Ready(trigger) => match &**trigger {
                DispatchTrigger::Inputs(inputs) => Some(inputs),
                DispatchTrigger::Absent | DispatchTrigger::Unreadable { .. } => None,
            },
            Trigger::Reading | Trigger::Failed(_) => None,
        }
    }

    /// Each field's value as the dispatch sends it.
    fn field_values(&self, inputs: &[WorkflowInput], cx: &App) -> Vec<String> {
        inputs
            .iter()
            .zip(&self.fields)
            .map(|(input, field)| match (field, &input.kind) {
                (Field::Text(field), _) => field.read(cx).text().trim().to_owned(),
                (Field::Boolean(on), _) => on.to_string(),
                (Field::Choice(chosen), InputKind::Choice(options)) => chosen
                    .and_then(|index| options.get(index).cloned())
                    .unwrap_or_default(),
                (Field::Choice(_), _) => String::new(),
            })
            .collect()
    }

    /// Fills the branch field with the default branch once GitHub named it, and starts on
    /// the workflow file once the branch is known or known to be unknowable (its head is
    /// part of what the kept trigger is good for).
    fn follow_default_branch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let repo = self.repo.clone();
        let branch = self
            .access
            .update(cx, |access, cx| access.default_branch(&repo, cx));
        if let DefaultBranch::Known(branch) = &branch
            && !self.ref_edited
            && self.git_ref.read(cx).text().is_empty()
        {
            self.git_ref
                .update(cx, |field, cx| field.set_text(branch, cx));
            // Filling the field is not the user's edit.
            self.ref_edited = false;
        }
        if branch != DefaultBranch::Reading
            && matches!(self.trigger, Trigger::Reading)
            && self.read.is_none()
        {
            self.read_trigger(window, cx);
        }
        cx.notify();
    }

    /// The key of the chosen workflow's trigger in the kept triggers.
    fn form_key(&mut self, cx: &mut Context<'_, Self>) -> Option<DispatchFormKey> {
        let repo = self.repo.clone();
        let branch = self
            .access
            .update(cx, |access, cx| access.default_branch(&repo, cx));
        let head = match branch {
            DefaultBranch::Known(branch) => default_branch_head(&self.repo, &branch, cx),
            DefaultBranch::Reading | DefaultBranch::Unknown => None,
        };
        Some(DispatchFormKey {
            repo,
            path: self.workflow()?.path.clone(),
            head,
        })
    }

    /// Shows the chosen workflow's trigger: the kept one at once, else read from its file.
    fn read_trigger(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(key) = self.form_key(cx) else {
            return;
        };
        if let Some(trigger) = cached_dispatch_trigger(&key, cx) {
            self.read = None;
            self.show_trigger(Trigger::Ready(trigger), window, cx);
            return;
        }
        self.trigger = Trigger::Reading;
        self.fields.clear();
        self.problems.clear();
        let github = AppState::global(cx).github.clone();
        let reading = load_dispatch_trigger(&github, key, cx);
        self.read = Some(cx.spawn_in(window, async move |this, cx| {
            let result = reading.await;
            this.update_in(cx, |this, window, cx| {
                this.read = None;
                let trigger = match result {
                    Ok(trigger) => Trigger::Ready(trigger),
                    Err(error) => {
                        Trigger::Failed(format!("Couldn't read the workflow file: {error}").into())
                    }
                };
                this.show_trigger(trigger, window, cx);
            })
            .ok();
        }));
    }

    /// Shows `trigger` and builds one control per input, each starting on its default.
    fn show_trigger(&mut self, trigger: Trigger, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.trigger = trigger;
        self.problems.clear();
        let inputs: Vec<WorkflowInput> = self.inputs().map_or_default(<[WorkflowInput]>::to_vec);
        self.fields = inputs
            .iter()
            .map(|input| match &input.kind {
                InputKind::Boolean => Field::Boolean(input.initial() == "true"),
                InputKind::Choice(options) => {
                    let initial = input.initial();
                    let chosen = options.iter().position(|option| *option == initial);
                    // GitHub's own form starts a choice without a default on its first option.
                    Field::Choice(chosen.or((!options.is_empty()).then_some(0)))
                }
                InputKind::Text | InputKind::Number | InputKind::Environment => {
                    let placeholder = match input.kind {
                        InputKind::Number => "A number",
                        InputKind::Environment => "An environment's name",
                        _ => "",
                    };
                    let field = cx.new(|cx| {
                        TextInput::new(window, cx)
                            .surface(Surface::Raised)
                            .placeholder(placeholder)
                            .with_text(&input.initial())
                    });
                    cx.subscribe(&field, |this, _, event, cx| {
                        if matches!(event, TextInputEvent::Changed)
                            && this.problems.iter().any(Option::is_some)
                        {
                            this.problems.clear();
                            cx.notify();
                        }
                    })
                    .detach();
                    Field::Text(field)
                }
            })
            .collect();
        cx.notify();
    }

    /// Chooses workflow `index` and shows its trigger.
    pub fn choose_workflow(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if index == self.chosen || index >= self.workflows.len() {
            return;
        }
        self.chosen = index;
        self.error = None;
        self.read_trigger(window, cx);
        cx.notify();
    }

    fn set_boolean(&mut self, index: usize, on: bool, cx: &mut Context<'_, Self>) {
        if let Some(Field::Boolean(value)) = self.fields.get_mut(index) {
            *value = on;
            cx.notify();
        }
    }

    fn set_choice(&mut self, index: usize, option: usize, cx: &mut Context<'_, Self>) {
        if let Some(Field::Choice(chosen)) = self.fields.get_mut(index) {
            *chosen = Some(option);
            self.problems.clear();
            cx.notify();
        }
    }

    /// Starts the run, unless a required input is empty or a number is not one.
    pub fn send(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.sending.is_some() {
            return;
        }
        let (Some(workflow), Some(inputs)) = (self.workflow(), self.inputs()) else {
            return;
        };
        let workflow_id = workflow.id;
        let inputs = inputs.to_vec();
        let git_ref = self.git_ref.read(cx).text().trim().to_owned();
        if git_ref.is_empty() {
            self.error = Some("Enter a branch or tag.".into());
            cx.notify();
            return;
        }
        let values = self.field_values(&inputs, cx);
        self.problems = inputs
            .iter()
            .zip(&values)
            .map(|(input, value)| input.problem(value))
            .collect();
        if self.problems.iter().any(Option::is_some) {
            cx.notify();
            return;
        }
        let session = AppState::global(cx).session.clone();
        let Some(account) = session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.error = Some(format!("Sign in to {} to do this.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.error = None;
        let dispatch = WorkflowDispatch::new(workflow_id, git_ref, &inputs, &values);
        let github = AppState::global(cx).github.clone();
        let sent = submit_workflow_dispatch(&github, account, &self.repo, &dispatch, cx);
        let repo = self.repo.clone();
        self.sending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = sent.await;
            this.update_in(cx, |this, window, cx| {
                this.sending = None;
                match result {
                    Ok(Some(run)) => {
                        // Only this dialog: a prompt sheet covering it stays.
                        crate::file_history::close_if_shown(cx.entity_id(), window, cx);
                        window.dispatch_action(
                            Box::new(OpenRun {
                                repo,
                                run_id: run.run_id,
                                job_id: None,
                            }),
                            cx,
                        );
                    }
                    Ok(None) => {
                        crate::file_history::close_if_shown(cx.entity_id(), window, cx);
                        this.list
                            .update(cx, RunListView::refresh_after_dispatch)
                            .ok();
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// One input: its name (starred when required), its description, its control, and what
    /// stops it from being sent.
    fn render_input(
        &self,
        index: usize,
        input: &WorkflowInput,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let view = cx.entity().downgrade();
        let label = if input.required {
            format!("{} *", input.name)
        } else {
            input.name.clone()
        };
        let control: AnyElement = match (self.fields.get(index), &input.kind) {
            (Some(Field::Text(field)), _) => field.clone().into_any_element(),
            (Some(Field::Boolean(on)), _) => div()
                .flex()
                .child(
                    Checkbox::new(("actions-dispatch-check", index), CheckState::from(*on))
                        .label(label.clone())
                        .on_change(move |state, _, cx| {
                            view.update(cx, |this, cx| {
                                this.set_boolean(index, state == CheckState::Checked, cx);
                            })
                            .ok();
                        }),
                )
                .into_any_element(),
            (Some(Field::Choice(chosen)), InputKind::Choice(options)) => options
                .iter()
                .fold(
                    Select::new(("actions-dispatch-choice", index)).surface(Surface::Raised),
                    |select, option| select.option(option.clone()),
                )
                .selected(*chosen)
                .on_select(move |option, _, cx| {
                    view.update(cx, |this, cx| this.set_choice(index, option, cx))
                        .ok();
                })
                .into_any_element(),
            _ => div().into_any_element(),
        };
        // A checkbox carries its own label.
        let labelled = !matches!(self.fields.get(index), Some(Field::Boolean(_)));
        div()
            .debug_selector(move || format!("actions-dispatch-input-{index}"))
            .flex()
            .flex_col()
            .gap_1()
            .when(labelled, |field| {
                field.child(
                    div()
                        .type_style(typography.sm_medium())
                        .text_color(colors.text_primary)
                        .child(label),
                )
            })
            .child(control)
            .children(input.description.clone().map(|description| {
                div()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(description)
            }))
            .children(self.problems.get(index).copied().flatten().map(|problem| {
                div()
                    .debug_selector(move || format!("actions-dispatch-problem-{index}"))
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(problem)
            }))
            .into_any_element()
    }

    /// What shows where the inputs go while there are none to show.
    fn render_notice(&self, notice: SharedString, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let reading = matches!(self.trigger, Trigger::Reading);
        let failed = matches!(self.trigger, Trigger::Failed(_));
        let page = self
            .workflow()
            .map(|workflow| workflow_page(&self.repo, workflow));
        div()
            .debug_selector(|| "actions-dispatch-notice".into())
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .type_style(theme.typography.md())
            .text_color(colors.text_secondary)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(reading, |row| {
                        row.child(Spinner::new("actions-dispatch-spinner"))
                    })
                    .child(notice),
            )
            .when(failed, |notice| {
                notice.child(
                    Button::new("actions-dispatch-retry", "Try again")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.read_trigger(window, cx);
                            cx.notify();
                        })),
                )
            })
            .when(!reading && !failed, |notice| {
                notice.children(page.map(|page| {
                    Button::new("actions-dispatch-open", "Open on GitHub")
                        .size(ButtonSize::Sm)
                        .icon(IconName::ExternalLink)
                        .on_click(move |_, _, cx| github_status::open_web(&page, cx))
                }))
            })
            .into_any_element()
    }
}

impl Focusable for DispatchDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DispatchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let view = cx.entity().downgrade();
        let workflow = self
            .workflows
            .iter()
            .fold(
                Select::new("actions-dispatch-workflow").surface(Surface::Raised),
                |select, workflow| select.option(workflow.name.clone()),
            )
            .selected(Some(self.chosen))
            .on_select(move |index, window, cx| {
                view.update(cx, |this, cx| this.choose_workflow(index, window, cx))
                    .ok();
            });
        let label = |text: &'static str| {
            div()
                .type_style(typography.sm_medium())
                .text_color(colors.text_primary)
                .child(text)
        };
        let inputs: Vec<AnyElement> = self
            .inputs()
            .map_or_default(<[WorkflowInput]>::to_vec)
            .iter()
            .enumerate()
            .map(|(index, input)| self.render_input(index, input, cx))
            .collect();
        let notice = self.notice().map(|notice| self.render_notice(notice, cx));
        let ready = self.inputs().is_some();
        Dialog::new("actions-dispatch", "Run workflow")
            .on_confirm(dialog_handler(cx, Self::send))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("actions-dispatch-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .debug_selector(|| "actions-dispatch-workflow".into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Workflow"))
                            .child(workflow),
                    )
                    .child(
                        div()
                            .debug_selector(|| "actions-dispatch-ref".into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Branch or tag"))
                            .child(self.git_ref.clone()),
                    )
                    .children(notice)
                    .children(inputs)
                    .when_some(self.error.clone(), |body, error| {
                        body.child(
                            div()
                                .debug_selector(|| "actions-dispatch-error".into())
                                .type_style(typography.sm())
                                .text_color(colors.danger)
                                .child(error),
                        )
                    }),
            )
            .footer(
                Button::new("actions-dispatch-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("actions-dispatch-send", "Run workflow")
                    .primary()
                    .loading(self.sending.is_some())
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workflows_page_is_named_by_its_file() {
        let repo = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        };
        let workflow = Workflow {
            id: 161_337,
            name: "Deploy".to_owned(),
            path: ".github/workflows/deploy.yml".to_owned(),
            active: true,
        };
        assert_eq!(
            workflow_page(&repo, &workflow),
            "https://github.com/octocat/Hello-World/actions/workflows/deploy.yml"
        );
    }
}
