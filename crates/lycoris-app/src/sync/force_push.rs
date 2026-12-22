//! "Force push with lease…": the confirmation that says exactly what the
//! push replaces on the remote, then a push that cannot delete work the user never saw.
//!
//! The push goes where a plain push of the branch goes ([`lycoris_git::PushRoute`]), which
//! need not be its upstream: in a fork set up by hand a branch pulls from `upstream/main` and
//! pushes to `origin/<branch>`, and it is the latter a rewritten branch has to replace. The
//! dialog names that remote and that branch, and the lease is its remote-tracking commit.
//!
//! Two guards protect the remote, both on the remote-tracking commit the dialog showed (the
//! lease):
//!
//! - **Integrated** (git's `--force-if-includes`, done by the engine because git skips it next
//!   to an explicit lease): every commit the push replaces must have been on the local branch
//!   at some point (its tip or its reflog). A teammate's commit that only arrived by a fetch
//!   was not, so the dialog says "The remote has commits you haven't integrated", lists them
//!   and offers Pull, or a merge when the branch pulls from elsewhere (a fork). Replacing them
//!   anyway is a separate, explicit step that names them.
//! - **Lease**: a push someone made after the last fetch is refused by git, and the refusal
//!   banner offers a fetch.
//!
//! The engine repeats the integration check right before pushing, so a dialog confirmed
//! before its check finished is still safe. A replaced commit cannot be brought back to the
//! remote by Undo (the operation log never touches a remote), so the toast after "Replace
//! anyway" lists the replaced commits' ids: they stay in the local object store, reachable
//! from the remote-tracking branch's reflog.

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, AppContext as _, AsyncApp, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{
    BranchKind, CommitSummary, Interrupt, LogQuery, LogScope, Oid, PullMode, PushRoute,
    UnintegratedCommit, UpstreamState,
};
use lycoris_state::{RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Theme};
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::controller::SyncController;
use super::verb::current_branch;
use crate::operations::MergeIntoCurrent;
use crate::shell::{close_dialog, dialog_handler};

/// How many commits the dialog lists by subject.
const LISTED: usize = 5;

/// What the force push would replace, read from the snapshot when the dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The current branch.
    pub(crate) branch: String,
    /// Its commit.
    pub(crate) local: Oid,
    /// The remote a push of the branch goes to.
    pub(crate) remote: String,
    /// The branch replaced there, by its name on the remote.
    pub(crate) destination: String,
    /// The commit of that branch's remote-tracking branch: the lease.
    pub(crate) lease: Oid,
    /// Commits on the remote branch that the local branch does not have. Known from the
    /// snapshot when the replaced branch is the upstream; `None` when it is another branch
    /// (a fork's), which the dialog then counts in the background.
    pub(crate) replaced: Option<usize>,
    /// Whether the replaced branch is the one a pull brings in. A fork's branch is not: the
    /// branch pulls from the parent, so its commits come in by a merge.
    pub(crate) pulled: bool,
}

impl Plan {
    /// The plan for the current branch: it replaces the branch a plain push would update
    /// (`route`, the branch's [`lycoris_git::Repository::push_route`]), when that branch is
    /// known here by a remote-tracking branch. `None` otherwise: nothing is there to replace.
    pub(crate) fn of(snapshot: &RepoSnapshot, route: Option<&PushRoute>) -> Option<Plan> {
        let name = snapshot.head.branch_name()?;
        let branch = current_branch(&snapshot.branches, name)?;
        let route = route.filter(|route| route.branch.as_bytes() == name.as_bytes())?;
        let tracking_name = format!("{}/{}", route.remote, route.destination);
        let tracking = snapshot.branches.iter().find(|candidate| {
            candidate.kind == BranchKind::Remote && candidate.name == tracking_name.as_bytes()
        })?;
        let upstream = branch
            .upstream
            .as_ref()
            .filter(|upstream| upstream.full_name == tracking.full_name);
        let pulled = upstream.is_some();
        let replaced = upstream.and_then(|upstream| match upstream.state {
            UpstreamState::Tracking(counts) => Some(counts.behind),
            UpstreamState::Gone => None,
        });
        Some(Plan {
            branch: name.to_string(),
            local: branch.oid,
            remote: route.remote.clone(),
            destination: route.destination.clone(),
            lease: tracking.oid,
            replaced,
            pulled,
        })
    }

    /// The plan for the current branch of `model`'s repository: [`Plan::of`] with the route
    /// from the configuration the repository holds since it was opened (no disk access).
    pub(crate) fn for_model(model: &Entity<RepositoryModel>, cx: &gpui::App) -> Option<Plan> {
        let model = model.read(cx);
        let snapshot = model.snapshot()?;
        let branch = snapshot.head.branch_name()?.to_string();
        let route = model.repository()?.push_route(&branch);
        Plan::of(snapshot, route.as_ref())
    }

    /// The replaced branch as the dialog names it: `main on origin`.
    fn target(&self) -> String {
        format!("{} on {}", self.destination, self.remote)
    }

    /// The replaced branch's remote-tracking branch: `origin/main`.
    fn tracking(&self) -> String {
        format!("{}/{}", self.remote, self.destination)
    }
}

/// Where the dialog starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The review of what the push replaces (the command).
    Review,
    /// Straight at "Replace anyway" when the check finds unintegrated commits (the refused
    /// push banner's button, after the user already saw the refusal).
    Replace,
}

/// What the integration check found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    /// Still reading.
    Reading,
    /// Every replaced commit was on the local branch before.
    Integrated,
    /// These commits were never on the local branch.
    Unintegrated(Vec<UnintegratedCommit>),
    /// The check could not run; the engine checks again when pushing.
    Unknown,
}

/// The confirmation dialog.
pub struct ForcePushDialog {
    plan: Plan,
    /// The repository the plan is about, which need not stay the active one.
    model: Entity<RepositoryModel>,
    controller: Entity<SyncController>,
    focus: FocusHandle,
    /// The replaced commits' subjects, once read; `None` while reading or when they cannot be
    /// listed exactly (merges among them).
    subjects: Option<Vec<SharedString>>,
    /// How many commits of the remote branch the local branch lacks: the plan's count, else
    /// the one read in the background; `None` while that is read or when it failed.
    replaced: Option<usize>,
    check: Check,
    /// The user chose "Replace anyway…" (or came from the banner's button).
    replacing: bool,
    _load: Task<()>,
}

impl std::fmt::Debug for ForcePushDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForcePushDialog")
            .field("plan", &self.plan)
            .field("check", &self.check)
            .field("replacing", &self.replacing)
            .finish_non_exhaustive()
    }
}

impl ForcePushDialog {
    /// The dialog for `plan` in `model`'s repository; starts reading the replaced commits and
    /// checking that they were integrated.
    pub(crate) fn new(
        plan: Plan,
        start: Start,
        model: Entity<RepositoryModel>,
        controller: Entity<SyncController>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let repository = model.read(cx).repository().cloned();
        let (branch, lease, known) = (plan.branch.clone(), plan.lease, plan.replaced);
        let local = plan.local;
        let read = cx.background_spawn(async move {
            let Some(repository) = repository else {
                return (None, known, Check::Unknown);
            };
            let check = match repository.unintegrated(&branch, lease) {
                Ok(commits) if commits.is_empty() => Check::Integrated,
                Ok(commits) => Check::Unintegrated(commits),
                Err(error) => {
                    tracing::warn!(%error, "cannot check what a force push replaces");
                    Check::Unknown
                }
            };
            // The snapshot counts against the upstream only: another branch is counted here.
            let count = known.or_else(|| {
                repository
                    .compare_ids(local, lease, &Interrupt::new())
                    .map_err(|error| {
                        tracing::warn!(%error, "cannot count what a force push replaces");
                    })
                    .ok()
                    .map(|comparison| comparison.behind.total())
            });
            let subjects = count.and_then(|count| {
                let query = LogQuery {
                    scope: LogScope::Tips(vec![lease]),
                    offset: 0,
                    limit: count,
                };
                repository
                    .log(&query, &Interrupt::new())
                    .ok()
                    .and_then(|page| replaced_subjects(&page.commits, count))
            });
            (subjects, count, check)
        });
        let load = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (subjects, replaced, check) = read.await;
            this.update(cx, |this, cx| {
                this.subjects = subjects;
                this.replaced = replaced;
                this.check = check;
                cx.notify();
            })
            .ok();
        });
        ForcePushDialog {
            replaced: plan.replaced,
            plan,
            model,
            controller,
            focus,
            subjects: None,
            check: Check::Reading,
            replacing: start == Start::Replace,
            _load: load,
        }
    }

    /// The commits the check found never integrated; empty while reading or when none.
    fn unintegrated(&self) -> &[UnintegratedCommit] {
        match &self.check {
            Check::Unintegrated(commits) => commits,
            _ => &[],
        }
    }

    /// Enter: the step the dialog shows. Unintegrated commits make Pull the safe default;
    /// only the explicit "Replace anyway" step replaces them.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.unintegrated().is_empty() || self.replacing {
            self.force_push(window, cx);
        } else {
            self.integrate(window, cx);
        }
    }

    /// Force pushes with the lease and closes. In the "Replace anyway" step the push may
    /// replace the commits the dialog named; otherwise the engine refuses any it finds.
    fn force_push(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        let Plan {
            branch,
            remote,
            destination,
            lease,
            ..
        } = self.plan.clone();
        let replacing = if self.replacing {
            self.unintegrated().to_vec()
        } else {
            Vec::new()
        };
        self.controller.update(cx, |controller, cx| {
            controller.force_push(
                &self.model,
                &branch,
                &remote,
                &destination,
                lease,
                &replacing,
                cx,
            );
        });
    }

    /// Closes and pulls the remote's commits in instead.
    fn pull(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        self.controller.update(cx, |controller, cx| {
            controller.pull_repository(&self.model, PullMode::Configured, cx);
        });
    }

    /// Goes to where the replaced branch's commits come into the branch: a pull, or the merge
    /// picker with that branch selected when a pull brings in another one.
    fn integrate(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.plan.pulled {
            self.pull(window, cx);
            return;
        }
        close_dialog(window, cx);
        let branch = Some(self.plan.tracking());
        window.dispatch_action(Box::new(MergeIntoCurrent { branch }), cx);
    }

    /// Moves to the explicit "Replace anyway" step.
    fn replace_anyway(&mut self, cx: &mut Context<'_, Self>) {
        self.replacing = true;
        cx.notify();
    }

    /// The title, body and footer buttons for the step showing.
    fn step(
        &self,
        theme: &Theme,
        cx: &Context<'_, Self>,
    ) -> (String, Vec<AnyElement>, Vec<AnyElement>) {
        let Plan { branch, remote, .. } = &self.plan;
        // The branch replaced: a fork or a renamed upstream names it differently.
        let target = self.plan.target();
        let text = |line: String| paragraph(theme, line);
        let cancel = Button::new("force-push-cancel", "Cancel")
            .ghost()
            .on_click(|_, window, cx| close_dialog(window, cx))
            .into_any_element();
        let unintegrated = self.unintegrated();
        if unintegrated.is_empty() {
            let summary = match self.replaced {
                // Still counting (a branch that is not the upstream), or the count failed.
                None => format!("Your branch replaces {target}."),
                Some(0) => {
                    format!("Your branch replaces {target}. Nothing there is missing here.")
                }
                Some(replaced) if self.check == Check::Integrated => format!(
                    "This replaces {} on {remote} that your branch had before you rewrote it.",
                    commits(replaced)
                ),
                Some(replaced) => format!(
                    "This replaces {} on {remote} that are not on your branch.",
                    commits(replaced)
                ),
            };
            let mut body = vec![text(summary)];
            body.extend(
                self.subjects
                    .as_deref()
                    .map(|subjects| commit_list(theme, subjects)),
            );
            body.push(text(format!(
                "If someone pushed to {remote} after your last fetch, git refuses the push and \
                 nothing is replaced."
            )));
            let confirm = Button::new("force-push-confirm", "Force push")
                .danger()
                .on_click(cx.listener(|this, _, window, cx| this.force_push(window, cx)))
                .into_any_element();
            let title = if self.plan.destination == *branch {
                format!("Force push {branch} to {remote}?")
            } else {
                format!("Force push {branch} to {target}?")
            };
            return (title, body, vec![cancel, confirm]);
        }

        let named: Vec<SharedString> = unintegrated.iter().map(describe).collect();
        let count = commits(unintegrated.len());
        if self.replacing {
            let body = vec![
                text(format!(
                    "These {count} will be deleted from {target}. They were never on your \
                     branch, and Undo cannot put them back on {remote}:"
                )),
                commit_list(theme, &named),
                text(
                    "Your copy stays until the next fetch; the notice after the push lists \
                     their ids."
                        .to_owned(),
                ),
            ];
            let confirm = Button::new("force-push-replace", format!("Replace {count}"))
                .danger()
                .on_click(cx.listener(|this, _, window, cx| this.force_push(window, cx)))
                .into_any_element();
            return (
                format!("Replace {count} on {remote}?"),
                body,
                vec![cancel, confirm],
            );
        }
        let body = vec![
            text(format!(
                "{target} has {count} that were never on your branch. A force push would \
                 delete them:"
            )),
            commit_list(theme, &named),
            text(if self.plan.pulled {
                "Pull to bring them into your branch, then push again.".to_owned()
            } else {
                format!(
                    "Merge {} to bring them into your branch, then push again.",
                    self.plan.tracking()
                )
            }),
        ];
        let replace = Button::new("force-push-replace-anyway", "Replace anyway…")
            .ghost()
            .on_click(cx.listener(|this, _, _, cx| this.replace_anyway(cx)))
            .into_any_element();
        let (id, label) = if self.plan.pulled {
            ("force-push-pull", "Pull")
        } else {
            ("force-push-merge", "Merge…")
        };
        let integrate = Button::new(id, label)
            .primary()
            .on_click(cx.listener(|this, _, window, cx| this.integrate(window, cx)))
            .into_any_element();
        (
            "The remote has commits you haven't integrated".to_owned(),
            body,
            vec![cancel, replace, integrate],
        )
    }
}

/// The subjects of the `count` commits at the top of a walk from the remote branch, when they
/// form one chain of single-parent commits. Such a chain holds exactly the commits the local
/// branch lacks: any commit in it the local branch had would bring all older ones along, and
/// fewer than `count` would be missing. With a merge among them the walk order says nothing,
/// so `None`.
pub(crate) fn replaced_subjects(walk: &[CommitSummary], count: usize) -> Option<Vec<SharedString>> {
    let top = walk.get(..count)?;
    let chained = top
        .iter()
        .zip(top.iter().skip(1))
        .all(|(newer, older)| newer.parents == [older.oid])
        && top.iter().all(|commit| commit.parents.len() == 1);
    chained.then(|| {
        top.iter()
            .map(|commit| SharedString::from(commit.summary.to_str_lossy().into_owned()))
            .collect()
    })
}

/// "Fix the parser (Ada)": a commit as the dialog names it.
fn describe(commit: &UnintegratedCommit) -> SharedString {
    format!(
        "{} ({})",
        commit.summary.to_str_lossy(),
        commit.author.to_str_lossy()
    )
    .into()
}

/// The toast detail after replacing commits: one `<short id> <subject>` line each.
pub(crate) fn replaced_detail(commits: &[UnintegratedCommit]) -> String {
    commits
        .iter()
        .map(|commit| format!("{} {}", commit.oid.short(7), commit.summary.to_str_lossy()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// "1 commit", "3 commits".
pub(crate) fn commits(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

/// A line of body text.
fn paragraph(theme: &Theme, line: String) -> AnyElement {
    div()
        .type_style(theme.typography.md())
        .text_color(theme.colors.text_secondary)
        .child(line)
        .into_any_element()
}

/// Up to [`LISTED`] commit lines, then "and N more".
fn commit_list(theme: &Theme, lines: &[SharedString]) -> AnyElement {
    let more = lines.len().saturating_sub(LISTED);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .children(lines.iter().take(LISTED).map(|line| {
            div()
                .truncate()
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_primary)
                .child(line.clone())
        }))
        .when(more > 0, |list| {
            list.child(
                div()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child(format!("and {more} more")),
            )
        })
        .into_any_element()
}

impl Focusable for ForcePushDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ForcePushDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let (title, body, footer) = self.step(cx.theme(), cx);
        let dialog = Dialog::new("force-push", title)
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(close_dialog)
            .child(
                // The focus handle lives on the body, so Enter and Esc reach the dialog.
                div()
                    .id("force-push-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(body),
            );
        footer.into_iter().fold(dialog, Dialog::footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::Signature;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    fn commit(n: u8, parents: &[u8]) -> CommitSummary {
        CommitSummary {
            oid: oid(n),
            parents: parents.iter().map(|p| oid(*p)).collect(),
            summary: format!("commit {n}").into(),
            author: Signature {
                name: "A".into(),
                email: "a@example.com".into(),
                time: 0,
                offset_seconds: 0,
            },
            refs: Vec::new(),
        }
    }

    #[test]
    fn a_single_parent_chain_is_listed_exactly() {
        let walk = [commit(3, &[2]), commit(2, &[1]), commit(1, &[0])];
        let subjects = replaced_subjects(&walk, 2).unwrap();
        assert_eq!(subjects, ["commit 3", "commit 2"]);
    }

    #[test]
    fn merges_or_a_short_walk_list_nothing() {
        let merge = [commit(3, &[2, 9]), commit(2, &[1])];
        assert_eq!(replaced_subjects(&merge, 2), None);
        let jump = [commit(3, &[2]), commit(5, &[4])];
        assert_eq!(replaced_subjects(&jump, 2), None, "not one chain");
        assert_eq!(replaced_subjects(&[commit(3, &[2])], 2), None);
        assert_eq!(replaced_subjects(&[], 0), Some(Vec::new()));
    }
}
