//! [`ChecksView`]: everything that ran for one commit, as a tree.
//!
//! Workflow runs come first, each with its jobs and each job with its steps: the newest run
//! of each workflow per trigger only (a re-run or a second trigger of the same workflow
//! replaces the older run, as GitHub shows the latest check per name), failed ones first,
//! then running, then passed, each group newest first. Skipped runs fold away under one
//! "N skipped" row. A run that failed or still runs starts expanded, and so does a failed
//! job. Clicking a run
//! or a job folds it; "View log" on a job, or a click on a step, dispatches
//! [`OpenRun`] to show the job's log in the Actions screen. Checks reported by other apps
//! follow: their title, summary and text (Markdown) expand in place, with "Details" opening
//! the app's page in the browser. A check that reported annotations lists them under its
//! text, as the Actions run detail does ([`super::annotations`]); they are read when the check
//! first unfolds, once per check run (again only if its count changed), and kept while the
//! view lives, so folding and unfolding asks GitHub nothing.
//!
//! Commit statuses (what a service reports through the statuses API, without a check run)
//! are rows among the other apps' checks, ordered with them: the context is the name, the
//! service's description follows it, and "Details" opens the service's page. A status has no
//! output to unfold and no log.
//!
//! Required checks (set by the host, which knows the pull request) carry a "Required" chip.
//!
//! The data is a [`CommitChecksScope`]: cached first, revalidated every 10 s while anything
//! is pending. The view draws every state: loading, empty, signed out, no access,
//! and offline, rate-limited or failed (a banner over cached rows, or the body when nothing is
//! cached).

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Annotation, CheckOutcome, CheckRunDetail, CommitStatus, Fetched, Job, RepoRef, RunState, Step,
};
use lycoris_state::{CommitChecks, CommitChecksScope, RunWithJobs, ScopeEvent, ScopeSync};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, ButtonSize, HoverFill as _, HoverFilled, Icon, Placeholder, Spinner, StateChip,
    StateTone, StyledExt as _,
};

use super::annotations::{self, ANNOTATION_ROWS_SHOWN, annotation_row};
use super::status::{Status, duration_text, now};
use crate::AppState;
use crate::accounts::SignIn;
use crate::github_status::{self, Body};
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};
use crate::screens::actions::OpenRun;

/// The rendered summary and text of an expanded check run.
#[derive(Default)]
struct Output {
    summary: Rendered,
    text: Rendered,
    task: Option<Task<()>>,
}

/// Another app's check run's annotations, as far as they have been read.
enum Annotations {
    /// On their way.
    Reading,
    /// GitHub's list, in its order.
    Read(Vec<Annotation>),
    /// Why they could not be read; the next unfold asks again.
    Failed(String),
}

/// The annotations of one check run and the count they were read for.
struct ReadAnnotations {
    count: u64,
    annotations: Annotations,
    task: Option<Task<()>>,
}

/// The checks of one commit. See the module docs.
pub struct ChecksView {
    repo: RemoteRepo,
    sync: Entity<ScopeSync<CommitChecksScope>>,
    required: HashSet<String>,
    /// Runs and jobs the user folded or unfolded, by id.
    toggled: HashMap<u64, bool>,
    /// Other apps' check runs whose output is open, by id.
    outputs: HashMap<u64, Output>,
    /// Other apps' check runs' annotations, by check run id: read on the first unfold, kept
    /// when folded.
    annotations: HashMap<u64, ReadAnnotations>,
    /// Annotations whose whole message is open, by check run id and position.
    open_annotations: HashSet<(u64, usize)>,
    /// The skipped runs are listed under their row.
    skipped_open: bool,
    _changes: Subscription,
}

/// Where a run sorts: failed first, then running, then passed; skipped runs fold away.
fn run_rank(state: RunState) -> u8 {
    match state {
        _ if state.is_failure() || state == RunState::ActionRequired => 0,
        _ if !state.is_terminal() => 1,
        RunState::Skipped => 3,
        _ => 2,
    }
}

/// Where another app's check sorts, as [`run_rank`].
fn check_rank(outcome: CheckOutcome) -> u8 {
    match outcome {
        CheckOutcome::Failure | CheckOutcome::Cancelled => 0,
        CheckOutcome::Pending => 1,
        CheckOutcome::Success | CheckOutcome::Neutral => 2,
        CheckOutcome::Skipped => 3,
    }
}

/// What something other than a workflow reported for the commit: an app's check run or a
/// commit status.
#[derive(Clone, Copy)]
enum Reported<'a> {
    Check(&'a CheckRunDetail),
    Status(&'a CommitStatus),
}

impl Reported<'_> {
    fn outcome(self) -> CheckOutcome {
        match self {
            Reported::Check(check) => check.outcome,
            Reported::Status(status) => status.outcome,
        }
    }
}

/// The runs worth a row, in order, and the skipped ones: the newest run of each workflow per
/// trigger (`workflows` is newest first), failed first, then running, then passed.
fn latest_runs(workflows: &[RunWithJobs]) -> (Vec<&RunWithJobs>, Vec<&RunWithJobs>) {
    let mut seen = HashSet::new();
    let mut latest: Vec<&RunWithJobs> = workflows
        .iter()
        .filter(|workflow| seen.insert((workflow.run.workflow_id, workflow.run.event.as_str())))
        .collect();
    // Stable: each group stays newest first.
    latest.sort_by_key(|workflow| run_rank(workflow.run.state));
    let skipped = latest.split_off(
        latest
            .iter()
            .position(|workflow| run_rank(workflow.run.state) == 3)
            .unwrap_or(latest.len()),
    );
    (latest, skipped)
}

impl std::fmt::Debug for ChecksView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChecksView")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl ChecksView {
    /// The checks of commit `oid` (full hex id) in `repo`, shown at once (the host hides it
    /// with [`ChecksView::set_shown`] when its tab is not visible).
    pub fn for_commit(
        repo: RemoteRepo,
        oid: impl Into<String>,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let context = AppState::global(cx).github.clone();
        let scope = CommitChecksScope {
            repo: repo.clone(),
            sha: oid.into(),
        };
        let sync = cx.new(|cx| {
            let mut sync = ScopeSync::new(scope, context, cx);
            sync.set_shown(true, cx);
            sync
        });
        let changes = cx.subscribe(&sync, |_, _, event: &ScopeEvent, cx| {
            if matches!(event, ScopeEvent::Changed) {
                cx.notify();
            }
        });
        Self {
            repo,
            sync,
            required: HashSet::new(),
            toggled: HashMap::new(),
            outputs: HashMap::new(),
            annotations: HashMap::new(),
            open_annotations: HashSet::new(),
            skipped_open: false,
            _changes: changes,
        }
    }

    /// Marks the checks named in `names` as required (from the pull request's branch rules).
    pub fn set_required(&mut self, names: HashSet<String>, cx: &mut Context<'_, Self>) {
        self.required = names;
        cx.notify();
    }

    /// Starts or stops revalidating (while the host's tab is visible).
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Asks GitHub now.
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
    }

    /// What is shown, if anything has loaded.
    pub fn checks<'a>(&self, cx: &'a App) -> Option<&'a CommitChecks> {
        self.sync.read(cx).value()
    }

    /// How many checks there are, as GitHub counts them: every job of the runs listed
    /// (`latest_runs`, skipped ones included; a run without jobs counts once), every other
    /// app's check run and every commit status.
    pub fn check_count(&self, cx: &App) -> Option<usize> {
        let checks = self.checks(cx)?;
        let (shown, skipped) = latest_runs(&checks.workflows);
        let jobs: usize = shown
            .iter()
            .chain(&skipped)
            .map(|workflow| workflow.jobs.len().max(1))
            .sum();
        Some(jobs + checks.others.len() + checks.statuses.len())
    }

    fn run_expanded(&self, workflow: &RunWithJobs) -> bool {
        self.toggled
            .get(&workflow.run.id)
            .copied()
            .unwrap_or_else(|| {
                !workflow.run.state.is_terminal()
                    || workflow.run.state.is_failure()
                    || workflow.jobs.iter().any(|job| job.state.is_failure())
            })
    }

    fn job_expanded(&self, job: &Job) -> bool {
        self.toggled
            .get(&job.id)
            .copied()
            .unwrap_or_else(|| job.state.is_failure())
    }

    fn toggle(&mut self, id: u64, expanded: bool, cx: &mut Context<'_, Self>) {
        self.toggled.insert(id, !expanded);
        cx.notify();
    }

    fn toggle_output(&mut self, check: &CheckRunDetail, cx: &mut Context<'_, Self>) {
        if self.outputs.remove(&check.id).is_some() {
            cx.notify();
            return;
        }
        let context = LinkContext::from(&self.repo);
        let summary = markdown::render(
            check.summary.clone().unwrap_or_default(),
            context.clone(),
            cx,
        );
        let text = markdown::render(check.text.clone().unwrap_or_default(), context, cx);
        let id = check.id;
        let task = cx.spawn(async move |this, cx| {
            let (summary, text) = (summary.await, text.await);
            this.update(cx, |this, cx| {
                if let Some(output) = this.outputs.get_mut(&id) {
                    output.summary = summary;
                    output.text = text;
                    output.task = None;
                    cx.notify();
                }
            })
            .ok();
        });
        self.outputs.insert(
            id,
            Output {
                task: Some(task),
                ..Output::default()
            },
        );
        self.read_annotations(check, cx);
        cx.notify();
    }

    /// Reads `check`'s annotations unless they were read for its current count or are on their
    /// way (module docs). Nothing to read without annotations or an account for the repository.
    fn read_annotations(&mut self, check: &CheckRunDetail, cx: &mut Context<'_, Self>) {
        if check.annotations_count == 0 {
            return;
        }
        let known = self.annotations.get(&check.id).is_some_and(|read| {
            read.count == check.annotations_count
                && !matches!(read.annotations, Annotations::Failed(_))
        });
        if known {
            return;
        }
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&self.repo)
        else {
            return;
        };
        let reference = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let id = check.id;
        let reading = cx
            .background_spawn(async move { client.check_annotations(&reference, id, None).await });
        let task = cx.spawn(async move |this, cx| {
            let answer = reading.await;
            this.update(cx, |this, cx| {
                let annotations = match answer {
                    Ok(Fetched::Fresh { value, .. }) => Annotations::Read(value.annotations),
                    // Asked without an ETag, so GitHub has nothing to compare: none.
                    Ok(Fetched::NotModified) => Annotations::Read(Vec::new()),
                    Err(error) => Annotations::Failed(github_status::failure_note(
                        "reading the annotations",
                        &error,
                    )),
                };
                if let Some(read) = this.annotations.get_mut(&id) {
                    read.annotations = annotations;
                    read.task = None;
                    cx.notify();
                }
            })
            .ok();
        });
        self.annotations.insert(
            id,
            ReadAnnotations {
                count: check.annotations_count,
                annotations: Annotations::Reading,
                task: Some(task),
            },
        );
    }

    fn open_job(&self, run_id: u64, job_id: u64, window: &mut Window, cx: &mut App) {
        window.dispatch_action(
            Box::new(OpenRun {
                repo: self.repo.clone(),
                run_id,
                job_id: Some(job_id),
            }),
            cx,
        );
    }

    fn render_rows(&self, checks: &CommitChecks, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let (shown, skipped) = latest_runs(&checks.workflows);
        // One list, as GitHub shows them: failed first whichever way they were reported.
        // Stable: within a group the check runs come first, each kind in GitHub's order.
        let mut others: Vec<Reported<'_>> = checks
            .others
            .iter()
            .map(Reported::Check)
            .chain(checks.statuses.iter().map(Reported::Status))
            .collect();
        others.sort_by_key(|reported| check_rank(reported.outcome()));
        let (others, skipped_others): (Vec<_>, Vec<_>) = others
            .into_iter()
            .partition(|reported| reported.outcome() != CheckOutcome::Skipped);
        self.push_runs(&shown, &mut rows, cx);
        self.push_others(&others, &mut rows, cx);
        let folded = skipped.len() + skipped_others.len();
        if folded > 0 {
            rows.push(self.render_skipped_row(folded, cx));
            if self.skipped_open {
                self.push_runs(&skipped, &mut rows, cx);
                self.push_others(&skipped_others, &mut rows, cx);
            }
        }
        rows
    }

    /// The rows of `runs`, each expanded run with its jobs (and an expanded job's steps).
    fn push_runs(
        &self,
        runs: &[&RunWithJobs],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<'_, Self>,
    ) {
        for workflow in runs.iter().copied() {
            let expanded = self.run_expanded(workflow);
            rows.push(Self::render_run(workflow, expanded, cx));
            if !expanded {
                continue;
            }
            for job in &workflow.jobs {
                let job_open = self.job_expanded(job);
                rows.push(self.render_job(workflow.run.id, job, job_open, cx));
                if job_open {
                    rows.extend(
                        job.steps
                            .iter()
                            .map(|step| Self::render_step(workflow.run.id, job.id, step, cx)),
                    );
                }
            }
        }
    }

    /// The rows of what other apps and services `reported`: a check run with its output when
    /// open, a commit status as one row.
    fn push_others(
        &self,
        reported: &[Reported<'_>],
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<'_, Self>,
    ) {
        for reported in reported.iter().copied() {
            match reported {
                Reported::Check(check) => {
                    rows.push(self.render_other(check, cx));
                    if let Some(output) = self.outputs.get(&check.id) {
                        rows.push(self.render_output(check, output, cx));
                    }
                }
                Reported::Status(status) => rows.push(self.render_status(status, cx)),
            }
        }
    }

    /// A commit status: its context, the service's description after it and "Details" for
    /// the service's page (module docs).
    fn render_status(&self, status: &CommitStatus, cx: &mut Context<'_, Self>) -> AnyElement {
        let id = status.id;
        let required = self.required.contains(&status.context);
        row_with(
            ("checks-status", id),
            0,
            None,
            Status::of_check(status.outcome),
            status.context.clone(),
            status.description.clone().map(Secondary::Sentence),
            String::new(),
            cx,
        )
        .when(required, |row| row.child(required_chip()))
        .when_some(status.target_url.clone(), |row, url| {
            row.child(
                Button::new(("checks-status-details", id), "Details")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, _, cx: &mut App| github_status::open_web(&url, cx)),
            )
        })
        .into_any_element()
    }

    /// "12 skipped": the skipped runs and checks, folded until clicked.
    fn render_skipped_row(&self, count: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let open = self.skipped_open;
        row(
            ("checks-skipped", 0),
            0,
            Some(open),
            Status::of_run(RunState::Skipped),
            format!("{count} skipped"),
            None,
            String::new(),
            cx,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.skipped_open = !this.skipped_open;
            cx.notify();
        }))
        .into_any_element()
    }

    fn render_run(
        workflow: &RunWithJobs,
        expanded: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let run = &workflow.run;
        let id = run.id;
        let detail = format!("#{} {}", run.run_number, run.event);
        row(
            ("checks-run", id),
            0,
            Some(expanded),
            Status::of_run(run.state),
            run.workflow_name.clone(),
            Some(detail),
            duration_text(run.duration()),
            cx,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(id, expanded, cx)))
        .into_any_element()
    }

    fn render_job(
        &self,
        run_id: u64,
        job: &Job,
        expanded: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let job_id = job.id;
        let required = self.required.contains(&job.name);
        let has_steps = !job.steps.is_empty();
        row(
            ("checks-job", job_id),
            1,
            has_steps.then_some(expanded),
            Status::of_run(job.state),
            job.name.clone(),
            None,
            duration_text(job.duration(now())),
            cx,
        )
        .when(required, |row| row.child(required_chip()))
        .child(
            Button::new(("checks-view-log", job_id), "View log")
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_job(run_id, job_id, window, cx);
                })),
        )
        .when(has_steps, |row| {
            row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle(job_id, expanded, cx);
            }))
        })
        .into_any_element()
    }

    fn render_step(
        run_id: u64,
        job_id: u64,
        step: &Step,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        row(
            ("checks-step", job_id * 1000 + u64::from(step.number)),
            2,
            None,
            Status::of_run(step.state),
            step.name.clone(),
            None,
            duration_text(step.duration(now())),
            cx,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.open_job(run_id, job_id, window, cx);
        }))
        .into_any_element()
    }

    fn render_other(&self, check: &CheckRunDetail, cx: &mut Context<'_, Self>) -> AnyElement {
        let id = check.id;
        let expanded = self.outputs.contains_key(&id);
        let has_output = check.title.is_some()
            || check.summary.is_some()
            || check.text.is_some()
            || check.annotations_count > 0;
        let required = self.required.contains(&check.name);
        let check_for_click = check.clone();
        row(
            ("checks-other", id),
            0,
            has_output.then_some(expanded),
            Status::of_check(check.outcome),
            check.name.clone(),
            check.app_name.clone(),
            duration_text(
                check
                    .started_at
                    .map(|started| check.completed_at.unwrap_or_else(now) - started),
            ),
            cx,
        )
        .when(required, |row| row.child(required_chip()))
        .when_some(check.details_url.clone(), |row, url| {
            row.child(
                Button::new(("checks-details", id), "Details")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, _, cx: &mut App| github_status::open_web(&url, cx)),
            )
        })
        .when(has_output, |row| {
            row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_output(&check_for_click, cx);
            }))
        })
        .into_any_element()
    }

    fn render_output(
        &self,
        check: &CheckRunDetail,
        output: &Output,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let annotations = self.render_annotations(check.id, cx);
        let theme = cx.theme();
        let id = check.id;
        div()
            .id(("checks-output", id))
            .flex()
            .flex_col()
            .gap_2()
            .pl(indent(1))
            .pr_3()
            .py_2()
            .max_w(metrics::DETAIL_TEXT_MAX_WIDTH)
            .when_some(check.title.clone(), |column, title| {
                column.child(
                    div()
                        .type_style(theme.typography.md_medium())
                        .text_color(theme.colors.text_primary)
                        .child(title),
                )
            })
            .child(MarkdownView::new(
                ("checks-summary", id),
                output.summary.clone(),
            ))
            .child(MarkdownView::new(("checks-text", id), output.text.clone()))
            .children(annotations)
            .into_any_element()
    }

    /// Check run `id`'s annotations under its text, once read; a failed read says why.
    fn render_annotations(&self, id: u64, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        match &self.annotations.get(&id)?.annotations {
            Annotations::Reading => None,
            Annotations::Read(list) if list.is_empty() => None,
            Annotations::Read(list) => Some(
                div()
                    .id(("checks-annotations", id))
                    .debug_selector(move || format!("checks-annotations-{id}"))
                    .flex()
                    .flex_col()
                    .gap_px()
                    .max_h(theme.list_row_height() * ANNOTATION_ROWS_SHOWN)
                    .overflow_y_scroll()
                    .children(list.iter().enumerate().map(|(index, annotation)| {
                        let repo = self.repo.clone();
                        let path = annotation.path.clone();
                        let line = annotation.start_line;
                        annotation_row(
                            format!("checks-annotation-{id}"),
                            index,
                            annotation,
                            self.open_annotations.contains(&(id, index)),
                            move |_, _, cx| annotations::open(&repo, &path, line, cx),
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if !this.open_annotations.remove(&(id, index)) {
                                    this.open_annotations.insert((id, index));
                                }
                                cx.notify();
                            }),
                            cx,
                        )
                    }))
                    .into_any_element(),
            ),
            Annotations::Failed(note) => Some(
                div()
                    .debug_selector(move || format!("checks-annotations-failed-{id}"))
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_secondary)
                    .child(note.clone())
                    .into_any_element(),
            ),
        }
    }

    fn render_body(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let sync = self.sync.read(cx);
        let problem = sync.problem().cloned();
        let loading = sync.is_loading() || sync.is_fetching();
        let synced_at = sync.synced_at();
        let checks = sync.value_arc();
        let has_value = checks.is_some();
        let rows = checks
            .as_ref()
            .map_or_default(|checks| self.render_rows(checks, cx));
        match github_status::body(rows.len(), has_value, loading, problem.as_ref()) {
            Body::Rows => {
                let this = cx.entity().downgrade();
                let banner = problem
                    .as_ref()
                    .and_then(|problem| {
                        github_status::banner("checks-banner", problem, synced_at, move |_, cx| {
                            // Gone with the view: nothing left to ask for.
                            this.update(cx, Self::refresh).ok();
                        })
                    })
                    .map(|banner| div().px_2().pt_2().child(banner));
                // The rows sit a row's padding inside the page column; the messages below
                // start on it with their own inset.
                div()
                    .flex()
                    .flex_col()
                    .px_6()
                    .children(banner)
                    .children(rows)
                    .into_any_element()
            }
            Body::Loading => {
                Placeholder::spinner("checks-loading", "checks-spinner").into_any_element()
            }
            Body::Empty => github_status::empty(
                "checks-empty",
                "No checks for this commit.",
                Some("Workflows and apps report here when they run on it.".to_owned()),
                None,
            ),
            Body::SignedOut => github_status::empty(
                "checks-signed-out",
                "Sign in to see checks.",
                None,
                Some(
                    Button::new("checks-sign-in", "Sign in")
                        .size(ButtonSize::Sm)
                        .on_click(|_, window: &mut Window, cx: &mut App| {
                            window.dispatch_action(Box::new(SignIn), cx);
                        })
                        .into_any_element(),
                ),
            ),
            Body::NoAccess => github_status::empty(
                "checks-no-access",
                "This account can't see this repository's checks.",
                Some("Ask for access, or sign in with an account that has it.".to_owned()),
                None,
            ),
            Body::Problem(problem) => {
                let this = cx.entity().downgrade();
                github_status::problem_state(
                    "checks-problem",
                    "checks-retry",
                    &problem,
                    move |_, cx| {
                        this.update(cx, Self::refresh).ok();
                    },
                )
            }
        }
    }
}

/// The left inset of a tree row at `depth`.
fn indent(depth: u8) -> gpui::Pixels {
    metrics::DIFF_HUNK_INSET + metrics::TREE_INDENT * f32::from(depth)
}

/// "Required" beside a check the branch rules require.
fn required_chip() -> StateChip {
    StateChip::new(IconName::Lock, "Required", StateTone::Neutral)
}

/// The text after a row's title.
enum Secondary {
    /// A short label that keeps its width: an app's name, an event.
    Label(String),
    /// A sentence of someone else's: it takes the room the title leaves and is cut with an
    /// ellipsis, so a long one never squeezes the title out.
    Sentence(String),
}

/// One tree row: a fold chevron (`Some(expanded)`) or its space, the status, the title, an
/// optional secondary text and the duration at the end. Callers add buttons and the click.
fn row(
    id: (&'static str, u64),
    depth: u8,
    expanded: Option<bool>,
    status: Status,
    title: String,
    secondary: Option<String>,
    duration: String,
    cx: &App,
) -> HoverFilled<gpui::Stateful<gpui::Div>> {
    row_with(
        id,
        depth,
        expanded,
        status,
        title,
        secondary.map(Secondary::Label),
        duration,
        cx,
    )
}

/// [`row`] with either kind of secondary text.
fn row_with(
    id: (&'static str, u64),
    depth: u8,
    expanded: Option<bool>,
    status: Status,
    title: String,
    secondary: Option<Secondary>,
    duration: String,
    cx: &App,
) -> HoverFilled<gpui::Stateful<gpui::Div>> {
    let theme = cx.theme();
    let colors = theme.colors;
    let status_icon: AnyElement = if status.spinning {
        Spinner::new((id.0, id.1))
            .size(metrics::ICON_MD)
            .color(status.tone.color(&colors))
            .immediate()
            .into_any_element()
    } else {
        Icon::new(status.icon)
            .color(status.tone.color(&colors))
            .into_any_element()
    };
    let chevron = div()
        .flex_none()
        .w(metrics::ICON_SM)
        .when_some(expanded, |slot, expanded| {
            slot.child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(metrics::ICON_SM)
                .color(colors.text_tertiary),
            )
        });
    div()
        .id(id)
        .debug_selector(move || format!("{}-{}", id.0, id.1))
        .flex()
        .items_center()
        .gap_2()
        .h(cx.theme().list_row_height())
        .pl(indent(depth))
        .pr_2()
        .cursor_pointer()
        .hover_fill(colors.hover_panel)
        .child(chevron)
        .child(status_icon)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_baseline()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .type_style(theme.typography.md())
                        .text_color(colors.text_primary)
                        .child(title),
                )
                .when_some(secondary, |line, secondary| {
                    let text = div()
                        .type_style(theme.typography.sm())
                        .text_color(colors.text_secondary);
                    line.child(match secondary {
                        Secondary::Label(label) => text.flex_none().child(label),
                        Secondary::Sentence(sentence) => text
                            .debug_selector(move || format!("{}-sentence-{}", id.0, id.1))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(sentence),
                    })
                }),
        )
        .child(
            div()
                .flex_none()
                .type_style(theme.typography.sm())
                .font_features(Typography::tabular_features())
                .text_color(colors.text_secondary)
                .child(duration),
        )
}

impl Render for ChecksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let body = self.render_body(cx);
        div()
            .id("checks-view")
            .size_full()
            .overflow_y_scroll()
            .bg(cx.theme().colors.bg_panel)
            .child(body)
    }
}
