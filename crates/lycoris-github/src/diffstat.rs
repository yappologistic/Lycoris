//! [`DiffStat`]: how much a pull request or a commit changes ("12 files +46 −15"), as GitHub
//! counts it (GraphQL `additions`, `deletions`, `changedFiles` on `PullRequest`;
//! `changedFilesIfAvailable` on `Commit`, which is `null` when GitHub could not compute it in
//! time).

/// Lines added and removed, and files changed when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiffStat {
    /// Lines added.
    pub additions: u64,
    /// Lines removed.
    pub deletions: u64,
    /// Files changed; `None` when GitHub could not count them.
    pub changed_files: Option<u64>,
}

impl DiffStat {
    /// The stat from the three optional wire fields. `None` when either line count is
    /// missing: a row cached before the fields were asked for, or a server that left them
    /// out, shows no stat rather than a wrong "+0".
    pub(crate) fn from_wire(
        additions: Option<u64>,
        deletions: Option<u64>,
        changed_files: Option<u64>,
    ) -> Option<DiffStat> {
        Some(DiffStat {
            additions: additions?,
            deletions: deletions?,
            changed_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::DiffStat;

    #[test]
    fn a_stat_needs_both_line_counts() {
        assert_eq!(
            DiffStat::from_wire(Some(46), Some(15), Some(2)),
            Some(DiffStat {
                additions: 46,
                deletions: 15,
                changed_files: Some(2)
            })
        );
        assert_eq!(
            DiffStat::from_wire(Some(46), Some(0), None).map(|stat| stat.changed_files),
            Some(None),
            "an uncounted file total keeps the line counts"
        );
        assert_eq!(DiffStat::from_wire(None, Some(15), Some(2)), None);
        assert_eq!(DiffStat::from_wire(Some(46), None, Some(2)), None);
    }
}
