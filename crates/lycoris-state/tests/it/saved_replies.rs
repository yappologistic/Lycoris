//! Saved replies in memory: one request per account per run however often they are asked
//! for, an answer from memory after that, and a failed read asked again only on purpose.
//! GitHub answers from `lycoris-github`'s `saved_replies` fixture (hand-written from the
//! GraphQL reference).

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_state::{SavedReplies, SavedRepliesState};
use lycoris_store::{AccountKey, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, session, viewer_exchange};

const TOKEN: &str = "ghp_FAKEsavedrepliestoken";

/// The first `count` exchanges of the `saved_replies` fixture.
fn fixture_exchanges(count: usize) -> Vec<Value> {
    let path = format!(
        "{}/../lycoris-github/tests/fixtures/saved_replies.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let scenario: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    scenario["exchanges"].as_array().unwrap()[..count].to_vec()
}

fn octocat() -> AccountKey {
    AccountKey {
        host: "github.com".into(),
        login: "octocat".into(),
    }
}

/// A session signed in to github.com as `octocat` over GitHub answering `exchanges`, and
/// the saved replies model over it.
fn model(
    cx: &mut TestAppContext,
    exchanges: Vec<Value>,
) -> (Entity<SavedReplies>, Arc<ReplayTransport>) {
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let transport =
        Arc::new(ReplayTransport::from_json(&json!({ "exchanges": all }).to_string()).unwrap());
    let (_notices, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    (cx.new(|_| SavedReplies::new(session)), transport)
}

fn state(replies: &Entity<SavedReplies>, cx: &mut TestAppContext) -> SavedRepliesState {
    replies.read_with(cx, |replies, _| replies.state(&octocat()))
}

fn load(replies: &Entity<SavedReplies>, cx: &mut TestAppContext) {
    replies.update(cx, |replies, cx| replies.load(&octocat(), cx));
}

/// Asking three times before the answer and twice after it sends one request; the list is
/// then in memory, in GitHub's order.
#[gpui::test]
fn an_accounts_saved_replies_are_read_once_per_run(cx: &mut TestAppContext) {
    let (replies, transport) = model(cx, fixture_exchanges(1));
    let signed_in = transport.requests().len();
    assert_eq!(state(&replies, cx), SavedRepliesState::Unread);
    assert_eq!(
        transport.requests().len(),
        signed_in,
        "reading the state asks nothing"
    );

    load(&replies, cx);
    load(&replies, cx);
    assert_eq!(state(&replies, cx), SavedRepliesState::Reading);
    load(&replies, cx);
    cx.run_until_parked();

    let SavedRepliesState::Read(read) = state(&replies, cx) else {
        panic!("not read: {:?}", state(&replies, cx));
    };
    let titles: Vec<&str> = read.iter().map(|reply| reply.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Needs a reproduction", "Duplicate", "Thanks, merged"]
    );

    load(&replies, cx);
    replies.update(cx, |replies, cx| replies.retry(&octocat(), cx));
    cx.run_until_parked();
    assert_eq!(
        transport.requests().len(),
        signed_in + 1,
        "one request this run"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A failed read is not repeated by `load` (a focus change must never hammer GitHub); only
/// `retry`, the user opening the picker, asks again.
#[gpui::test]
fn a_failed_read_is_asked_again_only_on_purpose(cx: &mut TestAppContext) {
    // GitHub has no answer recorded for the first request: it fails.
    let (replies, transport) = model(cx, Vec::new());
    // Intentional: empty replay simulates failed SavedReplies reads to verify load vs retry behavior.
    transport.allow_unmatched("empty replay simulates failed SavedReplies reads");
    let signed_in = transport.requests().len();

    load(&replies, cx);
    cx.run_until_parked();
    assert_eq!(state(&replies, cx), SavedRepliesState::Failed);
    assert_eq!(transport.requests().len(), signed_in + 1);

    load(&replies, cx);
    load(&replies, cx);
    cx.run_until_parked();
    assert_eq!(
        transport.requests().len(),
        signed_in + 1,
        "load never retries"
    );

    replies.update(cx, |replies, cx| replies.retry(&octocat(), cx));
    cx.run_until_parked();
    assert_eq!(
        transport.requests().len(),
        signed_in + 2,
        "retry asks once more"
    );
}

/// An account the session has no client for (signed out, never signed in) fails without a
/// request, and another account's list is never its answer.
#[gpui::test]
fn an_account_without_a_client_reads_nothing(cx: &mut TestAppContext) {
    let (replies, transport) = model(cx, fixture_exchanges(1));
    let signed_in = transport.requests().len();
    let stranger = AccountKey {
        host: "github.com".into(),
        login: "nobody".into(),
    };

    load(&replies, cx);
    replies.update(cx, |replies, cx| replies.load(&stranger, cx));
    cx.run_until_parked();

    assert_eq!(
        replies.read_with(cx, |replies, _| replies.state(&stranger)),
        SavedRepliesState::Failed
    );
    assert!(matches!(state(&replies, cx), SavedRepliesState::Read(_)));
    assert_eq!(transport.requests().len(), signed_in + 1);
}
