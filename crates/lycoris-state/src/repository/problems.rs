//! What a repository's reads could not read, said once.
//!
//! A read keeps the parts it could read ([`Parts::read`](crate::snapshot::Parts::read)), so
//! one unreadable ref or one failing part never hides the rest of the repository. What was
//! left out still has to reach the user, but a repository is read again on every watcher
//! event and window focus, and a problem that stands (a zero-length ref file a crash left
//! behind stays until someone repairs it) would otherwise be posted on each of them.
//!
//! The model therefore remembers, per part, whether its latest read failed and which refs the
//! latest branch and tag lists left out, and keeps at most two standing notices per
//! repository:
//!
//! - **refs left out:** one warning banner naming them, with the reader's reason as detail;
//! - **parts that failed:** one warning naming the parts, with the errors as detail.
//!
//! Each is posted when its problem appears or changes, never again while later reads meet the
//! same problem (also after the user dismissed it), and taken down when a read succeeds
//! again.

use gpui::Context;
use lycoris_git::UnreadableRef;

use crate::snapshot::Unread;
use crate::{NewNotice, NoticeId, Placement, RefreshScope, RepositoryModel};

/// The refs a notice names before it says how many more there are.
const NAMED_REFS: usize = 8;

/// What the latest reads of a repository could not read, and what was said about it.
#[derive(Debug, Default)]
pub(crate) struct ReadProblems {
    /// The parts whose latest read failed, with the error's text.
    failed: Vec<(RefreshScope, String)>,
    /// The refs the latest read of each list ([`RefreshScope::BRANCHES`],
    /// [`RefreshScope::TAGS`]) left out; a list that was whole has no entry.
    left_out: Vec<(RefreshScope, Vec<UnreadableRef>)>,
    refs_notice: Standing,
    parts_notice: Standing,
}

impl ReadProblems {
    /// The parts whose latest read failed.
    pub(crate) fn unread_parts(&self) -> RefreshScope {
        self.failed
            .iter()
            .fold(RefreshScope::EMPTY, |parts, (part, _)| parts | *part)
    }

    /// Takes in what a read of `scope` could not read: its parts replace what was known about
    /// them, the others stand.
    fn record(&mut self, scope: RefreshScope, unread: Unread) {
        self.failed.retain(|(part, _)| !scope.contains(*part));
        self.failed.extend(
            unread
                .parts
                .into_iter()
                .map(|(part, error)| (part, crate::notices::source_chain(&error))),
        );
        for (list, refs) in unread.refs {
            self.left_out.retain(|(known, _)| *known != list);
            if !refs.is_empty() {
                self.left_out.push((list, refs));
            }
        }
    }

    /// The notice about refs left out, when there are any.
    fn refs_notice(&self, repository: &str) -> Option<Words> {
        let count = |list| {
            self.left_out
                .iter()
                .filter(|(known, _)| *known == list)
                .map(|(_, refs)| refs.len())
                .sum::<usize>()
        };
        let (branches, tags) = (count(RefreshScope::BRANCHES), count(RefreshScope::TAGS));
        let what = match (branches, tags) {
            (0, 0) => return None,
            (1, 0) => "1 branch".to_owned(),
            (branches, 0) => format!("{branches} branches"),
            (0, 1) => "1 tag".to_owned(),
            (0, tags) => format!("{tags} tags"),
            (branches, tags) => format!("{} refs", branches + tags),
        };
        let refs = || self.left_out.iter().flat_map(|(_, refs)| refs);
        let mut names: Vec<String> = refs()
            .take(NAMED_REFS)
            .map(|broken| {
                if broken.name.is_empty() {
                    "(a ref the reader could not name)".to_owned()
                } else {
                    broken.name.to_string()
                }
            })
            .collect();
        let more = (branches + tags).saturating_sub(names.len());
        if more > 0 {
            names.push(format!("and {more} more"));
        }
        let reason = refs().next().map_or("", |broken| broken.reason.as_str());
        let detail = format!(
            "Left out, as git leaves them out: {}.\nEverything else in the repository is \
             shown. A ref file that is empty or names a missing commit is usually what a \
             crash or power loss during an update leaves behind.\n\n{reason}",
            names.join(", "),
        );
        Some(Words {
            title: format!("Couldn't read {what} in {repository}"),
            detail,
            placement: Placement::Banner,
        })
    }

    /// The notice about parts whose read failed, when there are any.
    fn parts_notice(&self, repository: &str) -> Option<Words> {
        const NAMES: [(RefreshScope, &str); 7] = [
            (RefreshScope::HEAD, "the current branch"),
            (RefreshScope::STATUS, "the changes"),
            (RefreshScope::BRANCHES, "the branches"),
            (RefreshScope::TAGS, "the tags"),
            (RefreshScope::REMOTES, "the remotes"),
            (RefreshScope::OPERATION, "the operation in progress"),
            (RefreshScope::STASHES, "the stashes"),
        ];
        let failed = self.unread_parts();
        let parts: Vec<&str> = NAMES
            .iter()
            .filter(|(part, _)| failed.contains(*part))
            .map(|(_, name)| *name)
            .collect();
        let what = match parts.as_slice() {
            [] => return None,
            [one] => (*one).to_owned(),
            [first @ .., last] => format!("{} and {last}", first.join(", ")),
        };
        let detail: Vec<&str> = NAMES
            .iter()
            .flat_map(|(part, _)| {
                self.failed
                    .iter()
                    .filter(move |(failed, _)| failed == part)
                    .map(|(_, error)| error.as_str())
            })
            .collect();
        Some(Words {
            title: format!("Couldn't read {what} of {repository}"),
            detail: detail.join("\n\n"),
            placement: Placement::Toast,
        })
    }
}

/// What a standing notice says and where.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Words {
    title: String,
    detail: String,
    placement: Placement,
}

/// The notice about one standing problem: what it said, so the same words are not posted
/// twice, and its id, so it can be taken down.
#[derive(Debug, Default)]
struct Standing(Option<(Words, NoticeId)>);

impl RepositoryModel {
    /// The parts whose latest read failed: the snapshot shows what an earlier read found for
    /// them, or nothing when they were never read. A view of one part can tell "not read
    /// yet" from "could not be read" with it (Changes, while
    /// [`status_pending`](crate::RepoSnapshot::status_pending) is set).
    pub fn unread_parts(&self) -> RefreshScope {
        self.problems.unread_parts()
    }

    /// Takes in what a read of `scope` could not read and brings the standing notices in
    /// line: see the module docs.
    pub(crate) fn note_unread(
        &mut self,
        scope: RefreshScope,
        unread: Unread,
        cx: &mut Context<'_, Self>,
    ) {
        self.problems.record(scope, unread);
        let refs = self.problems.refs_notice(&self.name);
        let parts = self.problems.parts_notice(&self.name);
        let mut refs_notice = std::mem::take(&mut self.problems.refs_notice);
        let mut parts_notice = std::mem::take(&mut self.problems.parts_notice);
        self.keep_standing(&mut refs_notice, refs, cx);
        self.keep_standing(&mut parts_notice, parts, cx);
        self.problems.refs_notice = refs_notice;
        self.problems.parts_notice = parts_notice;
    }

    /// Posts `notice` unless `standing` already said the same, and takes the earlier notice
    /// down when the problem changed or went away.
    fn keep_standing(
        &self,
        standing: &mut Standing,
        words: Option<Words>,
        cx: &mut Context<'_, Self>,
    ) {
        if standing.0.as_ref().map(|(said, _)| said) == words.as_ref() {
            return;
        }
        if let Some((_, id)) = standing.0.take() {
            self.services
                .notices
                .update(cx, |notices, cx| notices.dismiss(id, cx));
        }
        if let Some(words) = words {
            let notice = NewNotice::warning(words.title.clone())
                .detail(words.detail.clone())
                .placement(words.placement.clone())
                .scope(self.id);
            let id = self
                .services
                .notices
                .update(cx, |notices, cx| notices.post(notice, cx));
            standing.0 = Some((words, id));
        }
    }
}
