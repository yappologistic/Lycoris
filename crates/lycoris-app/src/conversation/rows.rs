//! What the timeline draws, worked out without GPUI: which items share a row, which runs of
//! events collapse, and the words of every event line.
//!
//! [`rows`] turns a conversation's items into the rows of the virtualized list:
//!
//! - comments and reviews with something to read are cards, one row each;
//! - consecutive pushed commits share one row ("added 3 commits" and a compact row each);
//! - consecutive label, assignment, review-request and milestone events by one person
//!   condense into one muted line ("added `bug` and removed `wontfix`, assigned mkovac");
//! - every other event is one muted line;
//! - a run of more than [`COLLAPSE_AFTER`] such lines shows only its last [`KEEP_SHOWN`],
//!   after a "N more events" row that expands the run.
//!
//! [`phrase`] and [`condensed`] give an event line's icon and words as [`Part`]s, which the
//! view turns into text, chips and links.

use std::collections::HashSet;

use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    CloseReason, DeploymentState, Event, EventKind, Label, LockReason, Reference, ReferenceState,
    RequestedReviewer, Review, ReviewState, TimelineItem,
};

/// A run of event lines longer than this collapses.
pub(crate) const COLLAPSE_AFTER: usize = 5;

/// How many lines at the end of a collapsed run stay visible.
pub(crate) const KEEP_SHOWN: usize = 3;

/// One row of the timeline list. Indices point into the conversation's items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// The opening post: the description card.
    Description,
    /// A comment card.
    Comment(usize),
    /// A review card with its inline comments.
    Review(usize),
    /// Consecutive pushed commits.
    Commits(Vec<usize>),
    /// One event line.
    Event(usize),
    /// Consecutive metadata events by one person, as one line.
    Condensed(Vec<usize>),
    /// The hidden middle of a long run of event lines. `run` is the run's first item, the
    /// key [`rows`] expands it by; `hidden` counts the hidden items.
    Collapsed {
        /// The first item of the run.
        run: usize,
        /// How many items the hidden lines hold.
        hidden: usize,
    },
}

impl Row {
    /// Whether the row is a muted line (it can collapse into "N more events").
    fn is_line(&self) -> bool {
        matches!(self, Row::Commits(_) | Row::Event(_) | Row::Condensed(_))
    }

    /// The items the row draws.
    fn items(&self) -> &[usize] {
        match self {
            Row::Comment(index) | Row::Review(index) | Row::Event(index) => {
                std::slice::from_ref(index)
            }
            Row::Commits(indices) | Row::Condensed(indices) => indices,
            Row::Description | Row::Collapsed { .. } => &[],
        }
    }
}

/// The timeline's rows: the description first, then `items` grouped as the module docs
/// describe. Runs whose first item is in `expanded` show every line.
pub(crate) fn rows(items: &[TimelineItem], expanded: &HashSet<usize>) -> Vec<Row> {
    let mut grouped: Vec<Row> = Vec::with_capacity(items.len() + 1);
    for (index, item) in items.iter().enumerate() {
        match item {
            TimelineItem::Comment(_) => grouped.push(Row::Comment(index)),
            TimelineItem::Review(review) if is_card(review) => grouped.push(Row::Review(index)),
            TimelineItem::Commit(_) => match grouped.last_mut() {
                Some(Row::Commits(commits)) => commits.push(index),
                _ => grouped.push(Row::Commits(vec![index])),
            },
            TimelineItem::Event(event) if is_metadata(&event.kind) => {
                let same_actor = match grouped.last() {
                    Some(Row::Condensed(events)) => events
                        .first()
                        .and_then(|&first| items.get(first).and_then(actor_of))
                        .zip(event.actor.as_ref())
                        .is_some_and(|(earlier, actor)| earlier == actor.login),
                    _ => false,
                };
                match grouped.last_mut() {
                    Some(Row::Condensed(events)) if same_actor => events.push(index),
                    _ => grouped.push(Row::Condensed(vec![index])),
                }
            }
            TimelineItem::Review(_) | TimelineItem::Event(_) => grouped.push(Row::Event(index)),
        }
    }

    let mut out = Vec::with_capacity(grouped.len() + 1);
    out.push(Row::Description);
    let mut run: Vec<Row> = Vec::new();
    for row in grouped {
        if row.is_line() {
            run.push(row);
        } else {
            flush_run(&mut run, expanded, &mut out);
            out.push(row);
        }
    }
    flush_run(&mut run, expanded, &mut out);
    out
}

/// Moves a run of event lines to `out`, collapsing its start when it is long.
fn flush_run(run: &mut Vec<Row>, expanded: &HashSet<usize>, out: &mut Vec<Row>) {
    let first = run.first().and_then(|row| row.items().first().copied());
    match first {
        Some(first) if run.len() > COLLAPSE_AFTER && !expanded.contains(&first) => {
            let split = run.len() - KEEP_SHOWN;
            let hidden = run.iter().take(split).map(|row| row.items().len()).sum();
            out.push(Row::Collapsed { run: first, hidden });
            out.extend(run.drain(split..));
            run.clear();
        }
        _ => out.append(run),
    }
}

/// Whether a review has anything to read: a body or inline comments. One without is an
/// event line ("approved these changes").
pub(crate) fn is_card(review: &Review) -> bool {
    !review.body.trim().is_empty() || !review.comments.is_empty()
}

/// Whether an event changes the sidebar's metadata (labels, assignees, review requests,
/// milestone): those condense.
fn is_metadata(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Labeled(_)
            | EventKind::Unlabeled(_)
            | EventKind::Assigned(_)
            | EventKind::Unassigned(_)
            | EventKind::ReviewRequested(_)
            | EventKind::ReviewRequestRemoved(_)
            | EventKind::Milestoned(_)
            | EventKind::Demilestoned(_)
    )
}

/// The login of whoever made an event.
fn actor_of(item: &TimelineItem) -> Option<&str> {
    match item {
        TimelineItem::Event(event) => event.actor.as_ref().map(|actor| actor.login.as_str()),
        _ => None,
    }
}

/// A piece of an event line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// Plain words in the line's muted colour.
    Text(String),
    /// A name in the primary colour (a person, a team, a title).
    Strong(String),
    /// A label chip.
    Label(Label),
    /// A branch name or a short commit id, in the code font.
    Code(String),
    /// A link that opens in the browser (always `https`).
    Link {
        /// The words.
        text: String,
        /// The target.
        url: String,
    },
}

/// An event line's icon and words. The actor's name comes before the words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Phrase {
    /// The icon on the timeline axis.
    pub(crate) icon: IconName,
    /// The words after the actor's name.
    pub(crate) parts: Vec<Part>,
}

/// The first seven characters of a commit id, as GitHub shows it.
pub(crate) fn short_oid(oid: &str) -> String {
    oid.chars().take(7).collect()
}

fn text(words: impl Into<String>) -> Part {
    Part::Text(words.into())
}

fn strong(words: impl Into<String>) -> Part {
    Part::Strong(words.into())
}

/// The words of one event in `repo`, in the conversation whose page is `this` (its
/// description's URL, which tells which end of a link is the other one).
pub(crate) fn phrase(event: &Event, repo: &RemoteRepo, this: Option<&str>) -> Phrase {
    let (icon, parts) = match &event.kind {
        EventKind::ForcePushed { before, after } => {
            let mut parts = vec![text("force-pushed the branch")];
            if let (Some(before), Some(after)) = (before, after) {
                parts.extend([
                    text("from"),
                    Part::Code(short_oid(before)),
                    text("to"),
                    Part::Code(short_oid(after)),
                    Part::Link {
                        text: "Compare".to_owned(),
                        url: format!(
                            "https://{}/{}/{}/compare/{before}..{after}",
                            repo.host, repo.owner, repo.name
                        ),
                    },
                ]);
            }
            (IconName::GitCompareArrows, parts)
        }
        EventKind::ReviewDismissed { reviewer, message } => {
            let mut parts = vec![text("dismissed")];
            match reviewer {
                Some(reviewer) => parts.extend([strong(reviewer.clone()), text("'s review")]),
                None => parts.push(text("a review")),
            }
            if let Some(message) = message
                .as_ref()
                .filter(|message| !message.trim().is_empty())
            {
                parts.push(text(format!(": {}", message.trim())));
            }
            (IconName::CircleX, parts)
        }
        EventKind::CrossReferenced { source, will_close } => {
            let mut parts = vec![text("mentioned this in"), reference_link(source, repo)];
            if *will_close {
                parts.push(text("(merging it closes this)"));
            }
            (IconName::Link, parts)
        }
        EventKind::ReferencedByCommit {
            oid,
            headline,
            repository,
        } => (
            IconName::GitCommit,
            vec![
                text("referenced this in commit"),
                Part::Link {
                    text: short_oid(oid),
                    url: format!("https://{}/{repository}/commit/{oid}", repo.host),
                },
                strong(headline.clone()),
            ],
        ),
        EventKind::Closed(reason) => {
            let words = match reason {
                Some(CloseReason::Completed) => "closed this as completed",
                Some(CloseReason::NotPlanned) => "closed this as not planned",
                Some(CloseReason::Duplicate) => "closed this as a duplicate",
                Some(_) | None => "closed this",
            };
            (IconName::GitPullRequestClosed, vec![text(words)])
        }
        EventKind::Reopened => (IconName::CircleDot, vec![text("reopened this")]),
        EventKind::Merged { oid, into } => {
            let mut parts = vec![text("merged")];
            if let Some(oid) = oid {
                parts.extend([text("commit"), Part::Code(short_oid(oid))]);
            }
            parts.extend([text("into"), Part::Code(into.clone())]);
            (IconName::GitMerge, parts)
        }
        EventKind::ReadyForReview => (
            IconName::Eye,
            vec![text("marked this pull request as ready for review")],
        ),
        EventKind::ConvertedToDraft => (
            IconName::GitPullRequestDraft,
            vec![text("marked this pull request as a draft")],
        ),
        EventKind::Renamed { from, to } => (
            IconName::Pencil,
            vec![
                text("changed the title from"),
                strong(from.clone()),
                text("to"),
                strong(to.clone()),
            ],
        ),
        EventKind::BaseChanged { from, to } => (
            IconName::GitBranch,
            vec![
                text("changed the base branch from"),
                Part::Code(from.clone()),
                text("to"),
                Part::Code(to.clone()),
            ],
        ),
        EventKind::HeadRefDeleted(branch) => (
            IconName::GitBranch,
            vec![
                text("deleted the"),
                Part::Code(branch.clone()),
                text("branch"),
            ],
        ),
        EventKind::HeadRefRestored => (IconName::GitBranch, vec![text("restored the head branch")]),
        EventKind::Locked(reason) => {
            let words = match reason.and_then(LockReason::words) {
                Some(why) => format!("locked this conversation as {why}"),
                None => "locked this conversation".to_owned(),
            };
            (IconName::Lock, vec![text(words)])
        }
        EventKind::Unlocked => (IconName::Lock, vec![text("unlocked this conversation")]),
        EventKind::AutoMergeEnabled => (IconName::GitMerge, vec![text("enabled auto-merge")]),
        EventKind::AutoMergeDisabled(reason) => (
            IconName::CircleSlash,
            with_reason(vec![text("disabled auto-merge")], reason.as_deref()),
        ),
        EventKind::AddedToMergeQueue => (
            IconName::Clock,
            vec![text("added this pull request to the merge queue")],
        ),
        EventKind::RemovedFromMergeQueue(reason) => (
            IconName::CircleSlash,
            with_reason(
                vec![text("removed this pull request from the merge queue")],
                reason.as_deref(),
            ),
        ),
        EventKind::AutomaticBaseChange {
            from,
            to,
            succeeded,
        } => (
            if *succeeded {
                IconName::GitBranch
            } else {
                IconName::TriangleAlert
            },
            vec![
                text(if *succeeded {
                    "changed the base branch automatically from"
                } else {
                    "could not change the base branch automatically from"
                }),
                Part::Code(from.clone()),
                text("to"),
                Part::Code(to.clone()),
            ],
        ),
        EventKind::Connected { source, subject } => (
            IconName::Link,
            vec![
                text("linked"),
                reference_link(other_end(source, subject, this), repo),
            ],
        ),
        EventKind::Disconnected { source, subject } => (
            IconName::Link,
            vec![
                text("unlinked"),
                reference_link(other_end(source, subject, this), repo),
            ],
        ),
        EventKind::MarkedAsDuplicate(canonical) => {
            let mut parts = vec![text("marked this as a duplicate")];
            if let Some(canonical) = canonical {
                parts.extend([text("of"), reference_link(canonical, repo)]);
            }
            (IconName::CircleSlash, parts)
        }
        EventKind::Transferred(from) => (
            IconName::ExternalLink,
            match from {
                Some(from) => vec![text("transferred this from"), Part::Code(from.clone())],
                None => vec![text("transferred this from another repository")],
            },
        ),
        EventKind::Pinned => (IconName::Bookmark, vec![text("pinned this")]),
        EventKind::Unpinned => (IconName::Bookmark, vec![text("unpinned this")]),
        EventKind::IssueTypeAdded(kind) => (
            IconName::Tag,
            match kind {
                Some(kind) => vec![text("added the"), strong(kind.clone()), text("issue type")],
                None => vec![text("added an issue type")],
            },
        ),
        EventKind::IssueTypeChanged { from, to } => (
            IconName::Tag,
            match (from, to) {
                (Some(from), Some(to)) => vec![
                    text("changed the issue type from"),
                    strong(from.clone()),
                    text("to"),
                    strong(to.clone()),
                ],
                (_, Some(to)) => vec![text("changed the issue type to"), strong(to.clone())],
                (_, None) => vec![text("changed the issue type")],
            },
        ),
        EventKind::IssueTypeRemoved(kind) => (
            IconName::Tag,
            match kind {
                Some(kind) => vec![
                    text("removed the"),
                    strong(kind.clone()),
                    text("issue type"),
                ],
                None => vec![text("removed the issue type")],
            },
        ),
        EventKind::SubIssueAdded(issue) => (
            IconName::ListTree,
            related(vec![text("added a sub-issue")], issue.as_ref(), repo),
        ),
        EventKind::SubIssueRemoved(issue) => (
            IconName::ListTree,
            related(vec![text("removed a sub-issue")], issue.as_ref(), repo),
        ),
        EventKind::ParentIssueAdded(issue) => (
            IconName::ListTree,
            related(vec![text("added a parent issue")], issue.as_ref(), repo),
        ),
        EventKind::ParentIssueRemoved(issue) => (
            IconName::ListTree,
            related(vec![text("removed a parent issue")], issue.as_ref(), repo),
        ),
        EventKind::BlockedByAdded(issue) => (
            IconName::CircleSlash,
            related(
                vec![text("marked this as blocked by")],
                issue.as_ref(),
                repo,
            ),
        ),
        EventKind::BlockedByRemoved(issue) => (
            IconName::CircleSlash,
            related(
                vec![text("marked this as no longer blocked by")],
                issue.as_ref(),
                repo,
            ),
        ),
        EventKind::BlockingAdded(issue) => (
            IconName::CircleSlash,
            related(vec![text("marked this as blocking")], issue.as_ref(), repo),
        ),
        EventKind::BlockingRemoved(issue) => (
            IconName::CircleSlash,
            related(
                vec![text("marked this as no longer blocking")],
                issue.as_ref(),
                repo,
            ),
        ),
        EventKind::Deployed(environment) => (
            IconName::CloudUpload,
            match environment {
                Some(environment) => {
                    vec![text("deployed this to"), Part::Code(environment.clone())]
                }
                None => vec![text("deployed this")],
            },
        ),
        EventKind::DeploymentEnvironmentChanged { environment, state } => {
            let mut parts = vec![text("marked the")];
            if let Some(environment) = environment {
                parts.push(Part::Code(environment.clone()));
            }
            parts.push(text(format!("deployment as {}", deployment_words(*state))));
            (IconName::CloudUpload, parts)
        }
        // Metadata events normally condense; alone they read the same way.
        EventKind::Labeled(_)
        | EventKind::Unlabeled(_)
        | EventKind::Assigned(_)
        | EventKind::Unassigned(_)
        | EventKind::ReviewRequested(_)
        | EventKind::ReviewRequestRemoved(_)
        | EventKind::Milestoned(_)
        | EventKind::Demilestoned(_) => {
            return condensed(std::slice::from_ref(event));
        }
    };
    Phrase { icon, parts }
}

/// The line of a review without a body or inline comments.
pub(crate) fn review_phrase(review: &Review) -> Phrase {
    let (icon, words) = review_state(review.state);
    Phrase {
        icon,
        parts: vec![text(words)],
    }
}

/// A review state's icon and words ("approved these changes").
pub(crate) fn review_state(state: ReviewState) -> (IconName, &'static str) {
    match state {
        ReviewState::Approved => (IconName::CircleCheck, "approved these changes"),
        ReviewState::ChangesRequested => (IconName::CircleX, "requested changes"),
        ReviewState::Dismissed => (IconName::CircleSlash, "reviewed (dismissed)"),
        ReviewState::Pending => (IconName::CircleDashed, "started a review"),
        _ => (IconName::MessageSquare, "reviewed"),
    }
}

/// `parts`, then GitHub's reason after a colon when it gave a non-blank one.
fn with_reason(mut parts: Vec<Part>, reason: Option<&str>) -> Vec<Part> {
    if let Some(reason) = reason.map(str::trim).filter(|reason| !reason.is_empty()) {
        parts.push(text(format!(": {reason}")));
    }
    parts
}

/// The end of a link that is not the conversation itself, whose page is `this`. Without
/// that page: GitHub links issues with pull requests, so on a pull request the issue end is
/// the other one; when both ends are of one kind, the linked item (`subject`).
fn other_end<'a>(
    source: &'a Reference,
    subject: &'a Reference,
    this: Option<&str>,
) -> &'a Reference {
    match this {
        Some(this) if subject.url == this => source,
        Some(this) if source.url == this => subject,
        _ => match (source.is_pull, subject.is_pull) {
            (false, true) => source,
            _ => subject,
        },
    }
}

/// `parts`, then "a sub-issue"'s or dependency's link, or "(no longer visible)" when GitHub no
/// longer shows it to the viewer: "added a sub-issue" stays readable without its target.
fn related(mut parts: Vec<Part>, issue: Option<&Reference>, repo: &RemoteRepo) -> Vec<Part> {
    match issue {
        Some(issue) => parts.push(reference_link(issue, repo)),
        None => parts.push(text("(no longer visible)")),
    }
    parts
}

/// A deployment state as the end of "marked the deployment as …".
fn deployment_words(state: DeploymentState) -> &'static str {
    match state {
        DeploymentState::Success => "active",
        DeploymentState::Failure => "failed",
        DeploymentState::Error => "errored",
        DeploymentState::Inactive => "inactive",
        DeploymentState::InProgress => "in progress",
        DeploymentState::Pending => "pending",
        DeploymentState::Queued => "queued",
        DeploymentState::Waiting => "waiting for approval",
        DeploymentState::Other => "changed",
    }
}

/// A link to the mentioning issue or pull request: `owner/name#n` outside this repository,
/// `#n` inside, with its title.
fn reference_link(reference: &Reference, repo: &RemoteRepo) -> Part {
    let here = format!("{}/{}", repo.owner, repo.name);
    let number = if reference.repository.eq_ignore_ascii_case(&here) {
        format!("#{}", reference.number)
    } else {
        format!("{}#{}", reference.repository, reference.number)
    };
    let state = match reference.state {
        ReferenceState::Open => "",
        ReferenceState::ClosedIssue(_) | ReferenceState::ClosedPull => " (closed)",
        ReferenceState::Merged => " (merged)",
    };
    Part::Link {
        text: format!("{} {number}{state}", reference.title),
        url: reference.url.clone(),
    }
}

/// The one line of consecutive metadata events by one person (see the module docs).
pub(crate) fn condensed(events: &[Event]) -> Phrase {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut assigned = Vec::new();
    let mut unassigned = Vec::new();
    let mut requested = Vec::new();
    let mut unrequested = Vec::new();
    let mut milestones = Vec::new();
    let mut demilestones = Vec::new();
    let actor = events
        .first()
        .and_then(|event| event.actor.as_ref())
        .map(|actor| actor.login.as_str());
    for event in events {
        match &event.kind {
            EventKind::Labeled(label) => push_unique(&mut added, label.clone()),
            EventKind::Unlabeled(label) => push_unique(&mut removed, label.clone()),
            EventKind::Assigned(login) => push_unique(&mut assigned, login.clone()),
            EventKind::Unassigned(login) => push_unique(&mut unassigned, login.clone()),
            EventKind::ReviewRequested(reviewer) => {
                push_unique(&mut requested, reviewer_name(reviewer.as_ref()));
            }
            EventKind::ReviewRequestRemoved(reviewer) => {
                push_unique(&mut unrequested, reviewer_name(reviewer.as_ref()));
            }
            EventKind::Milestoned(title) => push_unique(&mut milestones, title.clone()),
            EventKind::Demilestoned(title) => push_unique(&mut demilestones, title.clone()),
            _ => {}
        }
    }

    let mut clauses: Vec<Vec<Part>> = Vec::new();
    if !added.is_empty() || !removed.is_empty() {
        let mut clause = Vec::new();
        if !added.is_empty() {
            clause.push(text("added"));
            clause.extend(added.iter().cloned().map(Part::Label));
        }
        if !removed.is_empty() {
            clause.push(text(if added.is_empty() {
                "removed"
            } else {
                "and removed"
            }));
            clause.extend(removed.iter().cloned().map(Part::Label));
        }
        clause.push(text(if added.len() + removed.len() == 1 {
            "label"
        } else {
            "labels"
        }));
        clauses.push(clause);
    }
    let people = |verb: &str, logins: &[String], clauses: &mut Vec<Vec<Part>>| {
        if logins.is_empty() {
            return;
        }
        let only_self = logins.len() == 1 && logins.first().map(String::as_str) == actor;
        if only_self && verb == "assigned" {
            clauses.push(vec![text("self-assigned this")]);
            return;
        }
        let mut clause = vec![text(verb)];
        clause.extend(names(logins));
        clauses.push(clause);
    };
    people("assigned", &assigned, &mut clauses);
    people("unassigned", &unassigned, &mut clauses);
    if !requested.is_empty() {
        let mut clause = vec![text("requested a review from")];
        clause.extend(names(&requested));
        clauses.push(clause);
    }
    if !unrequested.is_empty() {
        let mut clause = vec![text("removed the review request for")];
        clause.extend(names(&unrequested));
        clauses.push(clause);
    }
    for title in &milestones {
        clauses.push(vec![
            text("added this to the"),
            strong(title.clone()),
            text("milestone"),
        ]);
    }
    for title in &demilestones {
        clauses.push(vec![
            text("removed this from the"),
            strong(title.clone()),
            text("milestone"),
        ]);
    }

    let icon = if !added.is_empty() || !removed.is_empty() {
        IconName::Tag
    } else if !assigned.is_empty() || !unassigned.is_empty() {
        IconName::UserPlus
    } else if !requested.is_empty() || !unrequested.is_empty() {
        IconName::Eye
    } else {
        IconName::Milestone
    };
    let mut parts = Vec::new();
    for (index, clause) in clauses.into_iter().enumerate() {
        if index > 0 {
            parts.push(text(","));
        }
        parts.extend(clause);
    }
    Phrase { icon, parts }
}

/// A reviewer's name, or "a deleted user".
fn reviewer_name(reviewer: Option<&RequestedReviewer>) -> String {
    reviewer.map_or_else(
        || "a deleted user".to_owned(),
        |reviewer| reviewer.display_name().to_owned(),
    )
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, value: T) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// Names joined with commas and a final "and", each strong.
fn names(logins: &[String]) -> Vec<Part> {
    let mut parts = Vec::new();
    for (index, login) in logins.iter().enumerate() {
        if index > 0 {
            let last = index + 1 == logins.len();
            parts.push(text(if last { "and" } else { "," }));
        }
        parts.push(strong(login.clone()));
    }
    parts
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};
    use lycoris_github::{Actor, Comment, PushedCommit};

    use super::*;

    fn actor(login: &str) -> Actor {
        Actor {
            login: login.to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        }
    }

    fn event(login: &str, kind: EventKind) -> TimelineItem {
        TimelineItem::Event(Event {
            actor: Some(actor(login)),
            at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
            kind,
        })
    }

    fn label(name: &str) -> Label {
        Label {
            name: name.to_owned(),
            color: "d73a4a".to_owned(),
            description: None,
        }
    }

    fn comment() -> TimelineItem {
        TimelineItem::Comment(Comment {
            id: "IC_1".to_owned(),
            database_id: Some(1),
            author: Some(actor("mkovac")),
            body: "Looks good".to_owned(),
            body_html: String::new(),
            created_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
            edited: false,
            url: String::new(),
            minimized: None,
            viewer_can_update: false,
            viewer_can_react: true,
            viewer_did_author: false,
            reactions: Vec::new(),
        })
    }

    fn commit(oid: &str) -> TimelineItem {
        TimelineItem::Commit(PushedCommit {
            oid: oid.to_owned(),
            headline: "Back off".to_owned(),
            committed_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
            author_name: Some("Mona".to_owned()),
            author: Some(actor("monalisa")),
            checks: None,
            diffstat: None,
        })
    }

    fn repo() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        }
    }

    /// The words of a phrase as one string; chips in brackets, code in backticks.
    fn words(phrase: &Phrase) -> String {
        let pieces: Vec<String> = phrase
            .parts
            .iter()
            .map(|part| match part {
                Part::Text(text) | Part::Strong(text) => text.clone(),
                Part::Label(label) => format!("[{}]", label.name),
                Part::Code(code) => format!("`{code}`"),
                Part::Link { text, url } => format!("<{text}|{url}>"),
            })
            .collect();
        pieces.join(" ").replace(" ,", ",")
    }

    #[test]
    fn metadata_events_by_one_person_condense_into_one_line() {
        let items = vec![
            event("monalisa", EventKind::Labeled(label("bug"))),
            event("monalisa", EventKind::Labeled(label("ui"))),
            event("monalisa", EventKind::Unlabeled(label("wontfix"))),
            event("monalisa", EventKind::Assigned("mkovac".to_owned())),
            event("mkovac", EventKind::Assigned("mkovac".to_owned())),
            comment(),
        ];
        let rows = rows(&items, &HashSet::new());
        assert_eq!(
            rows,
            [
                Row::Description,
                Row::Condensed(vec![0, 1, 2, 3]),
                Row::Condensed(vec![4]),
                Row::Comment(5),
            ]
        );
        let first: Vec<Event> = (0..4)
            .map(|index| match &items[index] {
                TimelineItem::Event(event) => event.clone(),
                _ => panic!("item {index} is an event"),
            })
            .collect();
        let phrase = condensed(&first);
        assert_eq!(phrase.icon, IconName::Tag);
        assert_eq!(
            words(&phrase),
            "added [bug] [ui] and removed [wontfix] labels, assigned mkovac"
        );
        let TimelineItem::Event(own) = &items[4] else {
            panic!("item 4 is an event")
        };
        assert_eq!(words(&phrase_of(own)), "self-assigned this");
    }

    fn phrase_of(event: &Event) -> Phrase {
        phrase(event, &repo(), None)
    }

    #[test]
    fn consecutive_commits_share_a_row_and_long_runs_collapse() {
        let mut items = vec![commit("a1"), commit("b2"), comment()];
        for title in ["one", "two", "three", "four", "five", "six"] {
            items.push(event(
                "monalisa",
                EventKind::Renamed {
                    from: title.to_owned(),
                    to: format!("{title}!"),
                },
            ));
        }
        let collapsed = rows(&items, &HashSet::new());
        assert_eq!(
            collapsed,
            [
                Row::Description,
                Row::Commits(vec![0, 1]),
                Row::Comment(2),
                Row::Collapsed { run: 3, hidden: 3 },
                Row::Event(6),
                Row::Event(7),
                Row::Event(8),
            ]
        );
        let expanded = rows(&items, &HashSet::from([3]));
        assert_eq!(expanded.len(), 3 + 6);
        assert!(
            !expanded
                .iter()
                .any(|row| matches!(row, Row::Collapsed { .. }))
        );
        let short = rows(&items[..5], &HashSet::new());
        assert!(
            !short.iter().any(|row| matches!(row, Row::Collapsed { .. })),
            "two lines never collapse"
        );
    }

    #[test]
    fn force_pushes_link_to_the_compare_view() {
        let TimelineItem::Event(pushed) = event(
            "monalisa",
            EventKind::ForcePushed {
                before: Some("1111111aaaa".to_owned()),
                after: Some("2222222bbbb".to_owned()),
            },
        ) else {
            panic!("the phrase's event")
        };
        let phrase = phrase_of(&pushed);
        assert_eq!(phrase.icon, IconName::GitCompareArrows);
        assert_eq!(
            words(&phrase),
            "force-pushed the branch from `1111111` to `2222222` \
             <Compare|https://github.com/octocat/Hello-World/compare/1111111aaaa..2222222bbbb>"
        );
    }

    #[test]
    fn cross_references_name_other_repositories_and_their_state() {
        let source = Reference {
            is_pull: true,
            number: 42,
            title: "Retry fetches".to_owned(),
            url: "https://github.com/octo-org/cli/pull/42".to_owned(),
            state: ReferenceState::Merged,
            repository: "octo-org/cli".to_owned(),
        };
        let TimelineItem::Event(mentioned) = event(
            "mkovac",
            EventKind::CrossReferenced {
                source,
                will_close: true,
            },
        ) else {
            panic!("the phrase's event")
        };
        assert_eq!(
            words(&phrase_of(&mentioned)),
            "mentioned this in <Retry fetches octo-org/cli#42 (merged)|\
             https://github.com/octo-org/cli/pull/42> (merging it closes this)"
        );
    }

    #[test]
    fn requests_name_people_with_a_final_and() {
        let items: Vec<Event> = ["ana", "bo", "cy"]
            .iter()
            .map(|login| Event {
                actor: Some(actor("monalisa")),
                at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
                kind: EventKind::ReviewRequested(Some(RequestedReviewer::User(Actor {
                    login: (*login).to_owned(),
                    avatar_url: String::new(),
                    is_bot: false,
                }))),
            })
            .collect();
        let phrase = condensed(&items);
        assert_eq!(phrase.icon, IconName::Eye);
        assert_eq!(words(&phrase), "requested a review from ana, bo and cy");
    }

    fn reference(is_pull: bool, number: u64, title: &str) -> Reference {
        Reference {
            is_pull,
            number,
            title: title.to_owned(),
            url: format!("https://github.com/octocat/Hello-World/{number}"),
            state: ReferenceState::Open,
            repository: "octocat/Hello-World".to_owned(),
        }
    }

    #[test]
    fn every_issue_event_from_iss_12_reads_as_one_line() {
        let sub = reference(false, 233, "Retry after wake");
        let other = Reference {
            repository: "octo/clock".to_owned(),
            url: "https://github.com/octo/clock/issues/9".to_owned(),
            ..reference(false, 9, "Clock source")
        };
        let link = "<Retry after wake #233|https://github.com/octocat/Hello-World/233>";
        let cases: Vec<(EventKind, IconName, String)> = vec![
            (EventKind::Unpinned, IconName::Bookmark, "unpinned this".to_owned()),
            (
                EventKind::IssueTypeAdded(Some("Bug".to_owned())),
                IconName::Tag,
                "added the Bug issue type".to_owned(),
            ),
            (
                EventKind::IssueTypeChanged {
                    from: Some("Task".to_owned()),
                    to: Some("Bug".to_owned()),
                },
                IconName::Tag,
                "changed the issue type from Task to Bug".to_owned(),
            ),
            (
                EventKind::IssueTypeChanged {
                    from: None,
                    to: Some("Bug".to_owned()),
                },
                IconName::Tag,
                "changed the issue type to Bug".to_owned(),
            ),
            (
                EventKind::IssueTypeRemoved(None),
                IconName::Tag,
                "removed the issue type".to_owned(),
            ),
            (
                EventKind::SubIssueAdded(Some(sub.clone())),
                IconName::ListTree,
                format!("added a sub-issue {link}"),
            ),
            (
                EventKind::SubIssueRemoved(Some(sub.clone())),
                IconName::ListTree,
                format!("removed a sub-issue {link}"),
            ),
            (
                EventKind::ParentIssueAdded(Some(sub.clone())),
                IconName::ListTree,
                format!("added a parent issue {link}"),
            ),
            (
                EventKind::ParentIssueRemoved(None),
                IconName::ListTree,
                "removed a parent issue (no longer visible)".to_owned(),
            ),
            (
                EventKind::BlockedByAdded(Some(other)),
                IconName::CircleSlash,
                "marked this as blocked by <Clock source octo/clock#9|https://github.com/octo/clock/issues/9>"
                    .to_owned(),
            ),
            (
                EventKind::BlockedByRemoved(Some(sub.clone())),
                IconName::CircleSlash,
                format!("marked this as no longer blocked by {link}"),
            ),
            (
                EventKind::BlockingAdded(Some(sub.clone())),
                IconName::CircleSlash,
                format!("marked this as blocking {link}"),
            ),
            (
                EventKind::BlockingRemoved(Some(sub)),
                IconName::CircleSlash,
                format!("marked this as no longer blocking {link}"),
            ),
        ];
        for (kind, icon, expected) in cases {
            let TimelineItem::Event(event) = event("monalisa", kind) else {
                panic!("an event")
            };
            let phrase = phrase_of(&event);
            assert_eq!(
                (phrase.icon, words(&phrase)),
                (icon, expected),
                "{:?}",
                event.kind
            );
        }
    }

    #[test]
    fn a_link_names_the_end_that_is_not_this_conversation() {
        let issue = reference(false, 1200, "Fetches hammer");
        let pull = reference(true, 1347, "Back off");
        let TimelineItem::Event(event) = event(
            "monalisa",
            EventKind::Connected {
                source: issue.clone(),
                subject: pull.clone(),
            },
        ) else {
            panic!("an event")
        };
        // On the issue, the pull request is the other end; on the pull request, the issue.
        let on_issue = phrase(&event, &repo(), Some(&issue.url));
        assert_eq!(
            words(&on_issue),
            "linked <Back off #1347|https://github.com/octocat/Hello-World/1347>"
        );
        let on_pull = phrase(&event, &repo(), Some(&pull.url));
        assert_eq!(
            words(&on_pull),
            "linked <Fetches hammer #1200|https://github.com/octocat/Hello-World/1200>"
        );
    }

    #[test]
    fn every_pull_request_event_from_pr_21_reads_as_one_line() {
        let this = reference(true, 1347, "Back off");
        let issue = reference(false, 1200, "Fetches hammer");
        let cases: Vec<(EventKind, IconName, &str)> = vec![
            (
                EventKind::AutoMergeEnabled,
                IconName::GitMerge,
                "enabled auto-merge",
            ),
            (
                EventKind::AutoMergeDisabled(Some("A new commit was pushed".to_owned())),
                IconName::CircleSlash,
                "disabled auto-merge : A new commit was pushed",
            ),
            (
                EventKind::AddedToMergeQueue,
                IconName::Clock,
                "added this pull request to the merge queue",
            ),
            (
                EventKind::RemovedFromMergeQueue(Some("  ".to_owned())),
                IconName::CircleSlash,
                "removed this pull request from the merge queue",
            ),
            (
                EventKind::AutomaticBaseChange {
                    from: "feature/core".to_owned(),
                    to: "main".to_owned(),
                    succeeded: true,
                },
                IconName::GitBranch,
                "changed the base branch automatically from `feature/core` to `main`",
            ),
            (
                EventKind::AutomaticBaseChange {
                    from: "release/1.4".to_owned(),
                    to: "main".to_owned(),
                    succeeded: false,
                },
                IconName::TriangleAlert,
                "could not change the base branch automatically from `release/1.4` to `main`",
            ),
            (
                EventKind::Connected {
                    source: this.clone(),
                    subject: issue.clone(),
                },
                IconName::Link,
                "linked <Fetches hammer #1200|https://github.com/octocat/Hello-World/1200>",
            ),
            (
                EventKind::Disconnected {
                    source: issue,
                    subject: this,
                },
                IconName::Link,
                "unlinked <Fetches hammer #1200|https://github.com/octocat/Hello-World/1200>",
            ),
            (
                EventKind::MarkedAsDuplicate(Some(reference(true, 1299, "Retry"))),
                IconName::CircleSlash,
                "marked this as a duplicate of <Retry #1299|https://github.com/octocat/Hello-World/1299>",
            ),
            (
                EventKind::MarkedAsDuplicate(None),
                IconName::CircleSlash,
                "marked this as a duplicate",
            ),
            (
                EventKind::Transferred(Some("octocat/Spoon-Knife".to_owned())),
                IconName::ExternalLink,
                "transferred this from `octocat/Spoon-Knife`",
            ),
            (EventKind::Pinned, IconName::Bookmark, "pinned this"),
            (
                EventKind::Deployed(Some("staging".to_owned())),
                IconName::CloudUpload,
                "deployed this to `staging`",
            ),
            (
                EventKind::DeploymentEnvironmentChanged {
                    environment: Some("staging".to_owned()),
                    state: DeploymentState::Success,
                },
                IconName::CloudUpload,
                "marked the `staging` deployment as active",
            ),
        ];
        for (kind, icon, expected) in cases {
            let TimelineItem::Event(event) = event("monalisa", kind) else {
                panic!("an event")
            };
            let phrase = phrase_of(&event);
            assert_eq!(
                (phrase.icon, words(&phrase).as_str()),
                (icon, expected),
                "{:?}",
                event.kind
            );
        }
    }
}
