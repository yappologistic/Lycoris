//! The command registry: every command the palette can run, with its title and availability.
//!
//! Each feature module registers its commands in its `init` with [`CommandRegistry::register`].
//! A command is an action plus what the palette needs to show it. Its shortcut is not stored:
//! the palette reads it from the active keymap, so user rebindings show up everywhere.
//!
//! The registry also remembers which commands ran recently, so an empty palette query lists
//! them first. Matching and ranking are the palette's (`palette::search`), which works on a
//! copy of the registry taken when it opens.

use std::rc::Rc;

use gpui::{Action, App, FocusHandle, Global, SharedString, Window};

use crate::{
    AppState,
    actions::{Quit, ResetZoom, ZoomIn, ZoomOut},
    shell::{Refresh, ToggleSidebar},
};

/// How many recently run commands the registry remembers.
const RECENT_LIMIT: usize = 5;

/// What a command is about; the shortcut sheet groups by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// The application as a whole: quit.
    Application,
    /// The window and what it shows: sidebar, zoom, refreshing the repository.
    View,
    /// Stashes: stash all changes, show, apply, pop, drop.
    Stashes,
    /// Settings: open them, search them.
    Settings,
    /// GitHub accounts: sign in.
    Accounts,
    /// Changes: staging, discarding, committing.
    Changes,
    /// Repositories: switch, add, clone, create, publish, remove, open elsewhere.
    Repository,
    /// Operations: merge, edit history, continue, skip and abort, undo and redo.
    Operations,
    /// Branches and tags: switch, create, rename, delete, rebase onto, create and push tags.
    Branches,
    /// Sync: fetch, pull, push, publish a branch, force push.
    Sync,
    /// History: show it, copy SHAs, and act on commits (reword, squash, revert, reset, ...).
    History,
    /// Pull requests and checks: create, preview, open on GitHub, re-run failed checks.
    PullRequests,
    /// Issues: show them, create one, open or filter them, create a branch for one.
    Issues,
    /// The Inbox: show it, open, mark done or read, save, unsubscribe.
    Inbox,
    /// Actions: show workflow runs, re-run, cancel or approve a run, open it on GitHub.
    Actions,
}

/// A predicate deciding whether a command can run in a window.
pub type AvailabilityPredicate = Rc<dyn Fn(&Window, &App) -> bool>;

/// A check that says why a command cannot run in a window ("No upstream branch"), or `None`
/// when it can.
pub type ReasonPredicate = Rc<dyn Fn(&Window, &App) -> Option<SharedString>>;

/// When a command can run.
#[derive(Clone)]
pub enum Availability {
    /// Always: an application-wide handler runs it.
    Always,
    /// When a view on the path from the focused element up to the window handles it.
    InFocus,
    /// When the predicate says so.
    When(AvailabilityPredicate),
    /// Unless the check gives a reason, which the palette shows when the command's title is
    /// typed exactly.
    Unless(ReasonPredicate),
}

impl std::fmt::Debug for Availability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Always => "Always",
            Self::InFocus => "InFocus",
            Self::When(_) => "When(..)",
            Self::Unless(_) => "Unless(..)",
        })
    }
}

/// One palette command.
#[derive(Debug)]
pub struct Command {
    /// The action the command dispatches.
    pub action: Box<dyn Action>,
    /// The palette label, sentence case: "Toggle sidebar".
    pub title: SharedString,
    /// Other words that should find it ("checkout" finds "Switch branch").
    pub synonyms: Vec<SharedString>,
    /// What the command is about.
    pub category: Category,
    /// When the command is listed.
    pub availability: Availability,
    /// Taken out of the palette ([`CommandRegistry::retire`]).
    retired: bool,
}

impl Command {
    /// A command that is always available.
    pub fn new(action: impl Action, title: impl Into<SharedString>, category: Category) -> Self {
        Self {
            action: Box::new(action),
            title: title.into(),
            synonyms: Vec::new(),
            category,
            availability: Availability::Always,
            retired: false,
        }
    }

    /// Adds words that should also find the command.
    #[must_use]
    pub fn synonyms(mut self, synonyms: &[&'static str]) -> Self {
        self.synonyms
            .extend(synonyms.iter().map(|word| SharedString::from(*word)));
        self
    }

    /// Sets when the command is listed.
    #[must_use]
    pub fn available(mut self, availability: Availability) -> Self {
        self.availability = availability;
        self
    }

    /// Whether the command was taken out of the palette. It keeps its place in the registry,
    /// so an index the open palette holds never names another command.
    pub fn is_retired(&self) -> bool {
        self.retired
    }

    /// Whether the command can run with focus at `focus` (the element focused before the
    /// palette opened).
    pub fn is_available(&self, focus: Option<&FocusHandle>, window: &Window, cx: &App) -> bool {
        self.unavailable(focus, window, cx).is_none()
    }

    /// `None` when the command can run with focus at `focus`; otherwise why not: the
    /// command's own reason, or `NOT_AVAILABLE` when it gives none.
    pub fn unavailable(
        &self,
        focus: Option<&FocusHandle>,
        window: &Window,
        cx: &App,
    ) -> Option<SharedString> {
        let not_here = || SharedString::from(NOT_AVAILABLE);
        match &self.availability {
            Availability::Always => None,
            Availability::InFocus => {
                let handled = focus.is_some_and(|focus| {
                    window.is_action_available_in(self.action.as_ref(), focus)
                });
                (!handled).then(not_here)
            }
            Availability::When(predicate) => (!predicate(window, cx)).then(not_here),
            Availability::Unless(check) => check(window, cx),
        }
    }
}

/// Why a command cannot run when it gives no reason of its own.
pub(crate) const NOT_AVAILABLE: &str = "Not available right now";

/// Every registered command, in registration order, and the recently run ones.
/// A GPUI global; feature modules add their commands in `init`.
#[derive(Debug, Default)]
pub struct CommandRegistry {
    commands: Vec<Command>,
    /// Their actions, most recent first.
    recent: Vec<Box<dyn Action>>,
}

impl Global for CommandRegistry {}

impl CommandRegistry {
    /// Adds `command` to the registry, creating the registry if needed.
    pub fn register(command: Command, cx: &mut App) {
        cx.default_global::<Self>().commands.push(command);
    }

    /// Takes the commands that dispatch an action like `action` out of the palette.
    pub fn retire(action: &dyn Action, cx: &mut App) {
        let registry = cx.default_global::<Self>();
        for command in &mut registry.commands {
            if command.action.partial_eq(action) {
                command.retired = true;
            }
        }
        registry.recent.retain(|recent| !recent.partial_eq(action));
    }

    /// Every registered command, in registration order, retired ones included.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// The command at `index` in [`Self::commands`].
    pub fn command(&self, index: usize) -> Option<&Command> {
        self.commands.get(index)
    }

    /// Remembers that the command dispatching `action` ran, for the empty-query list.
    pub fn record_run(&mut self, action: &dyn Action) {
        self.recent.retain(|recent| !recent.partial_eq(action));
        self.recent.insert(0, action.boxed_clone());
        self.recent.truncate(RECENT_LIMIT);
    }

    /// The command's place among the recently run ones (0 = most recent), or `None`.
    pub fn recency(&self, action: &dyn Action) -> Option<usize> {
        self.recent
            .iter()
            .position(|recent| recent.partial_eq(action))
    }
}

/// Registers the application frame's own commands.
pub(crate) fn init(cx: &mut App) {
    for command in [
        Command::new(ToggleSidebar, "Toggle sidebar", Category::View)
            .synonyms(&["collapse sidebar", "rail", "hide sidebar"])
            .available(Availability::InFocus),
        Command::new(ZoomIn, "Zoom in", Category::View).synonyms(&["larger text", "font size"]),
        Command::new(ZoomOut, "Zoom out", Category::View).synonyms(&["smaller text", "font size"]),
        Command::new(ResetZoom, "Reset zoom", Category::View)
            .synonyms(&["actual size", "font size"]),
        Command::new(Quit, "Quit Lycoris", Category::Application).synonyms(&["exit", "close"]),
        Command::new(Refresh, "Refresh repository", Category::View)
            .synonyms(&["reload", "rescan", "status"])
            .available(Availability::When(Rc::new(|_, cx| {
                AppState::global(cx).workspace.read(cx).active(cx).is_some()
            }))),
    ] {
        CommandRegistry::register(command, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_commands_are_ordered_and_bounded() {
        let mut registry = CommandRegistry::default();
        let actions: [&dyn Action; 6] = [
            &Quit,
            &ZoomIn,
            &ZoomOut,
            &ResetZoom,
            &ToggleSidebar,
            &gpui::NoAction,
        ];
        for action in actions {
            registry.record_run(action);
        }
        assert_eq!(registry.recent.len(), RECENT_LIMIT);
        assert_eq!(registry.recency(&gpui::NoAction), Some(0));
        assert_eq!(registry.recency(&ZoomIn), Some(4));
        assert_eq!(registry.recency(&Quit), None, "the oldest entry is dropped");

        registry.record_run(&ZoomIn);
        assert_eq!(
            registry.recency(&ZoomIn),
            Some(0),
            "running again moves it to the front"
        );
        assert_eq!(registry.recent.len(), RECENT_LIMIT, "without a duplicate");
    }
}
