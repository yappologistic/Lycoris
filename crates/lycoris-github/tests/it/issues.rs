//! Issues: the list and its pages, search inside one repository, the detail with every
//! timeline page (and its cached body), the writes as queued requests, and
//! the template folder through the contents API.

use http::StatusCode;
use lycoris_github::{
    ApiError, CloseReason, CreatedIssue, FromBody, IssueDetail, IssueSearch, IssueState,
    IssueStates, IssueSummary, IssueTemplates, IssueUpdate, NewIssue, ReferenceState,
    RepoPermission, RepoRef, StateChange, SubIssueProgress, TemplateContent, TimelineItem,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octo-org", "hello-world")
}

/// The JSON body of the `index`th request the replay received.
fn sent_body(replay: &lycoris_github::ReplayTransport, index: usize) -> Value {
    let requests = replay.requests();
    serde_json::from_slice(requests[index].body_bytes()).unwrap()
}

#[test]
fn the_list_reads_rows_and_follows_the_cursor() {
    let (client, replay) = client("issues_list");
    let first = run(client.issue_list(&hello(), IssueStates::Open, None)).unwrap();
    assert_eq!(first.total, 3);
    assert!(first.has_issues_enabled);
    assert_eq!(first.permission, RepoPermission::Triage);
    assert_eq!(first.issues.len(), 2, "the null node is skipped");
    let top = &first.issues[0];
    assert_eq!(top.number, 231);
    assert_eq!(top.database_id, Some(3_500_000_231));
    assert_eq!(top.state, IssueState::Open);
    assert_eq!(
        top.labels
            .iter()
            .map(|label| label.name.as_str())
            .collect::<Vec<_>>(),
        ["bug", "networking"]
    );
    assert_eq!(top.assignees.len(), 2);
    assert_eq!(top.comments, 4);
    assert_eq!(top.milestone.as_deref(), Some("0.2"));
    assert_eq!(
        top.sub_issues,
        Some(SubIssueProgress {
            completed: 2,
            total: 5
        })
    );
    assert_eq!(first.issues[1].author, None, "a deleted author is a ghost");
    assert_eq!(
        first.issues[1].sub_issues, None,
        "no sub-issues, no progress"
    );

    // Each cached row decodes to the same summary.
    assert_eq!(first.rows.len(), first.issues.len());
    for (row, issue) in first.rows.iter().zip(&first.issues) {
        assert_eq!(&IssueSummary::from_row_json(row).unwrap(), issue);
    }

    let next = first.next.as_deref().expect("a second page");
    let second = run(client.issue_list(&hello(), IssueStates::Open, Some(next))).unwrap();
    assert_eq!(second.issues[0].number, 198);
    assert_eq!(second.next, None);
    assert_finished(&replay);
}

#[test]
fn a_repository_with_issues_off_says_so_and_refuses_creation_with_410() {
    let (client, replay) = client("issues_disabled");
    let page = run(client.issue_list(&hello(), IssueStates::Open, None)).unwrap();
    assert!(!page.has_issues_enabled);
    assert_eq!(page.issues, []);

    let new = NewIssue {
        title: "Anything".to_owned(),
        body: String::new(),
        labels: Vec::new(),
        assignees: Vec::new(),
        milestone: None,
        issue_type: None,
    };
    let error = run(client.write(&new.write(&hello()))).unwrap_err();
    assert!(
        matches!(error, ApiError::Http { status, .. } if status == StatusCode::GONE),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn search_scopes_the_query_to_the_repository_and_keeps_only_issues() {
    let (client, replay) = client("issues_search");
    let search = IssueSearch {
        repo: hello(),
        query: "label:bug author:@me".to_owned(),
    };
    let page = run(client.issue_search(&search, None)).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.issues.len(), 1, "the pull request result is dropped");
    assert_eq!(page.rows.len(), 1);
    assert_eq!(
        page.issues[0].state,
        IssueState::Closed(Some(CloseReason::NotPlanned))
    );
    assert_finished(&replay);
}

#[test]
fn the_detail_reads_every_timeline_page_and_caches_them_together() {
    let (client, replay) = client("issues_detail");
    let (detail, raw) = run(client.issue_detail(&hello(), 231)).unwrap();
    assert_eq!(detail.summary.number, 231);
    assert_eq!(
        detail.summary.state,
        IssueState::Open,
        "REOPENED is no close reason"
    );
    assert!(detail.edited);
    assert_eq!(detail.labels.len(), 2);
    assert_eq!(
        detail.labels[0].description.as_deref(),
        Some("Something isn't working")
    );
    assert_eq!(detail.milestone.as_ref().map(|m| m.number), Some(2));
    assert_eq!(
        detail
            .summary
            .issue_type
            .as_ref()
            .map(|kind| kind.name.as_str()),
        Some("Bug")
    );
    assert_eq!(detail.parent.as_ref().map(|p| p.number), Some(200));
    assert_eq!(detail.linked_pulls.len(), 1);
    assert!(detail.linked_pulls[0].is_pull);
    assert_eq!(detail.linked_pulls[0].state, ReferenceState::Open);
    assert_eq!(
        detail.reactions.len(),
        2,
        "zero-count reactions are dropped"
    );
    assert!(detail.viewer.permission.can_write());
    assert_eq!(detail.locked, None);
    assert_eq!(detail.default_branch.as_deref(), Some("main"));

    // Both pages, in order; the subscription event is a type the conversation skips.
    assert_eq!(detail.timeline_total, 5);
    assert_eq!(detail.timeline.len(), 6);
    assert!(matches!(detail.timeline[1], TimelineItem::Comment(_)));
    let TimelineItem::Comment(last) = &detail.timeline[5] else {
        panic!("{:?}", detail.timeline[5]);
    };
    assert_eq!(last.body, "Fixed in #240, please verify.");
    assert_eq!(detail.summary.comments, 2);

    let cached = IssueDetail::from_body(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(cached, detail);
    assert_finished(&replay);
}

#[test]
fn a_pull_request_number_is_not_an_issue() {
    let (client, replay) = client("issues_detail_pull");
    let error = run(client.issue_detail(&hello(), 240)).unwrap_err();
    assert!(matches!(error, ApiError::NotFound), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn writes_send_exactly_the_documented_bodies() {
    let (client, replay) = client("issues_writes");
    let new = NewIssue {
        title: "Crash on start".to_owned(),
        body: "### What happened?\n\nIt crashed".to_owned(),
        labels: vec!["bug".to_owned()],
        assignees: Vec::new(),
        milestone: None,
        issue_type: None,
    };
    let answer = run(client.write(&new.write(&hello()))).unwrap();
    let created = CreatedIssue::from_response(&answer).unwrap();
    assert_eq!(created.number, 245);
    assert_eq!(
        sent_body(&replay, 0),
        json!({
            "title": "Crash on start",
            "body": "### What happened?\n\nIt crashed",
            "labels": ["bug"]
        })
    );

    let changes = [
        (
            StateChange::CloseNotPlanned,
            json!({ "state": "closed", "state_reason": "not_planned" }),
            IssueState::Closed(Some(CloseReason::NotPlanned)),
        ),
        (
            StateChange::CloseDuplicate {
                duplicate_of: 3_500_000_198,
            },
            json!({
                "state": "closed",
                "state_reason": "duplicate",
                "duplicate_issue_id": 3_500_000_198_u64
            }),
            IssueState::Closed(Some(CloseReason::Duplicate)),
        ),
        (
            StateChange::Reopen,
            json!({ "state": "open", "state_reason": "reopened" }),
            IssueState::Open,
        ),
    ];
    for (index, (change, body, state)) in changes.into_iter().enumerate() {
        let update = IssueUpdate {
            state: Some(change),
            ..IssueUpdate::default()
        };
        let answer = run(client.write(&update.write(&hello(), 231))).unwrap();
        assert_eq!(IssueUpdate::state_after(&answer).unwrap(), state);
        assert_eq!(change.result(), state);
        assert_eq!(sent_body(&replay, index + 1), body);
    }
    assert_finished(&replay);
}

#[test]
fn templates_come_from_the_contents_api_without_oversized_or_foreign_files() {
    let (client, replay) = client("issue_templates");
    let files = run(client.issue_template_files(&hello())).unwrap();
    let names: Vec<&str> = files.iter().map(|file| file.filename.as_str()).collect();
    assert_eq!(names, ["10_bug.yml", "config.yml", "feature.md"]);
    let templates = IssueTemplates::parse(files);
    assert!(!templates.blank_issues_enabled);
    assert_eq!(templates.contact_links.len(), 1);
    assert_eq!(templates.templates.len(), 2);
    assert!(matches!(
        templates.templates[0].content,
        TemplateContent::Form { .. }
    ));
    assert_eq!(templates.templates[1].labels, ["enhancement"]);
    assert_finished(&replay);
}

#[test]
fn a_repository_without_the_template_folder_has_no_templates() {
    let (client, replay) = client("issue_templates_none");
    assert_eq!(run(client.issue_template_files(&hello())).unwrap(), []);
    assert_finished(&replay);
}

/// An issue whose timeline has more pages is handed over with its first
/// page after one round trip.
#[test]
fn the_detail_shows_its_first_page_before_the_rest() {
    let (client, held) = crate::support::Held::client("issues_detail");
    let shown = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let partials = shown.clone();
    let repo = hello();
    let (answer, waves) = held.waves(
        client.issue_detail_progressive(&repo, 231, move |detail| {
            partials.lock().push(detail.timeline.len());
        }),
        |_| {},
    );
    let (detail, _) = answer.unwrap();
    assert_eq!(waves, [vec!["IssueDetail"], vec!["IssueTimeline"]]);
    let shown = shown.lock().clone();
    assert_eq!(
        shown.len(),
        1,
        "one partial value, after the first round trip"
    );
    assert!(shown[0] < detail.timeline.len(), "{shown:?}");
    assert_finished(held.replay());
}
