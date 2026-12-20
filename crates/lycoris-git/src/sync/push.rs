//! `push`: branches (with upstream, with a lease), tags, and deleting remote branches and tags.

use bstr::{BString, ByteSlice as _};

use super::porcelain::remote_messages;
use super::rejection::{self, RejectReason};
use crate::{GitEnv, GitError, Interrupt, Oid, Progress, Repository};

/// What to push to one remote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushRequest {
    /// The remote's name.
    pub remote: String,
    /// The local branch to push. It goes to `destination` when that is set, else to the
    /// branch it tracks on `remote` (`branch.<name>.merge`), or to the branch of the same
    /// name.
    pub branch: Option<String>,
    /// The branch on `remote` that `branch` is pushed to, by its name there (`release` for
    /// `refs/heads/release`): "Push to…". `None` follows the upstream as described
    /// on `branch`. Ignored without `branch`.
    pub destination: Option<String>,
    /// Record the pushed branch as the local branch's upstream (`--set-upstream`), as
    /// publishing a branch does.
    pub set_upstream: bool,
    /// Force the branch, but only if the remote branch is still at this commit:
    /// `--force-with-lease=<remote ref>:<oid>`. Someone else's push since then makes the push
    /// fail with [`RejectReason::NonFastForward`].
    ///
    /// Before git runs, the commit must also be integrated: reachable from the local branch
    /// or from its reflog ([`Repository::unintegrated`], git's `--force-if-includes` check,
    /// which git itself skips next to an explicit lease). Otherwise the push is refused with
    /// [`RejectReason::Unintegrated`], unless `replace_unintegrated` is set.
    pub force_with_lease: Option<Oid>,
    /// Force over commits the local branch never had (the user confirmed replacing them by
    /// name). The lease still holds: a remote that moved since is refused.
    pub replace_unintegrated: bool,
    /// Tags to push (short names).
    pub tags: Vec<String>,
    /// Tags to delete on the remote (short names).
    pub delete_tags: Vec<String>,
    /// Branches to delete on the remote, by their name there (`topic` for
    /// `refs/heads/topic`). git also drops the matching remote-tracking branch. A
    /// branch the remote no longer has is reported by the remote: accepted with a warning in
    /// the `messages` of [`PushOutcome::Pushed`], or refused.
    pub delete_branches: Vec<String>,
}

/// What a push did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// Every ref was accepted (or already current).
    Pushed {
        /// One entry per ref, in git's order.
        refs: Vec<PushedRef>,
        /// What the remote said (`remote: ` lines), such as the link to open a pull request.
        messages: Vec<String>,
    },
    /// Some or all refs were refused.
    Rejected {
        /// Why.
        reason: RejectReason,
        /// The refs git reported, accepted ones included; empty when a local hook stopped the
        /// push before it reached the remote.
        refs: Vec<PushedRef>,
    },
}

/// One ref in a push report (`<flag>\t<from>:<to>\t<summary>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushedRef {
    /// What happened to it.
    pub kind: PushedRefKind,
    /// The local ref pushed; empty for a deletion.
    pub from: BString,
    /// The remote ref updated.
    pub to: BString,
    /// git's summary (`9975786..ba3f573`, `[new tag]`, `[rejected] (fetch first)`).
    pub summary: String,
}

/// The flag of a porcelain push line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PushedRefKind {
    /// Fast-forwarded (` `).
    FastForward,
    /// Forced (`+`).
    Forced,
    /// Deleted (`-`).
    Deleted,
    /// Created (`*`).
    New,
    /// Already current (`=`).
    UpToDate,
    /// Refused (`!`).
    Rejected,
}

impl PushedRefKind {
    fn from_flag(flag: char) -> Option<PushedRefKind> {
        Some(match flag {
            ' ' => PushedRefKind::FastForward,
            '+' => PushedRefKind::Forced,
            '-' => PushedRefKind::Deleted,
            '*' => PushedRefKind::New,
            '=' => PushedRefKind::UpToDate,
            '!' => PushedRefKind::Rejected,
            _ => return None,
        })
    }
}

impl PushRequest {
    /// The refspec of a branch push with an explicit destination:
    /// `refs/heads/<branch>:refs/heads/<destination>`, exactly as [`Repository::push`] passes
    /// it to git. `None` unless both `branch` and `destination` are set (without a
    /// destination the remote ref comes from the repository's configuration).
    pub fn explicit_refspec(&self) -> Option<String> {
        let branch = self.branch.as_ref()?;
        let destination = self.destination.as_ref()?;
        Some(format!("refs/heads/{branch}:refs/heads/{destination}"))
    }

    /// The command a push with an explicit destination amounts to, as a dialog shows it
    /// before running: `git push [--set-upstream] <remote> <refspec>`. [`Repository::push`]
    /// adds only `--porcelain --progress` (how the output is reported) and
    /// `--end-of-options`. `None` when [`Self::explicit_refspec`] is.
    pub fn preview(&self) -> Option<String> {
        let refspec = self.explicit_refspec()?;
        let upstream = if self.set_upstream {
            " --set-upstream"
        } else {
            ""
        };
        Some(format!("git push{upstream} {} {refspec}", self.remote))
    }
}

impl PushOutcome {
    /// Reads the outcome of `git push --porcelain` from its output. Returns `None` when the
    /// push failed without a rejection (the remote could not be reached, authentication
    /// failed): the caller reports that as an error.
    pub fn parse(stdout: &[u8], stderr: &[u8], succeeded: bool) -> Option<PushOutcome> {
        let refs = parse_refs(stdout);
        let messages = remote_messages(stderr);
        if succeeded {
            return Some(PushOutcome::Pushed { refs, messages });
        }
        let rejections: Vec<(String, String)> = refs
            .iter()
            .filter(|pushed| pushed.kind == PushedRefKind::Rejected)
            .filter_map(|pushed| status_and_reason(&pushed.summary))
            .collect();
        let reason = rejection::classify(&rejections, &messages, &stderr.to_str_lossy())?;
        Some(PushOutcome::Rejected { reason, refs })
    }
}

fn parse_refs(stdout: &[u8]) -> Vec<PushedRef> {
    stdout
        .lines()
        .filter_map(|line| {
            let line = line.to_str().ok()?;
            let mut chars = line.chars();
            let kind = PushedRefKind::from_flag(chars.next()?)?;
            let mut fields = chars.as_str().strip_prefix('\t')?.splitn(2, '\t');
            let (from, to) = fields.next()?.split_once(':')?;
            Some(PushedRef {
                kind,
                from: from.into(),
                to: to.into(),
                summary: fields.next().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// `[remote rejected] (pre-receive hook declined)` → (`remote rejected`, `pre-receive hook
/// declined`).
fn status_and_reason(summary: &str) -> Option<(String, String)> {
    let (status, rest) = summary.strip_prefix('[')?.split_once("] ")?;
    let reason = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some((status.to_owned(), reason.to_owned()))
}

impl Repository {
    /// Pushes the requested branch and tags to one remote, and deletes the requested remote
    /// tags and branches: `git push --porcelain --progress [--set-upstream]
    /// [--force-with-lease=<ref>:<oid>] <remote> <refspecs>`. Tags travel only when listed;
    /// nothing else is pushed. A request with nothing to push returns [`PushOutcome::Pushed`]
    /// without running git.
    ///
    /// A force push first checks that the leased commit is integrated (see
    /// [`PushRequest::force_with_lease`]); a refusal there runs no git push and reports
    /// [`RejectReason::Unintegrated`] with no refs.
    ///
    /// Deleting a remote branch cannot be undone locally: the UI confirms it first.
    ///
    /// Refusals are [`PushOutcome::Rejected`]; failures to reach or authenticate with the
    /// remote are [`GitError`]s. Hooks run.
    pub fn push(
        &self,
        request: &PushRequest,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<PushOutcome, GitError> {
        let mut refspecs = Vec::new();
        let mut lease = None;
        if let Some(branch) = &request.branch {
            let destination = match request.explicit_refspec() {
                Some(_) => format!(
                    "refs/heads/{}",
                    request.destination.as_deref().unwrap_or_default()
                ),
                None => self.push_destination(branch, &request.remote)?,
            };
            if let Some(expected) = request.force_with_lease {
                if !request.replace_unintegrated {
                    let commits = self.unintegrated(branch, expected)?;
                    if !commits.is_empty() {
                        return Ok(PushOutcome::Rejected {
                            reason: RejectReason::Unintegrated { commits },
                            refs: Vec::new(),
                        });
                    }
                }
                lease = Some(format!("--force-with-lease={destination}:{expected}"));
            }
            refspecs.push(format!("refs/heads/{branch}:{destination}"));
        }
        refspecs.extend(
            request
                .tags
                .iter()
                .map(|tag| format!("refs/tags/{tag}:refs/tags/{tag}")),
        );
        refspecs.extend(
            request
                .delete_tags
                .iter()
                .map(|tag| format!(":refs/tags/{tag}")),
        );
        refspecs.extend(
            request
                .delete_branches
                .iter()
                .map(|branch| format!(":refs/heads/{branch}")),
        );
        if refspecs.is_empty() {
            return Ok(PushOutcome::Pushed {
                refs: Vec::new(),
                messages: Vec::new(),
            });
        }

        let mut command = self
            .network(net)
            .args(["push", "--porcelain", "--progress"]);
        if request.set_upstream {
            command = command.arg("--set-upstream");
        }
        if let Some(lease) = lease {
            // The explicit expected value protects against a remote that moved since the
            // check above; `--force-if-includes` would be a no-op next to it (git-push docs).
            command = command.arg(lease);
        }
        let output = command
            .args(["--end-of-options", &request.remote])
            .args(&refspecs)
            .on_progress(progress)
            .run(interrupt)?;
        match PushOutcome::parse(&output.stdout, &output.stderr, output.success()) {
            Some(outcome) => Ok(outcome),
            None => Err(output.into_failure()),
        }
    }

    /// The remote ref a push of `branch` to `remote` updates: the branch it tracks there, or
    /// the branch of the same name. The configuration is read afresh.
    fn push_destination(&self, branch: &str, remote: &str) -> Result<String, GitError> {
        let repo = self
            .fresh_gix()
            .map_err(|error| GitError::gix("cannot read the repository configuration", error))?;
        let config = repo.config_snapshot();
        let tracked_remote = config.string(format!("branch.{branch}.remote").as_str());
        let merge = config.string(format!("branch.{branch}.merge").as_str());
        let destination = match (tracked_remote, merge) {
            (Some(tracked), Some(merge)) if tracked.as_bstr() == remote.as_bytes().as_bstr() => {
                merge.to_str_lossy().into_owned()
            }
            _ => format!("refs/heads/{branch}"),
        };
        Ok(destination)
    }

    /// Where a plain push of the local branch `branch` goes ([`PushRoute`]), from the
    /// configuration read when the repository was opened: no disk access, so a view may ask
    /// while drawing. `None` when the branch has no remote to push to.
    pub fn push_route(&self, branch: &str) -> Option<PushRoute> {
        route(&self.gix().config_snapshot(), branch)
    }

    /// What a plain push of the local branch `branch` would do ([`PushPlan`]): its route
    /// with the configuration read afresh, the push remote's default branch and whether the
    /// user already confirmed this destination ([`Self::remember_push_destination`]). `None`
    /// when the branch has no remote to push to (publishing it is the next step). A read
    /// (gix, no process).
    pub fn push_plan(&self, branch: &str) -> Result<Option<PushPlan>, GitError> {
        let repo = self
            .fresh_gix()
            .map_err(|error| GitError::gix("cannot read the repository configuration", error))?;
        let config = repo.config_snapshot();
        let Some(route) = route(&config, branch) else {
            return Ok(None);
        };
        let confirmed = config
            .string(confirmed_key(branch).as_str())
            .is_some_and(|value| value.as_bstr() == route.destination_ref().as_bytes());
        let tracking = |name: &str| format!("refs/remotes/{}/{name}", route.remote);
        let recorded_head = repo
            .try_find_reference(tracking("HEAD").as_str())
            .map_err(|error| GitError::gix("cannot read the remote's HEAD", error))?
            .and_then(|reference| match reference.target() {
                gix::refs::TargetRef::Symbolic(target) => target
                    .as_bstr()
                    .strip_prefix(tracking("").as_bytes())
                    .map(|name| name.to_str_lossy().into_owned()),
                gix::refs::TargetRef::Object(_) => None,
            })
            // The remote renamed its default branch and a fetch pruned the old name: git
            // leaves the recorded HEAD pointing at a branch that is gone, which says nothing.
            .filter(|name| {
                repo.try_find_reference(tracking(name).as_str())
                    .ok()
                    .flatten()
                    .is_some()
            });
        // A remote added by hand (not cloned) records no HEAD until `git remote set-head`:
        // the usual names stand in, as for a merge's default base.
        let default_branch = match recorded_head {
            Some(name) => Some(name),
            None => ["main", "master"]
                .into_iter()
                .find(|name| {
                    repo.try_find_reference(tracking(name).as_str())
                        .ok()
                        .flatten()
                        .is_some()
                })
                .map(str::to_owned),
        };
        Ok(Some(PushPlan {
            route,
            default_branch,
            confirmed,
        }))
    }

    /// Records that the user confirmed pushing the local branch `branch` to `destination`
    /// (a branch name on its push remote), or forgets it with `None`. Stored in the
    /// repository's configuration as `branch.<branch>.lycorisConfirmedPush`, so it follows a
    /// rename and goes with a deletion of the branch; a later change of the destination asks
    /// again. Blocks.
    pub fn remember_push_destination(
        &self,
        branch: &str,
        destination: Option<&str>,
    ) -> Result<(), GitError> {
        let value = destination.map(|name| format!("refs/heads/{name}"));
        self.config_set(
            &confirmed_key(branch),
            value.as_deref(),
            crate::ConfigScope::Local,
        )
    }
}

/// Where a plain push of a local branch goes, decided as `git push` without arguments
/// decides it.
///
/// - The remote is `branch.<name>.pushRemote`, else `remote.pushDefault`, else the remote
///   the branch tracks (`branch.<name>.remote`).
/// - The destination is the branch it tracks (`branch.<name>.merge`) when it pushes to that
///   same remote; to another remote (a fork set up by hand: pull from `upstream`, push to
///   `origin`), or with `push.default` set to `current` or `matching`, it is the branch of
///   the same name.
///
/// git's default (`push.default = simple`) refuses a push whose destination is named
/// differently from the local branch; the app pushes there (branches it creates under
/// another local name rely on it) but says so ([`PushRoute::renamed`]) and asks first for a
/// default branch ([`PushPlan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRoute {
    /// The local branch.
    pub branch: String,
    /// The remote pushed to.
    pub remote: String,
    /// The branch on `remote` that is updated, by its name there (`main`).
    pub destination: String,
}

impl PushRoute {
    /// Whether the destination is named differently from the local branch.
    pub fn renamed(&self) -> bool {
        self.destination != self.branch
    }

    /// `refs/heads/<destination>`.
    pub fn destination_ref(&self) -> String {
        format!("refs/heads/{}", self.destination)
    }

    /// The push this route describes, with its destination spelled out, so the push goes
    /// where the route said even if the configuration changed in between.
    pub fn request(&self) -> PushRequest {
        PushRequest {
            remote: self.remote.clone(),
            branch: Some(self.branch.clone()),
            destination: Some(self.destination.clone()),
            ..PushRequest::default()
        }
    }

    /// Publishing the branch under its own name on the same remote instead, tracking it
    /// from then on: `git push --set-upstream <remote> <branch>:<branch>`.
    pub fn as_new_branch(&self) -> PushRequest {
        PushRequest {
            remote: self.remote.clone(),
            branch: Some(self.branch.clone()),
            destination: Some(self.branch.clone()),
            set_upstream: true,
            ..PushRequest::default()
        }
    }
}

/// A push about to happen ([`Repository::push_plan`]): its route, the push remote's default
/// branch, and whether the user already confirmed the destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushPlan {
    /// Where the push goes.
    pub route: PushRoute,
    /// The branch `refs/remotes/<remote>/HEAD` names when the remote still has it, else
    /// `main` or `master` when the remote has one; `None` when neither is known.
    pub default_branch: Option<String>,
    /// The user confirmed pushing to exactly this destination before
    /// ([`Repository::remember_push_destination`]).
    pub confirmed: bool,
}

impl PushPlan {
    /// Whether the push would update the remote's default branch from a branch of another
    /// name: what a branch made with `git switch -c feature origin/main` does.
    pub fn renames_onto_default(&self) -> bool {
        self.route.renamed() && self.default_branch.as_deref() == Some(&self.route.destination)
    }
}

/// `branch.<branch>.lycorisConfirmedPush`.
fn confirmed_key(branch: &str) -> String {
    format!("branch.{branch}.lycorisConfirmedPush")
}

/// The route of `branch` under `config` (see [`PushRoute`]).
fn route(config: &gix::config::Snapshot<'_>, branch: &str) -> Option<PushRoute> {
    let get = |key: String| {
        config
            .string(key.as_str())
            .map(|value| value.to_str_lossy().into_owned())
            .filter(|value| !value.is_empty())
    };
    let tracked = get(format!("branch.{branch}.remote"));
    let remote = get(format!("branch.{branch}.pushRemote"))
        .or_else(|| get("remote.pushDefault".to_owned()))
        .or_else(|| tracked.clone())?;
    if remote == "." {
        // Tracks a local branch: nothing goes to a remote.
        return None;
    }
    let same_name = get("push.default".to_owned())
        .is_some_and(|mode| matches!(mode.as_str(), "current" | "matching"));
    let merged = get(format!("branch.{branch}.merge"));
    let destination = match merged
        .as_deref()
        .and_then(|merge| merge.strip_prefix("refs/heads/"))
    {
        Some(name) if !same_name && tracked.as_deref() == Some(remote.as_str()) => name.to_owned(),
        _ => branch.to_owned(),
    };
    Some(PushRoute {
        branch: branch.to_owned(),
        remote,
        destination,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_lines_become_refs() {
        let stdout = b"To /tmp/origin.git\n\
            *\trefs/heads/main:refs/heads/topic\t[new branch]\n\
            -\t:refs/tags/old\t[deleted]\n\
            !\trefs/heads/main:refs/heads/main\t[rejected] (fetch first)\n\
            Done\n";
        let refs = parse_refs(stdout);
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].kind, PushedRefKind::New);
        assert_eq!(refs[0].to, "refs/heads/topic");
        assert_eq!(refs[1].from, "");
        assert_eq!(refs[2].summary, "[rejected] (fetch first)");
        assert_eq!(
            status_and_reason(&refs[2].summary),
            Some(("rejected".to_owned(), "fetch first".to_owned()))
        );
    }

    #[test]
    fn failures_without_a_rejection_are_not_outcomes() {
        let stderr = b"fatal: Authentication failed for 'https://github.com/o/r.git/'\n";
        assert_eq!(PushOutcome::parse(b"", stderr, false), None);
        let unreachable = b"fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: github.com\n";
        assert_eq!(PushOutcome::parse(b"", unreachable, false), None);
    }
}
