//! Words for operations in progress: what the banner says and what its buttons are called.
//!
//! Everything here is pure: it reads the snapshot's [`Operation`], conflict count, branches
//! and `HEAD`, the staged files that still contain conflict markers, plus what this session
//! remembers about why the operation stopped ([`Stop`]), and returns text. The banner itself
//! is posted by the tracker (`tracker.rs`), which also reads the markers.
//!
//! One wording for every operation: conflicted files make "Resolve conflicts" the primary
//! button; once none are left (and no staged file has markers) the banner says
//! "`<doing>`: ready to continue" with Continue as the primary button.

use bstr::{BString, ByteSlice as _};
use lycoris_git::{Branch, BranchKind, Head, Oid, Operation};
use lycoris_state::Severity;

/// Length of abbreviated commit ids in banners.
const SHORT_ID: usize = 7;

/// What kind of operation is in progress, which names its buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    /// `git merge`.
    Merge,
    /// `git rebase`, including history edits.
    Rebase,
    /// `git cherry-pick`.
    CherryPick,
    /// `git revert`.
    Revert,
    /// `git am`.
    ApplyMailbox,
    /// `git bisect`.
    Bisect,
}

impl OperationKind {
    /// Every kind.
    pub const ALL: [OperationKind; 6] = [
        OperationKind::Merge,
        OperationKind::Rebase,
        OperationKind::CherryPick,
        OperationKind::Revert,
        OperationKind::ApplyMailbox,
        OperationKind::Bisect,
    ];

    /// The kind of `operation`, or `None` when nothing is in progress.
    pub fn of(operation: &Operation) -> Option<OperationKind> {
        Some(match operation {
            Operation::None => return None,
            Operation::Merge { .. } => OperationKind::Merge,
            Operation::Rebase { .. } => OperationKind::Rebase,
            Operation::CherryPick { .. } => OperationKind::CherryPick,
            Operation::Revert { .. } => OperationKind::Revert,
            Operation::ApplyMailbox => OperationKind::ApplyMailbox,
            Operation::Bisect => OperationKind::Bisect,
        })
    }

    /// The git noun: "merge", "rebase", "cherry-pick", "revert".
    pub fn noun(self) -> &'static str {
        match self {
            OperationKind::Merge => "merge",
            OperationKind::Rebase => "rebase",
            OperationKind::CherryPick => "cherry-pick",
            OperationKind::Revert => "revert",
            OperationKind::ApplyMailbox => "patch series",
            OperationKind::Bisect => "bisect",
        }
    }

    /// Whether git can continue it (everything but a bisect).
    pub fn can_continue(self) -> bool {
        self != OperationKind::Bisect
    }

    /// Whether git can skip its current step (rebase, cherry-pick, revert, am).
    pub fn can_skip(self) -> bool {
        !matches!(self, OperationKind::Merge | OperationKind::Bisect)
    }

    /// The Continue button: "Continue merge".
    pub fn continue_label(self) -> String {
        format!("Continue {}", self.noun())
    }

    /// The Skip button.
    pub fn skip_label(self) -> &'static str {
        match self {
            OperationKind::ApplyMailbox => "Skip patch",
            _ => "Skip commit",
        }
    }

    /// The Abort button: "Abort merge"; a bisect is ended rather than aborted.
    pub fn abort_label(self) -> String {
        match self {
            OperationKind::Bisect => "End bisect".to_owned(),
            kind => format!("Abort {}", kind.noun()),
        }
    }

    /// The running label of a continue job: "Continuing the merge".
    pub fn continuing(self) -> String {
        format!("Continuing the {}", self.noun())
    }

    /// The running label of an abort job: "Aborting the merge".
    pub fn aborting(self) -> String {
        match self {
            OperationKind::Bisect => "Ending the bisect".to_owned(),
            kind => format!("Aborting the {}", kind.noun()),
        }
    }

    /// What a finished continue or skip reports: "Finished the merge".
    pub fn finished(self) -> String {
        format!("Finished the {}", self.noun())
    }
}

/// Why the operation in progress stopped, when this session knows more than git records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A history edit stopped at an `edit` commit so the user can amend it.
    Edit,
    /// Creating a commit failed (a hook or signing refused it); git's output.
    CommitFailed(String),
}

/// A button of the operation banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BannerAction {
    /// Show the conflicted files.
    Resolve,
    /// Continue the operation.
    Continue(OperationKind),
    /// Skip the current step of a rebase, cherry-pick, revert or patch series.
    Skip(OperationKind),
    /// Abort the operation (end a bisect).
    Abort(OperationKind),
    /// Show git's output for a commit that failed, with Continue and Abort.
    ShowDetails,
}

impl BannerAction {
    /// Every button the operation banner can show, for registering their handlers. Kinds
    /// share some labels ("Skip commit"); those buttons do the same thing.
    pub fn all() -> impl Iterator<Item = BannerAction> {
        let per_kind = OperationKind::ALL.into_iter().flat_map(|kind| {
            let resume = kind.can_continue().then_some(BannerAction::Continue(kind));
            let skip = kind.can_skip().then_some(BannerAction::Skip(kind));
            resume
                .into_iter()
                .chain(skip)
                .chain([BannerAction::Abort(kind)])
        });
        [BannerAction::Resolve, BannerAction::ShowDetails]
            .into_iter()
            .chain(per_kind)
    }

    /// The button label, also the name its handler is registered under.
    pub fn label(&self) -> String {
        match self {
            BannerAction::Resolve => RESOLVE.to_owned(),
            BannerAction::Continue(kind) => kind.continue_label(),
            BannerAction::Skip(kind) => kind.skip_label().to_owned(),
            BannerAction::Abort(kind) => kind.abort_label(),
            BannerAction::ShowDetails => SHOW_DETAILS.to_owned(),
        }
    }
}

/// The label of the banner button that shows the conflicted files.
const RESOLVE: &str = "Resolve conflicts";
/// The label of the banner button that shows a failed commit's output.
const SHOW_DETAILS: &str = "Show details";

/// What the operation banner shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerSpec {
    /// The sentence.
    pub title: String,
    /// Warning while something needs the user, info otherwise.
    pub severity: Severity,
    /// The next step, drawn as the primary button: Resolve while files are conflicted,
    /// Continue once nothing blocks it.
    pub primary: Option<BannerAction>,
    /// The other buttons, in order (at most two): Show details, Continue, Skip, Abort.
    pub secondary: Vec<BannerAction>,
    /// git's raw output, for "Show details" and "Copy details".
    pub detail: Option<String>,
}

/// The banner for a repository in `operation` with `conflicts` conflicted files and `marked`
/// staged files that still contain conflict markers, or `None` when there is nothing to show
/// (no operation and no conflicts).
pub fn banner(
    operation: &Operation,
    conflicts: usize,
    marked: &[BString],
    stop: Option<&Stop>,
    branches: &[Branch],
    head: &Head,
) -> Option<BannerSpec> {
    let Some(kind) = OperationKind::of(operation) else {
        // Conflicts left by something git does not track as an operation (a stash apply):
        // there is nothing to continue or abort.
        return (conflicts > 0).then(|| BannerSpec {
            title: conflict_count(conflicts),
            severity: Severity::Warning,
            primary: Some(BannerAction::Resolve),
            secondary: Vec::new(),
            detail: None,
        });
    };
    let abort = BannerAction::Abort(kind);
    if kind == OperationKind::Bisect {
        return Some(BannerSpec {
            title: "A bisect is in progress".to_owned(),
            severity: Severity::Info,
            primary: None,
            secondary: vec![abort],
            detail: None,
        });
    }
    let doing = doing(operation, branches, head);
    if conflicts > 0 {
        return Some(BannerSpec {
            title: format!("{doing}: {}", conflict_count(conflicts)),
            severity: Severity::Warning,
            primary: Some(BannerAction::Resolve),
            secondary: vec![abort],
            detail: None,
        });
    }
    Some(match stop {
        Some(Stop::CommitFailed(output)) => BannerSpec {
            title: format!("{doing}: the commit failed"),
            severity: Severity::Warning,
            primary: None,
            secondary: vec![BannerAction::ShowDetails, abort],
            detail: Some(output.clone()),
        },
        Some(Stop::Edit) => BannerSpec {
            title: match operation {
                Operation::Rebase {
                    stopped_at: Some(commit),
                    ..
                } => format!(
                    "Stopped to edit {}; make your changes, then continue",
                    commit.short(SHORT_ID)
                ),
                _ => format!("{doing}: stopped to edit; make your changes, then continue"),
            },
            severity: Severity::Info,
            // Skipping here would drop the commit being edited.
            primary: Some(BannerAction::Continue(kind)),
            secondary: vec![abort],
            detail: None,
        },
        // git sees no conflict, but a file was staged with its markers still in it: not ready.
        // Continue stays offered (it asks before committing the markers), just not as the
        // next step.
        None if !marked.is_empty() => BannerSpec {
            title: format!("{doing}: {}", marker_count(marked.len())),
            severity: Severity::Warning,
            primary: None,
            secondary: vec![BannerAction::Continue(kind), abort],
            detail: Some(marked_files(marked)),
        },
        None => BannerSpec {
            title: format!("{doing}: ready to continue"),
            severity: Severity::Info,
            primary: Some(BannerAction::Continue(kind)),
            secondary: if kind.can_skip() {
                vec![BannerAction::Skip(kind), abort]
            } else {
                vec![abort]
            },
            detail: None,
        },
    })
}

/// "1 file has conflicts", "3 files have conflicts".
pub fn conflict_count(conflicts: usize) -> String {
    if conflicts == 1 {
        "1 file has conflicts".to_owned()
    } else {
        format!("{conflicts} files have conflicts")
    }
}

/// "1 staged file still has conflict markers", "3 staged files still have conflict markers".
fn marker_count(files: usize) -> String {
    if files == 1 {
        "1 staged file still has conflict markers".to_owned()
    } else {
        format!("{files} staged files still have conflict markers")
    }
}

/// The marked files, one per line, for the banner's details.
fn marked_files(marked: &[BString]) -> String {
    marked
        .iter()
        .map(|path| path.to_str_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the operation is doing, as the start of a sentence: "Merging main into feature",
/// "Rebasing feature onto main, commit 2 of 5".
fn doing(operation: &Operation, branches: &[Branch], head: &Head) -> String {
    let current = current_name(head);
    match operation {
        Operation::Merge { heads, .. } => format!(
            "Merging {} into {current}",
            commit_name(heads.first().copied(), branches)
        ),
        Operation::Rebase {
            step,
            total,
            head_name,
            onto,
            ..
        } => {
            let branch = head_name.as_ref().map_or_else(
                || "HEAD".to_owned(),
                |name| name.to_str_lossy().into_owned(),
            );
            let onto = commit_name(*onto, branches);
            if *total > 0 && *step > 0 {
                format!("Rebasing {branch} onto {onto}, commit {step} of {total}")
            } else {
                format!("Rebasing {branch} onto {onto}")
            }
        }
        Operation::CherryPick { oid, .. } => {
            format!("Cherry-picking {} onto {current}", short(*oid))
        }
        Operation::Revert { oid, .. } => format!("Reverting {} on {current}", short(*oid)),
        Operation::ApplyMailbox => format!("Applying patches to {current}"),
        Operation::Bisect | Operation::None => current,
    }
}

/// The current branch's name, or the abbreviated commit of a detached `HEAD`.
pub(crate) fn current_name(head: &Head) -> String {
    match head {
        Head::Branch { name, .. } | Head::Unborn { name } => name.to_str_lossy().into_owned(),
        Head::Detached { oid } => oid.short(SHORT_ID),
    }
}

/// A commit named after a local branch pointing at it, else a remote-tracking branch, else
/// its abbreviated id.
fn commit_name(commit: Option<Oid>, branches: &[Branch]) -> String {
    let Some(commit) = commit else {
        return "another commit".to_owned();
    };
    [BranchKind::Local, BranchKind::Remote]
        .into_iter()
        .find_map(|kind| {
            branches
                .iter()
                .find(|branch| branch.kind == kind && branch.oid == commit)
        })
        .map_or_else(
            || commit.short(SHORT_ID),
            |branch| branch.name.to_str_lossy().into_owned(),
        )
}

fn short(commit: Option<Oid>) -> String {
    commit.map_or_else(|| "a commit".to_owned(), |commit| commit.short(SHORT_ID))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        format!("{n:040x}").parse().unwrap()
    }

    fn branch(name: &str, kind: BranchKind, at: u8) -> Branch {
        Branch {
            name: name.into(),
            full_name: format!("refs/heads/{name}").into(),
            kind,
            oid: oid(at),
            is_head: false,
            upstream: None,
            last_commit_time: 0,
        }
    }

    fn on_feature() -> Head {
        Head::Branch {
            name: "feature".into(),
            oid: oid(1),
        }
    }

    #[test]
    fn a_conflicted_merge_names_both_branches_and_offers_resolve() {
        let branches = [
            branch("origin/main", BranchKind::Remote, 2),
            branch("main", BranchKind::Local, 2),
        ];
        let merge = Operation::Merge {
            heads: vec![oid(2)],
            message: None,
        };
        let spec = banner(&merge, 2, &[], None, &branches, &on_feature()).unwrap();
        assert_eq!(
            spec.title,
            "Merging main into feature: 2 files have conflicts"
        );
        assert_eq!(spec.primary, Some(BannerAction::Resolve));
        assert_eq!(spec.secondary, [BannerAction::Abort(OperationKind::Merge)]);
        assert_eq!(spec.severity, Severity::Warning);

        let resolved = banner(&merge, 0, &[], None, &branches, &on_feature()).unwrap();
        assert_eq!(
            resolved.title,
            "Merging main into feature: ready to continue"
        );
        assert_eq!(
            resolved.primary,
            Some(BannerAction::Continue(OperationKind::Merge))
        );
        assert_eq!(resolved.primary.unwrap().label(), "Continue merge");
        // A merge has no step to skip.
        let labels: Vec<_> = resolved.secondary.iter().map(BannerAction::label).collect();
        assert_eq!(labels, ["Abort merge"]);
    }

    #[test]
    fn a_rebase_shows_its_progress_and_an_edit_stop_names_the_commit() {
        let rebase = Operation::Rebase {
            step: 2,
            total: 5,
            head_name: Some("feature".into()),
            onto: Some(oid(9)),
            stopped_at: Some(oid(3)),
            awaits_commit: true,
        };
        let spec = banner(&rebase, 1, &[], None, &[], &Head::Detached { oid: oid(4) }).unwrap();
        assert_eq!(
            spec.title,
            format!(
                "Rebasing feature onto {}, commit 2 of 5: 1 file has conflicts",
                oid(9).short(7)
            )
        );
        let edit = banner(&rebase, 0, &[], Some(&Stop::Edit), &[], &on_feature()).unwrap();
        assert_eq!(
            edit.title,
            format!(
                "Stopped to edit {}; make your changes, then continue",
                oid(3).short(7)
            )
        );
        assert_eq!(edit.primary.unwrap().label(), "Continue rebase");
        assert_eq!(
            edit.secondary,
            [BannerAction::Abort(OperationKind::Rebase)],
            "skipping an edit stop would drop the commit"
        );

        let ready = banner(&rebase, 0, &[], None, &[], &on_feature()).unwrap();
        assert_eq!(
            ready.primary,
            Some(BannerAction::Continue(OperationKind::Rebase))
        );
        let labels: Vec<_> = ready.secondary.iter().map(BannerAction::label).collect();
        assert_eq!(labels, ["Skip commit", "Abort rebase"]);
    }

    #[test]
    fn a_failed_commit_offers_its_output() {
        let pick = Operation::CherryPick {
            oid: Some(oid(5)),
            sequence: false,
        };
        let stop = Stop::CommitFailed("hook said no".to_owned());
        let spec = banner(&pick, 0, &[], Some(&stop), &[], &on_feature()).unwrap();
        assert_eq!(
            spec.title,
            format!(
                "Cherry-picking {} onto feature: the commit failed",
                oid(5).short(7)
            )
        );
        assert_eq!(spec.primary, None);
        assert_eq!(
            spec.secondary,
            [
                BannerAction::ShowDetails,
                BannerAction::Abort(OperationKind::CherryPick)
            ]
        );
        assert_eq!(spec.detail.as_deref(), Some("hook said no"));
    }

    #[test]
    fn conflicts_without_an_operation_still_show_and_nothing_shows_when_clean() {
        let spec = banner(&Operation::None, 1, &[], None, &[], &on_feature()).unwrap();
        assert_eq!(spec.title, "1 file has conflicts");
        assert_eq!(spec.primary, Some(BannerAction::Resolve));
        assert!(spec.secondary.is_empty(), "nothing to abort");
        let bisect = banner(&Operation::Bisect, 0, &[], None, &[], &on_feature()).unwrap();
        assert_eq!(bisect.secondary[0].label(), "End bisect");
        assert!(banner(&Operation::None, 0, &[], None, &[], &on_feature()).is_none());
    }

    #[test]
    fn a_staged_file_with_markers_is_not_ready_to_continue() {
        let merge = Operation::Merge {
            heads: vec![oid(2)],
            message: None,
        };
        let branches = [branch("main", BranchKind::Local, 2)];
        let marked = [BString::from("a.txt"), BString::from("b.txt")];
        let spec = banner(&merge, 0, &marked, None, &branches, &on_feature()).unwrap();
        assert_eq!(
            spec.title,
            "Merging main into feature: 2 staged files still have conflict markers"
        );
        assert_eq!(spec.severity, Severity::Warning);
        assert_eq!(spec.primary, None, "continuing would commit the markers");
        assert_eq!(
            spec.secondary,
            [
                BannerAction::Continue(OperationKind::Merge),
                BannerAction::Abort(OperationKind::Merge)
            ]
        );
        assert_eq!(spec.detail.as_deref(), Some("a.txt\nb.txt"));
    }

    #[test]
    fn buttons_follow_what_git_allows() {
        assert!(!OperationKind::Merge.can_skip());
        assert!(OperationKind::Rebase.can_skip());
        assert!(OperationKind::CherryPick.can_skip());
        assert!(!OperationKind::Bisect.can_continue());
        assert_eq!(OperationKind::Revert.abort_label(), "Abort revert");
        assert_eq!(OperationKind::Bisect.abort_label(), "End bisect");
    }
}
