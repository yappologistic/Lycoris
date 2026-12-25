//! Fetch, pull and push: the title-bar sync button, the status-bar
//! items for the last fetch, the offline state and GitHub's rate limit, the `sync::*`
//! commands and their keys,
//! "Push to…" another remote or branch (`push_to`), the question before a push onto a default or
//! protected branch of another name (`push_guard`),
//! force push with lease, refused-push banners (with the fixes for a refused private email
//! address, `private_email`) and auto-fetch.
//!
//! [`controller::SyncController`] runs everything and remembers what is running, so the
//! button, the keys, the command palette and the banners' buttons all share one state. The
//! button shows the verb the repository's state calls for (`verb::SyncVerb`): "Publish
//! repository" without a remote, "Publish branch" without an upstream, "↑ 2 Push",
//! "↓ 3 Pull" (also when diverged: pulling comes first) and "Fetch" otherwise.

mod actions;
pub(crate) mod branch_rules;
mod button;
pub(crate) mod controller;
mod force_push;
pub(crate) mod private_email;
mod push_guard;
pub(crate) use push_guard::shortened;
mod push_protection;
pub(crate) mod push_to;
pub(crate) mod rejection;
mod status;
pub(crate) mod verb;

use std::rc::Rc;

use gpui::{App, AppContext as _, Window};
use lycoris_git::PullMode;

pub use actions::{
    BranchOff, Cancel, Fetch, ForcePush, PublishBranch, Pull, PullMerge, PullRebase, Push, PushTo,
    ReauthorLast,
};
pub use branch_rules::{BRANCH_OFF, direct_push_note};
pub use controller::{AutoFetchPause, RunningState, SyncController, SyncOp};
pub use force_push::ForcePushDialog;
pub use private_email::NoreplyDialog;
pub use push_guard::PushGuardDialog;
pub use push_protection::BypassDialog;
pub use push_to::PushToDialog;

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::shell::{Shell, StatusSlot, TitlebarSlot};
use button::SyncButton;
use force_push::{Plan, Start};
use status::{LastFetch, Offline, RateLimit};

/// Installs the controller, the commands and their handlers, the banner buttons, and the
/// title-bar and status-bar items of every main window.
pub(crate) fn init(cx: &mut App) {
    SyncController::install(cx);
    private_email::init(cx);
    push_protection::init(cx);
    branch_rules::init(cx);
    register_handlers(cx);
    register_commands(cx);
    notices::register(
        HandlerKind::Custom(rejection::PULL_ACTION.into()),
        // A toast stays up when another repository is opened. It pulls the one it is about, on
        // screen: the pull may ask how to go on, or stop on conflicts.
        |notice, _, _, cx| {
            if let Some(repo) = notice.scope {
                let workspace = crate::AppState::global(cx).workspace.clone();
                if workspace.read(cx).repository(repo, cx).is_none() {
                    return;
                }
                workspace.update(cx, |workspace, cx| workspace.activate(repo, cx));
            }
            with_controller(cx, |c, cx| c.pull(PullMode::Configured, cx));
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(rejection::FETCH_ACTION.into()),
        |_, _, _, cx| with_controller(cx, |c, cx| c.fetch(false, cx)),
        cx,
    );
    // The banner of a Commit and Push into a repository without a remote, shown in that
    // repository: publishing it is a dialog about the active repository, which it then is.
    notices::register(
        HandlerKind::Custom(verb::SyncVerb::PublishRepository.label().into()),
        |_, _, _, cx| controller::open_publish_repository(cx),
        cx,
    );
    notices::register(
        HandlerKind::Custom(rejection::REPLACE_ACTION.into()),
        |_, _, _, cx| open_force_push(Start::Replace, cx),
        cx,
    );
    notices::register(
        HandlerKind::Custom(rejection::FORCE_PUSH_ACTION.into()),
        |_, _, _, cx| open_force_push(Start::Review, cx),
        cx,
    );
    cx.observe_new(|shell: &mut Shell, window: Option<&mut Window>, cx| {
        let (Some(window), Some(controller)) = (window, SyncController::global(cx)) else {
            return;
        };
        let button = cx.new(|cx| SyncButton::new(controller.clone(), window, cx));
        let last_fetch = cx.new(|cx| LastFetch::new(controller, cx));
        let offline = cx.new(Offline::new);
        let rate_limit = cx.new(RateLimit::new);
        shell.set_titlebar_slot(TitlebarSlot::SyncButton, Some(button.into()), cx);
        shell.set_status_slot(StatusSlot::LastFetch, Some(last_fetch.into()), cx);
        shell.set_status_slot(StatusSlot::Offline, Some(offline.into()), cx);
        shell.set_status_slot(StatusSlot::RateLimit, Some(rate_limit.into()), cx);
    })
    .detach();
}

/// Runs `f` on the app's controller.
fn with_controller(
    cx: &mut App,
    f: impl FnOnce(&mut SyncController, &mut gpui::Context<'_, SyncController>),
) {
    if let Some(controller) = SyncController::global(cx) {
        controller.update(cx, f);
    }
}

fn register_handlers(cx: &mut App) {
    cx.on_action(|_: &Push, cx| with_controller(cx, SyncController::push));
    cx.on_action(|_: &Pull, cx| with_controller(cx, |c, cx| c.pull(PullMode::Configured, cx)));
    cx.on_action(|_: &PullMerge, cx| with_controller(cx, |c, cx| c.pull(PullMode::Merge, cx)));
    cx.on_action(|_: &PullRebase, cx| {
        with_controller(cx, |c, cx| c.pull(PullMode::Rebase, cx));
    });
    cx.on_action(|_: &Fetch, cx| with_controller(cx, |c, cx| c.fetch(false, cx)));
    cx.on_action(|_: &PublishBranch, cx| with_controller(cx, SyncController::publish_branch));
    cx.on_action(|_: &Cancel, cx| with_controller(cx, SyncController::cancel));
    cx.on_action(|_: &ForcePush, cx| open_force_push(Start::Review, cx));
    cx.on_action(|_: &PushTo, cx| {
        let Some(model) = SyncController::global(cx).and_then(|c| c.read(cx).active_model(cx))
        else {
            return;
        };
        let branch = model.read(cx).snapshot().and_then(|snapshot| {
            snapshot.head.oid()?;
            Some(snapshot.head.branch_name()?.to_string())
        });
        if let Some(branch) = branch {
            push_to::open(&model, branch, cx);
        }
    });
}

/// Opens the force-push confirmation for the active repository's current branch, at
/// `start`.
fn open_force_push(start: Start, cx: &mut App) {
    let Some(controller) = SyncController::global(cx) else {
        return;
    };
    let Some(model) = controller.read(cx).active_model(cx) else {
        return;
    };
    let Some(plan) = Plan::for_model(&model, cx) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            ForcePushDialog::new(plan, start, model, controller, window, cx)
        });
    });
}

/// The active repository's snapshot, for command availability.
fn active_snapshot(cx: &App) -> Option<std::sync::Arc<lycoris_state::RepoSnapshot>> {
    let controller = SyncController::global(cx)?;
    let model = controller.read(cx).active_model(cx)?;
    model.read(cx).snapshot().cloned()
}

fn register_commands(cx: &mut App) {
    let has_remote: Availability = Availability::When(Rc::new(|_, cx| {
        active_snapshot(cx).is_some_and(|snapshot| !snapshot.remotes.is_empty())
    }));
    let tracks: Availability = Availability::When(Rc::new(|_, cx| {
        active_snapshot(cx).is_some_and(|snapshot| button::tracks_upstream(&snapshot))
    }));
    // A force push replaces the branch a push goes to, which a fork keeps on another remote
    // than the upstream.
    let replaces: Availability = Availability::When(Rc::new(|_, cx| {
        SyncController::global(cx)
            .and_then(|controller| controller.read(cx).active_model(cx))
            .is_some_and(|model| Plan::for_model(&model, cx).is_some())
    }));
    let on_branch: Availability = Availability::When(Rc::new(|_, cx| {
        active_snapshot(cx).is_some_and(|snapshot| {
            !snapshot.remotes.is_empty()
                && snapshot.head.branch_name().is_some()
                && snapshot.head.oid().is_some()
        })
    }));
    let has_commit: Availability = Availability::When(Rc::new(|_, cx| {
        active_snapshot(cx).is_some_and(|snapshot| snapshot.head.oid().is_some())
    }));
    let running: Availability = Availability::When(Rc::new(|_, cx| {
        SyncController::global(cx).is_some_and(|controller| {
            controller
                .read(cx)
                .running(cx)
                .is_some_and(|running| running.cancellable)
        })
    }));
    let commands = [
        Command::new(Fetch, "Fetch", Category::Sync)
            .synonyms(&["fetch all remotes", "refresh remote branches"])
            .available(has_remote),
        Command::new(Pull, "Pull", Category::Sync)
            .synonyms(&["update branch", "get changes"])
            .available(tracks.clone()),
        Command::new(PullMerge, "Pull (merge)", Category::Sync).available(tracks.clone()),
        Command::new(PullRebase, "Pull (rebase)", Category::Sync).available(tracks),
        Command::new(Push, "Push", Category::Sync)
            .synonyms(&["upload commits", "send changes"])
            .available(on_branch.clone()),
        Command::new(PublishBranch, "Publish branch", Category::Sync)
            .synonyms(&["set upstream", "push new branch"])
            .available(on_branch.clone()),
        Command::new(PushTo, push_to::PUSH_TO, Category::Sync)
            .synonyms(&[
                "push to another remote",
                "push to another branch",
                "push as",
            ])
            .available(on_branch),
        Command::new(ForcePush, "Force push with lease…", Category::Sync)
            .synonyms(&["push force", "overwrite remote branch"])
            .available(replaces),
        Command::new(BranchOff, BRANCH_OFF, Category::Sync)
            .synonyms(&["protected branch", "branch rule"])
            .available(Availability::When(Rc::new(|_, cx| {
                branch_rules::offers_branch_off(cx)
            }))),
        Command::new(ReauthorLast, private_email::REAUTHOR_LAST, Category::Sync)
            .synonyms(&[
                "reset author",
                "noreply",
                "private email",
                "fix author address",
            ])
            .available(has_commit),
        Command::new(Cancel, "Cancel sync", Category::Sync)
            .synonyms(&["stop fetch", "stop push", "stop pull"])
            .available(running),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}
