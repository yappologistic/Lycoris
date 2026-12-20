//! What a row says and how the list is arranged: reasons in words, the leading icon, the
//! date or repository sections, and the filter column's counts.

use std::borrow::Cow;
use std::collections::HashMap;

use chrono::{DateTime, Local, NaiveDate, Utc};
use lycoris_assets::IconName;
use lycoris_github::{Reason, RunOutcome, SubjectKind, SubjectState, SubjectTarget};
use lycoris_state::{InboxFilter, InboxThread, InboxView, ReasonGroup, RepoKey};
use lycoris_ui::github::ItemState;

/// How the list is sectioned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Grouping {
    /// Today, Yesterday, This week, Older.
    #[default]
    Date,
    /// One section per repository, most recently active first.
    Repository,
}

/// A titled run of rows: indexes into the filtered threads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Section {
    pub(crate) title: String,
    pub(crate) rows: Vec<usize>,
}

/// The reason a thread is in the inbox, as the row's second line says it.
pub(crate) fn reason_words(reason: &Reason) -> Cow<'static, str> {
    Cow::Borrowed(match reason {
        Reason::ApprovalRequested => "approval requested",
        Reason::Assign => "assigned",
        Reason::Author => "author",
        Reason::CiActivity => "workflow run",
        Reason::Comment => "commented",
        Reason::Invitation => "invited",
        Reason::Manual => "subscribed",
        Reason::Mention => "mentioned",
        Reason::ReviewRequested => "review requested",
        Reason::SecurityAdvisoryCredit => "advisory credit",
        Reason::SecurityAlert => "security alert",
        Reason::StateChange => "state changed",
        Reason::Subscribed => "watching",
        Reason::TeamMention => "team mentioned",
        other => return Cow::Owned(other.as_str().replace('_', " ")),
    })
}

/// A reason chip's label in the filter column.
pub(crate) fn reason_label(group: ReasonGroup) -> &'static str {
    match group {
        ReasonGroup::ReviewRequested => "Review requested",
        ReasonGroup::Mentioned => "Mentioned",
        ReasonGroup::Assigned => "Assigned",
        ReasonGroup::Ci => "Workflow runs",
        ReasonGroup::Commented => "Commented",
        ReasonGroup::StateChanged => "State changed",
    }
}

/// A reason chip's icon.
pub(crate) fn reason_icon(group: ReasonGroup) -> IconName {
    match group {
        ReasonGroup::ReviewRequested => IconName::GitPullRequest,
        ReasonGroup::Mentioned => IconName::MessageSquareWarning,
        ReasonGroup::Assigned => IconName::UserPlus,
        ReasonGroup::Ci => IconName::CirclePlay,
        ReasonGroup::Commented => IconName::MessageSquare,
        ReasonGroup::StateChanged => IconName::CircleDot,
    }
}

/// A view's label and icon in the filter column.
pub(crate) fn view_label(view: InboxView) -> (&'static str, IconName) {
    match view {
        InboxView::Unread => ("Unread", IconName::Inbox),
        InboxView::All => ("All", IconName::ListTree),
        InboxView::Participating => ("Participating", IconName::MessageSquare),
        InboxView::Saved => ("Saved", IconName::Bookmark),
    }
}

/// The glyph at the start of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leading {
    /// A pull request or issue whose state is known: its state icon in its colour.
    State(ItemState),
    /// Anything else: an icon in a tone.
    Icon(IconName, Tint),
}

/// The colour of a [`Leading::Icon`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tint {
    Neutral,
    Success,
    Danger,
}

/// The leading glyph for `thread`: the subject's state when known, else its kind.
pub(crate) fn leading(thread: &InboxThread) -> Leading {
    let kind = &thread.thread.subject.kind;
    if let Some(status) = thread.status {
        let state = match (kind, status.state) {
            (SubjectKind::PullRequest, SubjectState::Draft) => Some(ItemState::PullDraft),
            (SubjectKind::PullRequest, SubjectState::Merged) => Some(ItemState::PullMerged),
            (
                SubjectKind::PullRequest,
                SubjectState::Closed | SubjectState::Completed | SubjectState::NotPlanned,
            ) => Some(ItemState::PullClosed),
            (SubjectKind::PullRequest, SubjectState::Open) => Some(ItemState::PullOpen),
            (SubjectKind::Issue, SubjectState::NotPlanned) => Some(ItemState::IssueNotPlanned),
            (SubjectKind::Issue, SubjectState::Closed | SubjectState::Completed) => {
                Some(ItemState::IssueCompleted)
            }
            (SubjectKind::Issue, _) => Some(ItemState::IssueOpen),
            _ => None,
        };
        if let Some(state) = state {
            return Leading::State(state);
        }
    }
    if let SubjectTarget::WorkflowRun(run) = thread.thread.subject.target() {
        return match run.outcome {
            RunOutcome::Succeeded => Leading::Icon(IconName::CircleCheck, Tint::Success),
            RunOutcome::Failed => Leading::Icon(IconName::CircleX, Tint::Danger),
            RunOutcome::Cancelled => Leading::Icon(IconName::CircleSlash, Tint::Neutral),
            RunOutcome::Other => Leading::Icon(IconName::CirclePlay, Tint::Neutral),
        };
    }
    let icon = match kind {
        SubjectKind::PullRequest => IconName::GitPullRequest,
        SubjectKind::Issue => IconName::CircleDot,
        SubjectKind::CheckSuite => IconName::CirclePlay,
        SubjectKind::Release => IconName::Tag,
        SubjectKind::Discussion => IconName::MessageSquare,
        SubjectKind::Commit => IconName::GitCommit,
        _ => IconName::Inbox,
    };
    Leading::Icon(icon, Tint::Neutral)
}

/// The subject's number for the second line ("#418"), when it has one.
pub(crate) fn number(thread: &InboxThread) -> Option<String> {
    match thread.thread.subject.target() {
        SubjectTarget::PullRequest { number }
        | SubjectTarget::Issue { number }
        | SubjectTarget::Discussion { number } => Some(format!("#{number}")),
        _ => None,
    }
}

/// The calendar day of `at` as the user reads it: local time, UTC while the clock is pinned.
fn day(at: DateTime<Utc>) -> NaiveDate {
    if crate::clock::pinned() {
        at.date_naive()
    } else {
        at.with_timezone(&Local).date_naive()
    }
}

/// The date section `at` falls in, seen from `now`.
pub(crate) fn date_title(at: DateTime<Utc>, now: DateTime<Utc>) -> &'static str {
    let days = (day(now) - day(at)).num_days();
    match days {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=6 => "This week",
        _ => "Older",
    }
}

/// `threads` (newest first) in sections.
pub(crate) fn sections(
    threads: &[&InboxThread],
    grouping: Grouping,
    now: DateTime<Utc>,
) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    for (index, thread) in threads.iter().enumerate() {
        let title = match grouping {
            Grouping::Date => date_title(thread.thread.updated_at, now).to_owned(),
            Grouping::Repository => thread.thread.repository.to_string(),
        };
        // Newest first, so a repository's section opens where its newest thread is.
        match sections.iter_mut().find(|section| section.title == title) {
            Some(section) => section.rows.push(index),
            None => sections.push(Section {
                title,
                rows: vec![index],
            }),
        }
    }
    sections
}

/// The filter column's counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Threads in each view, in [`InboxView::ALL`] order.
    pub(crate) views: Vec<usize>,
    /// Threads of the current view under each reason chip, in [`ReasonGroup::ALL`] order.
    pub(crate) reasons: Vec<usize>,
    /// Repositories with threads in the current view, most threads first, with how many.
    pub(crate) repositories: Vec<(RepoKey, usize)>,
}

/// The counts the filter column shows for `threads` under `filter`.
pub(crate) fn counts(threads: &[InboxThread], filter: &InboxFilter) -> Counts {
    let views = InboxView::ALL
        .iter()
        .map(|view| {
            let in_view = InboxFilter {
                view: *view,
                ..InboxFilter::default()
            };
            threads
                .iter()
                .filter(|thread| in_view.in_view(thread))
                .count()
        })
        .collect();
    let shown: Vec<&InboxThread> = threads
        .iter()
        .filter(|thread| filter.in_view(thread))
        .collect();
    let reasons = ReasonGroup::ALL
        .iter()
        .map(|group| {
            shown
                .iter()
                .filter(|thread| ReasonGroup::of(&thread.thread.reason) == Some(*group))
                .count()
        })
        .collect();
    let mut by_repo: HashMap<RepoKey, usize> = HashMap::new();
    for thread in &shown {
        let key = RepoKey {
            host: thread.host.clone(),
            repo: thread.thread.repository.clone(),
        };
        *by_repo.entry(key).or_default() += 1;
    }
    let mut repositories: Vec<(RepoKey, usize)> = by_repo.into_iter().collect();
    repositories.sort_by(|(a, a_count), (b, b_count)| {
        b_count
            .cmp(a_count)
            .then_with(|| a.repo.to_string().cmp(&b.repo.to_string()))
            .then_with(|| a.host.cmp(&b.host))
    });
    Counts {
        views,
        reasons,
        repositories,
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{FromBody as _, NotificationThread, SubjectStatus};

    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    fn thread(id: &str, repo: &str, kind: &str, reason: &str, unread: bool) -> InboxThread {
        let url = match kind {
            "PullRequest" => format!("https://api.github.com/repos/{repo}/pulls/{id}"),
            _ => format!("https://api.github.com/repos/{repo}/issues/{id}"),
        };
        let body = serde_json::json!({
            "id": id,
            "repository": { "full_name": repo },
            "subject": { "title": "t", "url": url, "latest_comment_url": null, "type": kind },
            "reason": reason,
            "unread": unread,
            "updated_at": "2026-12-04T15:20:00Z",
            "last_read_at": null
        });
        let thread = NotificationThread::from_body(&serde_json::to_vec(&body).unwrap()).unwrap();
        InboxThread::new("github.com", thread)
    }

    #[test]
    fn reasons_read_as_words() {
        assert_eq!(reason_words(&Reason::ReviewRequested), "review requested");
        assert_eq!(reason_words(&Reason::TeamMention), "team mentioned");
        assert_eq!(
            reason_words(&Reason::Other("new_kind_of_thing".to_owned())),
            "new kind of thing"
        );
    }

    #[test]
    fn known_states_lead_with_their_icon() {
        let mut pull = thread("4", "octo/a", "PullRequest", "comment", true);
        assert_eq!(
            leading(&pull),
            Leading::Icon(IconName::GitPullRequest, Tint::Neutral),
            "unknown state: the kind's icon"
        );
        pull.status = Some(SubjectStatus {
            state: SubjectState::Merged,
            review_decision: None,
        });
        assert_eq!(leading(&pull), Leading::State(ItemState::PullMerged));
        let mut issue = thread("5", "octo/a", "Issue", "comment", true);
        issue.status = Some(SubjectStatus {
            state: SubjectState::NotPlanned,
            review_decision: None,
        });
        assert_eq!(leading(&issue), Leading::State(ItemState::IssueNotPlanned));
        assert_eq!(number(&issue).as_deref(), Some("#5"));
    }

    #[test]
    fn dates_fall_into_calendar_sections() {
        crate::clock::pin(Some(0));
        let now = at("2026-12-04T09:00:00Z");
        assert_eq!(date_title(at("2026-12-04T00:10:00Z"), now), "Today");
        assert_eq!(date_title(at("2026-12-03T23:50:00Z"), now), "Yesterday");
        assert_eq!(date_title(at("2026-11-28T12:00:00Z"), now), "This week");
        assert_eq!(date_title(at("2026-11-27T12:00:00Z"), now), "Older");
        crate::clock::pin(None);
    }

    #[test]
    fn repository_sections_keep_listing_order() {
        let a1 = thread("1", "octo/a", "Issue", "comment", true);
        let b = thread("2", "octo/b", "Issue", "comment", true);
        let a2 = thread("3", "octo/a", "Issue", "comment", true);
        let rows = [&a1, &b, &a2];
        let sections = sections(&rows, Grouping::Repository, at("2026-12-04T16:00:00Z"));
        assert_eq!(
            sections,
            [
                Section {
                    title: "octo/a".to_owned(),
                    rows: vec![0, 2]
                },
                Section {
                    title: "octo/b".to_owned(),
                    rows: vec![1]
                },
            ]
        );
    }

    #[test]
    fn counts_follow_the_view_not_the_narrowing() {
        let threads = vec![
            thread("1", "octo/a", "PullRequest", "review_requested", true),
            thread("2", "octo/a", "Issue", "mention", false),
            thread("3", "octo/b", "Issue", "subscribed", true),
        ];
        let filter = InboxFilter {
            view: InboxView::Unread,
            reason: Some(ReasonGroup::ReviewRequested),
            repository: None,
        };
        let counts = counts(&threads, &filter);
        // Unread 2, All 3, Participating 2 (review requested, mention), Saved 0.
        assert_eq!(counts.views, [2, 3, 2, 0]);
        // Within Unread: one review request, no mention (it is read).
        assert_eq!(counts.reasons[0], 1);
        assert_eq!(counts.reasons[1], 0);
        let repos: Vec<(String, usize)> = counts
            .repositories
            .iter()
            .map(|(key, count)| (key.repo.to_string(), *count))
            .collect();
        assert_eq!(repos, [("octo/a".to_owned(), 1), ("octo/b".to_owned(), 1)]);
    }
}
