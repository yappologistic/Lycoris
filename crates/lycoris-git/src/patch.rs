//! Patch files: making them from commits and applying them.
//!
//! - [`Repository::format_patch`] writes commits as one mailbox (`git format-patch --stdout`),
//!   oldest first, the form `git am` reads back.
//! - [`Repository::patch_summary`] reads a patch without applying it: whether it is a mailbox
//!   (commits with authors and messages) or a plain diff, the subjects of its commits, and
//!   the files it changes (`git apply --numstat`), for the preview shown before applying.
//! - [`Repository::import_patch`] applies one. A mailbox goes through `git am --3way` and
//!   becomes commits on the current branch; a patch that does not apply cleanly stops with
//!   `am` in progress ([`Operation::ApplyMailbox`](crate::Operation::ApplyMailbox)), continued,
//!   skipped or aborted like any stopped operation ([`Repository::continue_operation`]). A
//!   plain diff goes through `git apply --index --3way` into the index and working tree;
//!   hunks that need a merge leave conflict stages, resolved like any conflict.
//!
//! A mailbox is applied the way [`Repository::format_patch`] wrote it, so a saved patch
//! always reads back:
//!
//! - a commit without changes becomes a commit without changes (`--empty=keep`) instead of
//!   stopping the series;
//! - carriage returns inside the patch are kept (`--keep-cr`), because they belong to files
//!   stored with CRLF line endings. Only a mailbox whose own lines end in CRLF (one that went
//!   through a mail program) is left to git's default, which strips them;
//! - staged changes are refused before `am` starts
//!   ([`IntegrationOutcome::WouldOverwrite`] naming them). git refuses them too, but only
//!   after it has started, which would leave an operation whose "Continue" commits the
//!   staged work under the patch's message;
//! - local changes to a file the mailbox touches (an unstaged edit or deletion, an untracked
//!   file in its place) are refused the same way, before `am` starts. git stops on them
//!   with the operation in progress and the wording of a failed commit, though no patch
//!   could ever land: the only way on is Abort. Refusing first says why ("Local changes
//!   would be overwritten in …") and starts nothing. The work is not stashed for the user:
//!   a series that then stopped on a conflict would leave the stash to be remembered and
//!   popped by hand over the result. Local changes to other files do not matter and stay.
//!
//! Both kinds fall back to a three-way merge (`--3way`) when the patch names the blobs it was
//! made from and they exist here, so a patch made on an older version of a file still applies
//! or conflicts visibly instead of being refused.
//!
//! Applying is destructive and recorded as [`OpKind::ApplyPatch`](crate::OpKind::ApplyPatch):
//! a mailbox with [`CaptureScope::new`](crate::CaptureScope::new) (undo is `reset --keep` to
//! the old `HEAD`), a plain diff with [`CaptureScope::apply_patch`](crate::CaptureScope::apply_patch)
//! over [`PatchSummary::touched_paths`] (undo writes those paths back).

use bstr::{BStr, BString, ByteSlice};

use crate::file_log::unquote_path;
use crate::sequencer::IfUnchanged;
use crate::{GitError, IntegrationOutcome, Interrupt, Oid, Repository};

/// What a patch holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchKind {
    /// One or more emails (`git format-patch` output): each becomes a commit with its author,
    /// date and message.
    Mailbox,
    /// A plain diff (`git diff` output): changes for the index and working tree, no commit.
    Diff,
}

impl PatchKind {
    /// Tells a mailbox from a plain diff by its first line that is not blank: a mailbox
    /// starts with the `From <sha>` separator `git format-patch` writes or with an email
    /// header (`From:`, `Subject:`, `Date:`); anything else is a diff.
    pub fn detect(patch: &[u8]) -> PatchKind {
        let first = patch
            .lines()
            .map(ByteSlice::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        let headers: [&[u8]; 4] = [b"From ", b"From:", b"Subject:", b"Date:"];
        if headers.iter().any(|header| first.starts_with(header)) {
            PatchKind::Mailbox
        } else {
            PatchKind::Diff
        }
    }
}

/// A patch, read without applying it ([`Repository::patch_summary`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchSummary {
    /// Mailbox or plain diff.
    pub kind: PatchKind,
    /// For a mailbox, each commit's subject in order (`[PATCH 1/3]` prefixes removed); empty
    /// for a plain diff.
    pub subjects: Vec<String>,
    /// The files the patch changes, in the patch's order, each once.
    pub files: Vec<PatchFile>,
}

impl PatchSummary {
    /// Every path the patch can change: each file and, for a rename, its old path too. The
    /// scope [`CaptureScope::apply_patch`](crate::CaptureScope::apply_patch) records.
    pub fn touched_paths(&self) -> Vec<BString> {
        let mut paths: Vec<BString> = Vec::new();
        for file in &self.files {
            for path in file.old_path.iter().chain([&file.path]) {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
        paths
    }
}

/// One file a patch changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchFile {
    /// The path after the patch, relative to the working directory.
    pub path: BString,
    /// For a rename or copy, the path before.
    pub old_path: Option<BString>,
    /// Lines added and removed over the whole patch; `None` for a binary file.
    pub lines: Option<(u32, u32)>,
}

/// How applying a plain diff ([`Repository::import_patch`] with [`PatchKind::Diff`]) ended.
/// A mailbox ends in an [`IntegrationOutcome`] instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffApplyOutcome {
    /// Every change is in the index and the working tree.
    Applied,
    /// The patch applied, but these paths needed a three-way merge that conflicted: they hold
    /// conflict markers and unmerged index entries.
    Conflicted {
        /// The conflicted paths, in status order.
        paths: Vec<BString>,
    },
    /// Nothing changed: the patch does not apply here (its context is missing and the blobs
    /// it names are not in this repository), or local changes to its files are in the way.
    Rejected {
        /// git's reason (`error: patch failed: src/a.rs:12`), its last lines.
        message: String,
    },
}

/// How [`Repository::import_patch`] ended, by the patch's kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    /// A mailbox, applied with `git am`: done, stopped, or refused because of local changes.
    Mailbox(IntegrationOutcome),
    /// A plain diff, applied with `git apply --index`.
    Diff(DiffApplyOutcome),
}

impl Repository {
    /// `commits` as one mailbox, oldest first: `git format-patch --stdout`. Pass them newest
    /// first, as History lists them (git reverses the order it is given). Merge commits are
    /// left out, as `format-patch` does: a selection of merges alone is an empty mailbox.
    /// Reads only; blocks for about a millisecond per commit, so a long selection belongs on
    /// a background thread.
    pub fn format_patch(
        &self,
        commits: &[Oid],
        interrupt: &Interrupt,
    ) -> Result<Vec<u8>, GitError> {
        let command = self.git().args(["format-patch", "--stdout"]);
        // One revision alone means "everything since it" to format-patch; `-1` means itself.
        let command = match commits {
            [] => return Ok(Vec::new()),
            [_] => command.arg("-1"),
            _ => command,
        };
        // `--no-walk` names exactly these commits. Without it a lone merge is skipped by
        // walking on into its history, which exports a commit nobody selected. It has to come
        // after `-1`: a count given later turns walking back on.
        let command = command.arg("--no-walk=unsorted");
        let output = command
            .arg("--end-of-options")
            .args(commits.iter().map(Oid::to_string))
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        Ok(output.stdout)
    }

    /// Reads `patch` without applying it (module docs). A patch git cannot parse is
    /// [`GitError::Failed`] with git's reason; a mailbox whose commits change nothing is
    /// read as its subjects and no files. Reads only; blocks.
    pub fn patch_summary(&self, patch: &[u8]) -> Result<PatchSummary, GitError> {
        let kind = PatchKind::detect(patch);
        let subjects = match kind {
            PatchKind::Mailbox => subjects(patch),
            PatchKind::Diff => Vec::new(),
        };
        let command = self.git().args(["apply", "--numstat", "-z"]);
        // Emails that hold commits but no diff are a patch too (empty commits); anything
        // else without a diff is still refused.
        let command = if subjects.is_empty() {
            command
        } else {
            command.arg("--allow-empty")
        };
        let output = command
            .stdin(patch.to_vec())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut files = parse_numstat(&output.stdout);
        // `git apply --numstat` names a renamed file by its new path alone; where it came
        // from is in the patch's own headers.
        for (path, old_path) in rename_sources(patch) {
            if let Some(file) = files
                .iter_mut()
                .find(|file| file.path == path && file.old_path.is_none())
            {
                file.old_path = Some(old_path);
            }
        }
        Ok(PatchSummary {
            kind,
            subjects,
            files,
        })
    }

    /// Applies `patch` as `kind` says (module docs), with a three-way fallback. Blocks.
    ///
    /// Destructive: the write queue records [`OpKind::ApplyPatch`](crate::OpKind::ApplyPatch)
    /// first, with the scope the module docs name for `kind`.
    #[tracing::instrument(skip_all, fields(?kind))]
    pub fn import_patch(&self, patch: &[u8], kind: PatchKind) -> Result<ImportOutcome, GitError> {
        match kind {
            PatchKind::Mailbox => {
                let in_the_way = self.paths_am_refuses(patch)?;
                if !in_the_way.is_empty() {
                    return Ok(ImportOutcome::Mailbox(IntegrationOutcome::WouldOverwrite {
                        paths: in_the_way,
                    }));
                }
                let head_before = self.head()?.oid();
                let command = self.git().args(["am", "--3way", "--empty=keep"]);
                let command = if sent_with_crlf(patch) {
                    command
                } else {
                    command.arg("--keep-cr")
                };
                let output = command.stdin(patch.to_vec()).run(&Interrupt::new())?;
                self.settle(head_before, output, IfUnchanged::UpToDate)
                    .map(ImportOutcome::Mailbox)
            }
            PatchKind::Diff => self.apply_diff(patch).map(ImportOutcome::Diff),
        }
    }

    /// The paths `git am` cannot start over, in status order: everything staged or unmerged
    /// ("Dirty index"), and every local change to a file `patch` touches (module docs). The
    /// patch is read (`git apply --numstat`) only when the working tree has local changes.
    fn paths_am_refuses(&self, patch: &[u8]) -> Result<Vec<BString>, GitError> {
        let entries = self.status(&Interrupt::new())?.entries;
        // A mailbox git cannot read is left to `am`, which says what is wrong with it.
        let touched = if entries.iter().any(|entry| entry.worktree.is_some()) {
            self.patch_summary(patch)
                .map_or_default(|summary| summary.touched_paths())
        } else {
            Vec::new()
        };
        Ok(entries
            .into_iter()
            .filter(|entry| {
                entry.index.is_some()
                    || entry.conflict.is_some()
                    || (entry.worktree.is_some() && covers_any(entry.path.as_bstr(), &touched))
            })
            .map(|entry| entry.path)
            .collect())
    }

    /// `git apply --index --3way` of a plain diff.
    fn apply_diff(&self, patch: &[u8]) -> Result<DiffApplyOutcome, GitError> {
        let touched: Vec<BString> = self.patch_summary(patch)?.touched_paths();
        let output = self
            .git()
            .args(["apply", "--index", "--3way", "--whitespace=nowarn"])
            .stdin(patch.to_vec())
            .run(&Interrupt::new())?;
        if output.success() {
            return Ok(DiffApplyOutcome::Applied);
        }
        // git exits 1 both when it refused the patch (nothing changed) and when it applied it
        // with conflicts; the index tells which.
        let paths: Vec<BString> = self
            .conflicted_paths()?
            .into_iter()
            .filter(|path| touched.contains(path))
            .collect();
        if !paths.is_empty() {
            return Ok(DiffApplyOutcome::Conflicted { paths });
        }
        Ok(DiffApplyOutcome::Rejected {
            message: last_lines(output.stderr.as_bstr(), 3),
        })
    }
}

/// Whether the status path `entry` is one of `touched` or, for an untracked directory
/// (listed once, ending in `/`), holds one of them.
fn covers_any(entry: &BStr, touched: &[BString]) -> bool {
    touched.iter().any(|path| {
        path.as_bstr() == entry || (entry.ends_with(b"/") && path.starts_with(entry.as_bytes()))
    })
}

/// Whether the mailbox itself is written with CRLF line endings (its first line that is not
/// blank ends in a carriage return): mail that a program rewrote on the way, whose carriage
/// returns are not part of the files. `git format-patch` ends its own lines with a line feed
/// whatever the files hold.
fn sent_with_crlf(mailbox: &[u8]) -> bool {
    mailbox
        .split_str("\n")
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.ends_with(b"\r"))
}

/// Whether `line` separates two emails of a mailbox: `From `, then a sender, then a date that
/// ends in a time and a year (`From 1a2b… Mon Sep 17 00:00:00 2001`). The test git's own
/// splitter applies, so a body line that merely starts with "From " does not count.
fn is_separator(line: &[u8]) -> bool {
    let line = line.trim_end();
    let year = line
        .len()
        .checked_sub(4)
        .and_then(|start| line.get(start..))
        .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit));
    line.starts_with(b"From ") && year && line.contains(&b':')
}

/// The subjects of a mailbox's emails, `[PATCH n/m]` prefixes removed. Only headers count
/// (the lines from the start of an email to its first blank line): a message body may hold a
/// line starting with `Subject:` too. A folded header (continued on lines starting with
/// white space) is joined with single spaces, and words encoded for mail
/// (`=?UTF-8?q?Gr=C3=B6=C3=9Fe?=`, how `git format-patch` writes a subject that is not
/// ASCII) are decoded.
fn subjects(mailbox: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    // An email's headers run from its first line that is not blank to the next blank one.
    let mut in_headers = true;
    let mut headers_begun = false;
    let mut lines = mailbox.lines().peekable();
    while let Some(line) = lines.next() {
        if is_separator(line) {
            in_headers = true;
            headers_begun = false;
            continue;
        }
        if line.trim().is_empty() {
            in_headers = in_headers && !headers_begun;
            continue;
        }
        if !in_headers {
            continue;
        }
        headers_begun = true;
        let Some(rest) = line.strip_prefix(b"Subject:") else {
            continue;
        };
        let mut folded: Vec<&[u8]> = vec![rest.trim()];
        while let Some(next) = lines.peek() {
            if !next
                .first()
                .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
            {
                break;
            }
            folded.push(next.trim());
            lines.next();
        }
        let subject = decode_header(&folded);
        found.push(strip_patch_prefix(&subject).to_owned());
    }
    found
}

/// A header value from its folded lines: joined with single spaces, except that encoded
/// words that follow each other are joined directly (the white space between them is only
/// folding, RFC 2047), and each `=?charset?q?…?=` word is decoded. The bytes are read as
/// UTF-8, which is what git writes unless told otherwise; a word in the `b` encoding or cut
/// short is kept as written.
fn decode_header(folded: &[&[u8]]) -> String {
    let mut out: Vec<u8> = Vec::new();
    let mut after_encoded = false;
    for word in folded.iter().flat_map(|line| line.fields()) {
        let decoded = decode_word(word);
        if !(out.is_empty() || after_encoded && decoded.is_some()) {
            out.push(b' ');
        }
        after_encoded = decoded.is_some();
        out.extend(decoded.unwrap_or_else(|| word.to_vec()));
    }
    out.to_str_lossy().into_owned()
}

/// The bytes of one `=?charset?q?text?=` word: `=XX` is a byte in hexadecimal, `_` a space.
/// `None` when `word` is not such a word.
fn decode_word(word: &[u8]) -> Option<Vec<u8>> {
    let inner = word.strip_prefix(b"=?")?.strip_suffix(b"?=")?;
    let mut parts = inner.splitn_str(3, "?");
    let (_charset, encoding, text) = (parts.next()?, parts.next()?, parts.next()?);
    if !encoding.eq_ignore_ascii_case(b"q") {
        return None;
    }
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'_' => out.push(b' '),
            b'=' => {
                let hex = [bytes.next()?, bytes.next()?];
                let hex = std::str::from_utf8(&hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// The renames and copies a patch describes, as `(new path, old path)` in the patch's order,
/// read from the `rename from` / `rename to` (or `copy from` / `copy to`) lines of each
/// file's header. Only the lines between `diff --git` and the file's first hunk are headers,
/// so the same words in a commit message or in a file's content are not mistaken for one.
fn rename_sources(patch: &[u8]) -> Vec<(BString, BString)> {
    let mut found = Vec::new();
    let mut in_header = false;
    let mut source: Option<BString> = None;
    for line in patch.lines() {
        if line.starts_with(b"diff --git ") {
            in_header = true;
            source = None;
        } else if !in_header {
        } else if let Some(old) = line
            .strip_prefix(b"rename from ")
            .or_else(|| line.strip_prefix(b"copy from "))
        {
            source = Some(unquote_path(old));
        } else if let Some(new) = line
            .strip_prefix(b"rename to ")
            .or_else(|| line.strip_prefix(b"copy to "))
        {
            if let Some(old) = source.take() {
                found.push((unquote_path(new), old));
            }
        } else if [&b"@@"[..], b"--- ", b"Binary files ", b"GIT binary patch"]
            .iter()
            .any(|start| line.starts_with(start))
        {
            in_header = false;
        }
    }
    found
}

/// `subject` without a leading `[PATCH …]` tag.
fn strip_patch_prefix(subject: &str) -> &str {
    if subject.starts_with("[PATCH")
        && let Some(end) = subject.find(']')
    {
        return subject[end + 1..].trim_start();
    }
    subject
}

/// Parses `git apply --numstat -z`: one `added\tremoved\tpath\0` record per file of each
/// patch, `-` counts marking a binary file. A renamed file is named by its new path alone
/// (unlike `git diff --numstat -z`, `git apply` has no rename form; see [`rename_sources`]).
/// A path that appears in several patches of a series is merged into one entry with its
/// counts summed.
fn parse_numstat(output: &[u8]) -> Vec<PatchFile> {
    let mut files: Vec<PatchFile> = Vec::new();
    for record in output.split_str("\0") {
        let mut parts = record.splitn_str(3, "\t");
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let count = |field: &[u8]| {
            field
                .to_str()
                .ok()
                .and_then(|text| text.parse::<u32>().ok())
        };
        let lines = count(added).zip(count(removed));
        match files.iter_mut().find(|file| file.path == path) {
            Some(file) => {
                file.lines = file
                    .lines
                    .zip(lines)
                    .map(|((a, r), (more_a, more_r))| (a + more_a, r + more_r));
            }
            None => files.push(PatchFile {
                path: BString::from(path),
                old_path: None,
                lines,
            }),
        }
    }
    files
}

/// The last `count` lines of `text` that are not blank, joined by newlines.
fn last_lines(text: &BStr, count: usize) -> String {
    let lines: Vec<&[u8]> = text
        .lines()
        .map(ByteSlice::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(count);
    lines
        .iter()
        .skip(start)
        .map(|line| line.to_str_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{
        PatchFile, PatchKind, covers_any, parse_numstat, rename_sources, sent_with_crlf,
        strip_patch_prefix, subjects,
    };
    use bstr::{BStr, BString};

    #[test]
    fn a_local_change_is_in_the_way_only_on_a_path_the_patch_touches() {
        let touched = [BString::from("src/a.rs"), BString::from("docs/new/b.md")];
        assert!(covers_any(BStr::new("src/a.rs"), &touched));
        assert!(!covers_any(BStr::new("src/a.rs.orig"), &touched));
        assert!(!covers_any(BStr::new("src"), &touched));
        // An untracked directory is one status entry for everything below it.
        assert!(covers_any(BStr::new("docs/new/"), &touched));
        assert!(!covers_any(BStr::new("docs/ne/"), &touched));
        assert!(!covers_any(BStr::new("src/a.rs"), &[]));
    }

    #[test]
    fn mailboxes_and_diffs_are_told_apart() {
        let mailbox = b"From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\nFrom: A <a@b>\n";
        assert_eq!(PatchKind::detect(mailbox), PatchKind::Mailbox);
        assert_eq!(PatchKind::detect(b"\nSubject: x\n"), PatchKind::Mailbox);
        assert_eq!(PatchKind::detect(b"diff --git a/f b/f\n"), PatchKind::Diff);
        assert_eq!(PatchKind::detect(b"--- a/f\n+++ b/f\n"), PatchKind::Diff);
        assert_eq!(PatchKind::detect(b""), PatchKind::Diff);
    }

    #[test]
    fn subjects_drop_the_patch_tag_and_unfold() {
        let mailbox = b"From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            Subject: [PATCH 1/2] First\nFrom: x\n\nbody\n\
            From 1123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            From: x\nSubject: [PATCH 2/2] A long\n subject line\n\nbody\n";
        assert_eq!(subjects(mailbox), ["First", "A long subject line"]);
        assert_eq!(strip_patch_prefix("Plain"), "Plain");
        assert_eq!(strip_patch_prefix("[PATCH] One"), "One");
    }

    /// A commit message can quote a header; only the email's own headers name commits, or the
    /// preview would promise more commits than the patch holds.
    #[test]
    fn a_subject_line_in_a_message_body_is_not_a_commit() {
        let mailbox = b"From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            From: x\nSubject: [PATCH] Real\n\nSubject: quoted in the body\n\
            From here on, see 10:30 notes\nSubject: still the body\n---\n";
        assert_eq!(subjects(mailbox), ["Real"]);
        // One email without the separator line (saved from a mail program), after blank lines.
        assert_eq!(
            subjects(b"\n\nFrom: x\nSubject: Lone\n\nSubject: body\n"),
            ["Lone"]
        );
    }

    /// `git format-patch` writes a subject that is not ASCII as encoded words, folded when
    /// long; the preview shows the words the commit will have.
    #[test]
    fn subjects_encoded_for_mail_are_decoded() {
        let mailbox = b"From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            Subject: [PATCH] =?UTF-8?q?Gr=C3=B6=C3=9Fe=20=F0=9F=8E=89=20fix:=20a=20rat?=\n \
            =?UTF-8?q?her=20long_subject?=\n\n";
        assert_eq!(
            subjects(mailbox),
            ["Gr\u{f6}\u{df}e \u{1f389} fix: a rather long subject"]
        );
        // Plain words around an encoded one keep their spaces; a broken word is left alone.
        assert_eq!(
            subjects(b"Subject: Fix =?UTF-8?q?caf=C3=A9?= menu =?UTF-8?q?=C?=\n\n"),
            ["Fix caf\u{e9} menu =?UTF-8?q?=C?="]
        );
    }

    #[test]
    fn only_a_mailbox_written_with_crlf_counts_as_sent_with_it() {
        assert!(sent_with_crlf(b"\r\nFrom: x\r\nSubject: y\r\n"));
        // format-patch output for a file stored with CRLF: the headers end in a line feed.
        assert!(!sent_with_crlf(b"From: x\nSubject: y\n\n+line\r\n"));
        assert!(!sent_with_crlf(b""));
    }

    #[test]
    fn numstat_reads_binaries_and_repeats() {
        let output = b"1\t2\ta.txt\0-\t-\timg.png\0\x30\t0\tnew.txt\0\x33\t1\ta.txt\0";
        assert_eq!(
            parse_numstat(output),
            [
                PatchFile {
                    path: BString::from("a.txt"),
                    old_path: None,
                    lines: Some((4, 3)),
                },
                PatchFile {
                    path: BString::from("img.png"),
                    old_path: None,
                    lines: None,
                },
                PatchFile {
                    path: BString::from("new.txt"),
                    old_path: None,
                    lines: Some((0, 0)),
                },
            ]
        );
    }

    /// Where a renamed file came from is read from the file headers only, quoted names
    /// included; the same words in a message or in content are not a rename.
    #[test]
    fn rename_sources_come_from_file_headers_only() {
        let patch = b"Subject: x\n\nrename from nowhere\nrename to nothing\n---\n\
            diff --git a/old.txt b/new.txt\nsimilarity index 90%\n\
            rename from old.txt\nrename to new.txt\n--- a/old.txt\n+++ b/new.txt\n\
            @@ -1 +1 @@\n-rename from a\n+rename to b\n\
            diff --git \"a/t\\tab\" b/plain\nsimilarity index 100%\n\
            rename from \"t\\tab\"\nrename to plain\n";
        assert_eq!(
            rename_sources(patch),
            [
                (BString::from("new.txt"), BString::from("old.txt")),
                (BString::from("plain"), BString::from("t\tab")),
            ]
        );
    }
}
