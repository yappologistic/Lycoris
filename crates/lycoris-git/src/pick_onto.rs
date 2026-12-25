//! Cherry-picking onto a branch that is not checked out, without a working tree.
//!
//! `git cherry-pick` needs the target branch checked out. [`Repository::pick_onto`] applies
//! the commits in the object database instead, so the current checkout (`HEAD`, the index and
//! every file) is never touched:
//!
//! 1. For each commit, oldest first, `git merge-tree --write-tree --merge-base=<its parent>
//!    <tip so far> <commit>` merges the commit's change into the tip's tree (the three-way
//!    merge a cherry-pick does, with git's own rename detection and merge drivers). It only
//!    writes objects.
//! 2. `git commit-tree` makes the new commit on top of the tip so far: the original author,
//!    date and message, the current user as committer, signed when `commit.gpgSign` is set.
//! 3. After the last commit, one `git update-ref <branch> <new tip> <old tip>` moves the
//!    branch. The old value is a lease: if the branch moved meanwhile, nothing changes.
//!
//! A conflict stops before any ref moves ([`PickOntoOutcome::Conflicts`]); the objects written
//! so far are unreachable and `git gc` collects them. Commits whose change the branch already
//! has are left out, as `cherry_pick` does.
//!
//! Hooks do not run (`commit-tree` is plumbing), which matches a cherry-pick: it runs neither
//! `pre-commit` nor `commit-msg`.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

use bstr::{BStr, BString, ByteSlice as _, ByteVec as _};

use crate::branch::branch_ref;
use crate::{GitError, Interrupt, Oid, Output, Repository};

/// What [`Repository::pick_onto`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickOntoOutcome {
    /// The branch now ends in the picked commits.
    Done {
        /// The branch's new tip.
        tip: Oid,
        /// How many commits were created (commits already applied are left out).
        picked: usize,
    },
    /// Nothing changed: applying `commit` conflicts in these files. Resolving needs a working
    /// tree, so the caller offers to switch to the branch and cherry-pick there.
    Conflicts {
        /// The first commit that does not apply.
        commit: Oid,
        /// The conflicted paths, sorted and without duplicates.
        paths: Vec<BString>,
    },
    /// Nothing changed: the branch already has every commit's change.
    Empty,
    /// Nothing changed: the branch is checked out (here or in another worktree), where moving
    /// its ref would leave the files behind. Use `cherry_pick` in that worktree.
    CheckedOut,
    /// Nothing changed: the branch moved while the commits were applied.
    BranchMoved,
}

/// What a commit object says, as far as re-creating it needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawCommit {
    pub(crate) tree: Oid,
    pub(crate) parents: Vec<Oid>,
    author: Author,
    /// The `encoding` header, when the message is not UTF-8.
    pub(crate) encoding: Option<BString>,
    /// The message, byte for byte.
    pub(crate) message: BString,
}

/// A commit's author line, split for `GIT_AUTHOR_*`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Author {
    name: BString,
    email: BString,
    /// `<seconds> <zone>`, as the commit stores it.
    date: BString,
}

impl Repository {
    /// Applies `commits` on top of the local branch `branch`, which must not be checked out,
    /// as new commits, in history order (oldest first) whatever order they are given in
    /// (module docs). With `record_origin`, "(cherry picked from commit …)" is appended to
    /// each message, as `git cherry-pick -x` does.
    ///
    /// `HEAD`, the index and the working tree are never touched. Every outcome but
    /// [`PickOntoOutcome::Done`] leaves the branch where it was. [`GitError::NotFound`]
    /// without such a branch, and for a merge or root commit (neither has the single parent a
    /// pick is made against). [`GitError::Refused`] for the commit a shallow clone's history is
    /// cut at, whose change is not known.
    ///
    /// Destructive: the write queue records an oplog entry first (`OpKind::CherryPick` with
    /// `CaptureScope::new().with_branch(branch)`), so undo moves the branch back.
    pub fn pick_onto(
        &self,
        commits: &[Oid],
        branch: &BStr,
        record_origin: bool,
    ) -> Result<PickOntoOutcome, GitError> {
        let full = branch_ref(branch);
        let Some(old_tip) = self.ref_value(full.as_bstr())? else {
            return Err(GitError::NotFound {
                what: format!("the branch {branch}"),
            });
        };
        if self.worktree_of(full.as_bstr())? {
            return Ok(PickOntoOutcome::CheckedOut);
        }
        self.refuse_change_at_cut(commits)?;
        let ordered = self.history_order(commits)?;
        let sign = self.config_flag("commit.gpgSign")?;
        let mut tip = old_tip;
        let mut tip_tree = self.tree_of(old_tip)?;
        let mut picked = 0;
        for commit in ordered {
            let raw = self.raw_commit(commit)?;
            let [parent] = raw.parents.as_slice() else {
                return Err(GitError::NotFound {
                    what: format!("the single parent of {commit} that a pick is made against"),
                });
            };
            let tree = match self.merge_onto(*parent, tip, commit)? {
                Ok(tree) => tree,
                Err(paths) => return Ok(PickOntoOutcome::Conflicts { commit, paths }),
            };
            if tree == tip_tree {
                continue;
            }
            let message = if record_origin {
                with_origin(&raw.message, commit)
            } else {
                raw.message.clone()
            };
            tip = self.commit_tree(tree, Some(tip), &raw, &message, sign)?;
            tip_tree = tree;
            picked += 1;
        }
        if picked == 0 {
            return Ok(PickOntoOutcome::Empty);
        }
        let noun = if picked == 1 { "commit" } else { "commits" };
        let output = self
            .git()
            .args(["update-ref", "-m"])
            .arg(format!("cherry-pick: {picked} {noun} onto {branch}"))
            .arg("--end-of-options")
            .arg(full.to_os_str_lossy())
            .arg(tip.to_string())
            .arg(old_tip.to_string())
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(PickOntoOutcome::Done { tip, picked });
        }
        if self.ref_value(full.as_bstr())? == Some(old_tip) {
            Err(output.into_failure())
        } else {
            Ok(PickOntoOutcome::BranchMoved)
        }
    }

    /// Whether the ref `full` is checked out in any worktree of the repository.
    fn worktree_of(&self, full: &BStr) -> Result<bool, GitError> {
        let output = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(worktreepath)",
                "--end-of-options",
            ])
            .arg(full.to_os_str_lossy())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(!output.stdout.trim_ascii().is_empty())
    }

    /// The tree of `commit`.
    pub(crate) fn tree_of(&self, commit: Oid) -> Result<Oid, GitError> {
        let output = self
            .git()
            .args(["rev-parse", "--verify", "--end-of-options"])
            .arg(format!("{commit}^{{tree}}"))
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        parse_oid(&output, output.stdout.trim_ascii())
    }

    /// Merges the change `base..theirs` into `ours` in the object database: the merged tree,
    /// or the conflicted paths.
    fn merge_onto(
        &self,
        base: Oid,
        ours: Oid,
        theirs: Oid,
    ) -> Result<Result<Oid, Vec<BString>>, GitError> {
        let output = self
            .git()
            .args([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
            ])
            .arg(format!("--merge-base={base}"))
            .arg("--end-of-options")
            .arg(ours.to_string())
            .arg(theirs.to_string())
            .configs(self.without_own_merge_drivers())
            .run(&Interrupt::new())?;
        // `<tree>\0`, then each conflicted path when there are conflicts (exit status 1).
        let mut fields = output.stdout.split_str("\0");
        let tree = fields.next().unwrap_or_default();
        match output.code() {
            Some(0) => Ok(Ok(parse_oid(&output, tree)?)),
            Some(1) => {
                let mut paths: Vec<BString> = fields
                    .filter(|path| !path.is_empty())
                    .map(BString::from)
                    .collect();
                paths.sort();
                paths.dedup();
                Ok(Err(paths))
            }
            _ => Err(output.into_failure()),
        }
    }

    /// Reads the commit object `commit`.
    pub(crate) fn raw_commit(&self, commit: Oid) -> Result<RawCommit, GitError> {
        let output = self
            .git()
            .args(["cat-file", "commit"])
            .arg(commit.to_string())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        parse_commit(&output.stdout).ok_or_else(|| GitError::Parse {
            command: output.command.clone(),
            detail: format!("cannot read the commit object {commit}"),
        })
    }

    /// Creates a commit of `tree` on `parent` (`None`: a root commit) with `source`'s author
    /// and `message`, which is in `source`'s encoding.
    pub(crate) fn commit_tree(
        &self,
        tree: Oid,
        parent: Option<Oid>,
        source: &RawCommit,
        message: &[u8],
        sign: bool,
    ) -> Result<Oid, GitError> {
        let author = &source.author;
        let mut date = b"@".to_vec();
        date.extend_from_slice(&author.date);
        let env = self
            .env()
            .clone()
            .with_var("GIT_AUTHOR_NAME", OsString::from_vec(author.name.to_vec()))
            .with_var(
                "GIT_AUTHOR_EMAIL",
                OsString::from_vec(author.email.to_vec()),
            )
            .with_var("GIT_AUTHOR_DATE", OsString::from_vec(date));
        // Always named: the user's own `i18n.commitEncoding` is about messages they write, and
        // would label this one wrongly.
        let encoding = source
            .encoding
            .as_ref()
            .map_or("UTF-8".into(), |encoding| encoding.to_str_lossy());
        let mut command = self
            .git()
            .env(&env)
            .config("i18n.commitEncoding", encoding)
            .arg("commit-tree");
        if sign {
            command = command.arg("-S");
        }
        if let Some(parent) = parent {
            command = command.args(["-p", &parent.to_string()]);
        }
        let output = command
            .args(["-F", "-"])
            .arg(tree.to_string())
            .stdin(message)
            .run(&Interrupt::new())?
            .ensure_success()?;
        parse_oid(&output, output.stdout.trim_ascii())
    }
}

/// The object id git printed.
pub(crate) fn parse_oid(output: &Output, text: &[u8]) -> Result<Oid, GitError> {
    text.to_str()
        .ok()
        .and_then(|hex| hex.parse().ok())
        .ok_or_else(|| GitError::Parse {
            command: output.command.clone(),
            detail: format!("expected an object id, got {:?}", text.as_bstr()),
        })
}

/// Parses a commit object: its header lines, a blank line, the message.
fn parse_commit(raw: &[u8]) -> Option<RawCommit> {
    let (headers, message) = raw.split_once_str("\n\n").unwrap_or((raw, b""));
    let mut tree = None;
    let mut parents = Vec::new();
    let mut author = None;
    let mut encoding = None;
    for line in headers.lines() {
        // Continuation lines (a signature's body) start with a space and match no header.
        if let Some(parent) = line.strip_prefix(b"parent ") {
            parents.push(parent.to_str().ok()?.parse().ok()?);
        } else if let Some(line) = line.strip_prefix(b"tree ") {
            tree = Some(line.to_str().ok()?.parse().ok()?);
        } else if let Some(line) = line.strip_prefix(b"author ") {
            author = Some(parse_author(line)?);
        } else if let Some(name) = line.strip_prefix(b"encoding ") {
            encoding = Some(BString::from(name));
        }
    }
    Some(RawCommit {
        tree: tree?,
        parents,
        author: author?,
        encoding,
        message: BString::from(message),
    })
}

/// Splits `Name <email> <seconds> <zone>`.
fn parse_author(line: &[u8]) -> Option<Author> {
    let open = line.rfind_byte(b'<')?;
    let close = open + line.get(open..)?.find_byte(b'>')?;
    Some(Author {
        name: BString::from(line.get(..open)?.trim_ascii()),
        email: BString::from(line.get(open + 1..close)?),
        date: BString::from(line.get(close + 1..)?.trim_ascii()),
    })
}

/// `message` with git's `-x` line naming `commit`: after a blank line, or directly under a
/// closing block of trailers (`Signed-off-by: …`), as git writes it.
fn with_origin(message: &[u8], commit: Oid) -> BString {
    let mut text = BString::from(message.trim_end_with(|c| c == '\n'));
    let last_paragraph = text.rsplit_str("\n\n").next().unwrap_or_default();
    let has_trailers = text.contains_str("\n\n")
        && last_paragraph
            .lines()
            .all(|line| is_trailer(line) || line.starts_with(b"(cherry picked from commit "));
    text.push_str(if has_trailers { "\n" } else { "\n\n" });
    text.push_str(format!("(cherry picked from commit {commit})\n"));
    text
}

/// Whether `line` reads as a trailer: a token of letters, digits and dashes, then `: `.
fn is_trailer(line: &[u8]) -> bool {
    line.find(": ").is_some_and(|colon| {
        colon > 0
            && line
                .iter()
                .take(colon)
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    #[test]
    fn a_commit_object_gives_its_parents_author_and_message() {
        let raw = format!(
            "tree {}\nparent {}\nauthor Ada L <ada@example.invalid> 1700000000 +0130\n\
             committer C <c@example.invalid> 1700000001 +0000\ngpgsig -----BEGIN-----\n \
             author not a header\n -----END-----\nencoding ISO-8859-1\n\nsubject\n\nbody\n",
            oid(1),
            oid(2)
        );
        let commit = parse_commit(raw.as_bytes()).unwrap();
        assert_eq!(commit.tree, oid(1));
        assert_eq!(commit.parents, [oid(2)]);
        assert_eq!(commit.author.name, "Ada L");
        assert_eq!(commit.author.email, "ada@example.invalid");
        assert_eq!(commit.author.date, "1700000000 +0130");
        assert_eq!(commit.encoding, Some(BString::from("ISO-8859-1")));
        assert_eq!(commit.message, "subject\n\nbody\n");
    }

    #[test]
    fn an_author_name_may_hold_angle_brackets_and_be_empty() {
        let author = parse_author(b"A <B> C <c@example.invalid> 5 -0800").unwrap();
        assert_eq!(author.name, "A <B> C");
        assert_eq!(author.email, "c@example.invalid");
        assert_eq!(author.date, "5 -0800");
        let nameless = parse_author(b"<c@example.invalid> 5 +0000").unwrap();
        assert_eq!(nameless.name, "");
    }

    #[test]
    fn the_origin_line_follows_a_blank_line_or_joins_the_trailers() {
        let plain = with_origin(b"subject\n\nbody\n", oid(7));
        assert_eq!(
            plain,
            format!(
                "subject\n\nbody\n\n(cherry picked from commit {})\n",
                oid(7)
            )
        );
        let subject_only = with_origin(b"Fix: the parser\n", oid(7));
        assert_eq!(
            subject_only,
            format!(
                "Fix: the parser\n\n(cherry picked from commit {})\n",
                oid(7)
            ),
            "a subject with a colon is not a trailer block"
        );
        let trailers = with_origin(b"subject\n\nSigned-off-by: A <a@example.invalid>\n", oid(7));
        assert_eq!(
            trailers,
            format!(
                "subject\n\nSigned-off-by: A <a@example.invalid>\n(cherry picked from commit {})\n",
                oid(7)
            )
        );
    }
}
