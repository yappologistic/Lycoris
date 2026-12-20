//! Comments GitHub gave no clear answer to.
//!
//! A comment or reply whose send timed out, lost its connection or met a server error may be
//! on GitHub. Handing its text straight back invites a second copy, so the page reads the
//! conversation (or the review threads) again first, and hands the text back only when the
//! viewer's comment is not there ([`comment_landed`], [`reply_landed`]). When that read fails
//! too, the text comes back with a warning that it may have been posted
//! ([`COMMENT_MAY_BE_POSTED`]), since losing it would be worse.
//!
//! [`Unsure`] holds what waits for the read, with the subscription that settles it.

use std::collections::HashSet;

use chrono::{DateTime, TimeDelta, Utc};
use gpui::Subscription;
use lycoris_github::{ReviewThreads, TimelineItem};
use lycoris_state::WriteError;

/// How long before it was sent a matching comment may have been made: GitHub's clock and
/// this machine's disagree a little. Kept short, so that a copy the viewer posted earlier is
/// not taken for this one.
const CLOCK_SLACK: TimeDelta = TimeDelta::seconds(30);

/// The warning beside text handed back when GitHub could not be read to check it.
pub const COMMENT_MAY_BE_POSTED: &str =
    "Your comment may have been posted. Check the conversation before sending it again";

/// Whether a write that failed with `error` may still have been made on GitHub: no answer,
/// or a server error. Every other failure is a refusal or a write that was never sent.
pub(crate) fn may_have_been_made(error: &WriteError) -> bool {
    matches!(error, WriteError::TimedOut | WriteError::Unavailable)
}

/// A comment or reply sent without a clear answer: what to look for when the page is read
/// again.
#[derive(Clone, Debug)]
pub(crate) struct Sent {
    /// What the viewer wrote.
    pub(crate) body: String,
    /// When it was sent (this machine's clock).
    pub(crate) at: DateTime<Utc>,
    /// The ids of the viewer's comments with the same text the page already showed when it
    /// was sent: none of them is this one.
    pub(crate) before: HashSet<String>,
}

impl Sent {
    /// `body`, sent at `at` on a conversation that showed `timeline`.
    pub(crate) fn comment(body: String, at: DateTime<Utc>, timeline: &[TimelineItem]) -> Sent {
        let before = timeline
            .iter()
            .filter_map(|item| match item {
                TimelineItem::Comment(comment)
                    if comment.viewer_did_author && comment.body.trim() == body.trim() =>
                {
                    Some(comment.id.clone())
                }
                _ => None,
            })
            .collect();
        Sent { body, at, before }
    }

    /// A reply `body` sent at `at`.
    pub(crate) fn reply(body: String, at: DateTime<Utc>) -> Sent {
        Sent {
            body,
            at,
            before: HashSet::new(),
        }
    }
}

/// One comment as a read shows it.
struct Shown<'a> {
    id: &'a str,
    mine: bool,
    body: &'a str,
    at: DateTime<Utc>,
}

/// Whether `shown` holds a copy of `sent`: by the viewer, with its text (spaces around it
/// aside), made since it was sent (less [`CLOCK_SLACK`]), not one shown before it was sent,
/// and not one already `claimed` by another held comment (two identical comments sent in a
/// row need two copies). The copy found is claimed.
fn landed<'a>(
    mut shown: impl Iterator<Item = Shown<'a>>,
    sent: &Sent,
    claimed: &mut HashSet<String>,
) -> bool {
    let found = shown.find(|comment| {
        comment.mine
            && comment.body.trim() == sent.body.trim()
            && comment.at >= sent.at - CLOCK_SLACK
            && !sent.before.contains(comment.id)
            && !claimed.contains(comment.id)
    });
    found.is_some_and(|comment| claimed.insert(comment.id.to_owned()))
}

/// Whether `timeline` shows the comment `sent` ([`landed`]).
pub(crate) fn comment_landed(
    timeline: &[TimelineItem],
    sent: &Sent,
    claimed: &mut HashSet<String>,
) -> bool {
    let shown = timeline.iter().filter_map(|item| match item {
        TimelineItem::Comment(comment) => Some(Shown {
            id: &comment.id,
            mine: comment.viewer_did_author,
            body: &comment.body,
            at: comment.created_at,
        }),
        _ => None,
    });
    landed(shown, sent, claimed)
}

/// Whether thread `thread_id` of `threads` holds the reply `sent` ([`landed`]). A reply is
/// never the thread's first comment (the one replied to), which is not counted.
pub(crate) fn reply_landed(
    threads: &ReviewThreads,
    thread_id: &str,
    sent: &Sent,
    claimed: &mut HashSet<String>,
) -> bool {
    threads.get(thread_id).is_some_and(|thread| {
        let shown = thread.comments.iter().skip(1).map(|comment| Shown {
            id: &comment.id,
            mine: comment.viewer_did_author,
            body: &comment.body,
            at: comment.created_at,
        });
        landed(shown, sent, claimed)
    })
}

/// What waits for a read to end before it is settled, and the subscription that settles it.
pub(crate) struct Unsure<T> {
    held: Vec<T>,
    read: Option<Subscription>,
}

impl<T> Default for Unsure<T> {
    fn default() -> Self {
        Unsure {
            held: Vec::new(),
            read: None,
        }
    }
}

impl<T> Unsure<T> {
    /// Holds `item` until the read ends; `read` makes the subscription that settles it, once.
    pub(crate) fn hold(&mut self, item: T, read: impl FnOnce() -> Subscription) {
        self.held.push(item);
        if self.read.is_none() {
            self.read = Some(read());
        }
    }

    /// Whether anything waits.
    pub(crate) fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Everything held, to settle now; the subscription goes with it.
    pub(crate) fn take(&mut self) -> Vec<T> {
        self.read = None;
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{Comment, DiffSide, ReviewThread, ThreadComment};

    use super::*;

    fn comment(id: &str, body: &str, mine: bool, at: i64) -> TimelineItem {
        TimelineItem::Comment(Comment {
            id: id.to_owned(),
            database_id: Some(1),
            author: None,
            body: body.to_owned(),
            body_html: String::new(),
            created_at: DateTime::from_timestamp(at, 0).unwrap_or_default(),
            edited: false,
            url: String::new(),
            minimized: None,
            viewer_can_update: mine,
            viewer_can_react: true,
            viewer_did_author: mine,
            reactions: Vec::new(),
        })
    }

    /// Whether `timeline` shows `body` sent at `sent` with nothing shown before it.
    fn shows(timeline: &[TimelineItem], body: &str, sent: DateTime<Utc>) -> bool {
        comment_landed(
            timeline,
            &Sent::reply(body.to_owned(), sent),
            &mut HashSet::new(),
        )
    }

    #[test]
    fn only_the_viewers_own_copy_made_since_it_was_sent_counts() {
        let sent = DateTime::from_timestamp(10_000, 0).unwrap();
        let timeline = [comment("IC_1", "Looks good", true, 10_010)];
        assert!(shows(&timeline, " Looks good\n", sent));
        assert!(!shows(&timeline, "Looks great", sent), "another text");
        let theirs = [comment("IC_1", "Looks good", false, 10_010)];
        assert!(!shows(&theirs, "Looks good", sent), "someone else's");
        let earlier = [comment("IC_1", "Looks good", true, 10_000 - 3_600)];
        assert!(!shows(&earlier, "Looks good", sent), "an hour before");
        let minutes = [comment("IC_1", "Looks good", true, 10_000 - 120)];
        assert!(
            !shows(&minutes, "Looks good", sent),
            "two minutes before: an earlier copy of the viewer's"
        );
        let skewed = [comment("IC_1", "Looks good", true, 10_000 - 20)];
        assert!(
            shows(&skewed, "Looks good", sent),
            "a clock twenty seconds behind"
        );
    }

    /// A copy the page showed before the comment was sent is not it, and one
    /// copy answers for one comment only.
    #[test]
    fn a_copy_shown_before_or_claimed_already_does_not_count() {
        let sent = DateTime::from_timestamp(10_000, 0).unwrap();
        let before = [comment("IC_1", "Done", true, 9_990)];
        let held = Sent::comment("Done".to_owned(), sent, &before);
        let after = [comment("IC_1", "Done", true, 9_990)];
        assert!(
            !comment_landed(&after, &held, &mut HashSet::new()),
            "the copy shown before it was sent"
        );
        let landed_once = [
            comment("IC_1", "Done", true, 9_990),
            comment("IC_2", "Done", true, 10_005),
        ];
        let mut claimed = HashSet::new();
        assert!(comment_landed(&landed_once, &held, &mut claimed));
        assert!(
            !comment_landed(&landed_once, &held, &mut claimed),
            "a second identical comment needs a second copy"
        );
        let landed_twice = [
            comment("IC_2", "Done", true, 10_005),
            comment("IC_3", "Done", true, 10_006),
        ];
        let mut claimed = HashSet::new();
        assert!(comment_landed(&landed_twice, &held, &mut claimed));
        assert!(
            comment_landed(&landed_twice, &held, &mut claimed),
            "two identical comments, two copies: the second finds the copy not yet claimed"
        );
    }

    /// Thread `PRRT_1` holding `comments` (id, text, the viewer's, made at), oldest first.
    fn thread(comments: &[(&str, &str, bool, i64)]) -> ReviewThreads {
        let comments: Vec<ThreadComment> = comments
            .iter()
            .map(|(id, body, mine, at)| ThreadComment {
                id: (*id).to_owned(),
                database_id: None,
                author: None,
                body: (*body).to_owned(),
                body_html: String::new(),
                created_at: DateTime::from_timestamp(*at, 0).unwrap_or_default(),
                edited: false,
                diff_hunk: String::new(),
                url: String::new(),
                review_id: None,
                is_reply: false,
                original_commit: None,
                minimized: None,
                viewer_can_update: *mine,
                viewer_can_delete: *mine,
                viewer_can_minimize: false,
                viewer_can_unminimize: false,
                viewer_can_react: true,
                viewer_did_author: *mine,
                reactions: Vec::new(),
            })
            .collect();
        ReviewThreads {
            threads: vec![ReviewThread {
                id: "PRRT_1".to_owned(),
                path: "src/lib.rs".to_owned(),
                line: Some(3),
                original_line: Some(3),
                start_line: None,
                original_start_line: None,
                side: DiffSide::Right,
                start_side: None,
                resolved: false,
                resolved_by: None,
                outdated: false,
                on_file: false,
                viewer_can_resolve: true,
                viewer_can_unresolve: false,
                viewer_can_reply: true,
                comment_count: u64::try_from(comments.len()).unwrap_or_default(),
                comments,
            }],
            total: 1,
        }
    }

    /// A reply counts only when the viewer made it since it was sent,
    /// never the comment replied to, and one copy answers for one reply.
    #[test]
    fn only_the_viewers_reply_made_since_it_was_sent_counts() {
        let sent = DateTime::from_timestamp(10_000, 0).unwrap();
        let held = Sent::reply("Done".to_owned(), sent);
        let lands =
            |threads: &ReviewThreads| reply_landed(threads, "PRRT_1", &held, &mut HashSet::new());
        assert!(lands(&thread(&[
            ("C1", "Please fix", false, 9_000),
            ("C2", "Done", true, 10_003)
        ])));
        assert!(
            !lands(&thread(&[("C1", "Done", true, 10_003)])),
            "the comment replied to"
        );
        assert!(
            !lands(&thread(&[
                ("C1", "Please fix", false, 9_000),
                ("C2", "Done", true, 9_000)
            ])),
            "the viewer's earlier \"Done\" on the thread"
        );
        assert!(
            !lands(&thread(&[
                ("C1", "Please fix", false, 9_000),
                ("C2", "Done", false, 10_003)
            ])),
            "someone else's"
        );
        let both = thread(&[
            ("C1", "Please fix", false, 9_000),
            ("C2", "Done", true, 10_003),
        ]);
        let mut claimed = HashSet::new();
        assert!(reply_landed(&both, "PRRT_1", &held, &mut claimed));
        assert!(
            !reply_landed(&both, "PRRT_1", &held, &mut claimed),
            "a second identical reply needs a second copy"
        );
    }

    #[test]
    fn only_no_answer_or_a_server_error_leaves_a_write_unsure() {
        assert!(may_have_been_made(&WriteError::TimedOut));
        assert!(may_have_been_made(&WriteError::Unavailable));
        assert!(!may_have_been_made(&WriteError::Offline));
        assert!(!may_have_been_made(&WriteError::NoAccess));
        assert!(!may_have_been_made(&WriteError::Refused("no".to_owned())));
    }
}
