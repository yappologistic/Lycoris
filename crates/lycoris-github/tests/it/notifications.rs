//! Notifications: the inbox poll (conditional on both validators, paged, honouring
//! `X-Poll-Interval`), the thread writes, and a fine-grained token's refusal.

use std::time::Duration;

use chrono::{DateTime, Utc};
use http::StatusCode;
use lycoris_github::{
    ApiError, NotificationPoll, PollValidators, Reason, RepoRef, ReviewDecision, RunOutcome,
    SubjectKind, SubjectRef, SubjectState, SubjectStatus, SubjectTarget, ThreadId,
    WorkflowRunSubject, WriteRequest,
};

use crate::support::{self, assert_finished, run};

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

#[test]
fn the_poll_reads_pages_then_revalidates_with_both_validators() {
    let (client, replay) = support::client("notifications_poll");

    let NotificationPoll::Changed {
        page,
        validators,
        poll_interval,
    } = run(client.poll_notifications(&PollValidators::default())).unwrap()
    else {
        panic!("a poll without validators is always fresh");
    };
    assert_eq!(poll_interval, Some(Duration::from_secs(60)));
    assert_eq!(
        validators,
        PollValidators {
            etag: Some(
                "W/\"5c1f0e7d2a9b4c3e8f6a1b2c3d4e5f60718293a4b5c6d7e8f9012a3b4c5d6e7f\"".to_owned()
            ),
            last_modified: Some("Fri, 04 Dec 2026 15:20:36 GMT".to_owned()),
        }
    );
    let [review, mention] = page.items.as_slice() else {
        panic!("two threads on the first page, got {:?}", page.items);
    };
    assert_eq!(review.id, ThreadId::new("21000000001"));
    assert_eq!(review.repository, RepoRef::new("octo-org", "scheduler"));
    assert_eq!(review.reason, Reason::ReviewRequested);
    assert_eq!(review.subject.kind, SubjectKind::PullRequest);
    assert_eq!(review.subject.title, "Run fetches on a timer wheel");
    assert_eq!(
        review.subject.target(),
        SubjectTarget::PullRequest { number: 418 }
    );
    assert!(review.unread);
    assert_eq!(review.updated_at, at("2026-12-04T15:20:36Z"));
    assert_eq!(review.last_read_at, None);
    assert_eq!(mention.reason, Reason::Mention);
    assert_eq!(
        mention.subject.target(),
        SubjectTarget::Issue { number: 77 }
    );
    assert_eq!(mention.last_read_at, Some(at("2026-12-03T09:00:00Z")));

    let next = page.next.expect("the first page links the second");
    let second = run(client.notification_page(next)).unwrap();
    assert_eq!(second.next, None);
    let [run_thread] = second.items.as_slice() else {
        panic!("one thread on the second page, got {:?}", second.items);
    };
    assert_eq!(run_thread.reason, Reason::CiActivity);
    assert!(!run_thread.unread);
    assert_eq!(
        run_thread.subject.target(),
        SubjectTarget::WorkflowRun(WorkflowRunSubject {
            workflow: "Docs site".to_owned(),
            outcome: RunOutcome::Failed,
            branch: "main".to_owned(),
        })
    );

    // GitHub may lengthen the interval under load; the 304 carries the new one.
    let again = run(client.poll_notifications(&validators)).unwrap();
    assert_eq!(
        again,
        NotificationPoll::NotModified {
            poll_interval: Some(Duration::from_secs(120))
        }
    );

    let requests = replay.requests();
    let first = &requests[0];
    assert!(first.headers().get("if-none-match").is_none());
    assert!(first.headers().get("if-modified-since").is_none());
    let last = requests.last().unwrap();
    assert_eq!(
        last.headers()["if-modified-since"],
        "Fri, 04 Dec 2026 15:20:36 GMT"
    );
    assert_finished(&replay);
}

#[test]
fn thread_writes_send_the_documented_requests() {
    let (client, replay) = support::client("notifications_writes");
    let thread = |id: &str| ThreadId::new(id);

    run(client.write(&WriteRequest::mark_thread_read(&thread("21000000001")))).unwrap();
    // 304: already read, which is what was asked for.
    run(client.write(&WriteRequest::mark_thread_read(&thread("21000000003")))).unwrap();
    run(client.write(&WriteRequest::mark_thread_done(&thread("21000000002")))).unwrap();
    // 202: GitHub marks a large inbox in the background; the write still succeeded.
    run(client.write(&WriteRequest::mark_all_notifications_read(at(
        "2026-12-04T15:20:36Z",
    ))))
    .unwrap();
    run(client.write(&WriteRequest::set_thread_subscription(
        &thread("21000000001"),
        true,
    )))
    .unwrap();
    run(client.write(&WriteRequest::set_thread_subscription(
        &thread("21000000001"),
        false,
    )))
    .unwrap();

    let requests = replay.requests();
    assert!(
        requests[0].body_bytes().is_empty(),
        "mark read sends no body"
    );
    let body: serde_json::Value = serde_json::from_slice(requests[3].body_bytes()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "last_read_at": "2026-12-04T15:20:36Z", "read": true })
    );
    assert_finished(&replay);
}

#[test]
fn a_fine_grained_token_is_refused() {
    let (client, replay) = support::client("notifications_fine_grained");
    let error = run(client.poll_notifications(&PollValidators::default())).unwrap_err();
    assert!(
        matches!(
            &error,
            ApiError::Http { status: StatusCode::FORBIDDEN, message: Some(message) }
                if message.contains("personal access token")
        ),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn subject_states_survive_a_deleted_repository_in_the_batch() {
    let (client, replay) = support::client("notifications_subjects");
    let subject = |name: &str, number| SubjectRef {
        repository: RepoRef::new("octo-org", name),
        number,
    };
    let states = run(client.notification_subjects(&[
        subject("scheduler", 418),
        subject("scheduler", 77),
        subject("retired", 5),
    ]))
    .unwrap();
    assert_eq!(
        states,
        [
            Some(SubjectStatus {
                state: SubjectState::Merged,
                review_decision: Some(ReviewDecision::Approved),
            }),
            Some(SubjectStatus {
                state: SubjectState::Open,
                review_decision: None,
            }),
            None,
        ]
    );
    assert_finished(&replay);
}

#[test]
fn one_subject_behind_single_sign_on_does_not_hide_the_other_states() {
    let (client, replay) = support::client("notifications_subjects_sso");
    let subject = |owner: &str, name: &str, number| SubjectRef {
        repository: RepoRef::new(owner, name),
        number,
    };
    let states = run(client.notification_subjects(&[
        subject("octo-org", "scheduler", 418),
        subject("octo-org", "scheduler", 77),
        subject("acme-corp", "payments", 12),
        subject("octo-org", "widgets", 3),
    ]))
    .unwrap();
    assert_eq!(
        states,
        [
            Some(SubjectStatus {
                state: SubjectState::Open,
                review_decision: Some(ReviewDecision::Approved),
            }),
            Some(SubjectStatus {
                state: SubjectState::Open,
                review_decision: None,
            }),
            None,
            Some(SubjectStatus {
                state: SubjectState::Merged,
                review_decision: None,
            }),
        ]
    );
    // The batch, its two halves, then the refused half's two subjects alone.
    assert_eq!(replay.requests().len(), 5);
    assert_finished(&replay);
}
