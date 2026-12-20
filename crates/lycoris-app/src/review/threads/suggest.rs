//! Applying a suggested change from a review thread, through
//! [`suggestions`](crate::review::suggestions): a comment holding exactly one
//! ```` ```suggestion ```` block, on a thread whose lines are on the new side of the head,
//! shows "Apply suggestion" once the page has told the threads where the pull request's head
//! is ([`ReviewThreads::set_head`]).
//!
//! The suggestion commits locally when the head branch is checked out at that head, else on
//! GitHub (`createCommitOnBranch` with the expected head), with the reviewer as
//! `Co-authored-by`. While it runs the button reads "Applying…"; afterwards "Applied". A
//! refusal (the head moved, the lines changed) shows under the thread like any failed write.

use gpui::{Context, Entity};
use lycoris_git::{CoAuthor, Oid, RemoteRepo, Suggestion, SuggestionCommit, suggestions_in};
use lycoris_github::{Actor, DiffSide, ReviewThread, ThreadComment};
use lycoris_state::RepositoryModel;

use super::ReviewThreads;
use crate::review::suggestions::{self, ApplyRequest, DEFAULT_MESSAGE};

/// The head of the pull request the threads belong to: where suggestions are committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullHead {
    /// The repository holding the head branch (a fork's, for a pull request from one).
    pub repo: RemoteRepo,
    /// The head branch.
    pub branch: String,
    /// The head commit the threads were read at.
    pub oid: Oid,
}

/// Where a comment's suggestion stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionState {
    /// It can be applied.
    Ready,
    /// It is being committed.
    Applying,
    /// It was committed.
    Applied,
}

impl ReviewThreads {
    /// Tells the threads where the pull request's head is, and the repository that may have
    /// it checked out (suggestions then commit locally). `None` hides "Apply suggestion".
    pub fn set_head(
        &mut self,
        head: Option<PullHead>,
        local: Option<Entity<RepositoryModel>>,
        cx: &mut Context<'_, Self>,
    ) {
        self.local = local;
        if self.head != head {
            self.head = head;
            // Only a thread with a suggestion draws the head ("Apply suggestion"): hosts
            // redraw those, and nothing when there is none (a push moves the head of every
            // open pull request).
            let suggesting: Vec<String> = self
                .threads()
                .into_iter()
                .flat_map(|threads| &threads.threads)
                .filter(|thread| {
                    thread
                        .comments
                        .iter()
                        .any(|comment| suggestion_of(thread, comment).is_some())
                })
                .map(|thread| thread.id.clone())
                .collect();
            if !suggesting.is_empty() {
                Self::changed(suggesting, cx);
            }
        }
    }

    /// Where comment `comment`'s suggestion stands; `None` when it has none that applies.
    pub fn suggestion_state(&self, comment: &str) -> Option<SuggestionState> {
        self.head.as_ref()?;
        let (thread, index) = self.threads()?.find_comment(comment)?;
        suggestion_of(thread, thread.comments.get(index)?)?;
        Some(if self.applied.contains(comment) {
            SuggestionState::Applied
        } else if self.applying.contains(comment) {
            SuggestionState::Applying
        } else {
            SuggestionState::Ready
        })
    }

    /// Commits comment `comment`'s suggestion on the head (module docs).
    pub fn apply_suggestion(&mut self, comment: &str, cx: &mut Context<'_, Self>) {
        if self.suggestion_state(comment) != Some(SuggestionState::Ready) {
            return;
        }
        let (Some(head), Some((thread, suggestion, author))) = (
            self.head.clone(),
            self.threads().and_then(|threads| {
                let (thread, index) = threads.find_comment(comment)?;
                let found = thread.comments.get(index)?;
                Some((
                    thread.id.clone(),
                    suggestion_of(thread, found)?,
                    found.author.clone(),
                ))
            }),
        ) else {
            return;
        };
        let request = ApplyRequest {
            repo: head.repo,
            branch: head.branch,
            head: head.oid,
            suggestion,
            commit: SuggestionCommit {
                message: DEFAULT_MESSAGE.to_owned(),
                co_authors: author.iter().map(co_author).collect(),
            },
        };
        let local = suggestions::local_target(self.local.as_ref(), &request, cx);
        let task = suggestions::apply(request, local, cx);
        let comment = comment.to_owned();
        self.applying.insert(comment.clone());
        self.errors.remove(&thread);
        Self::changed(vec![thread.clone()], cx);
        self.sending.retain(|task| !task.is_ready());
        self.sending.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.applying.remove(&comment);
                match result {
                    Ok(_) => {
                        this.applied.insert(comment);
                    }
                    Err(message) => {
                        this.errors.insert(thread.clone(), message);
                    }
                }
                Self::changed(vec![thread], cx);
            })
            .ok();
        }));
    }
}

/// The suggestion comment `comment` of `thread` makes: its one suggestion block over the
/// thread's lines on the head. `None` for a hidden comment, a comment with no block or with
/// several (GitHub applies those one at a time from its page), and a thread that is
/// outdated, on the whole file or on the old side.
///
/// A multi-line thread must lie wholly on the new side: one starting on the old side
/// (`start_side` `LEFT`) counts its first line in the base's file, which says nothing about
/// the head's lines, so it is refused rather than applied over the wrong range.
fn suggestion_of(thread: &ReviewThread, comment: &ThreadComment) -> Option<Suggestion> {
    if comment.minimized.is_some()
        || thread.outdated
        || thread.on_file
        || thread.side != DiffSide::Right
        || thread
            .start_side
            .is_some_and(|side| side != DiffSide::Right)
    {
        return None;
    }
    let [replacement]: [Vec<String>; 1] = suggestions_in(&comment.body).try_into().ok()?;
    let end = usize::try_from(thread.line?).ok()?;
    let start = thread
        .start_line
        .and_then(|line| usize::try_from(line).ok())
        .unwrap_or(end);
    if start > end {
        return None;
    }
    Some(Suggestion {
        path: thread.path.clone(),
        start_line: start,
        end_line: end,
        replacement,
    })
}

/// The reviewer as a co-author, with the private address GitHub links to their account:
/// `<id>+<login>@users.noreply.github.com`, the id read from their avatar's address, or
/// `<login>@users.noreply.github.com` when it has none (an app's avatar).
fn co_author(actor: &Actor) -> CoAuthor {
    let email = match user_id(&actor.avatar_url) {
        Some(id) => format!("{id}+{}@users.noreply.github.com", actor.login),
        None => format!("{}@users.noreply.github.com", actor.login),
    };
    CoAuthor {
        name: actor.login.clone(),
        email,
    }
}

/// The account id in an avatar address (`…/u/<id>?v=4`).
fn user_id(avatar_url: &str) -> Option<u64> {
    let rest = avatar_url.split_once("/u/")?.1;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_lines_38_to_40(body: &str) -> (ReviewThread, ThreadComment) {
        let comment = ThreadComment {
            id: "C".into(),
            database_id: None,
            author: None,
            body: body.to_owned(),
            body_html: String::new(),
            created_at: chrono::DateTime::UNIX_EPOCH,
            edited: false,
            diff_hunk: String::new(),
            url: String::new(),
            review_id: None,
            is_reply: false,
            original_commit: None,
            minimized: None,
            viewer_can_update: false,
            viewer_can_delete: false,
            viewer_can_minimize: false,
            viewer_can_unminimize: false,
            viewer_can_react: false,
            viewer_did_author: false,
            reactions: Vec::new(),
        };
        let thread = ReviewThread {
            id: "T".into(),
            path: "src/fetch.rs".into(),
            line: Some(40),
            original_line: Some(40),
            start_line: Some(38),
            original_start_line: Some(38),
            side: DiffSide::Right,
            start_side: None,
            resolved: false,
            resolved_by: None,
            outdated: false,
            on_file: false,
            viewer_can_resolve: true,
            viewer_can_unresolve: false,
            viewer_can_reply: true,
            comments: vec![comment.clone()],
            comment_count: 1,
        };
        (thread, comment)
    }

    #[test]
    fn one_suggestion_on_current_lines_applies_and_anything_else_does_not() {
        let one = "Try this:\n```suggestion\nlet delay = 200;\n```";
        let (thread, comment) = on_lines_38_to_40(one);
        assert_eq!(
            suggestion_of(&thread, &comment),
            Some(Suggestion {
                path: "src/fetch.rs".into(),
                start_line: 38,
                end_line: 40,
                replacement: vec!["let delay = 200;".into()],
            })
        );
        let (outdated, comment) = on_lines_38_to_40(one);
        let outdated = ReviewThread {
            outdated: true,
            line: None,
            ..outdated
        };
        assert_eq!(suggestion_of(&outdated, &comment), None, "outdated");
        let (old_side, comment) = on_lines_38_to_40(one);
        let old_side = ReviewThread {
            side: DiffSide::Left,
            ..old_side
        };
        assert_eq!(suggestion_of(&old_side, &comment), None, "old side");
        let (outdated_on_a_line, comment) = on_lines_38_to_40(one);
        let outdated_on_a_line = ReviewThread {
            outdated: true,
            ..outdated_on_a_line
        };
        assert_eq!(
            suggestion_of(&outdated_on_a_line, &comment),
            None,
            "outdated, though GitHub still gives it a line"
        );
        let two = format!("{one}\n{one}");
        let (thread, comment) = on_lines_38_to_40(&two);
        assert_eq!(suggestion_of(&thread, &comment), None, "two blocks");
        let (thread, comment) = on_lines_38_to_40("No block.");
        assert_eq!(suggestion_of(&thread, &comment), None, "no block");
    }

    #[test]
    fn a_range_that_starts_on_the_old_side_or_runs_backwards_is_not_applied() {
        let one = "```suggestion\nlet delay = 200;\n```";
        let (on_new_side, comment) = on_lines_38_to_40(one);
        let on_new_side = ReviewThread {
            start_side: Some(DiffSide::Right),
            ..on_new_side
        };
        assert_eq!(
            suggestion_of(&on_new_side, &comment).map(|found| (found.start_line, found.end_line)),
            Some((38, 40)),
            "a range wholly on the new side applies"
        );
        // Line 10 of the base and line 25 of the head: the head's lines 10 to 25 are not it.
        let (from_old_side, comment) = on_lines_38_to_40(one);
        let from_old_side = ReviewThread {
            start_side: Some(DiffSide::Left),
            start_line: Some(10),
            line: Some(25),
            ..from_old_side
        };
        assert_eq!(
            suggestion_of(&from_old_side, &comment),
            None,
            "starts on the old side"
        );
        let (backwards, comment) = on_lines_38_to_40(one);
        let backwards = ReviewThread {
            start_line: Some(45),
            ..backwards
        };
        assert_eq!(
            suggestion_of(&backwards, &comment),
            None,
            "starts after it ends"
        );
    }

    #[test]
    fn the_co_author_is_the_reviewers_private_github_address() {
        let reviewer = Actor {
            login: "monalisa".into(),
            avatar_url: "https://avatars.githubusercontent.com/u/583231?v=4".into(),
            is_bot: false,
        };
        assert_eq!(
            co_author(&reviewer).email,
            "583231+monalisa@users.noreply.github.com"
        );
        let app = Actor {
            login: "hubot".into(),
            avatar_url: "https://avatars.githubusercontent.com/in/15368?v=4".into(),
            is_bot: true,
        };
        assert_eq!(co_author(&app).email, "hubot@users.noreply.github.com");
    }
}
