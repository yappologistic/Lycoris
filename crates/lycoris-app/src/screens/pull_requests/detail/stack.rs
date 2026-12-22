//! A stacked pull request in its detail: "Stack 2 of 3" in the header with a step to the
//! layer below and above ([`PullRequestDetail::render_stack_step`]), and the [`StackMap`]
//! over the merge box.
//!
//! The map lists the stack as it stands, the top layer first and the branch it lands on last,
//! each layer with its state; a click opens a layer. "Dissolve stack…" takes it apart after a
//! confirmation. When a branch of the stack lacks commits of what it targets, a line says how to
//! rebase the stack in the open clone: its button fetches, then opens the rebase dialog. For a
//! pull request in no stack that is based on the branch of another open one, the map is one
//! line that offers to link the two.
//!
//! Everything draws from the detail's cached value and the open pull requests already listed
//! for the branch switcher. GitHub is asked before a button is used in one case only: that list
//! does not know the base of a pull request that could join a stack, and the base is not the
//! repository's default branch. Then its pull request is read, once per page and base, and
//! again on F5. A pull request that is in no stack and could not join one draws nothing.

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{FetchOutcome, FetchRequest, FetchTarget, RefUpdateKind, RemoteRepo};
use lycoris_github::{PullDetail, PullStack, PullState, RepoRef, StackLayer};
use lycoris_state::{
    Blocker, NewNotice, PullChange, RefreshScope, RepositoryModel, StackLink, link_to_stack,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::{ItemState, StateIcon};
use lycoris_ui::{Button, ButtonSize, Icon, IconButton, StyledExt as _};

use super::PullRequestDetail;
use super::merge::tone_color;
use crate::git_jobs;
use crate::operations::dialog::ConfirmDialog;
use crate::pull_requests::context::clone_of;
use crate::pull_requests::stack::{
    ask_pull_of_branch, can_join, link_client, pull_of_branch, taken_words,
};
use crate::pull_requests::{LinkToStack, OpenPullRequest, Unstack};
use crate::screens::branches::RebaseDialog;
use crate::sync::controller::network_access;

/// What dissolving a stack does, in its confirmation.
const UNSTACK_BODY: &str = "The pull requests stay open, each on its own, with the branches \
     they have now. Ones already merged or queued to merge stay in the stack.";

/// Said when GitHub has no stacks for the repository.
const NO_STACKS: &str = "Stacked pull requests aren't available for this repository.";

/// The layer next to `stack`'s current one: above it when `up`, else below.
pub(super) fn neighbour(stack: &PullStack, up: bool) -> Option<&StackLayer> {
    if up {
        stack.above().next()
    } else {
        stack.below().next_back()
    }
}

/// The glyph of a layer's state.
fn layer_state(layer: &StackLayer) -> ItemState {
    match layer.state {
        PullState::Open if layer.draft => ItemState::PullDraft,
        PullState::Open => ItemState::PullOpen,
        PullState::Merged => ItemState::PullMerged,
        PullState::Closed => ItemState::PullClosed,
    }
}

/// The lowest open layer whose branch must be rebased before the stack can land, and whether
/// that is because it conflicts with what it targets.
fn stale(stack: &PullStack) -> Option<(&StackLayer, bool)> {
    stack
        .layers
        .iter()
        .filter(|layer| layer.state == PullState::Open && !layer.queued)
        .find_map(|layer| match Blocker::of(layer)? {
            Blocker::OutOfDate => Some((layer, false)),
            Blocker::Conflicts => Some((layer, true)),
            _ => None,
        })
}

/// Whether `branch` is the one checked out in `model`'s repository.
fn checked_out(model: &Entity<RepositoryModel>, branch: &str, cx: &App) -> bool {
    model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| snapshot.head.branch_name())
        .is_some_and(|name| name == branch)
}

/// Whether git left the remote-tracking branch `name` (`origin/main`) where it was because it
/// would not have been a fast-forward. Another ref refused, a tag for one, says nothing.
fn refused(fetched: &FetchOutcome, name: &str) -> bool {
    fetched.updates.iter().any(|update| {
        update.kind == RefUpdateKind::Rejected
            && update.local_ref == format!("refs/remotes/{name}").as_str()
    })
}

/// The stack of the pull request shown, over its merge box.
pub(super) struct StackMap {
    repo: RemoteRepo,
    number: u64,
    stack: Option<PullStack>,
    /// Whether the viewer may change the stack (write access).
    writes: bool,
    /// The open pull request below that this one could be linked to: its number.
    joins: Option<u64>,
    /// The base GitHub was asked about, with the number of its open pull request once known.
    asked: Option<(String, Option<u64>)>,
    asking: Option<Task<()>>,
    /// The link on its way to GitHub.
    linking: Option<Task<()>>,
    /// Why the last link did not happen.
    message: Option<SharedString>,
    /// The fetch before the rebase dialog opens.
    fetching: Option<Task<()>>,
    /// Whether the conversation, which holds the map, is on screen.
    shown: bool,
}

/// What the map asks of the detail.
#[derive(Debug, Clone, Copy)]
pub(super) enum StackEvent {
    /// GitHub said which pull request the base belongs to: hand the value over again.
    Answered,
    /// The link is on its way to GitHub.
    Linking,
    /// It ended. `changed` when the pull request may be on a stack now, also after an error
    /// (a request that timed out may have been carried out): read it again.
    Linked { changed: bool },
    /// "Dissolve stack…" was pressed.
    Dissolve,
}

impl gpui::EventEmitter<StackEvent> for StackMap {}

impl std::fmt::Debug for StackMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StackMap")
            .field("number", &self.number)
            .field("joins", &self.joins)
            .finish_non_exhaustive()
    }
}

impl StackMap {
    /// The map of pull request `number` of `repo`, empty until [`StackMap::set_pull`].
    pub(super) fn new(repo: RemoteRepo, number: u64) -> StackMap {
        StackMap {
            repo,
            number,
            stack: None,
            writes: false,
            joins: None,
            asked: None,
            asking: None,
            linking: None,
            message: None,
            fetching: None,
            shown: false,
        }
    }

    /// Takes the detail's value.
    pub(super) fn set_pull(&mut self, pull: &PullDetail, cx: &mut Context<'_, Self>) {
        self.stack.clone_from(&pull.stack);
        self.writes = pull.merge.viewer.merge;
        self.joins = None;
        if can_join(pull) {
            let listed = self.listed_below(pull, cx);
            if listed.is_none() && !self.has_asked(&pull.base) {
                self.ask_below(pull, cx);
            }
            self.joins = listed
                .or_else(|| {
                    let (asked, below) = self.asked.as_ref()?;
                    below.filter(|_| *asked == pull.base)
                })
                .filter(|below| *below != pull.number);
        }
        if self.joins.is_none() {
            self.message = None;
        }
        cx.notify();
    }

    /// The number of the pull request `pull`'s base belongs to, when the list of open ones
    /// knows it.
    fn listed_below(&self, pull: &PullDetail, cx: &App) -> Option<u64> {
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        pull_of_branch(&self.repo.host, &repo, &pull.base, cx).map(|below| below.number)
    }

    /// Whether GitHub was asked about `base`.
    fn has_asked(&self, base: &str) -> bool {
        self.asked.as_ref().is_some_and(|(asked, _)| asked == base)
    }

    /// F5: what GitHub said about the base may have changed (its pull request was closed), or
    /// the question failed. The offer stays as it is until the answer.
    pub(super) fn refresh(&mut self, pull: &PullDetail, cx: &mut Context<'_, Self>) {
        if can_join(pull) && self.listed_below(pull, cx).is_none() {
            self.ask_below(pull, cx);
        }
    }

    /// Asks GitHub for the pull request `pull`'s base belongs to, never for the default
    /// branch, or while that is not known. A failure is not repeated before F5: the offer then
    /// waits for the list of open pull requests.
    fn ask_below(&mut self, pull: &PullDetail, cx: &mut Context<'_, Self>) {
        let ordinary = pull
            .default_branch
            .as_ref()
            .is_none_or(|default| *default == pull.base);
        if ordinary {
            return;
        }
        let Some((client, repo)) = link_client(&self.repo, cx) else {
            return;
        };
        let base = pull.base.clone();
        if !self.has_asked(&base) {
            self.asked = Some((base.clone(), None));
        }
        // A question about an earlier base ends here.
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = ask_pull_of_branch(&client, &repo, &base).await;
            this.update(cx, |this, cx| {
                this.asking = None;
                match answer {
                    Ok(below) => {
                        this.asked = Some((base, below.map(|below| below.number)));
                        cx.emit(StackEvent::Answered);
                    }
                    Err(error) => {
                        tracing::debug!(%error, "reading the base's pull request failed");
                    }
                }
            })
            .ok();
        }));
    }

    /// Whether the conversation is on screen: a dialog opened from here never lands on
    /// another page.
    pub(super) fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    /// Whether the stack can be dissolved: it has a pull request that has not landed, and the
    /// viewer may write to the repository.
    pub(super) fn can_unstack(&self) -> bool {
        self.writes
            && self.stack.as_ref().is_some_and(|stack| {
                stack
                    .layers
                    .iter()
                    .any(|layer| layer.state != PullState::Merged && !layer.queued)
            })
    }

    /// The pull request below that this one can be linked to.
    pub(super) fn joins(&self) -> Option<u64> {
        self.joins.filter(|_| self.linking.is_none())
    }

    /// Puts the pull request on the stack of the one below. A failure is said here and leaves
    /// the button, which starts from where it stopped.
    pub(super) fn link(&mut self, cx: &mut Context<'_, Self>) {
        let Some(below) = self.joins() else {
            return;
        };
        let Some((client, repo)) = link_client(&self.repo, cx) else {
            self.message =
                Some(format!("Sign in to {} to stack this pull request.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.message = None;
        let number = self.number;
        self.linking = Some(cx.spawn(async move |this, cx| {
            let link = link_to_stack(&client, &repo, below, number).await;
            this.update(cx, |this, cx| {
                this.linking = None;
                let changed = matches!(link, Ok(StackLink::Linked(_)) | Err(_));
                cx.emit(StackEvent::Linked { changed });
                match link {
                    Ok(StackLink::Linked(_)) => {}
                    Ok(StackLink::Taken { top }) => {
                        this.message = Some(taken_words(below, top).into());
                    }
                    Ok(StackLink::Unavailable) => {
                        this.joins = None;
                        this.message = Some(NO_STACKS.into());
                    }
                    Err(error) => this.message = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.emit(StackEvent::Linking);
        cx.notify();
    }

    /// One layer: its state's glyph, title and number, and what it is or lacks.
    fn render_layer(&self, layer: &StackLayer, current: bool, cx: &App) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let (words, color) = match (layer.state, Blocker::of(layer)) {
            (PullState::Merged, _) => ("Merged", colors.text_tertiary),
            (PullState::Open, _) if layer.queued => ("In the merge queue", colors.warning),
            (_, Some(blocker)) => (blocker.label(), tone_color(blocker.tone(), &colors)),
            (_, None) => ("Ready", colors.success),
        };
        let (number, repo) = (layer.number, self.repo.clone());
        div()
            .id(("pull-stack-layer", number))
            .debug_selector(move || format!("pull-stack-layer-{number}"))
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(metrics::RADIUS_MD)
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .when(current, |row| {
                row.bg(colors.control_selected)
                    .text_color(colors.text_primary)
            })
            .when(!current, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(colors.field_hover))
                    .on_click(move |_, window, cx| {
                        let open = OpenPullRequest {
                            repo: repo.clone(),
                            number,
                        };
                        window.dispatch_action(Box::new(open), cx);
                    })
            })
            .child(StateIcon::new(layer_state(layer)).size(metrics::ICON_SM))
            .child(div().min_w_0().truncate().child(layer.title.clone()))
            .child(
                div()
                    .flex_none()
                    .text_color(colors.text_tertiary)
                    .child(format!("#{number}")),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(move || format!("pull-stack-state-{number}"))
                    .flex_none()
                    .text_color(color)
                    .child(words),
            )
            .into_any_element()
    }

    fn render_stack(&self, stack: &PullStack, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let missing = usize::try_from(stack.size)
            .unwrap_or(usize::MAX)
            .saturating_sub(stack.layers.len());
        div()
            .debug_selector(|| "pull-stack-map".into())
            .flex()
            .flex_col()
            .gap_0p5()
            .mt_4()
            .p_2()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .pb_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(format!("Stack of {}", stack.size)),
                    )
                    .when(self.can_unstack(), |header| {
                        header.child(
                            Button::new("pull-stack-dissolve", "Dissolve stack…")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(StackEvent::Dissolve))),
                        )
                    }),
            )
            .children(
                stack
                    .layers
                    .iter()
                    .rev()
                    .map(|layer| self.render_layer(layer, layer.number == self.number, cx)),
            )
            .child(
                div()
                    .debug_selector(|| "pull-stack-base".into())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(metrics::ICON_SM)
                            .color(colors.icon_default),
                    )
                    .child(div().min_w_0().truncate().child(stack.base.clone())),
            )
            .children(self.render_stale(stack, cx))
            .when(missing > 0, |map| {
                map.child(
                    div()
                        .debug_selector(|| "pull-stack-missing".into())
                        .px_2()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(if missing == 1 {
                            "1 pull request of this stack can't be shown here.".to_owned()
                        } else {
                            format!("{missing} pull requests of this stack can't be shown here.")
                        }),
                )
            })
            .into_any_element()
    }

    /// Fetches the remote of the open clone, then opens the rebase dialog on `base` there:
    /// GitHub compares with a commit the clone may not have yet. A failed or cancelled fetch
    /// is reported by the queue and opens nothing; one that git kept from moving the branch
    /// ([`refused`]) is said in a notice. Nothing opens either once the user went to another page or
    /// repository, or checked out another branch than `top`.
    fn fetch_and_rebase(&mut self, base: String, top: String, cx: &mut Context<'_, Self>) {
        if self.fetching.is_some() {
            return;
        }
        let Some((model, github)) = clone_of(&self.repo, cx) else {
            return;
        };
        let remote = github.remote;
        let (access, runtime) = network_access(cx);
        let request = FetchRequest {
            target: FetchTarget::Remote(remote.clone()),
            prune: true,
        };
        let job = git_jobs::network_job(
            format!("Fetching {remote}"),
            access,
            runtime,
            move |job, net| {
                let progress = |progress| job.report(progress);
                job.repository()
                    .fetch(&request, net, progress, job.interrupt())
            },
        )
        .refreshes(RefreshScope::REFS)
        .beside_writes();
        let fetched = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.fetching = Some(cx.spawn(async move |this, cx| {
            let fetched = fetched.await;
            this.update(cx, |this, cx| {
                this.fetching = None;
                cx.notify();
                let still_here = this.shown
                    && clone_of(&this.repo, cx).is_some_and(|(active, _)| active == model)
                    && checked_out(&model, &top, cx);
                let (Ok(fetched), true) = (fetched, still_here) else {
                    return;
                };
                let onto = format!("{remote}/{base}");
                if refused(&fetched.value, &onto) {
                    let notice = NewNotice::warning(format!("{onto} was not updated")).detail(
                        "Git refused to move it to GitHub's latest commit: this repository's \
                         fetch settings allow no rewritten branch.",
                    );
                    let repo = model.read(cx).id;
                    crate::notices::post(notice.scope(repo), cx);
                } else {
                    RebaseDialog::open(model, Some(onto), cx);
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// What to do in the open clone when a branch of the stack lacks commits of what it
    /// targets: from the top layer's branch, the rebase dialog moves every branch of the stack
    /// with it. Below the top it would leave the branches above behind, so the top is named
    /// instead. Nothing is pushed from here.
    fn render_stale(&self, stack: &PullStack, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let (layer, conflicts) = stale(stack)?;
        let (model, github) = clone_of(&self.repo, cx)?;
        let top = stack
            .layers
            .iter()
            .rfind(|layer| layer.state == PullState::Open)?;
        let on_top = checked_out(&model, &top.head, cx);
        let what = if conflicts {
            format!("#{} conflicts with {}.", layer.number, layer.base)
        } else {
            format!("#{} lacks commits of {}.", layer.number, layer.base)
        };
        let next = if on_top {
            "Rebase the stack from here, then push each branch.".to_owned()
        } else {
            format!("To rebase the stack, check out #{} at its top.", top.number)
        };
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let onto = format!("{}/{}", github.remote, layer.base);
        let (base, top) = (layer.base.clone(), top.head.clone());
        Some(
            div()
                .debug_selector(|| "pull-stack-stale".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_2()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(div().flex_1().min_w_0().child(format!("{what} {next}")))
                .when(on_top, |line| {
                    line.child(
                        Button::new("pull-stack-rebase", format!("Rebase onto {onto}…"))
                            .size(ButtonSize::Sm)
                            .loading(self.fetching.is_some())
                            .disabled(self.fetching.is_some())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.fetch_and_rebase(base.clone(), top.clone(), cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_offer(&self, below: u64, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        div()
            .debug_selector(|| "pull-stack-offer".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .mt_4()
            .px_4()
            .py_3()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .child(div().flex_1().min_w_0().child(format!(
                "Based on the branch of #{below}, which is still open."
            )))
            .child(
                Button::new("pull-stack-link", format!("Stack on #{below}"))
                    .size(ButtonSize::Sm)
                    .loading(self.linking.is_some())
                    .disabled(self.linking.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.link(cx))),
            )
            .into_any_element()
    }
}

impl Render for StackMap {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let body = match (&self.stack, self.joins) {
            (Some(stack), _) => Some(self.render_stack(stack, cx)),
            (None, Some(below)) => Some(self.render_offer(below, cx)),
            (None, None) => None,
        };
        div()
            .flex()
            .flex_col()
            .children(body)
            .children(self.message.clone().map(|message| {
                div()
                    .debug_selector(|| "pull-stack-message".into())
                    .pt_2()
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(message)
            }))
    }
}

impl PullRequestDetail {
    /// The stack of the pull request shown.
    fn stack<'a>(&'a self, cx: &'a App) -> Option<&'a PullStack> {
        self.conversation(cx)?.pull.stack.as_ref()
    }

    /// Whether there is a layer above (`up`) or below the one shown.
    pub(super) fn has_neighbour(&self, up: bool, cx: &App) -> bool {
        self.stack(cx)
            .is_some_and(|stack| neighbour(stack, up).is_some())
    }

    /// Opens the layer above (`up`) or below the one shown.
    pub(super) fn open_neighbour(&self, up: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let number = self
            .stack(cx)
            .and_then(|stack| neighbour(stack, up))
            .map(|layer| layer.number);
        if let Some(number) = number {
            let open = OpenPullRequest {
                repo: self.repo.clone(),
                number,
            };
            window.dispatch_action(Box::new(open), cx);
        }
    }

    /// Asks, then takes the stack apart.
    pub(super) fn confirm_unstack(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(stack) = self.stack(cx).map(|stack| stack.number) else {
            return;
        };
        let entity = cx.entity().downgrade();
        ConfirmDialog::open(
            "Dissolve this stack?".to_owned(),
            UNSTACK_BODY,
            "Dissolve stack",
            move |_, cx| {
                // Gone with the detail: nothing to do.
                entity
                    .update(cx, |this, cx| this.send(PullChange::Unstack { stack }, cx))
                    .ok();
            },
            window,
            cx,
        );
    }

    /// "Stack 2 of 3" and the steps down and up, for the header's byline.
    pub(super) fn render_stack_step(stack: &PullStack, cx: &mut Context<'_, Self>) -> AnyElement {
        let step = |id, icon, words: &'static str, keys: &'static str, up| {
            let next = neighbour(stack, up).map(|layer| layer.number);
            IconButton::new(id, icon)
                .tooltip(
                    next.map_or_else(|| words.to_owned(), |number| format!("{words}: #{number}")),
                    Some(keys.into()),
                )
                .disabled(next.is_none())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_neighbour(up, window, cx)),
                )
        };
        let down = step(
            "pull-stack-down",
            IconName::ArrowDown,
            "Down the stack",
            "Alt+Shift+Down",
            false,
        );
        let up = step(
            "pull-stack-up",
            IconName::ArrowUp,
            "Up the stack",
            "Alt+Shift+Up",
            true,
        );
        div()
            .debug_selector(|| "pull-stack-step".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .child(
                div()
                    .pr_1()
                    .child(format!("Stack {} of {}", stack.position, stack.size)),
            )
            .child(down)
            .child(up)
            .into_any_element()
    }

    /// The stack actions the detail handles now, on `detail`: a step only where there is a
    /// layer, dissolving and linking only where the map offers them.
    pub(super) fn stack_actions(
        &self,
        detail: gpui::Stateful<gpui::Div>,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use crate::pull_requests::{StackDown, StackUp};

        let map = self.stack_map.read(cx);
        let (dissolves, links) = (map.can_unstack(), map.joins().is_some());
        detail
            .when(self.has_neighbour(true, cx), |detail| {
                detail.on_action(cx.listener(|this, _: &StackUp, window, cx| {
                    this.open_neighbour(true, window, cx);
                }))
            })
            .when(self.has_neighbour(false, cx), |detail| {
                detail.on_action(cx.listener(|this, _: &StackDown, window, cx| {
                    this.open_neighbour(false, window, cx);
                }))
            })
            .when(dissolves, |detail| {
                detail.on_action(cx.listener(|this, _: &Unstack, window, cx| {
                    this.confirm_unstack(window, cx);
                }))
            })
            .when(links, |detail| {
                detail.on_action(cx.listener(|this, _: &LinkToStack, _, cx| {
                    this.stack_map.update(cx, StackMap::link);
                }))
            })
    }
}
