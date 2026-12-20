//! A push GitHub refused because a commit would publish a private email address
//! (GH007): the two buttons of that banner.
//!
//! - "Use my noreply address" sets `user.email` of this repository to the bound account's
//!   noreply address, after a confirmation that names the address. Nothing else changes.
//! - "Fix the refused commits" re-authors the unpushed commits that carry the refused
//!   address. When only the last commit does, it is amended with the new address (one oplog
//!   entry, Undo on its toast), after a confirmation naming the commit. Otherwise the rebase
//!   editor opens with `edit` set on each of them, and a note says to run [`ReauthorLast`]
//!   at each stop. No author is ever rewritten without the user asking for exactly that.
//!
//! The refused address is the repository's `user.email` when the fix starts; once that has
//! been replaced by the noreply address, it is the address that was replaced (remembered
//! for this run of the app).
//!
//! # Threading
//!
//! Configuration and history are read and written in jobs on the repository's queue.

use std::collections::HashMap;

use bstr::ByteSlice as _;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use lycoris_git::{
    CaptureScope, CommitOutcome, ConfigScope, EmailCommit, GitError, Interrupt, Oid, OpKind, Verb,
};
use lycoris_state::{Job, NewNotice, Notice, RepositoryModel};
use lycoris_store::RepoId;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::actions::ReauthorLast;
use super::controller::account_for_remote;
use super::rejection::{FIX_COMMITS_ACTION, NOREPLY_ACTION};
use super::verb::{current_branch, default_remote, remote_of};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::operations::dialog::ConfirmDialog;
use crate::shell::{close_dialog, dialog_handler};
use crate::{AppState, Shell};

/// The name of the command that re-authors the last commit, as the palette, the
/// confirmation and the rebase note say it.
pub(crate) const REAUTHOR_LAST: &str = "Amend the last commit with the new address";

/// The addresses "Use my noreply address" replaced, by repository: what "Fix the refused
/// commits" looks for once `user.email` no longer says.
#[derive(Default)]
struct ReplacedAddresses(HashMap<RepoId, String>);

impl Global for ReplacedAddresses {}

/// Registers the banner buttons and the [`ReauthorLast`] action.
pub(super) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(NOREPLY_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(model) = model_of(notice, cx) {
                offer_noreply(&model, false, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(FIX_COMMITS_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(model) = model_of(notice, cx) {
                fix_commits(&model, cx);
            }
        },
        cx,
    );
    cx.on_action(|_: &ReauthorLast, cx| {
        if let Some(model) = crate::operations::active_model(cx) {
            reauthor_last(&model, cx);
        }
    });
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

/// The noreply address GitHub gives the account with numeric id `id` and login `login`:
/// `<id>+<login>@users.noreply.github.com` (GitHub's "Email addresses reference"). Another
/// host uses its own name after `users.noreply.` (GitHub Enterprise Server).
pub(crate) fn noreply_address(host: &str, id: u64, login: &str) -> String {
    format!("{id}+{login}@users.noreply.{host}")
}

/// The current branch, the remote its pushes go to and the account's noreply address.
struct Target {
    branch: String,
    remote: String,
    address: String,
}

/// What the buttons act on in `model`'s repository; `None` (with a sentence posted) when no
/// signed-in account covers the remote, or `HEAD` is on no branch.
fn target(model: &Entity<RepositoryModel>, cx: &mut App) -> Option<Target> {
    let repo = model.read(cx).id;
    let snapshot = model.read(cx).snapshot().cloned()?;
    let branch = snapshot.head.branch_name()?.to_string();
    let tracked = current_branch(&snapshot.branches, branch.as_bytes().as_bstr())
        .and_then(|branch| branch.upstream.as_ref())
        .and_then(|upstream| remote_of(upstream.name.as_bstr(), &snapshot.remotes));
    let remote = tracked
        .or_else(|| default_remote(&snapshot.remotes))?
        .name
        .to_string();
    let viewer = account_for_remote(&snapshot, &remote, cx).and_then(|key| {
        let session = AppState::global(cx).session.read(cx);
        let viewer = session.account(&key)?.viewer.as_ref()?;
        Some((key.host.clone(), viewer.id, viewer.login.clone()))
    });
    let Some((host, id, login)) = viewer else {
        notices::post(
            NewNotice::info("Sign in to GitHub to look up your noreply address.").scope(repo),
            cx,
        );
        return None;
    };
    Some(Target {
        branch,
        remote,
        address: noreply_address(&host, id, &login),
    })
}

/// Asks whether this repository should commit with the account's noreply address, and sets
/// it on yes. With `then_fix`, "Fix the refused commits" continues afterwards.
fn offer_noreply(model: &Entity<RepositoryModel>, then_fix: bool, cx: &mut App) {
    let Some(target) = target(model, cx) else {
        return;
    };
    let model = model.clone();
    let address = target.address;
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            NoreplyDialog::new(model, address, then_fix, window, cx)
        });
    });
}

/// "Use your noreply address in this repository?": names the address before anything is
/// written. Nothing is deleted, so Enter confirms.
pub struct NoreplyDialog {
    model: Entity<RepositoryModel>,
    address: String,
    /// "Fix the refused commits" continues after the address is set.
    then_fix: bool,
    focus: FocusHandle,
}

impl std::fmt::Debug for NoreplyDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoreplyDialog")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl NoreplyDialog {
    fn new(
        model: Entity<RepositoryModel>,
        address: String,
        then_fix: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        NoreplyDialog {
            model,
            address,
            then_fix,
            focus,
        }
    }

    /// The address the dialog names: what `user.email` becomes on confirm.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Sets the address for this repository and closes.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        set_address(&self.model, self.address.clone(), self.then_fix, cx);
    }
}

impl Focusable for NoreplyDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for NoreplyDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        Dialog::new(
            "noreply-address",
            "Use your noreply address in this repository?",
        )
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(close_dialog)
        .child(
            div()
                .id("noreply-address-body")
                .track_focus(&self.focus)
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_secondary)
                .child(format!("Commits you make here will use {}.", self.address)),
        )
        .footer(
            Button::new("noreply-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("noreply-confirm", "Use this address")
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
        )
    }
}

/// Sets `user.email` of `model`'s repository to `address`, remembering the address it
/// replaces.
fn set_address(model: &Entity<RepositoryModel>, address: String, then_fix: bool, cx: &mut App) {
    let repo = model.read(cx).id;
    let job = {
        let address = address.clone();
        Job::local("Setting the commit address", move |job| {
            let repository = job.repository();
            let before = repository.config_value("user.email")?;
            repository.config_set("user.email", Some(&address), ConfigScope::Local)?;
            Ok::<_, GitError>(before)
        })
    };
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            if let Some(before) = outcome.value
                && !before.eq_ignore_ascii_case(&address)
            {
                cx.default_global::<ReplacedAddresses>()
                    .0
                    .insert(repo, before);
            }
            notices::post(
                NewNotice::success(format!("Commits here now use {address}")).scope(repo),
                cx,
            );
            if then_fix {
                fix_commits(&model, cx);
            }
        });
    })
    .detach();
}

/// What "Fix the refused commits" found.
struct Refused {
    /// `user.email` is not the noreply address yet.
    needs_address: bool,
    /// The refused address, when it can be told.
    private: Option<String>,
    /// The unpushed commits carrying it, newest first.
    commits: Vec<EmailCommit>,
    /// `HEAD` when the commits were read.
    head: Option<Oid>,
}

/// Finds the unpushed commits with the refused address and offers the fix that fits (see the
/// module docs).
fn fix_commits(model: &Entity<RepositoryModel>, cx: &mut App) {
    let Some(target) = target(model, cx) else {
        return;
    };
    let repo = model.read(cx).id;
    let remembered = cx
        .try_global::<ReplacedAddresses>()
        .and_then(|replaced| replaced.0.get(&repo).cloned());
    let job = {
        let (branch, remote, address) = (
            target.branch.clone(),
            target.remote.clone(),
            target.address.clone(),
        );
        Job::local("Looking for the refused commits", move |job| {
            let repository = job.repository();
            let current = repository.config_value("user.email")?;
            let needs_address = !current
                .as_deref()
                .is_some_and(|current| current.eq_ignore_ascii_case(&address));
            let private = if needs_address {
                current
            } else {
                remembered.clone()
            };
            let commits = match &private {
                Some(private) => {
                    repository.commits_with_email(&branch, &remote, private, &Interrupt::new())?
                }
                None => Vec::new(),
            };
            Ok::<_, GitError>(Refused {
                needs_address,
                private,
                commits,
                head: repository.head()?.oid(),
            })
        })
    };
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| offer_fix(&model, &target, &outcome.value, cx));
    })
    .detach();
}

/// The next step for what [`fix_commits`] found.
fn offer_fix(model: &Entity<RepositoryModel>, target: &Target, refused: &Refused, cx: &mut App) {
    let repo = model.read(cx).id;
    if refused.needs_address {
        // The new address comes first, or the amended commits would carry the old one again.
        offer_noreply(model, true, cx);
        return;
    }
    let (Some(newest), Some(oldest)) = (refused.commits.first(), refused.commits.last()) else {
        let text = match &refused.private {
            Some(private) => format!(
                "No unpushed commit on {} uses {private}. Push again.",
                target.branch
            ),
            None => format!(
                "This repository already commits as {}. Amend the refused commits by hand.",
                target.address
            ),
        };
        notices::post(NewNotice::info(text).scope(repo), cx);
        return;
    };
    let model = model.clone();
    if refused.commits.len() == 1 && Some(newest.oid) == refused.head {
        let body = format!(
            "“{}” is committed again as {}. Its changes and message stay as they are.",
            newest.summary, target.address
        );
        in_main_window(cx, move |window, cx| {
            ConfirmDialog::open(
                format!("{REAUTHOR_LAST}?"),
                body,
                "Amend",
                move |_, cx| reauthor_last(&model, cx),
                window,
                cx,
            );
        });
        return;
    }
    let base = oldest.parent;
    let edits: Vec<(Oid, Verb)> = refused
        .commits
        .iter()
        .map(|commit| (commit.oid, Verb::Edit))
        .collect();
    notices::post(
        NewNotice::info(format!(
            "The rebase stops at each marked commit. Run “{REAUTHOR_LAST}” there, then continue."
        ))
        .scope(repo),
        cx,
    );
    in_main_window(cx, move |window, cx| {
        crate::rebase_editor::open_prefilled_in(&model, base, edits, window, cx);
    });
}

/// Commits the last commit of `model`'s repository again as the configured identity
/// ([`lycoris_git::Repository::reauthor_head`]): one oplog entry, Undo on the toast. A hook
/// or signer that refuses is said as it is.
pub(crate) fn reauthor_last(model: &Entity<RepositoryModel>, cx: &mut App) {
    let repo = model.read(cx).id;
    let job = Job::local("Amending with the new address", |job| {
        job.repository().reauthor_head()
    })
    .destructive(OpKind::Amend, CaptureScope::new());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        let notice = match (outcome.value, outcome.oplog) {
            (CommitOutcome::Committed { .. }, Some(entry)) => {
                NewNotice::success("Amended the last commit with the new address").undo(entry)
            }
            (CommitOutcome::Committed { .. }, None) => {
                NewNotice::success("Amended the last commit with the new address")
            }
            (CommitOutcome::HookRejected { output, .. }, _) => {
                NewNotice::error("A hook refused the amended commit").detail(output)
            }
            (CommitOutcome::SigningFailed { output }, _) => {
                NewNotice::error("The amended commit could not be signed").detail(output)
            }
            (CommitOutcome::NothingToCommit, _) => return,
        };
        cx.update(|cx| {
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_noreply_address_is_id_plus_login_at_the_hosts_noreply_domain() {
        assert_eq!(
            noreply_address("github.com", 583_231, "octocat"),
            "583231+octocat@users.noreply.github.com"
        );
        assert_eq!(
            noreply_address("ghe.example.com", 7, "ada"),
            "7+ada@users.noreply.ghe.example.com"
        );
    }
}
