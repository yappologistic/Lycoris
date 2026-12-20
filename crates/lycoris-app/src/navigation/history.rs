//! [`History`]: the places the main window showed, in order, and where in that order it is
//! now. Pure data: nothing here knows a window.
//!
//! A [`Location`] is a *place* (the screen, the repository it showed and the item open in
//! it) and the *selection* there (a commit, a changed file, a pull request's tab). Places
//! are recorded as soon as they show ([`History::visit`]); a selection becomes an entry of
//! its own once it has rested ([`History::rest`]), so walking a list with the arrow keys
//! leaves one entry, not one per row.
//!
//! # Invariants
//!
//! - At most [`CAPACITY`] entries; a new one beyond that drops the oldest.
//! - Recording after going back drops the entries that were ahead, as a browser does.
//! - Two neighbouring entries are never equal.

use bstr::BString;
use lycoris_git::{Oid, RemoteRepo};
use lycoris_store::RepoId;

use crate::Screen;
use crate::screens::pull_requests::DetailTab;

/// The most entries the history holds.
pub(crate) const CAPACITY: usize = 50;

/// The item a screen shows in place of, or beside, its list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Detail {
    /// A pull request, in the Pull requests screen.
    PullRequest {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The pull request's number.
        number: u64,
    },
    /// An issue, in the Issues screen.
    Issue {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The issue's number.
        number: u64,
    },
    /// A workflow run of the screen's repository, in the Actions screen.
    Run {
        /// The run's id.
        run_id: u64,
    },
}

/// Which of the Changes screen's lists a file row is in: a partially staged file has a row
/// in each section of the split list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChangeSection {
    /// The single list of the simple mode.
    All,
    /// The split list's "Staged" section.
    Staged,
    /// The split list's "Unstaged" section.
    Unstaged,
}

/// What is selected at a place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Selection {
    /// The commit under the History list's cursor.
    Commit(Oid),
    /// The file under the Changes list's cursor.
    Path {
        /// The list the row is in.
        list: ChangeSection,
        /// The file's path in the repository.
        path: BString,
    },
    /// The tab a pull request shows.
    PullTab(DetailTab),
}

/// Somewhere the main window was.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Location {
    /// The screen.
    pub(crate) screen: Screen,
    /// The repository the screen showed, for a repository screen
    /// ([`Screen::needs_repository`]); `None` for the others, which show the same thing
    /// whichever repository is active.
    pub(crate) repo: Option<RepoId>,
    /// The item open in the screen, if any.
    pub(crate) detail: Option<Detail>,
    /// What was selected there, once known.
    pub(crate) selection: Option<Selection>,
}

impl Location {
    /// Whether `other` is the same screen, repository and item: only the selection may
    /// differ.
    pub(crate) fn same_place(&self, other: &Location) -> bool {
        self.screen == other.screen && self.repo == other.repo && self.detail == other.detail
    }
}

/// The visited locations and the one shown now.
#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    /// Oldest first.
    entries: Vec<Location>,
    /// The index of the location shown now; meaningless while `entries` is empty.
    cursor: usize,
}

impl History {
    /// The location shown now, once one was recorded.
    pub(crate) fn current(&self) -> Option<&Location> {
        self.entries.get(self.cursor)
    }

    /// How many entries are held.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is an entry before the current one.
    pub(crate) fn can_go_back(&self) -> bool {
        self.cursor > 0 && !self.entries.is_empty()
    }

    /// Whether there is an entry after the current one.
    pub(crate) fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    /// The window shows `location` now. A new place becomes the newest entry; the place
    /// already current only learns a selection it did not have. Returns whether an entry was
    /// added.
    pub(crate) fn visit(&mut self, location: Location) -> bool {
        match self.entries.get_mut(self.cursor) {
            Some(current) if current.same_place(&location) => {
                if current.selection.is_none() {
                    current.selection = location.selection;
                }
                false
            }
            _ => {
                self.push(location);
                true
            }
        }
    }

    /// The selection of `location` has rested. At the current place it fills an entry that
    /// had no selection, and otherwise becomes a new entry; at another place (the selection
    /// was made just before leaving) it is recorded like a visit. Returns whether an entry
    /// was added.
    pub(crate) fn rest(&mut self, location: Location) -> bool {
        match self.entries.get_mut(self.cursor) {
            Some(current) if *current == location => false,
            Some(current) if current.same_place(&location) && current.selection.is_none() => {
                current.selection = location.selection;
                false
            }
            _ => {
                self.push(location);
                true
            }
        }
    }

    /// Replaces the current entry with `location`: what the window really shows after a
    /// step back or forward whose entry could not be shown any more. An entry equal to a
    /// neighbour afterwards is merged with it.
    pub(crate) fn correct(&mut self, location: Location) {
        let Some(current) = self.entries.get_mut(self.cursor) else {
            self.push(location);
            return;
        };
        *current = location;
        if self.cursor > 0 && self.entries.get(self.cursor - 1) == self.entries.get(self.cursor) {
            self.entries.remove(self.cursor);
            self.cursor -= 1;
        } else if self.entries.get(self.cursor + 1) == self.entries.get(self.cursor) {
            self.entries.remove(self.cursor);
        }
    }

    /// Steps to the entry before the current one and returns it; `None` at the oldest.
    pub(crate) fn back(&mut self) -> Option<&Location> {
        if !self.can_go_back() {
            return None;
        }
        self.cursor -= 1;
        self.current()
    }

    /// Steps to the entry after the current one and returns it; `None` at the newest.
    pub(crate) fn forward(&mut self) -> Option<&Location> {
        if !self.can_go_forward() {
            return None;
        }
        self.cursor += 1;
        self.current()
    }

    /// Makes `location` the newest entry after the current one, dropping the entries that
    /// were ahead and, beyond [`CAPACITY`], the oldest.
    fn push(&mut self, location: Location) {
        if !self.entries.is_empty() {
            self.entries.truncate(self.cursor + 1);
        }
        self.entries.push(location);
        if self.entries.len() > CAPACITY {
            let excess = self.entries.len() - CAPACITY;
            self.entries.drain(..excess);
        }
        self.cursor = self.entries.len() - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(screen: Screen) -> Location {
        Location {
            screen,
            repo: None,
            detail: None,
            selection: None,
        }
    }

    fn pull(number: u64) -> Location {
        Location {
            detail: Some(Detail::PullRequest {
                repo: RemoteRepo {
                    host: "github.com".into(),
                    owner: "ada".into(),
                    name: "widgets".into(),
                },
                number,
            }),
            ..place(Screen::PullRequests)
        }
    }

    fn tab(location: Location, tab: DetailTab) -> Location {
        Location {
            selection: Some(Selection::PullTab(tab)),
            ..location
        }
    }

    #[test]
    fn back_and_forward_walk_the_visited_places() {
        let mut history = History::default();
        assert!(history.back().is_none());
        assert!(history.visit(place(Screen::Changes)));
        assert!(history.visit(place(Screen::History)));
        assert!(history.visit(pull(7)));
        assert!(!history.can_go_forward());
        assert_eq!(history.back(), Some(&place(Screen::History)));
        assert_eq!(history.back(), Some(&place(Screen::Changes)));
        assert!(history.back().is_none(), "the oldest entry stays current");
        assert_eq!(history.current(), Some(&place(Screen::Changes)));
        assert_eq!(history.forward(), Some(&place(Screen::History)));
        assert_eq!(history.forward(), Some(&pull(7)));
        assert!(history.forward().is_none());
    }

    #[test]
    fn the_same_place_again_adds_nothing() {
        let mut history = History::default();
        history.visit(pull(7));
        assert!(!history.visit(pull(7)));
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn a_new_place_after_going_back_drops_what_was_ahead() {
        let mut history = History::default();
        history.visit(place(Screen::Changes));
        history.visit(place(Screen::History));
        history.visit(pull(7));
        history.back();
        history.back();
        history.visit(place(Screen::Inbox));
        assert_eq!(history.len(), 2);
        assert!(!history.can_go_forward());
        assert_eq!(history.back(), Some(&place(Screen::Changes)));
    }

    #[test]
    fn the_fifty_first_entry_drops_the_oldest() {
        let mut history = History::default();
        for number in 1..=51 {
            history.visit(pull(number));
        }
        assert_eq!(history.len(), CAPACITY);
        assert_eq!(history.current(), Some(&pull(51)));
        let mut oldest = None;
        while let Some(location) = history.back() {
            oldest = Some(location.clone());
        }
        assert_eq!(oldest, Some(pull(2)), "pull request 1 was dropped");
    }

    #[test]
    fn a_rested_selection_is_an_entry_of_its_own_after_the_first() {
        let mut history = History::default();
        history.visit(pull(7));
        // The selection the place arrived with fills its entry.
        assert!(!history.rest(tab(pull(7), DetailTab::Conversation)));
        assert_eq!(history.len(), 1);
        assert!(history.rest(tab(pull(7), DetailTab::Files)));
        assert!(!history.rest(tab(pull(7), DetailTab::Files)), "no twins");
        assert_eq!(history.len(), 2);
        assert_eq!(history.back(), Some(&tab(pull(7), DetailTab::Conversation)));
    }

    #[test]
    fn a_visit_keeps_the_selection_its_place_already_has() {
        let mut history = History::default();
        history.visit(tab(pull(7), DetailTab::Conversation));
        history.rest(tab(pull(7), DetailTab::Files));
        // The observer sees the same place again, with the tab shown now.
        assert!(!history.visit(tab(pull(7), DetailTab::Files)));
        assert_eq!(history.len(), 2);
    }

    #[test]
    fn a_selection_that_rested_elsewhere_is_recorded_before_the_new_place() {
        let mut history = History::default();
        history.visit(tab(pull(7), DetailTab::Conversation));
        // Files was picked and the user left before it rested.
        assert!(history.rest(tab(pull(7), DetailTab::Files)));
        history.visit(place(Screen::Inbox));
        assert_eq!(history.back(), Some(&tab(pull(7), DetailTab::Files)));
    }

    #[test]
    fn a_corrected_entry_keeps_the_entries_ahead_and_merges_twins() {
        let mut history = History::default();
        history.visit(place(Screen::Changes));
        history.visit(pull(7));
        history.visit(place(Screen::Inbox));
        history.back();
        // Pull request 7 could not be shown; the list was.
        history.correct(place(Screen::PullRequests));
        assert_eq!(history.len(), 3);
        assert_eq!(history.forward(), Some(&place(Screen::Inbox)));
        history.back();
        // Now the window fell back to Changes, which is also the entry before.
        history.correct(place(Screen::Changes));
        assert_eq!(history.len(), 2);
        assert_eq!(history.current(), Some(&place(Screen::Changes)));
        assert_eq!(history.forward(), Some(&place(Screen::Inbox)));
    }
}
