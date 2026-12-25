//! What the detail shows and sends, as plain functions of the pull request: the sidebar's
//! [`Metadata`], the composer's close actions and lock reason, and the [`PullChange`] each
//! conversation event becomes. Kept apart from the view so tests can check every mapping.

use gpui::SharedString;
use lycoris_github::{
    Actor, Comment, Conversation, PullDetail, PullState, PullStateChange, PullSummary,
    RequestedReviewer, ReviewNodeId, ReviewState, TimelineItem,
};
use lycoris_state::PullChange;

use crate::conversation::{ComposerAction, MetaSidebarEvent, Metadata, TimelineEvent};

/// The sidebar's content for `pull`, seen by `viewer`.
pub(super) fn metadata(pull: &PullDetail, viewer: Option<Actor>) -> Metadata {
    let open = pull.state == PullState::Open;
    Metadata {
        reviewers: Some(pull.reviewers.clone()),
        suggested_reviewers: pull.suggested_reviewers.clone(),
        deployments: pull.deployments.clone(),
        assignees: pull.assignees.clone(),
        labels: pull.labels.clone(),
        milestone: pull.milestone.clone(),
        linked: pull.linked_issues.clone(),
        subscription: pull.subscription.filter(|_| pull.viewer.subscribe),
        draft: open.then_some(pull.draft),
        can_edit: pull.viewer.update,
        self_assignable: viewer.filter(|_| pull.viewer.assign),
        maintainer_edits: (open && pull.cross_repository && pull.viewer.is_author)
            .then_some(pull.maintainer_can_modify),
        author: pull.author.as_ref().map(|author| author.login.clone()),
        re_requestable: pull
            .reviewers
            .iter()
            .filter(|reviewer| reviewer.can_re_request(pull))
            .filter_map(|reviewer| match &reviewer.reviewer {
                RequestedReviewer::User(person) => Some(person.login.clone()),
                RequestedReviewer::Team { .. } => None,
            })
            .collect(),
    }
}

/// The write a sidebar edit becomes.
pub(super) fn sidebar_change(event: &MetaSidebarEvent) -> PullChange {
    match event.clone() {
        MetaSidebarEvent::AddAssignees(people) => PullChange::AddAssignees(people),
        MetaSidebarEvent::RemoveAssignee(person) => PullChange::RemoveAssignee(person),
        MetaSidebarEvent::AddLabels(labels) => PullChange::AddLabels(labels),
        MetaSidebarEvent::RemoveLabel(label) => PullChange::RemoveLabel(label),
        MetaSidebarEvent::SetMilestone(milestone) => PullChange::Milestone(milestone),
        MetaSidebarEvent::Subscribe(subscription) => PullChange::Subscription(subscription),
        MetaSidebarEvent::RequestReviewers(people) => PullChange::RequestReviewers(people),
        MetaSidebarEvent::RequestTeamReview(team) => PullChange::RequestTeamReview {
            slug: team.slug,
            name: team.name,
        },
        MetaSidebarEvent::RemoveReviewer(reviewer) => PullChange::RemoveReviewer(reviewer),
        MetaSidebarEvent::ReRequestReview(person) => PullChange::ReRequestReview(person),
        MetaSidebarEvent::SetDraft(draft) => PullChange::Draft(draft),
        MetaSidebarEvent::SetMaintainerEdits(allowed) => PullChange::MaintainerEdits(allowed),
    }
}

/// The write a timeline event becomes; `None` for a task toggle, which is made on the body
/// GitHub has now instead (`PullRequestDetail::toggle_task`).
pub(super) fn timeline_change(event: &TimelineEvent) -> Option<PullChange> {
    match event.clone() {
        TimelineEvent::React {
            subject,
            content,
            add,
        } => Some(PullChange::React {
            subject,
            content,
            add,
        }),
        TimelineEvent::EditDescription(body) => Some(PullChange::Body(body)),
        TimelineEvent::EditComment { id, body } => Some(PullChange::EditComment { id, body }),
        TimelineEvent::DeleteComment { id } => Some(PullChange::DeleteComment { id }),
        TimelineEvent::HideComment { node, reason } => {
            Some(PullChange::HideComment { node, reason })
        }
        TimelineEvent::DismissReview { review, message } => Some(PullChange::DismissReview {
            review: ReviewNodeId::new(review),
            message,
        }),
        TimelineEvent::ToggleTask { .. } => None,
    }
}

/// The opening post as the timeline draws it: the description as a comment named by the
/// pull request's node id.
pub(super) fn description(pull: &PullDetail) -> Comment {
    Comment {
        id: pull.id.clone(),
        database_id: None,
        author: pull.author.clone(),
        body: pull.body.clone(),
        body_html: pull.body_html.clone(),
        created_at: pull.created_at,
        edited: pull.edited,
        url: pull.url.clone(),
        minimized: None,
        viewer_can_update: pull.viewer.update,
        viewer_can_react: pull.viewer.react,
        viewer_did_author: pull.viewer.is_author,
        reactions: pull.reactions.clone(),
    }
}

/// The composer's state buttons and the state change each makes: close an open pull
/// request, reopen a closed one; a merged one has none.
pub(super) fn state_actions(pull: &PullDetail) -> Vec<(ComposerAction, PullStateChange)> {
    match pull.state {
        PullState::Open if pull.viewer.close => vec![(
            ComposerAction {
                label: "Close pull request".into(),
                with_comment: "Close with comment".into(),
            },
            PullStateChange::Closed,
        )],
        PullState::Closed if pull.viewer.reopen => vec![(
            ComposerAction {
                label: "Reopen pull request".into(),
                with_comment: "Reopen with comment".into(),
            },
            PullStateChange::Open,
        )],
        _ => Vec::new(),
    }
}

/// Why the composer is disabled: a locked conversation, in the issue detail's words. People
/// with write access keep commenting on a locked conversation (GitHub's lock rule, and the
/// issue detail's `comment_lock`), so the composer stays theirs.
pub(super) fn lock_text(pull: &PullDetail) -> Option<SharedString> {
    let reason = pull.locked?;
    if pull.merge.viewer.merge {
        return None;
    }
    Some(
        match reason.words() {
            Some(words) => {
                format!("This conversation is locked as {words}. Only collaborators can comment.")
            }
            None => "This conversation is locked. Only collaborators can comment.".to_owned(),
        }
        .into(),
    )
}

/// Everyone who wrote in the conversation, author first, each once: the composer offers
/// them first for `@` mentions.
pub(super) fn participants(conversation: &Conversation) -> Vec<Actor> {
    let mut people: Vec<Actor> = Vec::new();
    let mut add = |actor: Option<&Actor>| {
        if let Some(actor) = actor
            && !people.iter().any(|known| known.login == actor.login)
        {
            people.push(actor.clone());
        }
    };
    add(conversation.pull.author.as_ref());
    for item in &conversation.timeline {
        match item {
            TimelineItem::Comment(comment) => add(comment.author.as_ref()),
            TimelineItem::Review(review) => {
                add(review.author.as_ref());
                for comment in &review.comments {
                    add(comment.author.as_ref());
                }
            }
            TimelineItem::Commit(_) | TimelineItem::Event(_) => {}
        }
    }
    people
}

/// The commit `viewer` last submitted a review on, which offers "Since your last review" in
/// the Files tab: the newest of their submitted reviews that GitHub still has a
/// commit for. `None` when they have not reviewed, or reviewed the current head (nothing is
/// new since).
pub(super) fn last_review(conversation: &Conversation, viewer: &str) -> Option<String> {
    let commit = conversation
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Review(review)
                if review.state != ReviewState::Pending
                    && review
                        .author
                        .as_ref()
                        .is_some_and(|author| author.login.eq_ignore_ascii_case(viewer)) =>
            {
                review.commit.as_ref().map(|commit| (review.at, commit))
            }
            _ => None,
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, commit)| commit)?;
    (*commit != conversation.pull.head.sha).then(|| commit.clone())
}

/// The list row of `pull`, which checking it out takes.
pub(super) fn summary(pull: &PullDetail) -> PullSummary {
    PullSummary {
        number: pull.number,
        title: pull.title.clone(),
        state: pull.state,
        draft: pull.draft,
        url: pull.url.clone(),
        author: pull.author.as_ref().map(|author| author.login.clone()),
        base: pull.base.clone(),
        head: pull.head.clone(),
        updated_at: pull.updated_at,
        maintainer_can_modify: Some(pull.maintainer_can_modify),
        review_decision: pull.review_decision,
        checks: pull.checks,
    }
}

/// The words between the author and the branches: "wants to merge 3 commits into", or
/// what happened to them.
pub(super) fn merge_words(pull: &PullDetail) -> String {
    let commits = match pull.commit_count {
        1 => "1 commit".to_owned(),
        count => format!("{count} commits"),
    };
    match pull.state {
        PullState::Open => format!("wants to merge {commits} into"),
        PullState::Merged => format!("merged {commits} into"),
        PullState::Closed => format!("proposed {commits} for"),
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{
        FromBody as _, Label, LockReason, Milestone, ReactionContent, RequestedReviewer,
        Subscription,
    };

    use super::*;

    /// The `pull_conversation` fixture of lycoris-github (octocat/Hello-World #1347).
    fn conversation() -> Conversation {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../lycoris-github/tests/fixtures/pull_conversation.json"
        ))
        .unwrap();
        let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
        let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
        Conversation::from_body(body.to_string().as_bytes()).unwrap()
    }

    fn mona() -> Actor {
        Actor {
            login: "monalisa".to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        }
    }

    /// "Since your last review" starts at the viewer's newest submitted review's commit; a
    /// pending one, someone else's, or one on the current head offers nothing.
    #[test]
    fn the_last_review_is_the_viewers_newest_submitted_one_before_the_head() {
        let mut conversation = conversation();
        let reviewed = "7638417db6d59f3c431d3e1f261cc637155684cd";
        assert_eq!(
            last_review(&conversation, "mkovac").as_deref(),
            Some(reviewed)
        );
        assert_eq!(
            last_review(&conversation, "MKovac").as_deref(),
            Some(reviewed)
        );
        assert_eq!(last_review(&conversation, "monalisa"), None, "not theirs");

        let TimelineItem::Review(first) = conversation
            .timeline
            .iter()
            .find(|item| matches!(item, TimelineItem::Review(_)))
            .cloned()
            .unwrap()
        else {
            panic!("the fixture's first review")
        };
        let newer = |state, commit: &str, minutes| {
            let mut review = first.clone();
            review.state = state;
            review.commit = Some(commit.to_owned());
            review.at += chrono::Duration::minutes(minutes);
            TimelineItem::Review(review)
        };
        conversation
            .timeline
            .push(newer(ReviewState::Pending, "aaaa", 30));
        assert_eq!(
            last_review(&conversation, "mkovac").as_deref(),
            Some(reviewed),
            "a pending review is not submitted"
        );
        conversation
            .timeline
            .push(newer(ReviewState::Commented, "bbbb", 20));
        assert_eq!(
            last_review(&conversation, "mkovac").as_deref(),
            Some("bbbb"),
            "the newest submitted one"
        );
        let head = conversation.pull.head.sha.clone();
        conversation
            .timeline
            .push(newer(ReviewState::Approved, &head, 25));
        assert_eq!(
            last_review(&conversation, "mkovac"),
            None,
            "reviewed the head: nothing new since"
        );
    }

    #[test]
    fn every_sidebar_and_timeline_event_becomes_its_own_change() {
        let label = Label {
            name: "bug".to_owned(),
            color: "d73a4a".to_owned(),
            description: None,
        };
        let milestone = Milestone {
            number: 3,
            title: "v1.0".to_owned(),
            due_on: None,
            description: None,
        };
        let cases = [
            (
                MetaSidebarEvent::AddAssignees(vec![mona()]),
                PullChange::AddAssignees(vec![mona()]),
            ),
            (
                MetaSidebarEvent::RemoveAssignee(mona()),
                PullChange::RemoveAssignee(mona()),
            ),
            (
                MetaSidebarEvent::AddLabels(vec![label.clone()]),
                PullChange::AddLabels(vec![label.clone()]),
            ),
            (
                MetaSidebarEvent::RemoveLabel(label.clone()),
                PullChange::RemoveLabel(label),
            ),
            (
                MetaSidebarEvent::SetMilestone(Some(milestone.clone())),
                PullChange::Milestone(Some(milestone)),
            ),
            (
                MetaSidebarEvent::SetMilestone(None),
                PullChange::Milestone(None),
            ),
            (
                MetaSidebarEvent::Subscribe(Subscription::Unsubscribed),
                PullChange::Subscription(Subscription::Unsubscribed),
            ),
            (
                MetaSidebarEvent::RequestReviewers(vec![mona()]),
                PullChange::RequestReviewers(vec![mona()]),
            ),
            (
                MetaSidebarEvent::RemoveReviewer(RequestedReviewer::User(mona())),
                PullChange::RemoveReviewer(RequestedReviewer::User(mona())),
            ),
            (
                MetaSidebarEvent::ReRequestReview(mona()),
                PullChange::ReRequestReview(mona()),
            ),
            (MetaSidebarEvent::SetDraft(true), PullChange::Draft(true)),
            (MetaSidebarEvent::SetDraft(false), PullChange::Draft(false)),
        ];
        for (event, change) in cases {
            assert_eq!(sidebar_change(&event), change, "{event:?}");
        }
        assert_eq!(
            timeline_change(&TimelineEvent::EditDescription("- [x] done".to_owned())),
            Some(PullChange::Body("- [x] done".to_owned()))
        );
        assert_eq!(
            timeline_change(&TimelineEvent::ToggleTask {
                comment: None,
                seen: "- [ ] done".to_owned(),
                toggled: "- [x] done".to_owned(),
            }),
            None,
            "a toggle is made on the current body, not sent as seen"
        );
        assert_eq!(
            timeline_change(&TimelineEvent::EditComment {
                id: 7,
                body: "fixed".to_owned()
            }),
            Some(PullChange::EditComment {
                id: 7,
                body: "fixed".to_owned()
            })
        );
        assert_eq!(
            timeline_change(&TimelineEvent::React {
                subject: "IC_1".to_owned(),
                content: ReactionContent::Heart,
                add: false,
            }),
            Some(PullChange::React {
                subject: "IC_1".to_owned(),
                content: ReactionContent::Heart,
                add: false,
            })
        );
    }

    #[test]
    fn the_sidebar_offers_only_what_the_viewer_may_change() {
        let mut pull = conversation().pull;
        pull.viewer.update = true;
        pull.viewer.subscribe = true;
        pull.subscription = Some(Subscription::Subscribed);
        pull.state = PullState::Open;
        let shown = metadata(&pull, None);
        assert!(shown.can_edit);
        assert_eq!(shown.subscription, Some(Subscription::Subscribed));
        assert_eq!(shown.draft, Some(pull.draft));
        assert_eq!(
            shown.author,
            pull.author.as_ref().map(|author| author.login.clone())
        );

        pull.viewer.update = false;
        pull.viewer.subscribe = false;
        pull.state = PullState::Merged;
        let shown = metadata(&pull, None);
        assert!(!shown.can_edit);
        assert_eq!(shown.subscription, None, "no notifications scope");
        assert_eq!(
            shown.draft, None,
            "a merged pull request has no draft switch"
        );
    }

    #[test]
    fn the_composer_closes_open_and_reopens_closed_pull_requests_only() {
        let mut pull = conversation().pull;
        pull.viewer.close = true;
        pull.viewer.reopen = true;

        pull.state = PullState::Open;
        let actions = state_actions(&pull);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].0.with_comment.as_ref(), "Close with comment");
        assert_eq!(actions[0].1, PullStateChange::Closed);

        pull.state = PullState::Closed;
        assert_eq!(state_actions(&pull)[0].1, PullStateChange::Open);

        pull.state = PullState::Merged;
        assert!(
            state_actions(&pull).is_empty(),
            "a merged pull request is final"
        );

        pull.state = PullState::Open;
        pull.viewer.close = false;
        assert!(state_actions(&pull).is_empty(), "no permission, no button");
    }

    #[test]
    fn a_locked_conversation_says_why() {
        let mut pull = conversation().pull;
        // Read access: `merge.viewer.merge` is write access to the repository.
        pull.merge.viewer.merge = false;
        pull.locked = None;
        assert_eq!(lock_text(&pull), None);
        pull.locked = Some(LockReason::TooHeated);
        assert_eq!(
            lock_text(&pull).as_deref(),
            Some("This conversation is locked as too heated. Only collaborators can comment.")
        );
        pull.locked = Some(LockReason::Unknown);
        assert_eq!(
            lock_text(&pull).as_deref(),
            Some("This conversation is locked. Only collaborators can comment.")
        );
    }

    #[test]
    fn a_locked_conversation_stays_open_to_people_with_write_access() {
        let mut pull = conversation().pull;
        pull.locked = Some(LockReason::Resolved);
        pull.merge.viewer.merge = false;
        assert!(lock_text(&pull).is_some(), "a reader cannot comment");
        // GitHub takes comments from collaborators with write access on a locked
        // conversation, so the person who just locked it keeps the composer.
        pull.merge.viewer.merge = true;
        assert_eq!(lock_text(&pull), None);
    }

    #[test]
    fn participants_are_listed_once_author_first() {
        let conversation = conversation();
        let people = participants(&conversation);
        let logins: Vec<&str> = people.iter().map(|actor| actor.login.as_str()).collect();
        if let Some(author) = &conversation.pull.author {
            assert_eq!(logins.first(), Some(&author.login.as_str()));
        }
        let mut unique = logins.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), logins.len(), "{logins:?}");
    }

    #[test]
    fn the_header_says_what_happens_to_the_commits() {
        let mut pull = conversation().pull;
        pull.commit_count = 1;
        pull.state = PullState::Open;
        assert_eq!(merge_words(&pull), "wants to merge 1 commit into");
        pull.commit_count = 3;
        pull.state = PullState::Merged;
        assert_eq!(merge_words(&pull), "merged 3 commits into");
    }
}
