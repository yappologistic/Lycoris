//! Where a line of a shown commit range is in the whole pull request.
//!
//! GitHub anchors a new review comment to a line of the pull request's full diff at its head:
//! a line of the head (`RIGHT`), or a line the pull request deletes, numbered as on the merge
//! base (`LEFT`). The Files tab can show another diff: one commit, a run of commits, or
//! everything since the viewer's last review. [`Anchors`] translates between the two for one
//! file, by the lines git leaves unchanged between the commits on either side:
//!
//! ```text
//! merge base ── before ── shown old side ── shown diff ── shown new side ── after ── head
//! ```
//!
//! - **New comments** ([`Anchors::github`]): a new or unchanged line must still be at the head
//!   and in a hunk of the full diff; a deleted one must be a line the full diff deletes too.
//!   Several lines must all still be the same lines, next to each other, in one hunk. Anything
//!   else is [`Refused`], which says why in words.
//! - **Existing comments** ([`Placing::place`]): the same way back. A comment whose line is not
//!   certain in the shown diff is not placed. An outdated comment sits where it was written
//!   when the shown new side is the very commit it was written on ([`Placing::written_at`]).
//!
//! The file may have another name at the merge base or the head; renames are followed as git
//! finds them. [`read`] blocks; the tab runs it off the UI thread.

use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use lycoris_diff::{Content, FileDiff, FileStatus, Hunk, Line, LineKind, LineRange};
use lycoris_git::{ChangedFile, DiffRequest, DiffTarget, GitError, Interrupt, Oid, Repository};
use lycoris_ui::{DiffSide, LineRef};

use super::source::{LocalDiff, LocalPull};

/// Why GitHub cannot take a comment on the picked lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// A later commit changed or removed the line.
    ChangedLater,
    /// The line is at the head, but the pull request's full diff does not show it.
    OutsidePull,
    /// The full diff does not delete this deleted line.
    NotDeleted,
    /// The lines are no longer the same lines next to each other in one hunk.
    Apart,
    /// The pull request as a whole does not change the file.
    FileUnchanged,
    /// git could not relate the shown commits to the whole pull request.
    Unknown,
}

impl Refused {
    /// The reason, for the line it is about.
    pub(super) fn words(self) -> &'static str {
        match self {
            Refused::ChangedLater => {
                "A later commit changed this line, and GitHub only takes comments on the latest \
                 version. Comment on it under “All commits”."
            }
            Refused::OutsidePull => {
                "GitHub only takes comments on the lines a pull request changes and the few \
                 around them. This line isn't one of them."
            }
            Refused::NotDeleted => {
                "GitHub can't take a comment on this deleted line: the pull request as a whole \
                 doesn't delete it."
            }
            Refused::Apart => {
                "These lines aren't together in the pull request's full diff, or a later commit \
                 changed some of them, so GitHub can't take one comment on all of them. Pick \
                 fewer lines."
            }
            Refused::FileUnchanged => {
                "GitHub can't take a comment here: the pull request as a whole doesn't change \
                 this file."
            }
            Refused::Unknown => {
                "Lycoris couldn't find this line in the whole pull request, so a comment could \
                 land on the wrong line. Comment on it under “All commits”."
            }
        }
    }
}

/// How a file's lines moved from one commit to another.
#[derive(Debug, Clone)]
enum LineMap {
    /// The file is the same in both.
    Same,
    /// The lines this diff leaves unchanged.
    Diff(Arc<FileDiff>),
    /// The file is in only one of them, or has no lines.
    Lost,
}

impl LineMap {
    /// Where line `line` of the older commit is in the newer one, if it is unchanged there.
    fn forward(&self, line: u32) -> Option<u32> {
        match self {
            LineMap::Same => Some(line),
            LineMap::Diff(diff) => unchanged(diff.hunks(), line, DiffSide::Old),
            LineMap::Lost => None,
        }
    }

    /// Where line `line` of the newer commit was in the older one, if it is unchanged since.
    fn back(&self, line: u32) -> Option<u32> {
        match self {
            LineMap::Same => Some(line),
            LineMap::Diff(diff) => unchanged(diff.hunks(), line, DiffSide::New),
            LineMap::Lost => None,
        }
    }
}

/// The number of `line` on one side of a hunk line.
fn number(line: &Line, side: DiffSide) -> Option<u32> {
    match side {
        DiffSide::Old => line.old_line,
        DiffSide::New => line.new_line,
    }
}

/// The first line a range covers; for an empty one, the line after where it sits.
fn first_of(range: LineRange) -> u32 {
    if range.count == 0 {
        range.start.saturating_add(1)
    } else {
        range.start
    }
}

/// The other side's number of line `line` of `side`, when the diff leaves that line unchanged.
fn unchanged(hunks: &[Hunk], line: u32, side: DiffSide) -> Option<u32> {
    let other = match side {
        DiffSide::Old => DiffSide::New,
        DiffSide::New => DiffSide::Old,
    };
    // How far the lines between two hunks moved.
    let mut moved = 0;
    for hunk in hunks {
        let (here, there) = match side {
            DiffSide::Old => (hunk.old, hunk.new),
            DiffSide::New => (hunk.new, hunk.old),
        };
        let first = first_of(here);
        if line < first {
            break;
        }
        if line - first < here.count {
            return hunk
                .lines
                .iter()
                .find(|entry| number(entry, side) == Some(line))
                .and_then(|entry| number(entry, other));
        }
        moved = i64::from(first_of(there)) + i64::from(there.count)
            - i64::from(first)
            - i64::from(here.count);
    }
    u32::try_from(i64::from(line) + moved)
        .ok()
        .filter(|line| *line > 0)
}

/// Whether every line from `start` to `end`, of one side, is next to the one before it where
/// `moved` puts them; `first` is where it puts `start`.
fn together(
    start: LineRef,
    end: LineRef,
    first: LineRef,
    moved: impl Fn(LineRef) -> Option<LineRef>,
) -> bool {
    let shift = i64::from(first.line) - i64::from(start.line);
    (start.line.min(end.line)..=start.line.max(end.line)).all(|line| {
        moved(LineRef { line, ..start })
            .is_some_and(|at| i64::from(at.line) - i64::from(line) == shift)
    })
}

/// The rows `start` through `end` of the one hunk that has both.
fn rows(file: &FileDiff, start: LineRef, end: LineRef) -> Option<&[Line]> {
    file.hunks().iter().find_map(|hunk| {
        let row = |at: LineRef| {
            hunk.lines
                .iter()
                .position(|line| number(line, at.side) == Some(at.line))
        };
        let (start, end) = (row(start)?, row(end)?);
        hunk.lines.get(start.min(end)..=start.max(end))
    })
}

/// The commits a shown diff sits between, and what changed around it: the same for every file
/// of that diff.
#[derive(Debug)]
pub(super) struct Ends {
    /// The diff these are about, and the pull request it was read for.
    of: (LocalDiff, LocalPull),
    merge_base: Oid,
    head: Oid,
    /// What the whole pull request changes.
    whole: Vec<ChangedFile>,
    /// What changed from the shown new side to the head; nothing when it is the head.
    later: Vec<ChangedFile>,
}

/// Where the lines of one shown file are in the whole pull request (see the module docs).
#[derive(Debug)]
pub(super) struct Anchors {
    /// The head the lines are numbered at.
    head: String,
    /// The commit of the shown new side.
    shown: String,
    /// The file as the shown diff names it.
    shown_path: String,
    /// The file as GitHub names it in the full diff.
    path: String,
    /// The file's part of the full diff; `None` when the pull request does not change it.
    whole: Option<Arc<FileDiff>>,
    /// The merge base to the shown old side.
    before: LineMap,
    /// The shown new side to the head.
    after: LineMap,
}

impl Anchors {
    /// The head commit the comments are numbered at.
    pub(super) fn head(&self) -> &str {
        &self.head
    }

    /// The file's part of the pull request's full diff.
    pub(super) fn whole(&self) -> Option<&FileDiff> {
        self.whole.as_deref()
    }

    /// The path, first and last line GitHub takes for a comment on lines `start` through
    /// `end` of `file`, the diff on screen.
    pub(super) fn github(
        &self,
        file: &FileDiff,
        start: LineRef,
        end: LineRef,
    ) -> Result<(String, LineRef, LineRef), Refused> {
        let whole = self.whole.as_deref().ok_or(Refused::FileUnchanged)?;
        let (start, end) = (on_new_side(file, start), on_new_side(file, end));
        let first = self.at_head(whole, start)?;
        let last = if start == end {
            first
        } else {
            self.at_head(whole, end)?
        };
        if start != end {
            let between = rows(whole, first, last).ok_or(Refused::Apart)?;
            let same = if start.side == end.side {
                together(start, end, first, |at| self.at_head_row(at))
            } else {
                // Across the sides, every row between must be the same row in both diffs.
                rows(file, start, end).is_some_and(|shown| {
                    shown.len() == between.len()
                        && shown.iter().zip(between).all(|(shown, whole)| {
                            row_ref(shown).and_then(|at| self.at_head_row(at)) == row_ref(whole)
                        })
                })
            };
            if !same {
                return Err(Refused::Apart);
            }
        }
        Ok((self.path.clone(), first, last))
    }

    /// Where shown line `at` is in the full diff, wherever that is.
    fn at_head_row(&self, at: LineRef) -> Option<LineRef> {
        match at.side {
            DiffSide::New => self.after.forward(at.line).map(LineRef::new),
            DiffSide::Old => self.before.back(at.line).map(LineRef::old),
        }
    }

    /// Where shown line `at` is in the full diff, if GitHub takes a comment on it.
    fn at_head(&self, whole: &FileDiff, at: LineRef) -> Result<LineRef, Refused> {
        let found = self.at_head_row(at);
        let mut lines = whole.hunks().iter().flat_map(|hunk| &hunk.lines);
        match at.side {
            DiffSide::New => {
                let found = found.ok_or(Refused::ChangedLater)?;
                lines
                    .any(|line| line.new_line == Some(found.line))
                    .then_some(found)
                    .ok_or(Refused::OutsidePull)
            }
            DiffSide::Old => found
                .filter(|found| {
                    lines.any(|line| {
                        line.kind == LineKind::Removed && line.old_line == Some(found.line)
                    })
                })
                .ok_or(Refused::NotDeleted),
        }
    }

    /// Where line `at` of the full diff is on the shown one, if it is certain.
    fn in_shown(&self, at: LineRef) -> Option<LineRef> {
        match at.side {
            DiffSide::New => self.after.back(at.line).map(LineRef::new),
            DiffSide::Old => self.before.forward(at.line).map(LineRef::old),
        }
    }
}

/// `at` as GitHub sides it: an unchanged line is on the new side whichever number was pressed.
fn on_new_side(file: &FileDiff, at: LineRef) -> LineRef {
    match at.side {
        DiffSide::New => at,
        DiffSide::Old => unchanged(file.hunks(), at.line, DiffSide::Old).map_or(at, LineRef::new),
    }
}

/// A row as GitHub names it: a removed line on the old side, any other on the new.
fn row_ref(line: &Line) -> Option<LineRef> {
    match line.kind {
        LineKind::Removed => line.old_line.map(LineRef::old),
        LineKind::Added | LineKind::Context => line.new_line.map(LineRef::new),
    }
}

/// How the comments on GitHub's lines are placed in the shown file.
#[derive(Debug, Clone, Copy)]
pub(super) enum Placing<'a> {
    /// The pull request's full diff is shown: GitHub's lines are its lines. The file's path.
    Whole(&'a str),
    /// Another range is shown.
    Part(&'a Anchors),
}

impl Placing<'_> {
    /// Where a comment on `at` (from line `from`, for several) of GitHub's file `path` goes in
    /// the shown file; `None` when it is on another file or its line is not certain here.
    pub(super) fn place(
        self,
        path: &str,
        at: LineRef,
        from: Option<LineRef>,
    ) -> Option<(LineRef, Option<LineRef>)> {
        let anchors = match self {
            Placing::Whole(shown) => return (shown == path).then_some((at, from)),
            Placing::Part(anchors) => anchors,
        };
        if anchors.path != path {
            return None;
        }
        let shown_at = anchors.in_shown(at)?;
        let Some(from) = from else {
            return Some((shown_at, None));
        };
        let shown_from = anchors.in_shown(from)?;
        // Lines that changed or came between them since are not what was commented on.
        let same =
            from.side != at.side || together(from, at, shown_from, |line| anchors.in_shown(line));
        same.then_some((shown_at, Some(shown_from)))
    }

    /// Whether the shown new side is `commit`'s version of `path`, so a line a comment had
    /// when it was written on that commit is the same line here.
    pub(super) fn written_at(self, path: &str, commit: Option<&str>) -> bool {
        match self {
            Placing::Whole(_) => false,
            Placing::Part(anchors) => {
                anchors.shown_path == path && commit == Some(anchors.shown.as_str())
            }
        }
    }
}

/// Relates file `path` (`old_path` before a rename) of `diff` to the whole of `pull`, reusing
/// `ends` when they are about the same diff. `None` when the clone lacks the base commit, or
/// the base and the head share no commit. Blocks.
pub(super) fn read(
    repository: &Repository,
    diff: LocalDiff,
    pull: &LocalPull,
    path: &str,
    old_path: Option<&str>,
    ends: Option<Arc<Ends>>,
    interrupt: &Interrupt,
) -> Result<Option<(Arc<Ends>, Anchors)>, GitError> {
    let ends = match ends.filter(|ends| ends.of.0 == diff && ends.of.1 == *pull) {
        Some(ends) => ends,
        None => match read_ends(repository, diff, pull, interrupt)? {
            Some(ends) => Arc::new(ends),
            None => return Ok(None),
        },
    };
    let (from, to) = match diff {
        LocalDiff::Commit(oid) => (None, oid),
        LocalDiff::Range { from, to } => (Some(from), to),
    };
    let shown = BString::from(path);
    // The file's name at the head, then its part of the whole pull request.
    let renamed = |files: &[ChangedFile], old: &BString| {
        files
            .iter()
            .find(|file| file.status == FileStatus::Renamed && file.old_path.as_ref() == Some(old))
            .and_then(|file| file.new_path.clone())
    };
    let at_head = renamed(&ends.later, &shown).unwrap_or_else(|| shown.clone());
    let in_whole = |name: &BString| ends.whole.iter().find(|file| file.path() == name.as_bstr());
    let entry = in_whole(&at_head)
        .or_else(|| renamed(&ends.whole, &at_head).and_then(|name| in_whole(&name)));
    let github = entry.map_or_else(|| at_head.clone(), |entry| entry.path().to_owned());
    let at_base = entry
        .filter(|entry| entry.status == FileStatus::Renamed)
        .and_then(|entry| entry.old_path.clone())
        .unwrap_or_else(|| github.clone());
    let whole = match entry {
        Some(_) => file_diff(
            repository,
            (ends.merge_base, &at_base),
            (ends.head, &github),
            interrupt,
        )?
        .into_iter()
        .find(|file| file.path() == Some(github.as_bstr())),
        None => None,
    };
    let old_name = old_path.map_or_else(|| shown.clone(), BString::from);
    let before = match from {
        Some(from) => between(
            repository,
            (ends.merge_base, &at_base),
            (from, &old_name),
            interrupt,
        )?,
        None => LineMap::Lost,
    };
    let after = between(repository, (to, &shown), (ends.head, &at_head), interrupt)?;
    let anchors = Anchors {
        head: pull.head.clone(),
        shown: to.to_string(),
        shown_path: path.to_owned(),
        path: github.to_str_lossy().into_owned(),
        whole: whole.map(Arc::new),
        before,
        after,
    };
    Ok(Some((ends, anchors)))
}

fn read_ends(
    repository: &Repository,
    diff: LocalDiff,
    pull: &LocalPull,
    interrupt: &Interrupt,
) -> Result<Option<Ends>, GitError> {
    let (Ok(base), Ok(head)) = (pull.base.parse::<Oid>(), pull.head.parse::<Oid>()) else {
        return Ok(None);
    };
    let known = repository.commits_exist(&[pull.base.as_str(), pull.head.as_str()])?;
    if known.len() != 2 || known.contains(&false) {
        return Ok(None);
    }
    let Some(merge_base) = repository.merge_base(base, head)? else {
        return Ok(None);
    };
    let (LocalDiff::Commit(to) | LocalDiff::Range { to, .. }) = diff;
    let later = if to == head {
        Vec::new()
    } else {
        repository.range_files(to, head, interrupt)?
    };
    Ok(Some(Ends {
        of: (diff, pull.clone()),
        merge_base,
        head,
        whole: repository.range_files(merge_base, head, interrupt)?,
        later,
    }))
}

/// How the lines of one version of a file moved to another.
fn between(
    repository: &Repository,
    old: (Oid, &BString),
    new: (Oid, &BString),
    interrupt: &Interrupt,
) -> Result<LineMap, GitError> {
    if old.0 == new.0 {
        return Ok(if old.1 == new.1 {
            LineMap::Same
        } else {
            LineMap::Lost
        });
    }
    let files = file_diff(repository, old, new, interrupt)?;
    if files.is_empty() && old.1 == new.1 {
        return Ok(LineMap::Same);
    }
    Ok(files
        .into_iter()
        .find(|file| {
            file.old_path.as_ref() == Some(old.1)
                && file.new_path.as_ref() == Some(new.1)
                && matches!(file.content, Content::Text(_))
        })
        .map_or(LineMap::Lost, |file| LineMap::Diff(Arc::new(file))))
}

/// git's diff of one file between two commits, both of its names asked for.
fn file_diff(
    repository: &Repository,
    old: (Oid, &BString),
    new: (Oid, &BString),
    interrupt: &Interrupt,
) -> Result<Vec<FileDiff>, GitError> {
    let mut paths = vec![old.1.clone()];
    if new.1 != old.1 {
        paths.push(new.1.clone());
    }
    let target = DiffTarget::Range {
        from: old.0,
        to: new.0,
    };
    Ok(repository
        .diff(&DiffRequest::new(target).paths(paths), interrupt)?
        .files)
}

#[cfg(test)]
mod tests {
    use lycoris_testkit::TestRepo;

    use super::*;

    /// A pull request of three commits over a file of twenty lines:
    /// `first` changes line 10 and adds two lines after line 3, `second` adds a line at the
    /// top, changes one of the added lines and deletes line 15, `third` puts line 15 back.
    fn pull() -> (TestRepo, Repository) {
        let numbered = |edit: &dyn Fn(&mut Vec<String>)| {
            let mut lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
            edit(&mut lines);
            lines.join("\n") + "\n"
        };
        let first = |lines: &mut Vec<String>| {
            lines[9] = "ten".to_owned();
            lines.splice(3..3, ["added a".to_owned(), "added b".to_owned()]);
        };
        let second = |lines: &mut Vec<String>| {
            first(lines);
            lines[4] = "added B".to_owned();
            lines.retain(|line| line != "line 15");
            lines.insert(0, "top".to_owned());
        };
        let third = |lines: &mut Vec<String>| {
            second(lines);
            let at = lines.iter().position(|line| line == "line 16").unwrap();
            lines.insert(at, "line 15".to_owned());
        };
        let repo = TestRepo::script("write other.txt one\ncommit Start");
        let commit = |text: String, name: &str| {
            std::fs::write(repo.path().join("a.txt"), text).unwrap();
            repo.git(&["add", "a.txt"]);
            repo.git(&["commit", "-m", name]);
            repo.git(&["tag", name]);
        };
        commit(numbered(&|_| {}), "base");
        repo.git(&["switch", "-c", "feature"]);
        commit(numbered(&first), "first");
        commit(numbered(&second), "second");
        commit(numbered(&third), "third");
        let repository = Repository::discover_with(
            repo.path(),
            lycoris_git::RepositoryOptions {
                env: lycoris_git::GitEnv::hermetic(repo.home()),
                ..lycoris_git::RepositoryOptions::default()
            },
        )
        .unwrap();
        (repo, repository)
    }

    /// `path` of the diff `from..to`, and where its lines are in `base...head`.
    fn anchored(
        (repo, repository): &(TestRepo, Repository),
        (from, to, head): (&str, &str, &str),
        (old_path, path): (&str, &str),
    ) -> (FileDiff, Anchors) {
        let oid = |name: &str| -> Oid { repo.rev_parse(name).parse().unwrap() };
        let diff = LocalDiff::Range {
            from: oid(from),
            to: oid(to),
        };
        let pull = LocalPull {
            head: repo.rev_parse(head),
            base: repo.rev_parse("base"),
        };
        let interrupt = Interrupt::new();
        let (_, anchors) = read(
            repository,
            diff,
            &pull,
            path,
            (old_path != path).then_some(old_path),
            None,
            &interrupt,
        )
        .unwrap()
        .expect("the clone has every commit");
        let (old, new) = (BString::from(old_path), BString::from(path));
        let file = file_diff(repository, (oid(from), &old), (oid(to), &new), &interrupt)
            .unwrap()
            .remove(0);
        (file, anchors)
    }

    fn one(file: &FileDiff, anchors: &Anchors, at: LineRef) -> Result<LineRef, Refused> {
        anchors.github(file, at, at).map(|(path, start, end)| {
            assert_eq!((path.as_str(), start), ("a.txt", end));
            end
        })
    }

    /// In the first commit: its added line a later commit left alone is one line further down
    /// at the head, the one a later commit rewrote is refused, and so is a line of its context
    /// the full diff does not reach; its deleted line is numbered as on the merge base.
    #[test]
    fn a_commits_lines_are_found_at_the_head_or_refused() {
        let pull = pull();
        let (file, anchors) = anchored(&pull, ("base", "first", "third"), ("a.txt", "a.txt"));
        assert_eq!(
            one(&file, &anchors, LineRef::new(4)),
            Ok(LineRef::new(5)),
            "`added a`"
        );
        assert_eq!(
            one(&file, &anchors, LineRef::new(5)),
            Err(Refused::ChangedLater),
            "`added b` became `added B`"
        );
        assert_eq!(
            one(&file, &anchors, LineRef::old(10)),
            Ok(LineRef::old(10)),
            "`line 10` is deleted by the whole pull request too"
        );
        assert_eq!(
            one(&file, &anchors, LineRef::old(3)),
            Ok(LineRef::new(4)),
            "an unchanged line pressed on the old side is a line of the head"
        );
        assert_eq!(
            one(&file, &anchors, LineRef::new(20)),
            Err(Refused::OutsidePull),
            "far from every change"
        );
    }

    /// In the second commit: the line it deletes comes back later, so the full diff does not
    /// delete it, and the line it rewrites was never on the base.
    #[test]
    fn a_deleted_line_the_whole_pull_request_keeps_is_refused() {
        let pull = pull();
        let (file, anchors) = anchored(&pull, ("first", "second", "third"), ("a.txt", "a.txt"));
        assert_eq!(
            one(&file, &anchors, LineRef::old(17)),
            Err(Refused::NotDeleted),
            "`line 15` is back at the head"
        );
        assert_eq!(
            one(&file, &anchors, LineRef::old(5)),
            Err(Refused::NotDeleted),
            "`added b` was only ever inside the pull request"
        );
        // Without the commit that puts it back, it is deleted from the merge base's line 15.
        let (file, anchors) = anchored(&pull, ("first", "second", "second"), ("a.txt", "a.txt"));
        assert_eq!(one(&file, &anchors, LineRef::old(17)), Ok(LineRef::old(15)));
    }

    /// Several lines are taken only while they are the same lines, still together.
    #[test]
    fn a_range_must_still_be_the_same_lines_together() {
        let pull = pull();
        let (file, anchors) = anchored(&pull, ("base", "first", "third"), ("a.txt", "a.txt"));
        assert_eq!(
            anchors.github(&file, LineRef::new(2), LineRef::new(4)),
            Ok(("a.txt".to_owned(), LineRef::new(3), LineRef::new(5)))
        );
        assert_eq!(
            anchors.github(&file, LineRef::old(10), LineRef::new(12)),
            Ok(("a.txt".to_owned(), LineRef::old(10), LineRef::new(13))),
            "from the deleted line to the one in its place"
        );
        // `added b`, between them, was rewritten later: the ends alone are not the lines.
        let (above, below) = (LineRef::new(4), LineRef::new(6));
        assert!(one(&file, &anchors, above).is_ok() && one(&file, &anchors, below).is_ok());
        assert_eq!(anchors.github(&file, above, below), Err(Refused::Apart));
        // `line 14` and `line 16` are neighbours in the second commit, not at the head.
        let (file, anchors) = anchored(&pull, ("first", "second", "third"), ("a.txt", "a.txt"));
        let (above, below) = (LineRef::new(17), LineRef::new(18));
        assert!(rows(&file, above, below).is_some(), "together when shown");
        assert!(anchors.github(&file, above, below).is_err());
    }

    /// Comments go the same way back, and only where their line is certain.
    #[test]
    fn existing_comments_are_placed_only_on_a_certain_line() {
        let pull = pull();
        let (_, anchors) = anchored(&pull, ("base", "first", "third"), ("a.txt", "a.txt"));
        let placing = Placing::Part(&anchors);
        assert_eq!(
            placing.place("a.txt", LineRef::new(5), None),
            Some((LineRef::new(4), None))
        );
        assert_eq!(
            placing.place("a.txt", LineRef::new(6), None),
            None,
            "`added B` is not in this commit"
        );
        assert_eq!(
            placing.place("a.txt", LineRef::old(10), None),
            Some((LineRef::old(10), None))
        );
        assert_eq!(
            placing.place("a.txt", LineRef::new(5), Some(LineRef::new(1))),
            None,
            "its first line, `top`, is not in this commit"
        );
        assert_eq!(
            placing.place("a.txt", LineRef::new(7), Some(LineRef::new(5))),
            None,
            "`added B`, between its lines, is not in this commit"
        );
        assert_eq!(placing.place("other.txt", LineRef::new(5), None), None);
        let first = pull.0.rev_parse("first");
        assert!(placing.written_at("a.txt", Some(&first)));
        assert!(!placing.written_at("a.txt", Some(&pull.0.rev_parse("third"))));
        assert_eq!(
            Placing::Whole("a.txt").place("a.txt", LineRef::new(6), None),
            Some((LineRef::new(6), None))
        );
    }

    /// A file renamed after the shown commit takes its comments under its name at the head.
    #[test]
    fn a_later_rename_is_followed() {
        let pull = pull();
        pull.0.git(&["mv", "a.txt", "b.txt"]);
        pull.0.git(&["commit", "-m", "rename"]);
        let (file, anchors) = anchored(&pull, ("base", "first", "feature"), ("a.txt", "a.txt"));
        assert_eq!(
            anchors.github(&file, LineRef::new(4), LineRef::new(4)),
            Ok(("b.txt".to_owned(), LineRef::new(5), LineRef::new(5)))
        );
        assert_eq!(
            anchors.github(&file, LineRef::old(10), LineRef::old(10)),
            Ok(("b.txt".to_owned(), LineRef::old(10), LineRef::old(10)))
        );
        assert_eq!(
            Placing::Part(&anchors).place("b.txt", LineRef::new(5), None),
            Some((LineRef::new(4), None))
        );
    }
}
