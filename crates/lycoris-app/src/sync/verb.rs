//! What the sync button offers for the repository's state: the most
//! useful next git verb, derived from the snapshot alone.

use bstr::{BStr, ByteSlice as _};
use lycoris_git::{Branch, BranchKind, Head, Remote, Upstream, UpstreamState};
use lycoris_state::RepoSnapshot;

/// The sync button's verb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncVerb {
    /// The repository has no remote: publish it to GitHub.
    PublishRepository,
    /// The current branch has no upstream, or its upstream is gone: push it and track it.
    PublishBranch,
    /// The branch is only ahead of its upstream.
    Push {
        /// Commits to push.
        ahead: usize,
    },
    /// The branch is behind its upstream, and possibly also ahead (diverged): pulling comes
    /// first.
    Pull {
        /// Commits to pull.
        behind: usize,
        /// Local commits the upstream lacks.
        ahead: usize,
    },
    /// Up to date, detached or unborn: look for new commits.
    Fetch,
}

impl SyncVerb {
    /// The verb for `snapshot`.
    pub(crate) fn of(snapshot: &RepoSnapshot) -> SyncVerb {
        Self::from_parts(&snapshot.head, &snapshot.branches, &snapshot.remotes)
    }

    /// The verb for a repository with this `HEAD`, these branches and remotes.
    pub(crate) fn from_parts(head: &Head, branches: &[Branch], remotes: &[Remote]) -> SyncVerb {
        if remotes.is_empty() {
            return SyncVerb::PublishRepository;
        }
        let Head::Branch { name, .. } = head else {
            return SyncVerb::Fetch;
        };
        let Some(branch) = current_branch(branches, name.as_bstr()) else {
            return SyncVerb::Fetch;
        };
        match branch.upstream.as_ref().map(|upstream| &upstream.state) {
            None | Some(UpstreamState::Gone) => SyncVerb::PublishBranch,
            Some(UpstreamState::Tracking(counts)) if counts.behind > 0 => SyncVerb::Pull {
                behind: counts.behind,
                ahead: counts.ahead,
            },
            Some(UpstreamState::Tracking(counts)) if counts.ahead > 0 => SyncVerb::Push {
                ahead: counts.ahead,
            },
            Some(UpstreamState::Tracking(_)) => SyncVerb::Fetch,
        }
    }

    /// The word on the button.
    pub(crate) fn label(self) -> &'static str {
        match self {
            SyncVerb::PublishRepository => "Publish repository",
            SyncVerb::PublishBranch => "Publish branch",
            SyncVerb::Push { .. } => "Push",
            SyncVerb::Pull { .. } => "Pull",
            SyncVerb::Fetch => "Fetch",
        }
    }
}

/// The local branch named `name`.
pub(crate) fn current_branch<'a>(branches: &'a [Branch], name: &BStr) -> Option<&'a Branch> {
    branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name.as_bstr() == name)
}

/// The remote a remote-tracking branch name (`origin/feature/x`) belongs to: the longest
/// remote name that prefixes it, as remote names may contain `/` too.
pub(crate) fn remote_of<'a>(tracking: &BStr, remotes: &'a [Remote]) -> Option<&'a Remote> {
    remotes
        .iter()
        .filter(|remote| {
            tracking.len() > remote.name.len()
                && tracking.starts_with(remote.name.as_bytes())
                && tracking.get(remote.name.len()) == Some(&b'/')
        })
        .max_by_key(|remote| remote.name.len())
}

/// The branch name on `remote` of its remote-tracking branch `tracking` (`origin/feature/x`
/// → `feature/x`); `None` when `tracking` is not one of `remote`'s.
pub(crate) fn name_on_remote<'a>(tracking: &'a BStr, remote: &Remote) -> Option<&'a BStr> {
    let rest = tracking.strip_prefix(remote.name.as_bytes())?;
    rest.strip_prefix(b"/").map(<[u8]>::as_bstr)
}

/// Why a configured upstream has no remote-tracking branch.
///
/// git records both cases alike (`[gone]`), yet they read differently: after cloning an
/// empty repository the first commit's branch was never on the remote, so "gone" would
/// claim a deletion that never happened. The sync button offers "Publish branch" for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MissingUpstream {
    /// Nothing of the upstream's remote is known here (no remote-tracking branch at all):
    /// the branch waits for its first push.
    NotPublished,
    /// The remote has other branches: this one was deleted there and pruned here.
    Gone,
}

impl MissingUpstream {
    /// How `upstream` is missing among `branches` (the snapshot's, remote-tracking ones
    /// included); `None` while its tracking branch exists.
    pub(crate) fn of(upstream: &Upstream, branches: &[Branch], remotes: &[Remote]) -> Option<Self> {
        if upstream.state != UpstreamState::Gone {
            return None;
        }
        let Some(remote) = remote_of(upstream.name.as_bstr(), remotes) else {
            return Some(Self::Gone);
        };
        let remote_is_known = branches.iter().any(|branch| {
            branch.kind == BranchKind::Remote
                && name_on_remote(branch.name.as_bstr(), remote).is_some()
        });
        Some(if remote_is_known {
            Self::Gone
        } else {
            Self::NotPublished
        })
    }

    /// The state in a few words, after the upstream's name ("origin/main not published
    /// yet").
    pub(crate) fn phrase(self) -> &'static str {
        match self {
            Self::NotPublished => "not published yet",
            Self::Gone => "gone from the remote",
        }
    }
}

/// The remote a branch is published to by default: `origin` when it exists, else the first
/// remote.
pub(crate) fn default_remote(remotes: &[Remote]) -> Option<&Remote> {
    remotes
        .iter()
        .find(|remote| remote.name == "origin")
        .or_else(|| remotes.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::{AheadBehind, Oid, Upstream};

    fn oid() -> Oid {
        "11".repeat(20).parse().unwrap()
    }

    fn remote(name: &str) -> Remote {
        Remote {
            name: name.into(),
            fetch_url: "/r".into(),
            push_url: "/r".into(),
        }
    }

    fn branch(upstream: Option<UpstreamState>) -> Branch {
        Branch {
            name: "topic".into(),
            full_name: "refs/heads/topic".into(),
            kind: BranchKind::Local,
            oid: oid(),
            is_head: true,
            upstream: upstream.map(|state| Upstream {
                name: "origin/topic".into(),
                full_name: "refs/remotes/origin/topic".into(),
                state,
            }),
            last_commit_time: 0,
        }
    }

    fn verb(upstream: Option<UpstreamState>, remotes: &[Remote]) -> SyncVerb {
        let head = Head::Branch {
            name: "topic".into(),
            oid: oid(),
        };
        SyncVerb::from_parts(&head, &[branch(upstream)], remotes)
    }

    fn tracking(ahead: usize, behind: usize) -> UpstreamState {
        UpstreamState::Tracking(AheadBehind { ahead, behind })
    }

    #[test]
    fn the_verb_follows_the_table_of_04_b_9_3() {
        let origin = [remote("origin")];
        assert_eq!(verb(Some(tracking(0, 0)), &origin), SyncVerb::Fetch);
        assert_eq!(
            verb(Some(tracking(2, 0)), &origin),
            SyncVerb::Push { ahead: 2 }
        );
        assert_eq!(
            verb(Some(tracking(0, 3)), &origin),
            SyncVerb::Pull {
                behind: 3,
                ahead: 0
            }
        );
        assert_eq!(
            verb(Some(tracking(2, 3)), &origin),
            SyncVerb::Pull {
                behind: 3,
                ahead: 2
            },
            "diverged: pulling comes first"
        );
        assert_eq!(verb(None, &origin), SyncVerb::PublishBranch);
        assert_eq!(
            verb(Some(UpstreamState::Gone), &origin),
            SyncVerb::PublishBranch
        );
        assert_eq!(verb(Some(tracking(2, 0)), &[]), SyncVerb::PublishRepository);
    }

    fn tracking_branch(name: &str) -> Branch {
        Branch {
            name: name.into(),
            full_name: format!("refs/remotes/{name}").into(),
            kind: BranchKind::Remote,
            oid: oid(),
            is_head: false,
            upstream: None,
            last_commit_time: 0,
        }
    }

    fn missing(upstream: UpstreamState, others: &[Branch]) -> Option<MissingUpstream> {
        let local = branch(Some(upstream));
        let mut branches = vec![local.clone()];
        branches.extend_from_slice(others);
        let upstream = local.upstream.as_ref().unwrap();
        MissingUpstream::of(upstream, &branches, &[remote("origin"), remote("fork")])
    }

    #[test]
    fn an_upstream_missing_from_an_empty_remote_was_never_published() {
        // A clone of an empty repository after its first commit: nothing was ever fetched.
        assert_eq!(
            missing(UpstreamState::Gone, &[]),
            Some(MissingUpstream::NotPublished)
        );
        // Another remote's branches say nothing about this one.
        assert_eq!(
            missing(UpstreamState::Gone, &[tracking_branch("fork/main")]),
            Some(MissingUpstream::NotPublished)
        );
        // The remote has branches, this one no longer: deleted there.
        assert_eq!(
            missing(UpstreamState::Gone, &[tracking_branch("origin/main")]),
            Some(MissingUpstream::Gone)
        );
        assert_eq!(missing(tracking(1, 0), &[]), None);
        assert_eq!(MissingUpstream::NotPublished.phrase(), "not published yet");
        assert_eq!(MissingUpstream::Gone.phrase(), "gone from the remote");
    }

    #[test]
    fn detached_and_unknown_branches_fetch() {
        let origin = [remote("origin")];
        let detached = Head::Detached { oid: oid() };
        assert_eq!(
            SyncVerb::from_parts(&detached, &[branch(Some(tracking(1, 0)))], &origin),
            SyncVerb::Fetch
        );
        let unborn = Head::Unborn {
            name: "main".into(),
        };
        assert_eq!(SyncVerb::from_parts(&unborn, &[], &origin), SyncVerb::Fetch);
    }

    #[test]
    fn the_longest_remote_name_owns_a_tracking_branch() {
        let remotes = [remote("origin"), remote("origin/mirror"), remote("up")];
        let owner = |name: &str| remote_of(name.into(), &remotes).map(|r| r.name.to_string());
        assert_eq!(owner("origin/main").as_deref(), Some("origin"));
        assert_eq!(
            owner("origin/mirror/main").as_deref(),
            Some("origin/mirror")
        );
        assert_eq!(owner("upstream/main"), None, "a prefix must end at a slash");
        assert_eq!(owner("origin"), None);
        assert_eq!(
            default_remote(&[remote("up"), remote("origin")]).map(|r| r.name.to_string()),
            Some("origin".into())
        );
        assert_eq!(
            default_remote(&[remote("up")]).map(|r| r.name.to_string()),
            Some("up".into())
        );
    }
}
