//! The create dialog's half of stacked pull requests: a base that is the branch of another
//! open pull request makes the new one a layer on top of it, and a branch that contains the
//! commits of one is offered that base.
//!
//! What is open comes from the list kept for the branch switcher. When that list does not
//! know the chosen base and it is not the default branch, GitHub is asked once for its pull
//! request, and creating waits for the answer. The link itself is made after the pull request
//! exists ([`lycoris_state::link_to_stack`]); when it fails, the notice says so and the pull
//! request's own page offers it again.

use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Task, div,
};
use lycoris_github::{ApiError, Client, PullSummary, RepoRef};
use lycoris_state::{StackLink, link_to_stack};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, ButtonSize, StyledExt as _, Toggle};

use super::{CreatePullRequestDialog, client};
use crate::pull_requests::stack::{
    ask_pull_of_branch, is_open_from, listed_pulls, pull_of_branch, taken_words,
};

/// What the dialog knows about stacking the pull request.
#[derive(Default)]
pub(super) struct Stacking {
    /// The user wants the pull request on its own although its base has one.
    alone: bool,
    /// The base GitHub was asked about, with its open pull request.
    asked: Option<(RepoRef, String, Option<PullSummary>)>,
    /// The question on its way: about the base picked last.
    asking: Option<Asking>,
}

/// A question to GitHub: the repository and base it is about, and the number of the pull
/// request found (`None` for none, and for a failure).
type Asking = (RepoRef, String, Shared<Task<Option<u64>>>);

impl Stacking {
    /// What GitHub said about `base` of `repo`: its open pull request or none; `None` when it
    /// was not asked. A fork and its parent can both have a branch of that name.
    fn answer(&self, repo: &RepoRef, base: &str) -> Option<&Option<PullSummary>> {
        self.asked
            .as_ref()
            .filter(|(asked_repo, asked, _)| asked_repo == repo && asked == base)
            .map(|(_, _, pull)| pull)
    }

    /// The question about `base` of `repo`, while GitHub has not answered it.
    fn pending(&self, repo: &RepoRef, base: &str) -> Option<Shared<Task<Option<u64>>>> {
        self.asking
            .as_ref()
            .filter(|(asked_repo, asked, _)| asked_repo == repo && asked == base)
            .map(|(_, _, answered)| answered.clone())
    }
}

impl CreatePullRequestDialog {
    /// The open pull request whose branch is the chosen base: what the new one goes on top
    /// of. `None` for a head in another repository, which GitHub cannot stack.
    pub fn below(&self, cx: &App) -> Option<PullSummary> {
        if self.head_is_elsewhere() {
            return None;
        }
        let base = self.base_branch.as_ref()?;
        let repo = &self.target_repo().repo;
        pull_of_branch(&self.github.host, repo, base, cx)
            .or_else(|| self.stacking.answer(repo, base)?.clone())
    }

    /// The pull request the new one will be stacked on, unless the user turned that off.
    pub fn stacks_on(&self, cx: &App) -> Option<PullSummary> {
        self.below(cx).filter(|_| !self.stacking.alone)
    }

    /// Stacks the pull request on the one below, or leaves it on its own.
    pub fn set_stacked(&mut self, stacked: bool, cx: &mut Context<'_, Self>) {
        self.stacking.alone = !stacked;
        cx.notify();
    }

    /// The open pull request whose commits the comparison contains, the nearest to the head:
    /// the branch was started from it, so its branch is the better base.
    pub fn builds_on(&self, cx: &App) -> Option<PullSummary> {
        if self.head_is_elsewhere() {
            return None;
        }
        let repo = &self.target_repo().repo;
        let pulls = listed_pulls(&self.github.host, repo, cx)?;
        self.comparison(cx)?.commits.iter().find_map(|commit| {
            let oid = commit.oid.to_string();
            pulls
                .iter()
                .find(|pull| {
                    pull.head.sha == oid
                        && pull.head.branch != self.head.local
                        && Some(&pull.head.branch) != self.base_branch.as_ref()
                        && is_open_from(pull, repo, &pull.head.branch)
                })
                .cloned()
        })
    }

    /// Asks GitHub for the pull request of the chosen base, when it is not the default branch
    /// and the list of open ones does not know it.
    pub(super) fn look_below(&mut self, cx: &mut Context<'_, Self>) {
        let target = self.target_repo();
        let Some(base) = self.base_branch.clone() else {
            return;
        };
        if target.default_branch.as_ref() == Some(&base)
            || self.head_is_elsewhere()
            || self.below(cx).is_some()
            || self.stacking.answer(&target.repo, &base).is_some()
            || self.stacking.pending(&target.repo, &base).is_some()
        {
            return;
        }
        let repo = target.repo.clone();
        let Some(client) = client(&self.github, cx) else {
            return;
        };
        let about = (repo.clone(), base.clone());
        let answered = cx.spawn(async move |this, cx| {
            let answer = ask_pull_of_branch(&client, &repo, &base).await;
            let below = answer.iter().flatten().map(|pull| pull.number).next();
            this.update(cx, |this, cx| {
                // Another base was picked while a pull request being created waited for this.
                if this.stacking.pending(&repo, &base).is_none() {
                    return;
                }
                this.stacking.asking = None;
                match answer {
                    Ok(pull) => this.stacking.asked = Some((repo, base, pull)),
                    // It leaves the pull request on its own; its page offers the stack later.
                    Err(error) => {
                        tracing::debug!(%error, "reading the base's pull request failed");
                    }
                }
                cx.notify();
            })
            .ok();
            below
        });
        // Another base's question ends here, unless a pull request being created waits for it.
        self.stacking.asking = Some((about.0, about.1, answered.shared()));
    }

    /// The number of the pull request the one sent now goes on top of, once GitHub has said
    /// whether its base has one. `None` when it is to be on its own, and when that could not
    /// be found out.
    pub(super) fn settle_below(&self, cx: &mut Context<'_, Self>) -> Task<Option<u64>> {
        let known = self.below(cx).map(|below| below.number);
        let repo = self.target_repo().repo.clone();
        let base = self.base_branch.clone().unwrap_or_default();
        let answered = self.stacking.pending(&repo, &base);
        cx.spawn(async move |this, cx| {
            let below = match (known, answered) {
                (Some(below), _) => below,
                (None, Some(answered)) => answered.await?,
                (None, None) => return None,
            };
            // Read last: the toggle can be used until the pull request is created, and shows
            // only once GitHub has answered.
            let alone = this.read_with(cx, |this, _| this.stacking.alone).ok()?;
            (!alone).then_some(below)
        })
    }

    /// "Stack on #12" while the base has an open pull request, or the offer to use the branch
    /// of the one this branch was started from.
    pub(super) fn render_stacking(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        if let Some(below) = self.below(cx) {
            return Some(
                div()
                    .debug_selector(|| "pr-stacked".into())
                    .child(
                        Toggle::new("pr-stacked", !self.stacking.alone)
                            .label(format!("Stack on #{}: {}", below.number, below.title))
                            .on_change({
                                let view = cx.entity().downgrade();
                                move |on, _, cx| {
                                    view.update(cx, |this, cx| this.set_stacked(on, cx)).ok();
                                }
                            }),
                    )
                    .into_any_element(),
            );
        }
        let below = self.builds_on(cx)?;
        let branch = below.head.branch.clone();
        Some(
            div()
                .debug_selector(|| "pr-builds-on".into())
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(format!(
                            "This branch contains the commits of #{}: {}",
                            below.number, below.title
                        )),
                )
                .child(
                    Button::new("pr-stack-on", format!("Stack on #{}", below.number))
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.stacking.alone = false;
                            this.select_base_branch(branch.clone(), window, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}

/// Puts pull request `number` on top of `below`. `Err` says why it stayed on its own; a
/// repository without stacks is not a failure, the pull request is simply an ordinary one.
pub(super) async fn link(
    client: &Client,
    repo: &RepoRef,
    below: u64,
    number: u64,
) -> Result<(), ApiError> {
    match link_to_stack(client, repo, below, number).await? {
        StackLink::Linked(_) | StackLink::Unavailable => Ok(()),
        StackLink::Taken { top } => Err(ApiError::Validation {
            messages: vec![taken_words(below, top)],
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What GitHub said about a branch of the fork says nothing about its parent's.
    #[test]
    fn an_answer_counts_only_for_the_repository_it_is_about() {
        let (fork, parent) = (
            RepoRef::new("ada", "widgets"),
            RepoRef::new("octo", "widgets"),
        );
        let stacking = Stacking {
            asked: Some((fork.clone(), "dev".to_owned(), None)),
            ..Stacking::default()
        };
        assert!(stacking.answer(&fork, "dev").is_some());
        assert!(stacking.answer(&fork, "main").is_none());
        assert!(stacking.answer(&parent, "dev").is_none());
    }
}
