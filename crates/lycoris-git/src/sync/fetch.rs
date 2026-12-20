//! `fetch` and `fetch_pull_request`.

use std::time::Duration;

use bstr::{BString, ByteSlice as _};

use super::porcelain::optional_oid;
use crate::{GitEnv, GitError, Interrupt, Oid, Progress, Repository};

/// What to fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRequest {
    /// Which remotes.
    pub target: FetchTarget,
    /// Remove remote-tracking branches whose branch is gone on the remote (`--prune`).
    /// Local tags are never pruned.
    pub prune: bool,
}

impl FetchRequest {
    /// Every remote, pruning: what the fetch button and auto-fetch run.
    pub fn all() -> FetchRequest {
        FetchRequest {
            target: FetchTarget::All,
            prune: true,
        }
    }
}

/// The remotes a fetch talks to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchTarget {
    /// Every configured remote (`--all`).
    All,
    /// One remote by name.
    Remote(String),
}

/// The refs a fetch changed, as `git fetch --porcelain` reports them. Refs that were already
/// up to date are not listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchOutcome {
    /// One entry per changed local ref, in git's order.
    pub updates: Vec<RefUpdate>,
}

/// One local ref a fetch created, moved, deleted or refused to move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    /// What happened to the ref.
    pub kind: RefUpdateKind,
    /// Its value before; `None` when it did not exist.
    pub old: Option<Oid>,
    /// Its value after; `None` when it was deleted.
    pub new: Option<Oid>,
    /// The full local ref name (`refs/remotes/origin/main`, `refs/tags/v1`).
    pub local_ref: BString,
}

/// The flag of a porcelain fetch line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefUpdateKind {
    /// Fast-forwarded (` `).
    FastForward,
    /// Moved to an unrelated commit (`+`).
    Forced,
    /// Deleted because the remote no longer has it (`-`).
    Pruned,
    /// A tag was updated (`t`).
    TagUpdate,
    /// Created (`*`).
    New,
    /// Not updated, for example a tag that would have moved (`!`).
    Rejected,
    /// Already current (`=`); listed only by verbose fetches.
    UpToDate,
}

impl RefUpdateKind {
    fn from_flag(flag: char) -> Option<RefUpdateKind> {
        Some(match flag {
            ' ' => RefUpdateKind::FastForward,
            '+' => RefUpdateKind::Forced,
            '-' => RefUpdateKind::Pruned,
            't' => RefUpdateKind::TagUpdate,
            '*' => RefUpdateKind::New,
            '!' => RefUpdateKind::Rejected,
            '=' => RefUpdateKind::UpToDate,
            _ => return None,
        })
    }
}

impl FetchOutcome {
    /// Parses `git fetch --porcelain` output: `<flag> <old> <new> <local ref>` per line, where
    /// both ids are full object ids (all zeros for none) and the ref is a full ref name.
    /// Lines of any other shape are skipped, and lines may end in `\r` as well as `\n`, so
    /// stderr can be read too: when git fetches several remotes in parallel, each child's
    /// porcelain lines arrive there, between its progress lines.
    pub fn parse(output: &[u8]) -> FetchOutcome {
        let updates = output
            .split(|&byte| byte == b'\n' || byte == b'\r')
            .filter_map(|line| {
                let line = line.to_str().ok()?;
                let mut chars = line.chars();
                let kind = RefUpdateKind::from_flag(chars.next()?)?;
                let rest = chars.as_str().strip_prefix(' ')?;
                let mut fields = rest.splitn(3, ' ');
                let old = fields.next().filter(|id| is_object_id(id))?;
                let new = fields.next().filter(|id| is_object_id(id))?;
                let local_ref = fields.next().filter(|name| name.starts_with("refs/"))?;
                Some(RefUpdate {
                    kind,
                    old: optional_oid(old),
                    new: optional_oid(new),
                    local_ref: local_ref.into(),
                })
            })
            .collect();
        FetchOutcome { updates }
    }
}

/// Whether `text` is a full object id (all zeros for no ref): anything else makes the line
/// not a porcelain line.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The most remotes one fetch talks to at the same time.
const MAX_PARALLEL_FETCHES: usize = 8;

impl Repository {
    /// Fetches from the requested remotes with every tag: `git fetch --porcelain --progress
    /// --tags [--prune] (--all [--jobs=<n>] | <remote>)`.
    ///
    /// Every remote is fetched at the same time ([`Repository::parallel_fetches`]), so a
    /// fork with an `upstream` costs one round trip, not two, unless the user's own
    /// `fetch.parallel` says otherwise.
    ///
    /// A fetch that git ends unsuccessfully only because it refused some ref updates still
    /// returns those updates (with [`RefUpdateKind::Rejected`] entries); any other failure is a
    /// [`GitError`].
    pub fn fetch(
        &self,
        request: &FetchRequest,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<FetchOutcome, GitError> {
        self.fetch_until(request, None, net, progress, interrupt)
    }

    /// [`Repository::fetch`] that gives up after `limit`: git is stopped as an interrupt
    /// would stop it and the fetch fails with [`GitError::TimedOut`]. For a fetch nobody
    /// waits for, like the automatic one, which must not hold its lane for good on a remote
    /// that accepts the connection and then trickles or says nothing.
    pub fn fetch_within(
        &self,
        request: &FetchRequest,
        limit: Duration,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<FetchOutcome, GitError> {
        self.fetch_until(request, Some(limit), net, progress, interrupt)
    }

    fn fetch_until(
        &self,
        request: &FetchRequest,
        limit: Option<Duration>,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<FetchOutcome, GitError> {
        let mut command = self
            .network(net)
            .args(["fetch", "--porcelain", "--progress", "--tags"])
            .arg(if request.prune {
                "--prune"
            } else {
                "--no-prune"
            });
        command = match &request.target {
            FetchTarget::All => match self.parallel_fetches() {
                Some(jobs) => command.arg("--all").arg(format!("--jobs={jobs}")),
                None => command.arg("--all"),
            },
            FetchTarget::Remote(remote) => command.args(["--end-of-options", remote]),
        };
        if let Some(limit) = limit {
            command = command.deadline(limit);
        }
        let output = command.on_progress(progress).run(interrupt)?;
        // One remote at a time prints the porcelain lines on stdout; several at once, on
        // stderr (git groups each child's output). Never both.
        let mut outcome = FetchOutcome::parse(&output.stdout);
        outcome
            .updates
            .extend(FetchOutcome::parse(&output.stderr).updates);
        let refused = outcome
            .updates
            .iter()
            .any(|update| update.kind == RefUpdateKind::Rejected);
        if output.success() || refused {
            Ok(outcome)
        } else {
            Err(output.into_failure())
        }
    }

    /// How many remotes a fetch of every remote talks to at once: one per remote, at most
    /// `MAX_PARALLEL_FETCHES` (8). `None` (git's own choice) when there is only one remote or
    /// the user set `fetch.parallel`, which git then follows. The configuration is read
    /// afresh, so a remote added from a terminal counts.
    pub fn parallel_fetches(&self) -> Option<usize> {
        let repo = self.fresh_gix().ok()?;
        let configured = repo.config_snapshot().integer("fetch.parallel").is_some();
        let remotes = repo.remote_names().len();
        (!configured && remotes > 1).then(|| remotes.min(MAX_PARALLEL_FETCHES))
    }

    /// Fetches the head of pull request `number` from `remote` (GitHub's
    /// `refs/pull/<number>/head`) into the hidden ref `refs/lycoris/pr/<number>`, replacing what
    /// an earlier fetch stored there, and returns its commit. The ref keeps the commits
    /// reachable until the pull request is checked out.
    ///
    /// With `base` (the pull request's base branch), the same fetch also brings that branch's
    /// tip into its remote-tracking ref `refs/remotes/<remote>/<base>`, as a plain fetch of the
    /// remote would, so the base commit the pull request is compared with is in the clone.
    ///
    /// A pull request the remote does not have is [`GitError::NotFound`].
    pub fn fetch_pull_request(
        &self,
        remote: &str,
        number: u64,
        base: Option<&str>,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<Oid, GitError> {
        let local = format!("refs/lycoris/pr/{number}");
        let head = format!("refs/pull/{number}/head");
        let refspec = format!("+{head}:{local}");
        let base = base.map(|base| format!("+refs/heads/{base}:refs/remotes/{remote}/{base}"));
        let output = self
            .network(net)
            .args(["fetch", "--porcelain", "--progress", "--no-tags"])
            .args(["--end-of-options", remote, &refspec])
            .args(base.as_slice())
            .on_progress(progress)
            .run(interrupt)?;
        if !output.success() {
            if output
                .stderr
                .contains_str(format!("couldn't find remote ref {head}"))
            {
                return Err(GitError::NotFound {
                    what: format!("pull request #{number} on {remote}"),
                });
            }
            return Err(output.into_failure());
        }
        let oid = self
            .gix()
            .find_reference(local.as_str())
            .and_then(|mut reference| Ok(reference.peel_to_id()?.detach()))
            .map_err(|error| GitError::gix(format!("cannot read {local}"), error))?;
        Ok(oid.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Several remotes fetched at once print their porcelain lines on stderr,
    /// each child's output in one piece between progress segments; only well-formed lines
    /// count.
    #[test]
    fn porcelain_lines_are_found_between_progress_on_stderr() {
        let old = "06324e2d4e241226ce9f3865500a51fb134020d2";
        let new = "9b090d80ffff22e8111bd11f2dad97788ca82a9d";
        let stderr = format!(
            "remote: Enumerating objects: 3, done.\n\
             Receiving objects:  33% (1/3)\rReceiving objects: 100% (3/3), done.\n\
             \x20 {old} {new} refs/remotes/origin/main\n\
             Receiving objects: 100% (1/1), done.\r\
             * {zero} {new} refs/remotes/upstream/topic\n\
             \x20 hook said {old} refs/remotes/origin/main\n\
             * {zero} {new} FETCH_HEAD\n\
             ! {old} {new}0 refs/tags/v1\n",
            zero = "0".repeat(40),
        );
        let outcome = FetchOutcome::parse(stderr.as_bytes());
        let found: Vec<_> = outcome
            .updates
            .iter()
            .map(|update| (update.kind, update.local_ref.to_string(), update.old))
            .collect();
        assert_eq!(
            found,
            [
                (
                    RefUpdateKind::FastForward,
                    "refs/remotes/origin/main".to_owned(),
                    Some(old.parse().unwrap())
                ),
                (
                    RefUpdateKind::New,
                    "refs/remotes/upstream/topic".to_owned(),
                    None
                ),
            ]
        );
    }

    #[test]
    fn porcelain_lines_become_updates() {
        let stdout = b"  06324e2d4e241226ce9f3865500a51fb134020d2 9b090d80ffff22e8111bd11f2dad97788ca82a9d refs/remotes/origin/main\n\
            * 0000000000000000000000000000000000000000 9b090d80ffff22e8111bd11f2dad97788ca82a9d refs/tags/v1\n\
            - 9b090d80ffff22e8111bd11f2dad97788ca82a9d 0000000000000000000000000000000000000000 refs/remotes/origin/gone\n\
            not a porcelain line\n";
        let outcome = FetchOutcome::parse(stdout);
        let kinds: Vec<_> = outcome
            .updates
            .iter()
            .map(|update| (update.kind, update.local_ref.to_string()))
            .collect();
        assert_eq!(
            kinds,
            [
                (
                    RefUpdateKind::FastForward,
                    "refs/remotes/origin/main".to_owned()
                ),
                (RefUpdateKind::New, "refs/tags/v1".to_owned()),
                (RefUpdateKind::Pruned, "refs/remotes/origin/gone".to_owned()),
            ]
        );
        assert_eq!(outcome.updates[1].old, None);
        assert_eq!(outcome.updates[2].new, None);
        assert!(outcome.updates[0].old.is_some());
    }
}
