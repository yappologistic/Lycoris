//! A push GitHub refused because it holds a secret (GH013 push protection): what the
//! banner lists and its two buttons.
//!
//! - The banner's details list every detected secret: its kind, where it is (`file:line`) and
//!   the commit, instead of GitHub's raw text ([`panel`]).
//! - "Remove from commits" starts taking the secret out of history. When every secret is in
//!   the last commit, the staged changes are folded into it
//!   ([`rewrite::amend_older`](crate::operations::rewrite::amend_older)); with nothing staged
//!   a sentence says to delete the secret and stage that first. Otherwise the rebase editor
//!   opens with `edit` on each commit that holds one. Nothing is rewritten unasked.
//! - "Bypass…" ([`BypassDialog`]) tells GitHub to let the secrets through, with a reason:
//!   one write per secret through the write queue, sent once. Afterwards the push is offered
//!   again; it is never repeated by itself.
//!
//! The secrets of a repository's last refused push are kept for this run of the app, so the
//! buttons act on what the banner shows.
//!
//! # Threading
//!
//! History is read in a job on the repository's queue; writes to GitHub go through
//! `GitHubWrites` on the background executor.

use std::collections::HashMap;

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Task, Window, div,
};
use lycoris_git::{DetectedSecret, GitError, Interrupt, Oid, Verb};
use lycoris_github::{BypassReason, PushProtectionBypass, RepoRef};
use lycoris_state::{Job, NewNotice, NewWrite, Notice, NoticeAction, RepositoryModel};
use lycoris_store::{AccountKey, RepoId};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, Select, StyledExt as _, Surface};

use super::actions::Push;
use super::controller::account_for_remote;
use super::verb::{current_branch, default_remote, remote_of};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::shell::close_dialog;
use crate::{AppState, Shell};

/// The name of the custom notice action that starts removing the secrets from history.
pub(crate) const REMOVE_ACTION: &str = "Remove from commits";

/// The name of the custom notice action that opens [`BypassDialog`].
pub(crate) const BYPASS_ACTION: &str = "Bypass…";

/// The name of the custom notice action that pushes again after a bypass.
pub(crate) const PUSH_AGAIN_ACTION: &str = "Push again";

/// The secrets of each repository's last refused push.
#[derive(Default)]
struct Refused(HashMap<RepoId, Vec<DetectedSecret>>);

impl Global for Refused {}

/// Remembers `secrets` as what `repo`'s last push was refused for.
pub(crate) fn remember(repo: RepoId, secrets: Vec<DetectedSecret>, cx: &mut App) {
    cx.default_global::<Refused>().0.insert(repo, secrets);
}

fn remembered(repo: RepoId, cx: &App) -> Vec<DetectedSecret> {
    cx.try_global::<Refused>()
        .and_then(|refused| refused.0.get(&repo).cloned())
        .unwrap_or_default()
}

/// Where one secret is: `README.md:4`, or the path alone when GitHub named no line.
fn location(secret: &DetectedSecret) -> String {
    match secret.line {
        Some(line) => format!("{}:{line}", secret.path),
        None => secret.path.clone(),
    }
}

/// The banner's details: one line per detected secret, `kind · file:line · commit id`.
pub(crate) fn panel(secrets: &[DetectedSecret]) -> String {
    secrets
        .iter()
        .map(|secret| {
            format!(
                "{} · {} · commit {}",
                secret.kind,
                location(secret),
                secret.commit
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether GitHub gave any of `secrets` an id a bypass can name.
pub(crate) fn can_bypass(secrets: &[DetectedSecret]) -> bool {
    secrets.iter().any(|secret| secret.placeholder_id.is_some())
}

/// Registers the banner buttons.
pub(super) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(REMOVE_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(model) = model_of(notice, cx) {
                remove(&model, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(BYPASS_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(model) = model_of(notice, cx) {
                open_bypass(&model, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(PUSH_AGAIN_ACTION.into()),
        |notice, _, window, cx| {
            let notice = notice.id;
            let center = AppState::global(cx).notices.clone();
            center.update(cx, |center, cx| center.dismiss(notice, cx));
            window.dispatch_action(Box::new(Push), cx);
        },
        cx,
    );
}

/// The repository a banner is about.
fn model_of(notice: &Notice, cx: &App) -> Option<Entity<RepositoryModel>> {
    let repo = notice.scope?;
    AppState::global(cx)
        .workspace
        .read(cx)
        .repositories()
        .iter()
        .find(|model| model.read(cx).id == repo)
        .cloned()
}

/// The current branch of `model`'s repository and the remote it pushes to.
fn branch_and_remote(model: &Entity<RepositoryModel>, cx: &App) -> Option<(String, String)> {
    let snapshot = model.read(cx).snapshot()?;
    let branch = snapshot.head.branch_name()?.to_string();
    let tracked = current_branch(&snapshot.branches, branch.as_bytes().as_bstr())
        .and_then(|branch| branch.upstream.as_ref())
        .and_then(|upstream| remote_of(upstream.name.as_bstr(), &snapshot.remotes));
    let remote = tracked
        .or_else(|| default_remote(&snapshot.remotes))?
        .name
        .to_string();
    Some((branch, remote))
}

/// Starts removing the remembered secrets of `model`'s repository from its unpushed commits
/// (module docs).
fn remove(model: &Entity<RepositoryModel>, cx: &mut App) {
    let repo = model.read(cx).id;
    let secrets = remembered(repo, cx);
    let Some((branch, remote)) = branch_and_remote(model, cx) else {
        return;
    };
    let names: Vec<String> = secrets.iter().map(|secret| secret.commit.clone()).collect();
    let job = {
        let branch = branch.clone();
        Job::local("Looking for the refused commits", move |job| {
            let repository = job.repository();
            let commits =
                repository.unpushed_commits_named(&branch, &remote, &names, &Interrupt::new())?;
            Ok::<_, GitError>((commits, repository.head()?.oid()))
        })
    };
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let (commits, head) = outcome.value;
        cx.update(|cx| {
            let (Some(newest), Some(oldest)) = (commits.first(), commits.last()) else {
                notices::post(
                    NewNotice::info(format!(
                        "The commits GitHub named aren't among the unpushed commits of {branch} \
                         any more. Push again."
                    ))
                    .scope(repo),
                    cx,
                );
                return;
            };
            if commits.len() == 1 && Some(newest.oid) == head {
                amend_last(&model, newest.oid, &secrets, cx);
                return;
            }
            let base = oldest.parent;
            let edits: Vec<(Oid, Verb)> = commits
                .iter()
                .map(|commit| (commit.oid, Verb::Edit))
                .collect();
            notices::post(
                NewNotice::info(
                    "The rebase stops at each marked commit. Delete the secret there, amend \
                     the commit, then continue.",
                )
                .scope(repo),
                cx,
            );
            in_main_window(cx, move |window, cx| {
                crate::rebase_editor::open_prefilled_in(&model, base, edits, window, cx);
            });
        });
    })
    .detach();
}

/// Every secret is in the last commit `head`: folds the staged changes into it, or says what
/// to stage first.
fn amend_last(
    model: &Entity<RepositoryModel>,
    head: Oid,
    secrets: &[DetectedSecret],
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let staged = model.read(cx).snapshot().is_some_and(|snapshot| {
        snapshot
            .status
            .entries
            .iter()
            .any(|entry| entry.index.is_some())
    });
    if !staged {
        let mut places: Vec<String> = secrets.iter().map(location).collect();
        places.dedup();
        notices::post(
            NewNotice::info(format!(
                "Delete the secret from {} and stage the change, then choose “{REMOVE_ACTION}” \
                 again.",
                places.join(", ")
            ))
            .scope(repo),
            cx,
        );
        return;
    }
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        crate::operations::rewrite::amend_older(&model, head, window, cx);
    });
}

/// What a bypass is sent to and as whom.
#[derive(Clone)]
struct BypassTarget {
    account: AccountKey,
    repo: RepoRef,
}

fn bypass_target(model: &Entity<RepositoryModel>, cx: &App) -> Option<BypassTarget> {
    let (_, remote) = branch_and_remote(model, cx)?;
    let snapshot = model.read(cx).snapshot()?;
    let account = account_for_remote(snapshot, &remote, cx)?;
    let remote = snapshot
        .remotes
        .iter()
        .find(|candidate| candidate.name == remote.as_str())?;
    let parsed = lycoris_git::parse_remote_url(remote.fetch_url.as_bstr())?;
    Some(BypassTarget {
        account,
        repo: RepoRef::new(parsed.owner, parsed.name),
    })
}

/// Opens [`BypassDialog`] for the remembered secrets of `model`'s repository that GitHub gave
/// an id; says so when it gave none or nobody is signed in for the remote.
fn open_bypass(model: &Entity<RepositoryModel>, cx: &mut App) {
    let repo = model.read(cx).id;
    let mut secrets: Vec<DetectedSecret> = remembered(repo, cx)
        .into_iter()
        .filter(|secret| secret.placeholder_id.is_some())
        .collect();
    // One request per secret, however many places it is in.
    secrets.dedup_by(|a, b| a.placeholder_id == b.placeholder_id);
    let target = bypass_target(model, cx);
    let (Some(target), false) = (target, secrets.is_empty()) else {
        notices::post(
            NewNotice::info("Sign in to GitHub to bypass push protection from here.").scope(repo),
            cx,
        );
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            BypassDialog::new(repo, target, secrets, window, cx)
        });
    });
}

/// "Bypass push protection?": the secrets, a reason, and the one sentence about what GitHub
/// is told.
pub struct BypassDialog {
    repo: RepoId,
    target: BypassTarget,
    secrets: Vec<DetectedSecret>,
    /// The chosen index into [`BypassReason::ALL`]; none chosen at first.
    reason: Option<usize>,
    error: Option<SharedString>,
    task: Option<Task<()>>,
    focus: FocusHandle,
}

impl std::fmt::Debug for BypassDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BypassDialog")
            .field("secrets", &self.secrets.len())
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl BypassDialog {
    fn new(
        repo: RepoId,
        target: BypassTarget,
        secrets: Vec<DetectedSecret>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        BypassDialog {
            repo,
            target,
            secrets,
            reason: None,
            error: None,
            task: None,
            focus,
        }
    }

    /// The listed secrets, as the dialog words them (tests).
    pub fn lines(&self) -> Vec<String> {
        self.secrets
            .iter()
            .map(|secret| format!("{} in {}", secret.kind, location(secret)))
            .collect()
    }

    /// Chooses the reason at `index` of [`BypassReason::ALL`].
    pub fn choose_reason(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index < BypassReason::ALL.len() {
            self.reason = Some(index);
            self.error = None;
            cx.notify();
        }
    }

    /// GitHub's refusal of the last attempt, in the write queue's words (tests).
    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    /// Sends one bypass per secret with the chosen reason; closes and offers the push again
    /// once GitHub accepted them all. Does nothing until a reason is chosen.
    pub fn bypass(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(reason) = self.reason.and_then(|index| BypassReason::ALL.get(index)) else {
            return;
        };
        if self.task.is_some() {
            return;
        }
        let writes = AppState::global(cx).github.writes.clone();
        // One secret found in several commits has one id: GitHub is told once per id.
        let mut ids: Vec<String> = Vec::new();
        for id in self
            .secrets
            .iter()
            .filter_map(|secret| secret.placeholder_id.as_ref())
        {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        let sent: Vec<_> = ids
            .into_iter()
            .map(|placeholder_id| {
                let bypass = PushProtectionBypass {
                    reason: *reason,
                    placeholder_id,
                };
                let write = NewWrite::new(
                    self.target.account.clone(),
                    "Bypass push protection",
                    bypass.request(&self.target.repo),
                )
                .in_repository(self.repo);
                writes.update(cx, |writes, cx| writes.submit(write, cx))
            })
            .collect();
        let repo = self.repo;
        let window_handle = window.window_handle();
        // What was sent holds even when the dialog closes, and how it ended is still said.
        let this = cx.entity();
        self.task = Some(cx.spawn(async move |_, cx| {
            let mut failure = None;
            for write in sent {
                if let Err(error) = write.result.await {
                    failure.get_or_insert(error);
                }
            }
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.task = None;
                    if let Some(error) = failure {
                        if !crate::shell::is_open(cx.entity_id(), cx) {
                            notices::post(
                                NewNotice::error(format!(
                                    "GitHub didn't let the secret through: {error}"
                                ))
                                .caused_by(&error)
                                .scope(repo),
                                cx,
                            );
                        }
                        this.error = Some(error.to_string().into());
                    } else {
                        // Only this dialog: a prompt sheet covering it stays.
                        crate::shell::close_if_shown(cx.entity_id(), window, cx);
                        notices::post(
                            NewNotice::success(
                                "GitHub will let the secret through for now. Push again.",
                            )
                            .primary(NoticeAction::Custom(PUSH_AGAIN_ACTION.into()))
                            .scope(repo),
                            cx,
                        );
                    }
                    cx.notify();
                });
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for BypassDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BypassDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let view = cx.entity().downgrade();
        let reasons = BypassReason::ALL
            .iter()
            .fold(
                Select::new("bypass-reason")
                    .surface(Surface::Raised)
                    .placeholder("Choose a reason"),
                |select, reason| select.option(reason.label()),
            )
            .selected(self.reason)
            .on_select(move |index, _, cx| {
                view.update(cx, |this, cx| this.choose_reason(index, cx))
                    .ok();
            });
        let ready = self.reason.is_some() && self.task.is_none();
        // No Enter default: telling GitHub to let a secret through is confirmed on its button.
        Dialog::new("bypass-push-protection", "Bypass push protection?")
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("bypass-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_secondary)
                            .child(format!(
                                "This tells GitHub to let these through on {} for a few hours. \
                                 Nothing is pushed until you push again.",
                                self.target.repo
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .type_style(theme.typography.md())
                            .children(self.lines()),
                    )
                    .child(reasons)
                    .children(self.error.clone().map(|error| {
                        div()
                            .debug_selector(|| "bypass-error".into())
                            .type_style(theme.typography.sm())
                            .text_color(colors.danger)
                            .child(error)
                    })),
            )
            .footer(
                Button::new("bypass-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("bypass-confirm", "Bypass")
                    .danger()
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, window, cx| this.bypass(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(kind: &str, path: &str, line: Option<u32>, commit: &str) -> DetectedSecret {
        DetectedSecret {
            kind: kind.to_owned(),
            path: path.to_owned(),
            line,
            commit: commit.to_owned(),
            bypass_url: None,
            placeholder_id: None,
        }
    }

    #[test]
    fn the_panel_lists_kind_place_and_commit_per_secret() {
        let secrets = [
            secret(
                "GitHub Personal Access Token",
                "README.md",
                Some(4),
                "8728dbe67",
            ),
            secret("Stripe API Key", "config/pay.yml", None, "03d69e5d3"),
        ];
        assert_eq!(
            panel(&secrets),
            "GitHub Personal Access Token · README.md:4 · commit 8728dbe67\n\
             Stripe API Key · config/pay.yml · commit 03d69e5d3"
        );
        assert!(!can_bypass(&secrets));
    }
}
