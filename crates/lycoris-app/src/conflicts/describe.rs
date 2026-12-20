//! What the conflict panel says about a conflicted file and which resolutions it offers.

use bstr::ByteSlice as _;
use lycoris_git::{ConflictKind, ConflictSides, Resolution};

/// How a conflict happened, in words: "Both modified", "Deleted by main".
pub fn kind_text(kind: ConflictKind, sides: Option<&ConflictSides>) -> String {
    let (ours, theirs) = labels(sides);
    match kind {
        ConflictKind::BothModified => "Both modified".to_owned(),
        ConflictKind::BothAdded => "Both added".to_owned(),
        ConflictKind::BothDeleted => "Both deleted".to_owned(),
        ConflictKind::AddedByUs => format!("Added by {ours}"),
        ConflictKind::AddedByThem => format!("Added by {theirs}"),
        ConflictKind::DeletedByUs => format!("Deleted by {ours}, modified by {theirs}"),
        ConflictKind::DeletedByThem => format!("Modified by {ours}, deleted by {theirs}"),
    }
}

/// Whether the file of a `kind` conflict holds merged content with markers to edit out (both
/// sides have the file).
pub fn has_content(kind: ConflictKind) -> bool {
    matches!(kind, ConflictKind::BothModified | ConflictKind::BothAdded)
}

/// What a conflicted file's diff compares, for its header: the file against git's "ours"
/// side, the other side's lines and the markers added ("Against main · feature's lines
/// added between markers").
pub(crate) fn legend(sides: Option<&ConflictSides>) -> String {
    let (ours, theirs) = labels(sides);
    format!("Against {ours} · {theirs}'s lines added between markers")
}

/// What happened to the file of a `kind` conflict that has no merged content to show as a
/// diff (one side deleted or never had it) and what resolves it; `None` for a conflict with
/// content, whose diff shows it.
pub fn summary(kind: ConflictKind, sides: Option<&ConflictSides>) -> Option<String> {
    let (ours, theirs) = labels(sides);
    Some(match kind {
        ConflictKind::BothModified | ConflictKind::BothAdded => return None,
        ConflictKind::DeletedByUs => format!(
            "{ours} deleted this file and {theirs} changed it. Keep {theirs}'s version, or \
             delete the file."
        ),
        ConflictKind::DeletedByThem => format!(
            "{theirs} deleted this file and {ours} changed it. Keep {ours}'s version, or \
             delete the file."
        ),
        ConflictKind::AddedByUs => {
            format!("Only {ours} has this file. Keep {ours}'s version, or delete the file.")
        }
        ConflictKind::AddedByThem => {
            format!("Only {theirs} has this file. Keep {theirs}'s version, or delete the file.")
        }
        ConflictKind::BothDeleted => {
            "Both sides deleted this file. Delete it to resolve the conflict.".to_owned()
        }
    })
}

/// Why a staging key does nothing on a `kind` conflict, and what to do instead: an
/// unmerged file is resolved, never staged or discarded line by line.
pub(crate) fn resolve_first(kind: ConflictKind) -> &'static str {
    match kind {
        ConflictKind::BothModified | ConflictKind::BothAdded => {
            "Resolve this file first: use one side, or edit out the markers and mark it resolved."
        }
        ConflictKind::BothDeleted => "Resolve this file first: delete it.",
        ConflictKind::AddedByUs
        | ConflictKind::AddedByThem
        | ConflictKind::DeletedByUs
        | ConflictKind::DeletedByThem => {
            "Resolve this file first: keep the remaining version, or delete it."
        }
    }
}

/// A button that resolves a conflicted file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveChoice {
    /// The button's label: "Use main", "Delete file".
    pub label: String,
    /// What it does.
    pub resolution: Resolution,
}

/// The resolutions offered for a `kind` conflict, sides named from `sides`: both sides when
/// each has the file, keeping the one that has it and deleting otherwise. Mark resolved is a
/// separate button (it depends on the markers).
pub fn choices(kind: ConflictKind, sides: Option<&ConflictSides>) -> Vec<ResolveChoice> {
    let (ours, theirs) = labels(sides);
    let choice = |label: String, resolution| ResolveChoice { label, resolution };
    let delete = || choice("Delete file".to_owned(), Resolution::Delete);
    match kind {
        ConflictKind::BothModified | ConflictKind::BothAdded => vec![
            choice(format!("Use {ours}"), Resolution::Ours),
            choice(format!("Use {theirs}"), Resolution::Theirs),
        ],
        ConflictKind::AddedByUs | ConflictKind::DeletedByThem => {
            vec![
                choice(format!("Keep {ours}'s version"), Resolution::Ours),
                delete(),
            ]
        }
        ConflictKind::AddedByThem | ConflictKind::DeletedByUs => {
            vec![
                choice(format!("Keep {theirs}'s version"), Resolution::Theirs),
                delete(),
            ]
        }
        ConflictKind::BothDeleted => vec![delete()],
    }
}

/// The names of git's "ours" and "theirs" sides; without names (a stash that conflicted, an
/// operation git keeps no record of) the current branch and the incoming change.
pub(crate) fn labels(sides: Option<&ConflictSides>) -> (String, String) {
    (
        side_label(
            sides.map(|sides| &sides.ours.label[..]),
            "the current branch",
        ),
        side_label(
            sides.map(|sides| &sides.theirs.label[..]),
            "the incoming change",
        ),
    )
}

fn side_label(label: Option<&[u8]>, fallback: &str) -> String {
    label.filter(|label| !label.is_empty()).map_or_else(
        || fallback.to_owned(),
        |label| label.to_str_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::ConflictSide;

    fn sides() -> ConflictSides {
        ConflictSides {
            ours: ConflictSide {
                label: "main".into(),
                commit: None,
            },
            theirs: ConflictSide {
                label: "feature".into(),
                commit: None,
            },
        }
    }

    #[test]
    fn content_conflicts_offer_each_side_by_name() {
        let labels: Vec<_> = choices(ConflictKind::BothModified, Some(&sides()))
            .into_iter()
            .map(|choice| (choice.label, choice.resolution))
            .collect();
        assert_eq!(
            labels,
            [
                ("Use main".to_owned(), Resolution::Ours),
                ("Use feature".to_owned(), Resolution::Theirs),
            ]
        );
    }

    #[test]
    fn delete_conflicts_offer_keeping_the_side_that_has_the_file() {
        let choices = choices(ConflictKind::DeletedByUs, Some(&sides()));
        assert_eq!(choices[0].label, "Keep feature's version");
        assert_eq!(choices[0].resolution, Resolution::Theirs);
        assert_eq!(choices[1].resolution, Resolution::Delete);
        assert_eq!(
            kind_text(ConflictKind::DeletedByThem, Some(&sides())),
            "Modified by main, deleted by feature"
        );
    }

    #[test]
    fn the_diff_legend_and_summaries_name_the_sides() {
        assert_eq!(
            legend(Some(&sides())),
            "Against main · feature's lines added between markers"
        );
        assert_eq!(
            summary(ConflictKind::DeletedByUs, Some(&sides())).as_deref(),
            Some(
                "main deleted this file and feature changed it. Keep feature's version, or delete the file."
            )
        );
        assert_eq!(
            summary(ConflictKind::DeletedByThem, Some(&sides())).as_deref(),
            Some(
                "feature deleted this file and main changed it. Keep main's version, or delete the file."
            )
        );
        assert_eq!(summary(ConflictKind::BothModified, Some(&sides())), None);
        assert_eq!(summary(ConflictKind::BothAdded, None), None);
    }

    #[test]
    fn without_sides_the_words_stay_neutral() {
        assert_eq!(
            choices(ConflictKind::BothAdded, None)[0].label,
            "Use the current branch"
        );
        assert_eq!(
            kind_text(ConflictKind::AddedByThem, None),
            "Added by the incoming change"
        );
    }
}
