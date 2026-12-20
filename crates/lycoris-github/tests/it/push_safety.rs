//! Forks, branch rules and push-protection bypasses over recorded responses: the exact
//! request bodies of the writes, what the reads decode, and how refusals come back.

use http::Method;
use lycoris_github::{
    ApiError, BranchRule, BranchRules, BypassReason, BypassReceipt, Fetched, FromBody, NewFork,
    PatternOperator, PushProtectionBypass, Repo, RepoRef, Request, SyncFork, SyncKind, SyncOutcome,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

fn fresh<T>(fetched: Fetched<T>) -> (T, Option<String>) {
    match fetched {
        Fetched::Fresh { value, etag, .. } => (value, etag),
        Fetched::NotModified => panic!("expected a fresh response"),
    }
}

/// The JSON body `request` carried; `Null` when it had none.
fn sent_body(request: &Request) -> Value {
    if request.body_bytes().is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(request.body_bytes()).unwrap()
    }
}

/// A fork is one POST without a body; its answer describes the fork, which is
/// reachable a little later.
#[test]
fn forking_answers_the_fork_which_is_reachable_after_a_while() {
    let (api, replay) = client("forks_create");

    let body = run(api.write(&NewFork::default().request(&hello()))).unwrap();
    let fork = Repo::from_body(&body).unwrap();
    assert_eq!(fork.full_name, RepoRef::new("octofork", "Hello-World"));
    assert!(fork.fork);
    assert_eq!(fork.parent, Some(hello()));
    assert_eq!(
        fork.clone_url,
        "https://github.com/octofork/Hello-World.git"
    );

    // Not created yet, then there.
    let early = run(api.repo("octofork", "Hello-World", None));
    assert!(matches!(early, Err(ApiError::NotFound)), "{early:?}");
    let (ready, _) = fresh(run(api.repo("octofork", "Hello-World", None)).unwrap());
    assert_eq!(ready.full_name, fork.full_name);
    assert!(
        ready
            .permissions
            .is_some_and(|permissions| permissions.push)
    );

    let into_org = NewFork {
        organization: Some("octo-org".to_owned()),
        name: Some("hello-fork".to_owned()),
    };
    let body = run(api.write(&into_org.request(&hello()))).unwrap();
    assert_eq!(
        Repo::from_body(&body).unwrap().full_name,
        RepoRef::new("octo-org", "hello-fork")
    );

    let refused =
        run(api.write(&NewFork::default().request(&RepoRef::new("octocat", "Spoon-Knife"))));
    assert!(
        matches!(&refused, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{refused:?}"
    );

    let requests = replay.requests();
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(
        sent_body(&requests[0]),
        Value::Null,
        "a plain fork sends no body"
    );
    assert_eq!(
        sent_body(&requests[3]),
        json!({ "organization": "octo-org", "name": "hello-fork" })
    );
    assert_finished(&replay);
}

/// Syncing names the branch and nothing else; a conflict is a 409.
#[test]
fn syncing_a_fork_says_how_the_branch_moved_or_that_it_conflicts() {
    let (api, replay) = client("forks_sync");
    let fork = RepoRef::new("octofork", "Hello-World");
    let sync = SyncFork {
        branch: "main".to_owned(),
    };

    let moved = SyncOutcome::from_body(&run(api.write(&sync.request(&fork))).unwrap()).unwrap();
    assert_eq!(moved.kind, SyncKind::FastForward);
    assert_eq!(moved.base_branch.as_deref(), Some("octocat:main"));
    assert_eq!(
        moved.message,
        "Successfully fetched and fast-forwarded from upstream octocat:main"
    );
    let same = SyncOutcome::from_body(&run(api.write(&sync.request(&fork))).unwrap()).unwrap();
    assert_eq!(same.kind, SyncKind::UpToDate);
    let conflict = run(api.write(&sync.request(&fork)));
    assert!(
        matches!(&conflict, Err(ApiError::Http { status, .. }) if status.as_u16() == 409),
        "{conflict:?}"
    );

    for request in replay.requests() {
        assert_eq!(request.method(), Method::POST);
        assert_eq!(sent_body(&request), json!({ "branch": "main" }));
    }
    assert_finished(&replay);
}

/// The rules of a branch, revalidated for free, with names percent-encoded; a
/// repository whose rules cannot be read says so with an error the caller hides.
#[test]
fn branch_rules_say_what_blocks_a_push_and_which_names_are_refused() {
    let (api, replay) = client("branch_rules_main");

    let (main, etag) = fresh(run(api.branch_rules(&hello(), "main", None)).unwrap());
    assert_eq!(
        main.rules,
        [
            BranchRule::Other("deletion".to_owned()),
            BranchRule::NonFastForward,
            BranchRule::PullRequest,
            BranchRule::Other("required_status_checks".to_owned()),
        ]
    );
    assert!(main.blocks_direct_push());
    assert!(main.blocks_force_push());
    assert_eq!(etag.as_deref(), Some("W/\"rules-main-1\""));
    let again = run(api.branch_rules(&hello(), "main", etag.as_deref())).unwrap();
    assert_eq!(again, Fetched::NotModified);

    let (topic, _) = fresh(run(api.branch_rules(&hello(), "feature/login", None)).unwrap());
    assert!(!topic.blocks_direct_push());
    let operators: Vec<PatternOperator> = topic
        .name_patterns()
        .map(|pattern| pattern.operator)
        .collect();
    assert_eq!(
        operators,
        [
            PatternOperator::StartsWith,
            PatternOperator::Contains,
            PatternOperator::Regex
        ]
    );
    assert_eq!(topic.refuses_name("feature/login"), None);
    assert_eq!(
        topic
            .refuses_name("login")
            .map(lycoris_github::NamePattern::describe),
        Some("must start with feature/".to_owned())
    );
    assert_eq!(
        topic
            .refuses_name("feature/wip-login")
            .map(lycoris_github::NamePattern::describe),
        Some("must not contain wip".to_owned())
    );

    let (none, _) = fresh(run(api.branch_rules(&hello(), "scratch", None)).unwrap());
    assert_eq!(none, BranchRules::default());
    assert!(!none.blocks_direct_push());

    let hidden = run(api.branch_rules(&RepoRef::new("octocat", "Private"), "main", None));
    assert!(matches!(hidden, Err(ApiError::NotFound)), "{hidden:?}");
    let locked = run(api.branch_rules(&RepoRef::new("octocat", "Locked"), "main", None));
    assert!(
        matches!(&locked, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{locked:?}"
    );
    assert_finished(&replay);
}

/// A bypass sends exactly `reason` and `placeholder_id`.
#[test]
fn a_push_protection_bypass_sends_its_reason_and_placeholder() {
    let (api, replay) = client("push_protection_bypass");
    let later = PushProtectionBypass {
        reason: BypassReason::WillFixLater,
        placeholder_id: "2k4dM4tseyC5lPIsjl5emX9sPNk".to_owned(),
    };
    let receipt = BypassReceipt::from_body(&run(api.write(&later.request(&hello()))).unwrap());
    let receipt = receipt.unwrap();
    assert_eq!(receipt.reason.as_deref(), Some("will_fix_later"));
    assert_eq!(receipt.token_type.as_deref(), Some("mailchimp_api_key"));
    assert_eq!(
        receipt.expire_at.map(|at| at.to_rfc3339()),
        Some("2026-12-06T07:30:00+00:00".to_owned())
    );

    let tests = PushProtectionBypass {
        reason: BypassReason::UsedInTests,
        placeholder_id: "2k4dM4tseyC5lPIsjl5emX9sPNl".to_owned(),
    };
    run(api.write(&tests.request(&hello()))).unwrap();
    let gone = PushProtectionBypass {
        reason: BypassReason::FalsePositive,
        placeholder_id: "gone".to_owned(),
    };
    let refused = run(api.write(&gone.request(&hello())));
    assert!(
        matches!(refused, Err(ApiError::Validation { .. })),
        "{refused:?}"
    );

    let bodies: Vec<Value> = replay.requests().iter().map(sent_body).collect();
    assert_eq!(
        bodies,
        [
            json!({ "reason": "will_fix_later", "placeholder_id": "2k4dM4tseyC5lPIsjl5emX9sPNk" }),
            json!({ "reason": "used_in_tests", "placeholder_id": "2k4dM4tseyC5lPIsjl5emX9sPNl" }),
            json!({ "reason": "false_positive", "placeholder_id": "gone" }),
        ],
        "exactly the two documented keys"
    );
    assert_finished(&replay);
}
