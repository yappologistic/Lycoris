//! Undo and redo: Ctrl+Z and Ctrl+Shift+Z, the Undo button of every toast that
//! offers one, and the toasts that report an undo or a redo.
//!
//! - [`Undo`] and [`Redo`] run `RepositoryModel::{undo, redo}` on the active repository. An
//!   undo that worked posts "Undid the merge" with a Redo button; a redo posts "Redid the
//!   merge" with Undo. A refusal is posted by the model with its reason; "Nothing to undo"
//!   says so.
//! - Undoing a commit (or amend, merge, rebase, history edit, cherry-pick, revert) that the
//!   branch's upstream already has asks first, in a dialog: "Already pushed; undoing will
//!   require a force push". "Undo locally" (Enter) undoes it; Cancel
//!   leaves everything as it was. The toast's Undo button asks the same way.
//! - A toast's Undo acts only while its entry is still the newest operation of its
//!   repository, and only once the repository's queued jobs have finished; otherwise it says
//!   what came after instead of undoing something else. Redo on a toast likewise needs its
//!   undo to be the newest entry.
//! - Only one undo offer shows at a time: posting a toast with Undo or Redo dismisses the
//!   older ones, whichever feature posted them.
//! - Every Undo button is handled here. A git operation's toast carries
//!   `NoticeAction::Undo(entry)` (`NewNotice::undo`); a change Lycoris makes outside git, which
//!   has no oplog entry (removing a repository from the list), is posted with
//!   `post_with_undo` and its Undo runs the closure given there, once, while its toast shows.
//!
//! - The undo history and "Restore to before this" (several operations taken back as one)
//!   are in [`history_panel`].
//!
//! # Threading
//!
//! Undo and redo are jobs on the repository's queue; the newest-entry check reads the data
//! database in the background.

mod actions;
pub mod history_panel;

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, Global, Subscription, Window};
use lycoris_git::OpKind;
use lycoris_state::{
    NewNotice, Notice, NoticeAction, NoticeCenter, NoticeEvent, NoticeId, Placement,
    RepositoryModel, TaskState, UndoOutcome,
};
use lycoris_store::OplogId;

pub use actions::{Redo, Undo};
pub use history_panel::{ShowUndoHistory, UndoHistoryPanel};

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::operations::active_model;
use crate::operations::dialog::ConfirmDialog;

/// The label of the Redo button on an "Undid …" toast.
pub const REDO: &str = "Redo";

/// The label (and handler name) of the Undo button of a toast posted with [`post_with_undo`].
const RESTORE: &str = "Undo";

/// What the Undo button of a [`post_with_undo`] toast runs.
type Restore = Box<dyn FnOnce(&mut Window, &mut App)>;

/// The sentence the pushed-undo dialog says.
pub const PUSHED_WARNING: &str = "Already pushed; undoing will require a force push.";

/// Registers the actions' handlers, the toast buttons and the palette commands, and starts
/// replacing older undo toasts. Called from [`crate::init`] before the keymap loads.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Undo, cx| {
        in_main_window(cx, |window, cx| {
            if let Some(model) = active_model(cx) {
                undo(&model, window, cx);
            }
        });
    });
    cx.on_action(|_: &Redo, cx| {
        in_main_window(cx, |window, cx| {
            if let Some(model) = active_model(cx) {
                redo(&model, window, cx);
            }
        });
    });
    notices::register(
        HandlerKind::Undo,
        |notice, action, window, cx| {
            if let NoticeAction::Undo(entry) = action {
                undo_from_toast(notice, *entry, window, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(REDO.into()),
        |notice, _, window, cx| redo_from_toast(notice, window, cx),
        cx,
    );
    notices::register(
        HandlerKind::Custom(RESTORE.into()),
        |notice, _, window, cx| restore_from_toast(notice, window, cx),
        cx,
    );
    UndoToasts::install(cx);
    history_panel::init(cx);
    CommandRegistry::register(
        Command::new(Undo, "Undo", Category::Operations)
            .synonyms(&["undo last operation", "revert last action"])
            .available(Availability::When(Rc::new(|_, cx| {
                active_model(cx).is_some()
            }))),
        cx,
    );
    CommandRegistry::register(
        Command::new(Redo, "Redo", Category::Operations)
            .synonyms(&["redo last undo"])
            .available(Availability::When(Rc::new(|_, cx| {
                active_model(cx).is_some_and(|model| model.read(cx).can_redo())
            }))),
        cx,
    );
}

/// Undoes the newest operation in `model`'s repository and reports it.
pub fn undo(model: &Entity<RepositoryModel>, window: &mut Window, cx: &mut App) {
    reverse(model, Direction::Undo, window, cx);
}

/// Redoes the newest undo of this session in `model`'s repository and reports it.
pub fn redo(model: &Entity<RepositoryModel>, window: &mut Window, cx: &mut App) {
    reverse(model, Direction::Redo, window, cx);
}

/// Posts `notice` as a toast with an Undo button that runs `restore`: the undo offer for a
/// change Lycoris made outside git, which has no oplog entry to undo (removing a repository
/// from the list). Like every undo offer it replaces the older ones; `restore` runs at most
/// once, and only while the toast shows.
pub(crate) fn post_with_undo(
    notice: NewNotice,
    restore: impl FnOnce(&mut Window, &mut App) + 'static,
    cx: &mut App,
) -> NoticeId {
    let id = notices::post(notice.action(NoticeAction::Custom(RESTORE.into())), cx);
    if cx.has_global::<UndoToasts>() {
        cx.global_mut::<UndoToasts>()
            .restore
            .insert(id, Box::new(restore));
    }
    id
}

/// What the user reads for an operation of `kind`: "Undid the merge", "Redid deleting the
/// branch".
pub fn operation_noun(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Commit => "the commit",
        OpKind::Amend => "the amend",
        OpKind::Discard => "the discard",
        OpKind::Ignore => "the ignore",
        OpKind::BranchCreate => "creating the branch",
        OpKind::BranchRename => "renaming the branch",
        OpKind::BranchDelete => "deleting the branch",
        OpKind::Checkout => "the checkout",
        OpKind::StashPop => "the stash pop",
        OpKind::StashDrop => "the stash drop",
        OpKind::StashApply => "the stash apply",
        OpKind::TagCreate => "creating the tag",
        OpKind::TagDelete => "deleting the tag",
        OpKind::Reset => "the reset",
        OpKind::FastForward => "the fast-forward",
        OpKind::Merge => "the merge",
        OpKind::Rebase => "the rebase",
        OpKind::HistoryEdit => "the history edit",
        OpKind::CherryPick => "the cherry-pick",
        OpKind::Revert => "the revert",
        OpKind::MoveCommits => "moving the commits",
        OpKind::Resolve => "the resolution",
        OpKind::RestoreFile => "restoring the file",
        OpKind::ApplyPatch => "applying the patch",
        OpKind::Stage => "the staging change",
        OpKind::Undo => "an undo",
        OpKind::Restore => "the restore",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Undo,
    /// Undo after the user agreed that the commits were pushed ("Undo locally").
    UndoPushed,
    Redo,
}

fn reverse(model: &Entity<RepositoryModel>, direction: Direction, _: &mut Window, cx: &mut App) {
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| match direction {
        Direction::Undo => model.undo(cx),
        Direction::UndoPushed => model.undo_pushed(cx),
        Direction::Redo => model.redo(cx),
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        // Failures are posted by the queue, refusals by the model.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let notice = match (outcome.value, direction) {
                (UndoOutcome::Pushed { kind }, _) => {
                    confirm_pushed(model, kind, cx);
                    return;
                }
                (UndoOutcome::Undone { kind, entry }, Direction::Undo | Direction::UndoPushed) => {
                    let notice = NewNotice::success(format!("Undid {}", operation_noun(kind)))
                        .action(NoticeAction::Custom(REDO.into()))
                        .scope(repo);
                    let id = notices::post(notice, cx);
                    UndoToasts::remember_redo(id, entry, cx);
                    return;
                }
                (UndoOutcome::Undone { kind, entry }, Direction::Redo) => {
                    NewNotice::success(format!("Redid {}", operation_noun(kind))).undo(entry)
                }
                (UndoOutcome::Nothing, Direction::Undo | Direction::UndoPushed) => {
                    NewNotice::info("Nothing to undo")
                }
                (UndoOutcome::Nothing, Direction::Redo) => NewNotice::info("Nothing to redo"),
                (UndoOutcome::Blocked(_), _) => return,
            };
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

/// Asks before undoing `kind` whose commits the upstream already has; "Undo locally" undoes
/// it anyway in `model`'s repository.
fn confirm_pushed(model: Entity<RepositoryModel>, kind: OpKind, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        ConfirmDialog::open(
            format!("Undo {}?", operation_noun(kind)),
            PUSHED_WARNING,
            "Undo locally",
            move |window, cx| reverse(&model, Direction::UndoPushed, window, cx),
            window,
            cx,
        );
    });
}

/// The Undo button of a toast: undoes when `entry` is still the newest operation.
fn undo_from_toast(notice: &Notice, entry: OplogId, window: &mut Window, cx: &mut App) {
    let Some(model) = notice_model(notice, cx) else {
        return;
    };
    when_newest(&model, entry, Direction::Undo, window, cx);
}

/// The Redo button of an "Undid …" toast: redoes when its undo is still the newest entry.
fn redo_from_toast(notice: &Notice, window: &mut Window, cx: &mut App) {
    let entry = cx
        .try_global::<UndoToasts>()
        .and_then(|toasts| toasts.redo.get(&notice.id).copied());
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));
    let (Some(entry), Some(model)) = (entry, notice_model(notice, cx)) else {
        return;
    };
    when_newest(&model, entry, Direction::Redo, window, cx);
}

/// The Undo button of a [`post_with_undo`] toast: dismisses it and runs its restore.
fn restore_from_toast(notice: &Notice, window: &mut Window, cx: &mut App) {
    let restore = if cx.has_global::<UndoToasts>() {
        cx.global_mut::<UndoToasts>().restore.remove(&notice.id)
    } else {
        None
    };
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));
    if let Some(restore) = restore {
        restore(window, cx);
    }
}

/// Undoes or redoes in `model`'s repository if `entry` is still its newest oplog entry and no
/// job is queued there; otherwise says why not.
fn when_newest(
    model: &Entity<RepositoryModel>,
    entry: OplogId,
    direction: Direction,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let verb = match direction {
        Direction::Undo | Direction::UndoPushed => "undo",
        Direction::Redo => "redo",
    };
    let busy = AppState::global(cx)
        .tasks
        .read(cx)
        .tasks()
        .find(|task| {
            task.repo == repo && matches!(task.state, TaskState::Queued | TaskState::Running { .. })
        })
        .map(|task| task.label.clone());
    if let Some(label) = busy {
        notices::post(
            NewNotice::info(format!("Wait for “{label}” to finish, then {verb}")).scope(repo),
            cx,
        );
        return;
    }
    let db = AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .db
        .clone();
    let read = cx.background_spawn(async move { db.oplog(repo, 1) });
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let newest = read.await;
        let _ = window_handle.update(cx, |_, window, cx| match newest {
            Ok(entries) => match entries.first() {
                Some(newest) if newest.id == entry => match direction {
                    Direction::Undo | Direction::UndoPushed => undo(&model, window, cx),
                    Direction::Redo if model.read(cx).can_redo() => redo(&model, window, cx),
                    Direction::Redo => {
                        notices::post(NewNotice::info("Nothing to redo").scope(repo), cx);
                    }
                },
                newest => {
                    let since = newest
                        .and_then(|newest| OpKind::from_name(&newest.kind))
                        .map_or("something else", operation_noun);
                    notices::post(
                        NewNotice::info(format!(
                            "Can't {verb} that anymore: {since} came after it"
                        ))
                        .scope(repo),
                        cx,
                    );
                }
            },
            Err(error) => {
                notices::post(
                    NewNotice::error("Can't read the undo history")
                        .caused_by(&error)
                        .scope(repo),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// The repository a toast is about: its scope, else the active repository.
fn notice_model(notice: &Notice, cx: &App) -> Option<Entity<RepositoryModel>> {
    match notice.scope {
        Some(repo) => AppState::global(cx)
            .workspace
            .read(cx)
            .repository(repo, cx)
            .cloned(),
        None => active_model(cx),
    }
}

/// Whether `notice` is a toast offering Undo or Redo.
fn offers_undo(notice: &Notice) -> bool {
    notice.placement == Placement::Toast
        && (notice.undo.is_some()
            || notice.actions.iter().any(|action| {
                matches!(action, NoticeAction::Custom(name) if name == REDO || name == RESTORE)
            }))
}

/// What the Undo and Redo buttons showing act on, and the subscription that keeps one undo
/// offer at a time.
struct UndoToasts {
    /// The undo entry each "Undid …" toast's Redo button redoes.
    redo: HashMap<NoticeId, OplogId>,
    /// What each [`post_with_undo`] toast's Undo button runs.
    restore: HashMap<NoticeId, Restore>,
    _notices: Subscription,
}

impl Global for UndoToasts {}

impl UndoToasts {
    fn install(cx: &mut App) {
        let notices = AppState::global(cx).notices.clone();
        let subscription = cx.subscribe(&notices, |notices, event, cx| {
            Self::on_notice_event(&notices, event, cx);
        });
        cx.set_global(UndoToasts {
            redo: HashMap::new(),
            restore: HashMap::new(),
            _notices: subscription,
        });
    }

    fn remember_redo(notice: NoticeId, entry: OplogId, cx: &mut App) {
        if cx.has_global::<UndoToasts>() {
            cx.global_mut::<UndoToasts>().redo.insert(notice, entry);
        }
    }

    fn on_notice_event(notices: &Entity<NoticeCenter>, event: &NoticeEvent, cx: &mut App) {
        match *event {
            NoticeEvent::Posted(id) => {
                let replaces = notices.read(cx).get(id).is_some_and(offers_undo);
                if replaces {
                    notices.update(cx, |notices, cx| {
                        notices.dismiss_where(|notice| notice.id != id && offers_undo(notice), cx);
                    });
                }
            }
            NoticeEvent::Dismissed(id) => {
                if cx.has_global::<UndoToasts>() {
                    let toasts = cx.global_mut::<UndoToasts>();
                    toasts.redo.remove(&id);
                    toasts.restore.remove(&id);
                }
            }
            NoticeEvent::Repeated(_) => {}
        }
    }
}
