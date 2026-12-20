//! Repository → account bindings: keeps the session's bindings in step with the
//! workspace, and binds the active repository when the user switches account.
//!
//! The app database keeps one account per repository (`Workspace::account_binding`). The
//! session needs each binding twice: by repository id, so git network jobs in it answer with
//! the bound token, and by GitHub repository (its `github_remote`), so its screens use the
//! bound account's client. The second is known only once the repository's remotes are read,
//! so the [`Binder`] recomputes the list whenever the workspace changes or a bound
//! repository's snapshot does, and hands it to `Session::set_repository_bindings`, which
//! ignores a list equal to the last one.
//!
//! # Threading
//!
//! UI thread only. Recomputing reads models already in memory (no I/O); saving a binding
//! runs on the background executor inside `Workspace::bind_account`.

use std::collections::HashMap;

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription};
use lycoris_state::{NewNotice, RepositoryBinding, RepositoryEvent, github_remote};
use lycoris_store::{AccountKey, RepoId};

use crate::AppState;
use crate::notices;

/// Starts keeping the session's bindings in step. Call once, after the app state exists.
pub(crate) fn init(cx: &mut App) {
    let binder = cx.new(Binder::new);
    cx.set_global(BinderHandle { _binder: binder });
}

/// Binds the active repository to `account` (the account menu). The repository's screens keep
/// what they show and revalidate with the account's client; its next fetch or push answers
/// with the account's token. A failure to save is posted as a notice (the binding still holds
/// for this run). Does nothing without an active repository.
pub(crate) fn bind_active_repository(account: AccountKey, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let Some(id) = workspace.read(cx).active(cx).map(|model| model.read(cx).id) else {
        return;
    };
    let save = workspace.update(cx, |workspace, cx| {
        workspace.bind_account(id, Some(account), cx)
    });
    cx.spawn(async move |cx| {
        if let Err(error) = save.await {
            cx.update(|cx| {
                notices::post(
                    NewNotice::error("Couldn't save the repository's account").caused_by(&error),
                    cx,
                );
            });
        }
    })
    .detach();
}

/// Keeps the [`Binder`] alive for the app's lifetime.
struct BinderHandle {
    _binder: Entity<Binder>,
}

impl Global for BinderHandle {}

/// Recomputes the session's bindings when the workspace or a bound repository changes.
struct Binder {
    /// The bound repositories whose snapshots are watched (their remote may change).
    watched: HashMap<RepoId, Subscription>,
    _workspace: Subscription,
}

impl Binder {
    fn new(cx: &mut Context<'_, Self>) -> Binder {
        let workspace = AppState::global(cx).workspace.clone();
        let mut binder = Binder {
            watched: HashMap::new(),
            _workspace: cx.observe(&workspace, |binder, _, cx| binder.sync(cx)),
        };
        binder.sync(cx);
        binder
    }

    /// Hands the current bindings to the session and watches the bound repositories.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx);
        let workspace = state.workspace.read(cx);
        let mut bound = Vec::new();
        let mut bindings = Vec::new();
        for (repo, account) in workspace.account_bindings() {
            let Some(model) = workspace.repository(repo, cx) else {
                continue;
            };
            let remote = model
                .read(cx)
                .snapshot()
                .and_then(|snapshot| github_remote(&snapshot.remotes));
            bindings.push(RepositoryBinding {
                repo,
                remote,
                account: account.clone(),
            });
            bound.push((repo, model.clone()));
        }
        // The workspace keeps bindings in a map; a stable order lets the session skip a list
        // equal to the last one.
        bindings.sort_by_key(|binding| binding.repo);
        let session = state.session.clone();

        self.watched
            .retain(|repo, _| bound.iter().any(|(bound, _)| bound == repo));
        for (repo, model) in bound {
            self.watched.entry(repo).or_insert_with(|| {
                cx.subscribe(&model, |binder, _, event, cx| {
                    if let RepositoryEvent::SnapshotChanged(_) = event {
                        binder.sync(cx);
                    }
                })
            });
        }
        session.update(cx, |session, cx| {
            session.set_repository_bindings(bindings, cx);
        });
    }
}
