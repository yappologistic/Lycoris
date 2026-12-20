//! The commit box's notes: short facts about the commit about to be made, stacked above the
//! summary field, worst first.
//!
//! Each check owns one slot ([`NoteSource`]) and replaces its note whenever it learns
//! something new; a check that finds nothing clears its slot. A note is one sentence with up
//! to two actions ("Use 1+ada@users.noreply.github.com", "Create a branch and commit there").
//!
//! Notes never hold up the commit button: every check reads off the UI thread and posts its
//! note when it is done, while the button follows the staging state in the frame it changes.
//! Only a note whose level is [`NoteLevel::Blocks`] disables the button, and its sentence is
//! the button's tooltip; every other note is advice. The branch-rules note is read from the
//! rules cache while drawing (it is in memory), the others are stored here by the composer.
//!
//! The stack has a ceiling: the [`SHOWN`] worst notes are drawn and the rest fold behind one
//! small button ("2 more notes") that unfolds them in place and folds them again ("Show
//! fewer notes"). Five notes of two or three lines each would otherwise leave a short window
//! (800×500) about one row of the file list. A blocking note sorts first, so it is never
//! among the folded ones while a milder note shows.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, ButtonSize, Icon, StyledExt as _};

/// How much a note matters. Declared worst first: the stack is sorted by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NoteLevel {
    /// Committing now would fail on GitHub's side for certain (a file over GitHub's size
    /// limit): the button is disabled with the note's sentence as its reason.
    Blocks,
    /// The commit works, but GitHub will treat it differently than the user expects.
    Warns,
    /// Worth knowing; nothing goes wrong.
    Informs,
}

/// The check a note comes from: one note per check at most. Declaration order breaks ties
/// between notes of the same level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NoteSource {
    /// A staged file GitHub will refuse or warn about for its size.
    LargeFiles,
    /// A rule keeps direct pushes off the current branch.
    BranchRules,
    /// The commit email is not one of the account's verified emails.
    Attribution,
    /// A co-author GitHub will not recognise.
    CoAuthors,
    /// The signing key is not on the account.
    Signing,
}

impl NoteSource {
    /// The stable part of the note's element ids: `commit-note-<name>`.
    fn name(self) -> &'static str {
        match self {
            NoteSource::LargeFiles => "large-files",
            NoteSource::BranchRules => "branch-rules",
            NoteSource::Attribution => "attribution",
            NoteSource::CoAuthors => "co-authors",
            NoteSource::Signing => "signing",
        }
    }
}

/// A button on a note.
#[derive(Clone)]
pub(crate) struct NoteAction {
    /// Part of the button's element id: `commit-note-<source>-<id>`.
    pub(crate) id: &'static str,
    pub(crate) label: SharedString,
    pub(crate) run: Rc<NoteRun>,
}

/// What a note's button does when clicked.
pub(crate) type NoteRun = dyn Fn(&mut Window, &mut App);

impl NoteAction {
    pub(crate) fn new(
        id: &'static str,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> NoteAction {
        NoteAction {
            id,
            label: label.into(),
            run: Rc::new(run),
        }
    }
}

impl std::fmt::Debug for NoteAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteAction")
            .field("id", &self.id)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// One note.
#[derive(Clone, Debug)]
pub(crate) struct CommitNote {
    pub(crate) source: NoteSource,
    pub(crate) level: NoteLevel,
    /// One sentence, no full stop: "GitHub won't link these commits to @ada".
    pub(crate) text: SharedString,
    /// At most two; the first is the suggested way out.
    pub(crate) actions: Vec<NoteAction>,
}

impl CommitNote {
    pub(crate) fn new(
        source: NoteSource,
        level: NoteLevel,
        text: impl Into<SharedString>,
    ) -> CommitNote {
        CommitNote {
            source,
            level,
            text: text.into(),
            actions: Vec::new(),
        }
    }

    /// Adds a button; past two, the extra ones are dropped (the column is narrow).
    #[must_use]
    pub(crate) fn action(mut self, action: NoteAction) -> CommitNote {
        debug_assert!(
            self.actions.len() < 2,
            "a commit note has at most two actions"
        );
        if self.actions.len() < 2 {
            self.actions.push(action);
        }
        self
    }
}

/// The notes of the repository on screen, one per [`NoteSource`].
#[derive(Clone, Debug, Default)]
pub(crate) struct CommitNotes {
    notes: Vec<CommitNote>,
}

impl CommitNotes {
    /// Replaces `source`'s note (`None` clears it). Returns whether anything changed, so the
    /// caller redraws only then.
    pub(crate) fn set(&mut self, source: NoteSource, note: Option<CommitNote>) -> bool {
        debug_assert!(note.as_ref().is_none_or(|note| note.source == source));
        let old = self.notes.iter().position(|note| note.source == source);
        let changed = match (old, &note) {
            (None, None) => false,
            (Some(index), Some(new)) => {
                let Some(old) = self.notes.get(index) else {
                    return false;
                };
                old.level != new.level
                    || old.text != new.text
                    || old.actions.len() != new.actions.len()
                    || old
                        .actions
                        .iter()
                        .zip(&new.actions)
                        .any(|(a, b)| a.id != b.id || a.label != b.label)
            }
            _ => true,
        };
        if let Some(index) = old {
            self.notes.remove(index);
        }
        self.notes.extend(note);
        changed
    }

    /// Forgets every note (another repository is on screen).
    pub(crate) fn clear(&mut self) {
        self.notes.clear();
    }

    /// The stored notes and `extra` (notes read while drawing), worst first; ties keep
    /// [`NoteSource`] order.
    pub(crate) fn stack(&self, extra: impl IntoIterator<Item = CommitNote>) -> Vec<CommitNote> {
        let mut stack: Vec<CommitNote> = self.notes.iter().cloned().chain(extra).collect();
        stack.sort_by_key(|note| (note.level, note.source as u8));
        stack
    }

    /// The first note that disables the commit button, among the stored ones.
    pub(crate) fn blocking(&self) -> Option<&CommitNote> {
        self.notes
            .iter()
            .filter(|note| note.level == NoteLevel::Blocks)
            .min_by_key(|note| note.source as u8)
    }
}

/// How many notes the folded stack draws: the worst ones.
pub(crate) const SHOWN: usize = 2;

/// Whether a stack past its ceiling draws only its worst notes or all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fold {
    /// The [`SHOWN`] worst notes, and a count of the rest.
    #[default]
    Folded,
    /// Every note.
    Unfolded,
}

impl Fold {
    /// The other state: what a click on the fold button asks for.
    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Folded => Self::Unfolded,
            Self::Unfolded => Self::Folded,
        }
    }
}

/// How many notes of a stack of `count` are drawn, and the fold button's label: `None`
/// when the stack fits without one.
pub(crate) fn fold(count: usize, state: Fold) -> (usize, Option<String>) {
    match count.saturating_sub(SHOWN) {
        0 => (count, None),
        _ if state == Fold::Unfolded => (count, Some("Show fewer notes".to_owned())),
        1 => (SHOWN, Some("1 more note".to_owned())),
        more => (SHOWN, Some(format!("{more} more notes"))),
    }
}

/// Draws `stack` (from [`CommitNotes::stack`]) as rows above the summary; nothing when empty.
/// Past [`SHOWN`] notes the rest are folded unless `state` unfolds them; `toggle` runs when
/// the fold button is clicked.
pub(crate) fn render(
    stack: Vec<CommitNote>,
    state: Fold,
    toggle: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    if stack.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let colors = theme.colors;
    let (shown, fold_label) = fold(stack.len(), state);
    let fold_button = fold_label.map(|label| {
        // Aligned with the sentences above it (icon 14 + gap 6 = `pl_5`), like their actions.
        div().pl_5().child(
            Button::new("commit-notes-fold", label)
                .ghost()
                .size(ButtonSize::Sm)
                .flush()
                .on_click(move |_: &ClickEvent, window, cx| toggle(window, cx)),
        )
    });
    let rows = stack.into_iter().take(shown).map(|note| {
        let (icon, tone) = match note.level {
            NoteLevel::Blocks => (IconName::OctagonAlert, colors.danger),
            NoteLevel::Warns => (IconName::TriangleAlert, colors.warning),
            NoteLevel::Informs => (IconName::Info, colors.text_secondary),
        };
        let name = note.source.name();
        let actions: Vec<Button> = note
            .actions
            .into_iter()
            .map(|action| {
                let run = action.run.clone();
                Button::new(
                    SharedString::from(format!("commit-note-{name}-{}", action.id)),
                    action.label,
                )
                .ghost()
                .size(ButtonSize::Sm)
                .flush()
                .on_click(move |_: &ClickEvent, window, cx| run(window, cx))
            })
            .collect();
        div()
            .id(SharedString::from(format!("commit-note-{name}")))
            .debug_selector(move || format!("commit-note-{name}"))
            .flex()
            .flex_col()
            .items_start()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_1p5()
                    .w_full()
                    .type_style(theme.typography.sm())
                    .text_color(if note.level == NoteLevel::Informs {
                        colors.text_secondary
                    } else {
                        colors.text_primary
                    })
                    .child(
                        div()
                            .flex_none()
                            .h(theme.typography.sm().line_height)
                            .flex()
                            .items_center()
                            .child(Icon::new(icon).size(metrics::ICON_SM).color(tone)),
                    )
                    .child(div().flex_1().min_w_0().child(note.text)),
            )
            .when(!actions.is_empty(), |row| {
                // Under the sentence, starting where it starts (icon 14 + gap 6 = `pl_5`).
                row.child(div().flex().flex_wrap().gap_x_3().pl_5().children(actions))
            })
    });
    Some(
        div()
            .debug_selector(|| "commit-notes".into())
            .flex()
            .flex_col()
            .gap_2()
            .children(rows)
            .children(fold_button)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{CommitNote, CommitNotes, Fold, NoteAction, NoteLevel, NoteSource, SHOWN, fold};

    #[test]
    fn a_stack_past_its_ceiling_folds_the_mildest_notes_behind_a_count() {
        assert_eq!(fold(0, Fold::Folded), (0, None));
        assert_eq!(fold(SHOWN, Fold::Folded), (SHOWN, None));
        assert_eq!(
            fold(SHOWN, Fold::Unfolded),
            (SHOWN, None),
            "nothing to unfold"
        );
        assert_eq!(
            fold(3, Fold::Folded),
            (SHOWN, Some("1 more note".to_owned()))
        );
        assert_eq!(
            fold(5, Fold::Folded),
            (SHOWN, Some("3 more notes".to_owned()))
        );
        assert_eq!(
            fold(5, Fold::Unfolded),
            (5, Some("Show fewer notes".to_owned()))
        );
        assert_eq!(Fold::Folded.toggled().toggled(), Fold::Folded);
    }

    fn note(source: NoteSource, level: NoteLevel, text: &str) -> CommitNote {
        CommitNote::new(source, level, text.to_owned())
    }

    #[test]
    fn the_stack_is_worst_first_and_one_per_source() {
        let mut notes = CommitNotes::default();
        assert!(notes.set(
            NoteSource::Signing,
            Some(note(NoteSource::Signing, NoteLevel::Warns, "unverified"))
        ));
        assert!(notes.set(
            NoteSource::Attribution,
            Some(note(NoteSource::Attribution, NoteLevel::Warns, "unlinked"))
        ));
        assert!(notes.set(
            NoteSource::LargeFiles,
            Some(note(NoteSource::LargeFiles, NoteLevel::Blocks, "too big"))
        ));
        let rules = note(NoteSource::BranchRules, NoteLevel::Informs, "rules");
        let order: Vec<String> = notes
            .stack([rules])
            .iter()
            .map(|note| note.text.to_string())
            .collect();
        assert_eq!(order, ["too big", "unlinked", "unverified", "rules"]);

        // Replacing a note keeps one per source; the same note again is no change.
        assert!(notes.set(
            NoteSource::Signing,
            Some(note(
                NoteSource::Signing,
                NoteLevel::Warns,
                "still unverified"
            ))
        ));
        assert!(!notes.set(
            NoteSource::Signing,
            Some(note(
                NoteSource::Signing,
                NoteLevel::Warns,
                "still unverified"
            ))
        ));
        assert_eq!(notes.stack([]).len(), 3);
        assert!(notes.set(NoteSource::Signing, None));
        assert!(!notes.set(NoteSource::Signing, None));
        assert_eq!(notes.stack([]).len(), 2);
    }

    #[test]
    fn only_a_blocking_note_blocks() {
        let mut notes = CommitNotes::default();
        notes.set(
            NoteSource::Attribution,
            Some(note(NoteSource::Attribution, NoteLevel::Warns, "unlinked")),
        );
        assert!(notes.blocking().is_none());
        notes.set(
            NoteSource::LargeFiles,
            Some(note(NoteSource::LargeFiles, NoteLevel::Blocks, "too big")),
        );
        assert_eq!(
            notes
                .blocking()
                .map(|note| note.text.to_string())
                .as_deref(),
            Some("too big")
        );
        notes.clear();
        assert!(notes.blocking().is_none());
    }

    #[test]
    fn a_changed_action_counts_as_a_change() {
        let mut notes = CommitNotes::default();
        let with = |label: &str| {
            note(NoteSource::Attribution, NoteLevel::Warns, "unlinked").action(NoteAction::new(
                "use",
                label.to_owned(),
                |_, _| {},
            ))
        };
        notes.set(NoteSource::Attribution, Some(with("Use a")));
        assert!(!notes.set(NoteSource::Attribution, Some(with("Use a"))));
        assert!(notes.set(NoteSource::Attribution, Some(with("Use b"))));
    }
}
