//! Issue extras over replayed fixtures: issue types and pinned issues in the list's one
//! query; sub-issues, dependencies, issue fields and linked branches in the
//! detail's one query; every issue event the conversation draws;
//! a comment's edit history; lock and unlock; and the
//! `createLinkedBranch` mutation.
//!
//! Older servers: a GitHub Enterprise Server whose schema refuses a full issue
//! document is asked again with the basic one, once, and the refusal is remembered
//! (`issues_ghes_*.json`, whose `source` documents the refusal's shape).

use std::sync::Arc;

use http::StatusCode;
use lycoris_github::{
    ApiError, Client, CommentEdits, DocumentKind, EventKind, FilteredQueries, FromBody, Host,
    IssueDetail, IssueFieldValue, IssueSearch, IssueStates, IssueSummary, IssueTypeColor,
    LinkedBranch, LockReason, NewLinkedBranch, ReferenceState, ReplayTransport, RepoRef, Secret,
    SubIssueProgress, TimelineItem, WriteRequest,
};
use serde_json::{Value, json};

use crate::support::{TOKEN, assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octo-org", "hello-world")
}

fn sent_body(replay: &ReplayTransport, index: usize) -> Option<Value> {
    let requests = replay.requests();
    let bytes = requests[index].body_bytes();
    (!bytes.is_empty()).then(|| serde_json::from_slice(bytes).unwrap())
}

#[test]
fn the_list_reads_types_and_pinned_issues_in_one_request() {
    let (client, replay) = client("issues_list_pinned");
    let (page, pinned) = run(client.issue_list_with_pinned(&hello(), IssueStates::Open)).unwrap();
    assert_eq!(replay.requests().len(), 1, "pinned issues cost no request");
    let kind = page.issues[0].issue_type.as_ref().unwrap();
    assert_eq!(
        (kind.name.as_str(), kind.color),
        ("Bug", IssueTypeColor::Red)
    );
    assert_eq!(page.issues[1].issue_type, None);
    assert_eq!(
        pinned
            .issues
            .iter()
            .map(|issue| issue.number)
            .collect::<Vec<_>>(),
        [100, 101]
    );
    assert_eq!(
        pinned.issues[1].issue_type.as_ref().map(|kind| kind.color),
        Some(IssueTypeColor::Other),
        "a colour added later still decodes"
    );
    // Cached rows keep the type.
    for (row, issue) in pinned.rows.iter().zip(&pinned.issues) {
        assert_eq!(&IssueSummary::from_row_json(row).unwrap(), issue);
    }
    assert_finished(&replay);
}

/// The words an event's kind carries, for comparing a whole timeline at once.
fn kind_name(item: &TimelineItem) -> String {
    let TimelineItem::Event(event) = item else {
        return format!("{item:?}");
    };
    let reference = |reference: &Option<lycoris_github::Reference>| {
        reference.as_ref().map_or("none".to_owned(), |reference| {
            format!("#{}", reference.number)
        })
    };
    match &event.kind {
        EventKind::Transferred(from) => format!("transferred {}", from.as_deref().unwrap_or("?")),
        EventKind::MarkedAsDuplicate(of) => format!("duplicate {}", reference(of)),
        EventKind::Pinned => "pinned".to_owned(),
        EventKind::Unpinned => "unpinned".to_owned(),
        EventKind::Connected { subject, .. } => format!("connected #{}", subject.number),
        EventKind::Disconnected { subject, .. } => format!("disconnected #{}", subject.number),
        EventKind::IssueTypeAdded(name) => format!("type+ {}", name.as_deref().unwrap_or("?")),
        EventKind::IssueTypeChanged { from, to } => format!(
            "type {}>{}",
            from.as_deref().unwrap_or("?"),
            to.as_deref().unwrap_or("?")
        ),
        EventKind::IssueTypeRemoved(name) => format!("type- {}", name.as_deref().unwrap_or("?")),
        EventKind::SubIssueAdded(issue) => format!("sub+ {}", reference(issue)),
        EventKind::SubIssueRemoved(issue) => format!("sub- {}", reference(issue)),
        EventKind::ParentIssueAdded(issue) => format!("parent+ {}", reference(issue)),
        EventKind::ParentIssueRemoved(issue) => format!("parent- {}", reference(issue)),
        EventKind::BlockedByAdded(issue) => format!("blocked+ {}", reference(issue)),
        EventKind::BlockedByRemoved(issue) => format!("blocked- {}", reference(issue)),
        EventKind::BlockingAdded(issue) => format!("blocking+ {}", reference(issue)),
        EventKind::BlockingRemoved(issue) => format!("blocking- {}", reference(issue)),
        EventKind::ReferencedByCommit { oid, .. } => format!("commit {}", &oid[..7]),
        other => format!("{other:?}"),
    }
}

#[test]
fn the_detail_reads_every_extra_and_every_issue_event_in_one_request() {
    let (client, replay) = client("issues_extras");
    let (detail, raw) = run(client.issue_detail(&hello(), 231)).unwrap();
    assert_eq!(replay.requests().len(), 1);

    let kind = detail.summary.issue_type.as_ref().unwrap();
    assert_eq!(kind.name, "Bug");
    assert_eq!(
        detail.default_branch_oid.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );

    // Sub-issues: the null node is skipped, the total stays GitHub's.
    assert_eq!(detail.sub_issues.total, 3);
    let subs: Vec<_> = detail
        .sub_issues
        .issues
        .iter()
        .map(|sub| (sub.issue.number, sub.issue.state, sub.sub_issues))
        .collect();
    assert_eq!(
        subs,
        [
            (
                233,
                ReferenceState::ClosedIssue(Some(lycoris_github::CloseReason::Completed)),
                None
            ),
            (
                235,
                ReferenceState::Open,
                Some(SubIssueProgress {
                    completed: 1,
                    total: 4
                })
            ),
        ]
    );
    assert_eq!(detail.blocked_by.total, 1);
    assert_eq!(
        detail.blocked_by.issues[0].issue.repository,
        "octo-org/clock"
    );
    assert!(detail.blocking.is_empty());

    let field = |name: &str, value: &str| IssueFieldValue {
        name: name.to_owned(),
        value: value.to_owned(),
    };
    assert_eq!(
        detail.fields,
        [
            field("Priority", "P1"),
            field("Estimate", "3"),
            field("Due", "2026-12-31"),
            field("Notes", "Only on laptops"),
            field("Platforms", "Linux, BSD"),
        ],
        "blank values and values without a field are left out"
    );
    assert_eq!(
        detail.linked_branches,
        [LinkedBranch {
            name: "231-fetch-scheduler-stalls".to_owned(),
            repository: "octo-org/hello-world".to_owned(),
        }]
    );

    let kinds: Vec<String> = detail.timeline.iter().map(kind_name).collect();
    assert_eq!(
        kinds,
        [
            "transferred octo-org/old-home",
            "duplicate #198",
            "pinned",
            "unpinned",
            "connected #240",
            "disconnected #240",
            "type+ Task",
            "type Task>Bug",
            "type- Bug",
            "sub+ #233",
            "sub- #234",
            "parent+ #200",
            "parent- #150",
            "blocked+ #210",
            "blocked- #211",
            "blocking+ #250",
            "blocking- none",
            // The issue queries alias the commit as the decoder reads it.
            "commit a1b2c3d",
        ]
    );

    let cached = IssueDetail::from_body(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(cached, detail);
    assert_finished(&replay);
}

#[test]
fn a_detail_cached_before_the_extras_still_reads() {
    let (client, _replay) = client("issues_extras");
    let (_, mut raw) = run(client.issue_detail(&hello(), 231)).unwrap();
    let issue = raw.pointer_mut("/repository/issue").unwrap();
    for key in [
        "subIssues",
        "blockedBy",
        "blocking",
        "issueFieldValues",
        "linkedBranches",
    ] {
        issue.as_object_mut().unwrap().remove(key);
    }
    raw["repository"]["defaultBranchRef"] = json!({ "name": "main" });
    let old = IssueDetail::from_body(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert!(old.sub_issues.is_empty() && old.fields.is_empty() && old.linked_branches.is_empty());
    assert_eq!(old.default_branch_oid, None);
}

#[test]
fn an_edit_history_lists_versions_newest_first_without_deleted_text() {
    let (client, replay) = client("comment_edits_history");
    let history: CommentEdits = run(client.comment_edits("IC_kwDO1")).unwrap();
    assert_eq!(
        sent_body(&replay, 0).unwrap()["variables"],
        json!({ "id": "IC_kwDO1" })
    );
    let texts: Vec<Option<&str>> = history
        .edits
        .iter()
        .map(|edit| edit.text.as_deref())
        .collect();
    assert_eq!(
        texts,
        [
            Some("I can reproduce this on Linux 7.3."),
            None,
            Some("I can reproduce this."),
        ]
    );
    assert_eq!(history.edits[0].editor, None, "a deleted editor is a ghost");
    assert!(history.edits[1].editor.as_ref().unwrap().is_bot);
    assert!(history.ends_with_creation());
    assert_finished(&replay);
}

#[test]
fn lock_and_unlock_send_the_documented_requests_and_a_refusal_is_an_error() {
    let (client, replay) = client("lock_round_trip");
    run(client.write(&WriteRequest::lock_conversation(
        &hello(),
        231,
        Some(LockReason::TooHeated),
    )))
    .unwrap();
    assert_eq!(
        sent_body(&replay, 0),
        Some(json!({ "lock_reason": "too heated" }))
    );
    run(client.write(&WriteRequest::unlock_conversation(&hello(), 231))).unwrap();
    assert_eq!(sent_body(&replay, 1), None);
    let refused =
        run(client.write(&WriteRequest::lock_conversation(&hello(), 231, None))).unwrap_err();
    assert!(
        matches!(refused, ApiError::Http { status, .. } if status == StatusCode::FORBIDDEN),
        "{refused:?}"
    );
    assert_eq!(sent_body(&replay, 2), None, "no reason, no body");
    let methods: Vec<String> = replay
        .requests()
        .iter()
        .map(|request| request.method().to_string())
        .collect();
    assert_eq!(methods, ["PUT", "DELETE", "PUT"]);
    assert_finished(&replay);
}

#[test]
fn a_linked_branch_is_created_with_exactly_the_documented_variables() {
    let (client, replay) = client("issues_linked_branch");
    let new = NewLinkedBranch {
        issue_id: "I_kwDOExtras231".to_owned(),
        oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        name: "231-fetch-scheduler-stalls".to_owned(),
    };
    let answer = run(client.write(&new.write())).unwrap();
    let sent = sent_body(&replay, 0).unwrap();
    assert_eq!(sent["operationName"], json!("CreateLinkedBranch"));
    assert_eq!(
        sent["variables"],
        json!({
            "issueId": "I_kwDOExtras231",
            "oid": "0123456789abcdef0123456789abcdef01234567",
            "name": "231-fetch-scheduler-stalls"
        })
    );
    assert_eq!(
        LinkedBranch::from_created(&answer).unwrap(),
        LinkedBranch {
            name: "231-fetch-scheduler-stalls".to_owned(),
            repository: "octo-org/hello-world".to_owned(),
        }
    );
    assert_finished(&replay);
}

/// The response keys every `... on <type_name>` selects in `selections`, fragments' and
/// nested fields' selections included.
fn keys_selected_on(
    selections: &[apollo_compiler::ast::Selection],
    type_name: &str,
    keys: &mut Vec<String>,
) {
    use apollo_compiler::ast::Selection;
    for selection in selections {
        match selection {
            Selection::Field(field) => keys_selected_on(&field.selection_set, type_name, keys),
            Selection::FragmentSpread(_) => {}
            Selection::InlineFragment(fragment) => {
                if fragment
                    .type_condition
                    .as_ref()
                    .is_some_and(|condition| condition.as_str() == type_name)
                {
                    keys.extend(fragment.selection_set.iter().filter_map(|selection| {
                        let Selection::Field(field) = selection else {
                            return None;
                        };
                        Some(field.alias.as_ref().unwrap_or(&field.name).to_string())
                    }));
                }
                keys_selected_on(&fragment.selection_set, type_name, keys);
            }
        }
    }
}

/// A commit that references an issue or a pull request decodes from the response key
/// `referencedCommit` (`timeline.rs`), and a missing key decodes as "no commit" without an
/// error. So a document that selects the commit under another key drops every commit
/// reference silently (the two issue documents did, until they were aliased). Every document that
/// selects `ReferencedEvent` must use the decoder's key.
#[test]
fn every_timeline_document_selects_a_referenced_commit_under_the_key_the_decoder_reads() {
    use apollo_compiler::ast::{Definition, Document};

    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/graphql");
    let mut checked = Vec::new();
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".graphql") || name == "schema.docs.graphql" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        if !text.contains("ReferencedEvent") {
            continue;
        }
        let Ok(document) = Document::parse(text, &name) else {
            panic!("{name} parses");
        };
        let mut keys = Vec::new();
        for definition in &document.definitions {
            match definition {
                Definition::OperationDefinition(operation) => {
                    keys_selected_on(&operation.selection_set, "ReferencedEvent", &mut keys);
                }
                Definition::FragmentDefinition(fragment) => {
                    keys_selected_on(&fragment.selection_set, "ReferencedEvent", &mut keys);
                }
                _ => {}
            }
        }
        if keys.is_empty() {
            // Only `CrossReferencedEvent`, or the type named in a comment.
            continue;
        }
        assert!(
            keys.iter().any(|key| key == "referencedCommit"),
            "{name} selects ReferencedEvent's commit as {keys:?}, which the decoder does not read"
        );
        assert!(
            !keys.iter().any(|key| key == "commit"),
            "{name} selects a bare `commit` on ReferencedEvent: {keys:?}"
        );
        checked.push(name);
    }
    checked.sort();
    assert_eq!(
        checked,
        [
            "issue_detail.graphql",
            "issue_detail_basic.graphql",
            "issue_timeline.graphql",
            "issue_timeline_basic.graphql",
            "pull_timeline.graphql"
        ],
        "the documents that read commit references"
    );
}

// ---------------------------------------------------------------------------------------
// Older servers: the basic documents

/// The Enterprise Server of the `issues_ghes_*` fixtures.
pub(crate) const SERVER: &str = "ghe.example.com";

/// A client for [`SERVER`] over `replay`, with a record of its own of what the server lacks.
pub(crate) fn enterprise_over(replay: &Arc<ReplayTransport>) -> Client {
    let host = Host::from_address(SERVER).unwrap();
    Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone())
}

/// A client for [`SERVER`] over the named fixture.
pub(crate) fn enterprise(fixture: &str) -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::fixture(fixture).expect("fixture loads"));
    (enterprise_over(&replay), replay)
}

/// The GraphQL operation names the replay received, in order.
pub(crate) fn operations(replay: &ReplayTransport) -> Vec<String> {
    replay
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter_map(|body| body["operationName"].as_str().map(str::to_owned))
        .collect()
}

/// The text of `src/graphql/<name>.graphql`.
pub(crate) fn document(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/graphql")
        .join(format!("{name}.graphql"));
    std::fs::read_to_string(path).unwrap()
}

/// The document text of the `index`th request.
pub(crate) fn sent_document(replay: &ReplayTransport, index: usize) -> String {
    sent_body(replay, index).unwrap()["query"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// An Enterprise Server 3.20 has no issue field values, so it refuses the full detail. The
/// read is answered from the basic document after that one refusal; later reads, by any
/// client sharing the record, ask for the basic document alone; and the list, which that
/// server has every field of, is still read in full.
#[test]
fn a_server_without_the_new_fields_gets_the_basic_document_after_one_refusal() {
    let (client, replay) = enterprise("issues_ghes_detail");
    let schemas = client.schemas().clone();
    assert!(!schemas.reads_basic(SERVER, DocumentKind::IssueDetail));

    let (detail, raw) = run(client.issue_detail(&hello(), 231)).unwrap();
    assert_eq!(
        operations(&replay),
        ["IssueDetail", "IssueDetailBasic", "IssueTimelineBasic"],
        "one refusal, then the basic documents for the issue and its later page"
    );
    assert_eq!(sent_document(&replay, 0), document("issue_detail"));
    let basic = sent_document(&replay, 1);
    assert_eq!(basic, document("issue_detail_basic"));
    let selected: Vec<&str> = basic
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    for extra in [
        "issueFieldValues",
        "blockedBy",
        "blocking",
        "subIssues(",
        "linkedBranches",
        "ISSUE_TYPE_ADDED_EVENT",
    ] {
        assert!(
            !selected.iter().any(|line| line.contains(extra)),
            "the basic detail selects `{extra}`"
        );
    }
    assert_eq!(
        sent_document(&replay, 2),
        document("issue_timeline_basic"),
        "the later page is read with the documents that answered the first"
    );

    // Everything from before the extras is there.
    assert_eq!(detail.summary.number, 231);
    assert_eq!(detail.timeline.len(), 6, "both timeline pages");
    assert_eq!(detail.linked_pulls.len(), 1);
    assert_eq!(
        detail.parent.as_ref().map(|parent| parent.number),
        Some(200)
    );
    assert_eq!(
        detail.summary.sub_issues,
        Some(SubIssueProgress {
            completed: 2,
            total: 5
        })
    );
    assert_eq!(
        detail
            .summary
            .issue_type
            .as_ref()
            .map(|kind| kind.name.as_str()),
        Some("Bug")
    );
    assert_eq!(detail.default_branch.as_deref(), Some("main"));
    assert!(
        detail.viewer.can_assign,
        "whoever may label may assign: the two need the same role"
    );
    // The extras are absent, not an error.
    assert!(detail.sub_issues.is_empty());
    assert!(detail.blocked_by.is_empty());
    assert!(detail.blocking.is_empty());
    assert_eq!(detail.fields, []);
    assert_eq!(detail.linked_branches, []);
    assert_eq!(
        detail.default_branch_oid, None,
        "no head commit, so the branch for an issue is made locally"
    );
    // The body cached from the basic answer restores the same issue.
    let cached = IssueDetail::from_body(&serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(cached, detail);

    // The refusal is remembered for the server's details, not for its rows.
    assert!(schemas.reads_basic(SERVER, DocumentKind::IssueDetail));
    assert!(!schemas.reads_basic(SERVER, DocumentKind::IssueRows));
    assert!(!schemas.reads_basic("github.com", DocumentKind::IssueDetail));

    // Another client of the same server that shares the record (another account, a renewed
    // token) is not refused again.
    let second = enterprise_over(&replay).with_schemas(schemas);
    let (again, _) = run(second.issue_detail(&hello(), 231)).unwrap();
    assert_eq!(again, detail);
    assert_eq!(
        operations(&replay)[3..],
        ["IssueDetailBasic", "IssueTimelineBasic"],
        "the full detail is not asked for again"
    );

    // The list still gets the full document, with the pinned issues.
    let (page, pinned) = run(second.issue_list_with_pinned(&hello(), IssueStates::Open)).unwrap();
    assert_eq!(operations(&replay)[5..], ["IssueList"]);
    assert_eq!(pinned.issues.len(), 2);
    assert!(page.issues[0].issue_type.is_some());
    assert_finished(&replay);
}

/// A server that refuses the full list is asked for the basic one once; the later page, the
/// search and the filtered list, which share the row fields, then ask for their basic
/// documents without being refused first.
#[test]
fn a_refused_list_moves_every_row_document_to_basic() {
    let (client, replay) = enterprise("issues_ghes_list");

    let first = run(client.issue_list_with_pinned(&hello(), IssueStates::Open)).unwrap();
    assert_eq!(operations(&replay), ["IssueList", "IssueListBasic"]);
    assert_eq!(sent_document(&replay, 1), document("issue_list_basic"));
    let (page, pinned) = first;
    assert_eq!(page.total, 3);
    assert_eq!(page.issues.len(), 2);
    assert_eq!(page.issues[0].number, 231);
    assert_eq!(
        page.issues[0].issue_type, None,
        "no type without the extras"
    );
    assert_eq!(pinned.issues, [], "and no pinned issues");
    assert!(
        client
            .schemas()
            .reads_basic(SERVER, DocumentKind::IssueRows)
    );
    assert!(
        !client
            .schemas()
            .reads_basic(SERVER, DocumentKind::IssueDetail)
    );

    let next = page.next.as_deref();
    let second = run(client.issue_list(&hello(), IssueStates::Open, next)).unwrap();
    assert_eq!(second.issues.len(), 1);
    let search = IssueSearch {
        repo: hello(),
        query: "label:bug author:@me".to_owned(),
    };
    let found = run(client.issue_search(&search, None)).unwrap();
    assert_eq!(found.issues.len(), 1);
    let filter = |state: &str| format!("repo:octo-org/hello-world is:issue {state} label:bug");
    let queries = FilteredQueries {
        rows: format!("{} sort:created-asc", filter("is:closed")),
        open: filter("is:open"),
        closed: filter("is:closed"),
    };
    let (filtered, counts) = run(client.filtered_issues(&queries)).unwrap();
    assert_eq!(filtered.issues.len(), 1);
    assert_eq!((counts.open, counts.closed), (7, 2));

    assert_eq!(
        operations(&replay)[2..],
        ["IssueListBasic", "IssueSearchBasic", "FilteredIssuesBasic"],
        "one refusal for all the row documents"
    );
    assert_eq!(sent_document(&replay, 3), document("issue_search_basic"));
    assert_eq!(sent_document(&replay, 4), document("filtered_issues_basic"));
    assert_finished(&replay);
}

/// Whether an error is the one a failure maps to.
type Check = fn(&ApiError) -> bool;

/// Only the schema's refusal falls back. A rejected token, a forbidden repository, the rate
/// limit, a missing repository, a failed query, a gateway error and a failed connection each
/// stay that error: no second request, and nothing remembered about the server.
#[test]
fn an_auth_or_network_error_does_not_fall_back_to_the_basic_document() {
    let (client, replay) = enterprise("issues_ghes_not_schema");
    let list = |client: &Client| run(client.issue_list(&hello(), IssueStates::Open, None));
    let expected: [(&str, Check); 6] = [
        ("a rejected token", |error| {
            matches!(error, ApiError::Unauthorized)
        }),
        (
            "a forbidden repository",
            |error| matches!(error, ApiError::Http { status, .. } if *status == StatusCode::FORBIDDEN),
        ),
        ("the rate limit", |error| {
            matches!(error, ApiError::RateLimited { .. })
        }),
        ("a missing repository", |error| {
            matches!(error, ApiError::NotFound)
        }),
        ("a failed query", |error| {
            matches!(error, ApiError::GraphQl { .. })
        }),
        (
            "a gateway error",
            |error| matches!(error, ApiError::Http { status, .. } if *status == StatusCode::BAD_GATEWAY),
        ),
    ];
    for (index, (what, is_expected)) in expected.into_iter().enumerate() {
        let error = list(&client).expect_err(what);
        assert!(is_expected(&error), "{what}: {error:?}");
        assert_eq!(
            operations(&replay).len(),
            index + 1,
            "{what} is not followed by a second request"
        );
        assert!(
            !client
                .schemas()
                .reads_basic(SERVER, DocumentKind::IssueRows),
            "{what} says nothing about the schema"
        );
    }

    // No connection: the transport fails before any answer.
    let offline = Arc::new(ReplayTransport::from_json(r#"{"exchanges": []}"#).unwrap());
    offline.allow_unmatched("empty replay simulates an unreachable network");
    let unreachable = enterprise_over(&offline);
    let error = list(&unreachable).expect_err("no connection");
    assert!(matches!(error, ApiError::Transport(_)), "{error:?}");
    assert_eq!(offline.requests().len(), 1, "one attempt, no fallback");
    assert!(
        !unreachable
            .schemas()
            .reads_basic(SERVER, DocumentKind::IssueRows)
    );

    // The same server refusing for its schema does fall back.
    let page = list(&client).unwrap();
    assert_eq!(page.issues.len(), 2);
    assert_eq!(operations(&replay)[6..], ["IssueList", "IssueListBasic"]);
    assert!(
        client
            .schemas()
            .reads_basic(SERVER, DocumentKind::IssueRows)
    );
    assert_finished(&replay);
}

/// A server can lack a timeline item and nothing else: the refusal then names the `itemTypes`
/// literal (`argumentLiteralsIncompatible`) before any unknown type. That is a schema refusal
/// like the others, wherever in the list the telling error stands.
#[test]
fn a_refusal_for_an_enum_value_the_server_lacks_falls_back_too() {
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/issues_ghes_detail.json")).unwrap();
    let mut answer = fixture["exchanges"][1].clone();
    answer["response"]["body"]["data"]["repository"]["issue"]["timelineItems"]["pageInfo"] =
        json!({ "endCursor": null, "hasNextPage": false });
    let item_types = json!(["query IssueDetail", "repository", "issue", "timelineItems"]);
    let refusal = json!({
        "request": {
            "method": "POST",
            "url": "https://ghe.example.com/api/graphql",
            "body": { "operationName": "IssueDetail" }
        },
        "response": { "status": 200, "body": { "errors": [
            {
                // Not a schema code: the variable is unused only because of what follows.
                "path": ["query IssueDetail"],
                "extensions": { "code": "variableNotUsed", "variableName": "number" },
                "locations": [{ "line": 7, "column": 1 }],
                "message": "Variable $number is declared by IssueDetail but not used"
            },
            {
                "path": [item_types[0], item_types[1], item_types[2], item_types[3], "itemTypes"],
                "extensions": {
                    "code": "argumentLiteralsIncompatible",
                    "typeName": "Field",
                    "argumentName": "itemTypes"
                },
                "locations": [{ "line": 62, "column": 7 }],
                "message": "Argument 'itemTypes' on Field 'timelineItems' has an invalid value ([ISSUE_COMMENT, ISSUE_TYPE_ADDED_EVENT]). Expected type '[IssueTimelineItemsItemType!]'."
            }
        ] } }
    });
    let scenario = json!({ "exchanges": [refusal, answer] });
    let replay = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
    let client = enterprise_over(&replay);

    let (detail, _) = run(client.issue_detail(&hello(), 231)).unwrap();
    assert_eq!(detail.summary.number, 231);
    assert_eq!(operations(&replay), ["IssueDetail", "IssueDetailBasic"]);
    assert!(
        client
            .schemas()
            .reads_basic(SERVER, DocumentKind::IssueDetail)
    );
    assert_finished(&replay);
}

/// The basic documents are for Enterprise Server 3.17 and later. Checked against the schema
/// GitHub published for 3.17 (`tests/fixtures/issues_ghes_3_17_schema.graphql`, verbatim
/// from `src/graphql/data/ghes-3.17/schema.docs-enterprise.graphql` at commit `3b0973dc` of
/// github.com/github/docs, the last before that release was retired; read 2026-12-13): every
/// basic document and every full issue row document validates, and the full issue detail and
/// timeline, pull request rows and detail and review threads do not, which is why the fallback exists.
/// A field that server lacks, added to a basic document, fails here.
#[test]
fn the_basic_documents_validate_against_the_oldest_server_they_are_for() {
    use apollo_compiler::{ExecutableDocument, Schema};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/issues_ghes_3_17_schema.graphql");
    let schema = Schema::parse_and_validate(std::fs::read_to_string(path).unwrap(), "ghes-3.17")
        .map_err(|invalid| invalid.errors.to_string())
        .expect("the published schema validates");
    let refusal = |name: &str| {
        ExecutableDocument::parse_and_validate(&schema, document(name), name)
            .err()
            .map(|invalid| invalid.errors.to_string())
    };
    for accepted in [
        "issue_list_basic",
        "issue_search_basic",
        "filtered_issues_basic",
        "issue_detail_basic",
        "issue_timeline_basic",
        "issue_list",
        "issue_search",
        "filtered_issues",
        "pull_detail_basic",
        "review_threads_basic",
        "pull_timeline",
        "pull_list_basic",
        "search_pulls_basic",
        "filtered_pulls_basic",
    ] {
        assert_eq!(refusal(accepted), None, "{accepted} on 3.17");
    }
    for (refused, missing) in [
        ("pull_detail", "viewerCanAssign"),
        ("pull_detail", "stackEntry"),
        ("pull_list", "stackEntry"),
        ("search_pulls", "stackEntry"),
        ("filtered_pulls", "stackEntry"),
        ("review_threads", "viewerCanUnminimize"),
    ] {
        let errors = refusal(refused).unwrap_or_else(|| panic!("3.17 refuses {refused}"));
        assert!(errors.contains(missing), "`{missing}` in: {errors}");
    }
    let detail = refusal("issue_detail").expect("3.17 refuses the full detail");
    for missing in ["blockedBy", "issueFieldValues", "ISSUE_TYPE_ADDED_EVENT"] {
        assert!(detail.contains(missing), "`{missing}` in: {detail}");
    }
    // `Issue.viewerCanAssign` exists only from 3.23 on. Selected by the full detail, it would
    // be the one field that keeps the extras from a 3.22, which has all the others.
    for name in ["issue_detail", "issue_detail_basic"] {
        let text = document(name);
        let selects = text
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("viewerCanAssign"));
        assert!(!selects, "{name} selects `viewerCanAssign`");
    }
    let timeline = refusal("issue_timeline").expect("3.17 refuses the full timeline");
    assert!(timeline.contains("ISSUE_TYPE_ADDED_EVENT"), "{timeline}");
}

/// Pinned issues are asked for with the first page only: the first page's variables
/// say `pinned`, a later page's say not, and the document reads the field on that word.
#[test]
fn pinned_issues_are_asked_for_with_the_first_page_only() {
    let (client, replay) = client("issues_list");
    let first = run(client.issue_list(&hello(), IssueStates::Open, None)).unwrap();
    let next = first.next.as_deref().expect("a second page");
    run(client.issue_list(&hello(), IssueStates::Open, Some(next))).unwrap();
    let pinned = |index: usize| sent_body(&replay, index).unwrap()["variables"]["pinned"].clone();
    assert_eq!(pinned(0), json!(true), "the first page reads them");
    assert_eq!(pinned(1), json!(false), "a later page does not");
    assert!(
        document("issue_list").contains("pinnedIssues(first: 3) @include(if: $pinned)"),
        "the document leaves the field out on that variable"
    );
    assert_finished(&replay);
}
