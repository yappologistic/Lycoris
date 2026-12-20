//! Navigation in the main window: reaching it from code that has none, and going back and
//! forward through the places it showed.
//!
//! # Reaching the main window
//!
//! Workspace keys (Ctrl+B, Ctrl+Shift+N, Ctrl+Shift+↑) run global handlers, which get the
//! application but no window, while the window is still dispatching the key. [`in_main_window`]
//! defers the work until that dispatch ends, then runs it inside the main window; [`navigate`]
//! shows a screen that way. Views inside the main window may call
//! [`Shell::navigate`](crate::Shell::navigate) on the shell directly.
//!
//! # Back and forward
//!
//! `Alt+←` and `Alt+→` ([`GoBack`], [`GoForward`]) and the mouse's back and forward buttons
//! walk the last [`history::CAPACITY`] places: the screen, the repository it showed, the
//! pull request, issue or run open in it, and the selection there (History's commit,
//! Changes' file, a pull request's tab).
//!
//! - **Places record themselves.** The history watches the shell and the screens that open
//!   an item, and reads where the window is once per update cycle (`place::current`), after
//!   the update that changed it has ended. Opening a pull request from the Inbox is one
//!   entry, however many steps the opening took, and no opener has to say what it did.
//! - **Selections are reported by their owner** with [`selection_changed`]. A selection
//!   becomes an entry once it has rested [`SELECTION_REST`]; leaving the place sooner records
//!   it at once, so going back returns to exactly what was left.
//! - **Going back draws at once.** Screens keep their views, and the pull requests and
//!   issues opened lately are kept whole (`RecentDetails`), so a restored place is drawn
//!   complete, scrolled where it was, in its first frame, before any request.
//! - **A step never rewrites the history.** After a step, what the window then shows is
//!   taken as the entry stepped to: a place that can no longer be shown (its repository was
//!   removed, the account signed out) corrects that entry and keeps the ones ahead.
//!
//! # Threading
//!
//! Everything here runs on the UI thread and reads only what views already hold. The one
//! timer is the selection's rest, which exists only between a selection and its entry.

mod history;
pub(crate) mod links;
mod place;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyView, AnyWeakView, App, EntityId, Global, Subscription, Task, Window, actions};
use lycoris_store::RepoId;

pub(crate) use history::{ChangeSection, Selection};
use history::{History, Location};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::{AppState, Screen, Shell};

actions!(
    navigation,
    [
        /// Returns to the place shown before this one (Alt+←, the mouse's back button).
        GoBack,
        /// Returns to the place shown before the last step back (Alt+→, the mouse's forward
        /// button).
        GoForward,
    ]
);

/// How long a selection stays put before it becomes a history entry.
pub const SELECTION_REST: Duration = Duration::from_millis(500);

/// A way through the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    /// To the place shown before.
    Back,
    /// To the place left by the last step back.
    Forward,
}

/// The main window's navigation history and what feeds it.
#[derive(Default)]
struct Navigation {
    history: History,
    /// The last selection each screen reported, per repository: what a place's entry starts
    /// with when the window comes back to it another way.
    latest: HashMap<(Screen, Option<RepoId>), Selection>,
    /// A reported selection waiting out [`SELECTION_REST`], with its timer.
    resting: Option<(Location, Task<()>)>,
    /// A read of the window's place is already queued for the end of this update cycle.
    read_queued: bool,
    /// A step back or forward was just made: the next read is what that entry became.
    settling: bool,
    /// Whether the window shows a conversation (see [`note_conversation`]).
    conversation: bool,
    /// The shells and the screens that open an item, watched for changes of place, by entity.
    /// A shell's entry goes when the shell is released; any other entry whose entity was
    /// released goes when the next shell or screen is watched. So windows reopened from
    /// background mode and rebuilt screens do not pile up.
    watched: HashMap<EntityId, Watched>,
}

/// A shell or screen the history watches, and the subscription that does it.
struct Watched {
    view: AnyWeakView,
    _subscription: Subscription,
}

impl Global for Navigation {}

/// Starts the history and registers [`GoBack`] and [`GoForward`].
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Navigation::default());
    cx.observe_new(|_: &mut Shell, _, cx| {
        let shell = cx.entity();
        let watch = App::observe(cx, &shell, |_, cx| place_may_have_changed(cx));
        let watched = Watched {
            view: AnyView::from(shell.clone()).downgrade(),
            _subscription: watch,
        };
        let id = shell.entity_id();
        let entries = &mut cx.global_mut::<Navigation>().watched;
        // A window reopened from background mode replaces a shell released by now.
        entries.retain(|_, entry| entry.view.upgrade().is_some());
        entries.insert(id, watched);
        // A closed window's shell may outlive the next one's start: its watch goes when the
        // shell does.
        cx.on_release(move |_, cx| {
            if cx.has_global::<Navigation>() {
                cx.global_mut::<Navigation>().watched.remove(&id);
            }
        })
        .detach();
        place_may_have_changed(cx);
    })
    .detach();
    cx.on_action(|_: &GoBack, cx| {
        in_main_window(cx, |window, cx| go(Direction::Back, window, cx));
    });
    cx.on_action(|_: &GoForward, cx| {
        in_main_window(cx, |window, cx| go(Direction::Forward, window, cx));
    });
    // Find in the conversation shown: the pull request's or the issue's timeline.
    cx.on_action(|_: &crate::conversation::Find, cx| {
        in_main_window(cx, |window, cx| {
            if let Some(timeline) = place::shown_timeline(cx) {
                timeline.update(cx, |timeline, cx| timeline.open_find(window, cx));
            }
        });
    });
    let can = |direction: Direction| {
        Availability::When(Rc::new(move |_: &Window, cx: &App| can_go(direction, cx)))
    };
    let commands = [
        Command::new(GoBack, "Go back", Category::View)
            .synonyms(&["previous place", "navigate back", "history back"])
            .available(can(Direction::Back)),
        Command::new(GoForward, "Go forward", Category::View)
            .synonyms(&["next place", "navigate forward", "history forward"])
            .available(can(Direction::Forward)),
        Command::new(
            crate::conversation::Find,
            "Find in conversation",
            Category::View,
        )
        .synonyms(&["search comments", "find in pull request", "find in issue"])
        // Read from what was noted, never from the views: the palette asks this while the
        // shell is being updated, when the shell cannot be read.
        .available(Availability::When(Rc::new(|_: &Window, cx: &App| {
            shows_conversation(cx)
        }))),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// Runs `f` inside the main window once the current update ends, so it works from global
/// handlers and from the main window's own handlers alike. Returns `false` when there is no
/// main window (it has not opened yet, or was closed); `f` then never runs.
pub(crate) fn in_main_window(
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) + 'static,
) -> bool {
    let Some(window) = AppState::global(cx).main_window() else {
        tracing::debug!("no main window to run in");
        return false;
    };
    cx.defer(move |cx| {
        // The window may have closed in the meantime; then there is nothing to do.
        let _ = window.update(cx, |_, window, cx| f(window, cx));
    });
    true
}

/// Shows `screen` in the main window and focuses it, once the current update ends. Returns
/// `false` when there is no main window.
pub fn navigate(screen: Screen, cx: &mut App) -> bool {
    in_main_window(cx, move |window, cx| {
        if let Some(shell) = AppState::global(cx).shell() {
            shell.update(cx, |shell, cx| shell.navigate(screen, window, cx));
        }
    })
}

/// Whether there is a place to go to in `direction`.
fn can_go(direction: Direction, cx: &App) -> bool {
    cx.try_global::<Navigation>()
        .is_some_and(|navigation| match direction {
            Direction::Back => navigation.history.can_go_back(),
            Direction::Forward => navigation.history.can_go_forward(),
        })
}

/// Whether the main window shows a conversation, as last noted. Reads no view, so it is
/// safe inside any update.
fn shows_conversation(cx: &App) -> bool {
    cx.try_global::<Navigation>()
        .is_some_and(|navigation| navigation.conversation)
}

/// Notes whether the window shows a conversation now. It reads the shell and the screen
/// shown, so it is only called once an update cycle has ended.
fn note_conversation(cx: &mut App) {
    let shown = place::shown_timeline(cx).is_some();
    cx.global_mut::<Navigation>().conversation = shown;
}

/// How many places the history holds (tests).
pub fn history_len(cx: &App) -> usize {
    cx.try_global::<Navigation>()
        .map_or(0, |navigation| navigation.history.len())
}

/// The mouse's back or forward button was pressed on the shell: steps once the press has
/// been dispatched.
pub(crate) fn mouse_button(direction: Direction, cx: &mut App) {
    in_main_window(cx, move |window, cx| go(direction, window, cx));
}

/// `screen` selected `selection` (a commit, a changed file, a pull request's tab). It is
/// remembered as the screen's latest and becomes a history entry once it has rested
/// [`SELECTION_REST`], or at once when the place is left sooner. Safe to call from inside any
/// update: the place is read after the update ends.
pub(crate) fn selection_changed(screen: Screen, selection: Selection, cx: &mut App) {
    if !cx.has_global::<Navigation>() {
        return;
    }
    cx.defer(move |cx| {
        // A pull request's tab decides whether its conversation shows.
        note_conversation(cx);
        let repo = place::repository_of(screen, cx);
        cx.global_mut::<Navigation>()
            .latest
            .insert((screen, repo), selection.clone());
        // A selection in a screen that is not the one shown (a list refreshing in the
        // background) is only remembered.
        let Some(mut location) = current(cx).filter(|location| location.screen == screen) else {
            return;
        };
        location.selection = Some(selection);
        let timer = cx.spawn(async move |cx| {
            cx.background_executor().timer(SELECTION_REST).await;
            cx.update(|cx| {
                let navigation = cx.global_mut::<Navigation>();
                if let Some((location, _)) = navigation.resting.take() {
                    navigation.history.rest(location);
                }
            });
        });
        cx.global_mut::<Navigation>().resting = Some((location, timer));
    });
}

/// Where the window is: its place as the views show it, with the selection the place shows
/// itself (a pull request's tab) or the one its screen reported last.
fn current(cx: &App) -> Option<Location> {
    let mut location = place::current(cx)?;
    if location.selection.is_none() {
        location.selection = cx
            .global::<Navigation>()
            .latest
            .get(&(location.screen, location.repo))
            .cloned();
    }
    Some(location)
}

/// Something that decides the window's place changed (the shell, a screen with an item
/// open): reads the place once this update cycle has ended, however many changes it holds.
fn place_may_have_changed(cx: &mut App) {
    let navigation = cx.global_mut::<Navigation>();
    if std::mem::replace(&mut navigation.read_queued, true) {
        return;
    }
    cx.defer(|cx| {
        cx.global_mut::<Navigation>().read_queued = false;
        watch_screens(cx);
        note_conversation(cx);
        let Some(location) = current(cx) else {
            return;
        };
        let navigation = cx.global_mut::<Navigation>();
        let same_place = navigation
            .history
            .current()
            .is_some_and(|entry| entry.same_place(&location));
        if std::mem::take(&mut navigation.settling) {
            if !same_place {
                navigation.history.correct(location);
            }
            return;
        }
        if same_place {
            return;
        }
        // The place is being left: a selection still resting there is part of what Back
        // returns to.
        if let Some((resting, _)) = navigation.resting.take() {
            navigation.history.rest(resting);
        }
        navigation.history.visit(location);
    });
}

/// Watches the screens that open an item (built on their first visit), so opening or
/// closing one is seen, and forgets the shells and screens released since the last call.
fn watch_screens(cx: &mut App) {
    let mut watched = std::mem::take(&mut cx.global_mut::<Navigation>().watched);
    watched.retain(|_, entry| entry.view.upgrade().is_some());
    let known: HashSet<EntityId> = watched.keys().copied().collect();
    for (view, watch) in place::watch_screens(&known, cx, place_may_have_changed) {
        let entry = Watched {
            view: view.downgrade(),
            _subscription: watch,
        };
        watched.insert(view.entity_id(), entry);
    }
    cx.global_mut::<Navigation>().watched = watched;
}

/// How many shells and screens the history watches (tests): the live ones, plus those
/// released since the place was last read.
pub fn watched_len(cx: &App) -> usize {
    cx.try_global::<Navigation>()
        .map_or(0, |navigation| navigation.watched.len())
}

/// Steps through the history in `direction` and shows the entry stepped to. Nothing happens
/// at either end.
fn go(direction: Direction, window: &mut Window, cx: &mut App) {
    let navigation = cx.global_mut::<Navigation>();
    // What is selected now belongs to the entry being left.
    if let Some((resting, _)) = navigation.resting.take() {
        navigation.history.rest(resting);
    }
    let target = match direction {
        Direction::Back => navigation.history.back(),
        Direction::Forward => navigation.history.forward(),
    }
    .cloned();
    let Some(target) = target else {
        return;
    };
    navigation.settling = true;
    place::show(&target, window, cx);
    place_may_have_changed(cx);
}
