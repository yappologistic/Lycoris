//! The commit page's extras: what a commit belongs to beyond its own text. Each one
//! is asked for only when the user rests on the commit or asks, so arrowing through History
//! costs no request and no git process.
//!
//! - **Pull request**: the number the summary names (`(#123)`, "Merge pull request #123
//!   from …") or the open pull request whose head the commit is, from memory. Otherwise
//!   GitHub's "pull requests associated with a commit", once per commit per run, asked only
//!   after the commit stayed shown for [`PULL_LOOKUP_REST`] ([`CommitPulls`]: one per app,
//!   the last 256 answers kept).
//! - **Checks**: folded at first. Unfolding makes a [`ChecksView`] for the commit (it polls
//!   only while something is pending); folding, or showing another commit, drops it.
//! - **Branches**: "Show branches and tags" reads which branches and tags contain the commit
//!   (`for-each-ref --contains`, first 50 of each kind), once, for the shown commit.
//! - **Copy link**: the commit's page on GitHub, beside "Copy SHA" in the metadata
//!   ([`commit_link`]).
//!
//! Pull requests and checks need an account for the GitHub remote; the branches row and the
//! link need only the remote (the link) or nothing (the branches).
//!
//! # Threading
//!
//! Everything here runs on the UI thread; the reads run where their models run them (the
//! background executor), and dropping [`PageExtras`]' tasks interrupts them.

use std::sync::Arc;
use std::time::Duration;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{CommitDetail, Containment, Oid, RemoteRepo};
use lycoris_state::{CommitPulls, CommitPullsForgotten, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, ButtonSize, HoverFill as _, Tooltip};

use super::DetailPane;
use crate::AppState;
use crate::checks::ChecksView;
use crate::pull_requests::OpenPullRequest;

/// How long a commit must stay shown before GitHub is asked for its pull requests.
pub(crate) const PULL_LOOKUP_REST: Duration = Duration::from_millis(500);

/// How many of the pull requests GitHub names for a commit the row shows.
const PULLS_SHOWN: usize = 3;

/// The app's one [`CommitPulls`].
struct CommitPullsGlobal(Entity<CommitPulls>);

impl Global for CommitPullsGlobal {}

/// The app's one [`CommitPulls`], made on first use from the app's session.
pub(crate) fn commit_pulls(cx: &mut App) -> Entity<CommitPulls> {
    if let Some(global) = cx.try_global::<CommitPullsGlobal>() {
        return global.0.clone();
    }
    let session = AppState::global(cx).session.clone();
    let pulls = cx.new(|cx| CommitPulls::new(session, cx));
    cx.set_global(CommitPullsGlobal(pulls.clone()));
    pulls
}

/// The commit's page on GitHub.
pub(crate) fn commit_link(repo: &RemoteRepo, oid: Oid) -> String {
    format!(
        "https://{}/{}/{}/commit/{oid}",
        repo.host, repo.owner, repo.name
    )
}

/// The pull request `detail`'s summary names, or the open one of `repo` whose head it is.
fn named_pull(detail: &CommitDetail, repo: &RemoteRepo, cx: &App) -> Option<u64> {
    if let Some(number) = super::super::log::summary_pull(&detail.summary) {
        return Some(u64::from(number));
    }
    let sync = AppState::global(cx).sync.read(cx);
    let (host, listed) = sync.open_pulls_repository()?;
    let same = host == repo.host
        && listed.owner.eq_ignore_ascii_case(&repo.owner)
        && listed.name.eq_ignore_ascii_case(&repo.name);
    if !same {
        return None;
    }
    let sha = detail.oid.to_string();
    sync.open_pulls()
        .pulls
        .iter()
        .find(|pull| pull.head.sha == sha)
        .map(|pull| pull.number)
}

/// The "Branches" row's state.
#[derive(Default)]
enum Contained {
    /// Not asked for: the button shows.
    #[default]
    Hidden,
    /// `for-each-ref --contains` runs; dropping the task interrupts it.
    Reading {
        _task: Task<()>,
    },
    Shown(Arc<Containment>),
    Failed(SharedString),
}

/// The extras of the commit a [`DetailPane`] shows. See the module docs.
#[derive(Default)]
pub(crate) struct PageExtras {
    /// The commit they are for.
    oid: Option<Oid>,
    /// Whether the commit stayed shown for [`PULL_LOOKUP_REST`].
    rested: bool,
    /// The [`PULL_LOOKUP_REST`] timer.
    rest: Option<Task<()>>,
    /// The app's [`CommitPulls`], once this pane asked it something.
    pulls: Option<Entity<CommitPulls>>,
    /// Draws again when an answer lands, and asks again when the answers were forgotten.
    pulls_watch: Option<[Subscription; 2]>,
    /// The commit's checks, while unfolded.
    checks: Option<Entity<ChecksView>>,
    contained: Contained,
}

impl PageExtras {
    /// Forgets the previous commit's extras (its reads are interrupted) for `oid`'s.
    pub(crate) fn reset(&mut self, oid: Option<Oid>) {
        self.oid = oid;
        self.rested = false;
        self.rest = None;
        self.checks = None;
        self.contained = Contained::Hidden;
    }

    /// What the "Branches" row reads once known (tests).
    pub(crate) fn branches_text(&self) -> Option<String> {
        match &self.contained {
            Contained::Shown(containment) => Some(containment_text(containment)),
            _ => None,
        }
    }
}

impl DetailPane {
    /// Starts the rest timer of the commit just shown; when it ends, the pull request lookup
    /// may run.
    pub(super) fn start_rest(&mut self, cx: &mut Context<'_, Self>) {
        let Some(oid) = self.page.oid else {
            return;
        };
        self.page.rest = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PULL_LOOKUP_REST).await;
            let _ = this.update(cx, |this, cx| {
                if this.page.oid == Some(oid) {
                    this.page.rested = true;
                    this.look_up_pulls(cx);
                }
            });
        }));
    }

    /// Asks GitHub for the shown commit's pull requests once it has rested and its details
    /// are read, unless the summary or an open pull request names one, or there is no
    /// account for its GitHub remote.
    pub(super) fn look_up_pulls(&mut self, cx: &mut Context<'_, Self>) {
        if !self.page.rested || self.between.is_some() {
            return;
        }
        let (Some(oid), Some(detail)) = (self.page.oid, self.detail().cloned()) else {
            return;
        };
        let Some(repo) = crate::screens::active_github_repository(cx) else {
            return;
        };
        if named_pull(&detail, &repo, cx).is_some() {
            return;
        }
        let pulls = self.page_pulls(cx);
        pulls.update(cx, |pulls, cx| pulls.load(&repo, oid, cx));
    }

    /// The app's [`CommitPulls`], watched by this pane from the first use.
    fn page_pulls(&mut self, cx: &mut Context<'_, Self>) -> Entity<CommitPulls> {
        if let Some(pulls) = &self.page.pulls {
            return pulls.clone();
        }
        let pulls = commit_pulls(cx);
        self.page.pulls_watch = Some([
            cx.observe(&pulls, |_, _, cx| cx.notify()),
            cx.subscribe(&pulls, |this, _, _: &CommitPullsForgotten, cx| {
                this.look_up_pulls(cx);
            }),
        ]);
        self.page.pulls = Some(pulls.clone());
        pulls
    }

    /// Unfolds the checks (a fresh [`ChecksView`]) or folds them away.
    fn toggle_checks(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.page.checks.take().is_none()
            && let (Some(oid), Some(repo)) =
                (self.page.oid, crate::screens::active_github_repository(cx))
        {
            let sha = oid.to_string();
            self.page.checks = Some(cx.new(|cx| ChecksView::for_commit(repo, sha, window, cx)));
        }
        cx.notify();
    }

    /// Reads which branches and tags contain the shown commit.
    fn show_containment(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(oid), Some(model)) = (self.page.oid, self.model.clone()) else {
            return;
        };
        let read = model.update(cx, |model: &mut RepositoryModel, cx| {
            model.contains(oid, cx)
        });
        let task = cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.page.oid != Some(oid) {
                    return;
                }
                this.page.contained = match read {
                    Ok(containment) => Contained::Shown(containment),
                    Err(error) => Contained::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        });
        self.page.contained = Contained::Reading { _task: task };
        cx.notify();
    }

    /// The extras' rows, the last of the metadata grid, for the shown commit `detail`; the
    /// unfolded checks follow them.
    pub(super) fn render_page_extras(
        &self,
        detail: &CommitDetail,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let repo = crate::screens::active_github_repository(cx);
        let row = |label: &'static str, value: AnyElement| {
            div()
                .flex()
                .items_center()
                .min_h(metrics::DETAIL_META_ROW_HEIGHT)
                .child(
                    div()
                        .flex_none()
                        .w(metrics::DETAIL_LABEL_WIDTH)
                        .text_color(colors.text_tertiary)
                        .child(label),
                )
                .child(div().flex().flex_1().min_w_0().items_center().child(value))
        };
        let muted = |id: &'static str, text: SharedString| {
            div()
                .debug_selector(move || id.into())
                .text_color(colors.text_tertiary)
                .child(text)
                .into_any_element()
        };
        let chip = |repo: &RemoteRepo, number: u64, title: Option<String>| {
            let action = OpenPullRequest {
                repo: repo.clone(),
                number,
            };
            div()
                .id(("commit-pull", usize::try_from(number).unwrap_or(usize::MAX)))
                .debug_selector(move || format!("commit-pull #{number}"))
                .px_1()
                .rounded(metrics::RADIUS_SM)
                .bg(colors.chip_fill)
                .text_color(colors.accent_text)
                .cursor_pointer()
                .hover_fill(colors.hover_panel)
                .when_some(title, |chip, title| {
                    chip.tooltip(Tooltip::builder(title, None))
                })
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(action.clone()), cx);
                })
                .child(format!("#{number}"))
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(repo) = &repo {
            let value = if let Some(number) = named_pull(detail, repo, cx) {
                chip(repo, number, None).into_any_element()
            } else {
                let known = self
                    .page
                    .pulls
                    .as_ref()
                    .and_then(|pulls| pulls.read(cx).known(repo, detail.oid));
                match known {
                    Some(pulls) if pulls.is_empty() => muted("commit-pull-none", "None".into()),
                    Some(pulls) => div()
                        .flex()
                        .gap_1()
                        .children(
                            pulls
                                .iter()
                                .take(PULLS_SHOWN)
                                .map(|pull| chip(repo, pull.number, Some(pull.title.clone()))),
                        )
                        .into_any_element(),
                    None => muted("commit-pull-pending", "\u{2026}".into()),
                }
            };
            rows.push(row("Pull request", value).into_any_element());
            let open = self.page.checks.is_some();
            rows.push(
                row(
                    "Checks",
                    Button::new(
                        "commit-checks-toggle",
                        if open { "Hide checks" } else { "Show checks" },
                    )
                    .ghost()
                    .flush()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_checks(window, cx)))
                    .into_any_element(),
                )
                .into_any_element(),
            );
        }
        let contained = match &self.page.contained {
            Contained::Hidden => Button::new("commit-contained-show", "Show branches and tags")
                .ghost()
                .flush()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.show_containment(cx)))
                .into_any_element(),
            Contained::Reading { .. } => {
                muted("commit-contained-reading", "Reading\u{2026}".into())
            }
            Contained::Failed(error) => muted("commit-contained-failed", error.clone()),
            Contained::Shown(containment) => {
                let text: SharedString = containment_text(containment).into();
                div()
                    .id("commit-contained")
                    .debug_selector(|| "commit-contained".into())
                    .min_w_0()
                    .truncate()
                    .text_color(colors.text_secondary)
                    .tooltip(Tooltip::builder(text.clone(), None))
                    .child(text)
                    .into_any_element()
            }
        };
        rows.push(row("Branches", contained).into_any_element());

        div()
            .flex()
            .flex_col()
            .children(rows)
            .when_some(self.page.checks.clone(), |page, checks| {
                page.child(
                    div()
                        .debug_selector(|| "commit-checks".into())
                        .mt_1()
                        .h(metrics::DETAIL_CHECKS_HEIGHT)
                        .border_1()
                        .border_color(colors.border_subtle)
                        .rounded(metrics::RADIUS_SM)
                        .overflow_hidden()
                        .child(checks),
                )
            })
            .into_any_element()
    }
}

/// "main, origin/main · v1.0", what the "Branches" row reads once known.
pub(crate) fn containment_text(containment: &Containment) -> String {
    let join = |names: &[BString]| {
        names
            .iter()
            .map(|name| name.to_str_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let branches: Vec<BString> = containment
        .branches
        .iter()
        .chain(&containment.remote_branches)
        .cloned()
        .collect();
    let mut parts = Vec::new();
    if !branches.is_empty() {
        parts.push(join(&branches));
    }
    if !containment.tags.is_empty() {
        parts.push(join(&containment.tags));
    }
    let mut text = if parts.is_empty() {
        "No branch or tag contains this commit".to_owned()
    } else {
        parts.join(" \u{b7} ")
    };
    if containment.truncated {
        text.push_str(" \u{b7} and more");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<BString> {
        list.iter().map(|name| BString::from(*name)).collect()
    }

    #[test]
    fn the_branches_row_lists_branches_then_tags_and_says_when_more_exist() {
        let containment = Containment {
            branches: names(&["main"]),
            remote_branches: names(&["origin/main"]),
            tags: names(&["v1.0"]),
            truncated: false,
        };
        assert_eq!(containment_text(&containment), "main, origin/main · v1.0");
        let cut = Containment {
            tags: Vec::new(),
            truncated: true,
            ..containment
        };
        assert_eq!(containment_text(&cut), "main, origin/main · and more");
        let none = Containment {
            branches: Vec::new(),
            remote_branches: Vec::new(),
            tags: Vec::new(),
            truncated: false,
        };
        assert_eq!(
            containment_text(&none),
            "No branch or tag contains this commit"
        );
    }

    #[test]
    fn a_commit_link_is_its_page_on_the_host() {
        let repo = RemoteRepo {
            host: "github.com".to_owned(),
            owner: "ada".to_owned(),
            name: "widgets".to_owned(),
        };
        let oid: Oid = "6dcb09b5b57875f334f61aebed695e2e4193db5e"
            .parse()
            .expect("an object id");
        assert_eq!(
            commit_link(&repo, oid),
            "https://github.com/ada/widgets/commit/6dcb09b5b57875f334f61aebed695e2e4193db5e"
        );
    }
}
