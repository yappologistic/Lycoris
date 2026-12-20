//! A held write and an undo made while their account signed out are kept, and sent after
//! signing back in.
#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_github::ReplayTransport;
use lycoris_github::{Host, Secret, ThreadId};
use lycoris_state::{GitHubContext, Inbox, Session, ThreadKey, WindowActivity};
use lycoris_store::{CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, replay, session, temp_paths};

const TOKEN: &str = "ghp_FAKEinboxtoken";
const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

fn thread(id: &str) -> Value {
    json!({
        "id": id,
        "repository": { "name": "scheduler", "full_name": "octo-org/scheduler" },
        "subject": {
            "title": format!("Thread {id}"),
            "url": format!("https://api.github.com/repos/octo-org/scheduler/issues/{id}"),
            "latest_comment_url": null,
            "type": "Issue"
        },
        "reason": "comment",
        "unread": true,
        "updated_at": "2026-12-04T15:00:00Z",
        "last_read_at": null,
        "url": format!("https://api.github.com/notifications/threads/{id}")
    })
}

/// An Inbox over one signed-in account listing threads 31 and 32 (twice: once per sign-in),
/// with six revalidations and `extra` exchanges after them.
struct Held {
    inbox: Entity<Inbox>,
    session: Entity<Session>,
    transport: Arc<ReplayTransport>,
    data: Arc<DataDb>,
    _root: tempfile::TempDir,
}

impl Held {
    fn new(revalidations: usize, extra: Vec<Value>, cx: &mut TestAppContext) -> Held {
        let listing = json!({
            "request": { "method": "GET", "url": LISTING },
            "response": {
                "status": 200,
                "headers": { "etag": "W/\"e1\"", "x-poll-interval": "60" },
                "body": [thread("31"), thread("32")]
            }
        });
        let revalidate = json!({
            "request": { "method": "GET", "url": LISTING, "headers": { "if-none-match": "W/\"e1\"" } },
            "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
        });
        let viewer = json!({
            "request": {
                "method": "GET",
                "url": "https://api.github.com/user",
                "headers": { "authorization": format!("Bearer {TOKEN}") }
            },
            "response": {
                "status": 200,
                "headers": { "x-oauth-scopes": "notifications, repo" },
                "body": { "login": "octocat", "id": 1, "name": null,
                          "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4" }
            }
        });
        let mut exchanges = vec![viewer.clone(), viewer, listing];
        exchanges.extend((0..revalidations).map(|_| revalidate.clone()));
        exchanges.extend(extra);
        let transport = replay(Value::Array(exchanges));
        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            transport.clone(),
            Arc::new(FakeGh::default()),
        );
        sign_in(&session, cx);
        let (root, paths) = temp_paths();
        let cache = Arc::new(CacheDb::open(&paths).unwrap());
        let data = Arc::new(DataDb::open(&paths).unwrap());
        let context = cx.update(|cx| GitHubContext {
            session: session.clone(),
            cache: cache.clone(),
            writes: cx.new(|_| lycoris_state::GitHubWrites::new(session.clone(), data.clone())),
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| lycoris_state::Capabilities::new()),
        });
        let inbox = cx.new(|cx| Inbox::new(context, data.clone(), cx));
        cx.run_until_parked();
        Held {
            inbox,
            session,
            transport,
            data,
            _root: root,
        }
    }

    fn sign_out(&self, cx: &mut TestAppContext) {
        let key = self
            .session
            .read_with(cx, |session, _| session.accounts()[0].key.clone());
        let signed_out = self
            .session
            .update(cx, |session, cx| session.sign_out(&key, None, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(signed_out);
    }

    fn deletes_of_32(&self) -> usize {
        self.transport
            .requests()
            .iter()
            .filter(|request| {
                request.method() == "DELETE" && request.url().path() == "/notifications/threads/32"
            })
            .count()
    }
}

fn sign_in(session: &Entity<Session>, cx: &mut TestAppContext) {
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
}

fn key(id: &str) -> ThreadKey {
    ThreadKey {
        host: "github.com".to_owned(),
        id: ThreadId::new(id),
    }
}

/// The user marks a thread done and signs out of its account within the 8 s
/// Undo. When the hold ends, `mark_done` finds no account to send with and `store_held`
/// finds no account key, so the record stays in `pending_writes` under this instance's own
/// lease. Signed back in, `held_records` asked `lease_held` about that lease, which is true
/// for its own holder (a second open file description cannot take the lock), so `take_held`
/// treated the record as another instance's: the done was never sent, and `lease_check`
/// re-read the database every 10 s for the rest of the session.
#[gpui::test]
fn a_done_held_while_its_account_signed_out_is_sent_after_signing_back_in(cx: &mut TestAppContext) {
    let delete = json!({
        "request": { "method": "DELETE", "url": "https://api.github.com/notifications/threads/32" },
        "response": { "status": 204 }
    });
    let held = Held::new(2, vec![delete], cx);
    held.inbox.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("32")], Duration::from_secs(8), cx);
    });
    advance(cx, 1_000);

    // Signed out within the Undo; the hold ends while signed out.
    held.sign_out(cx);
    advance(cx, 9_000);

    // Signed back in: the record is nobody else's, so the done goes out once the listing is in.
    sign_in(&held.session, cx);
    advance(cx, 30_000);
    let listed = held
        .inbox
        .read_with(cx, |inbox, _| inbox.thread(&key("31")).is_some());
    assert!(listed, "the account's listing is in again");
    let records = held.data.pending_writes().unwrap();
    // Whose lease the record names, and whether `lease_held` calls it alive: this instance's
    // own, alive, is what `take_held` read as "another instance holds it".
    let holders: Vec<(String, bool)> = records
        .iter()
        .filter_map(|row| serde_json::from_slice::<Value>(&row.record).ok())
        .filter_map(|record| record["holder"].as_str().map(str::to_owned))
        .map(|holder| {
            let alive = held.data.lease_held(&holder);
            (holder, alive)
        })
        .collect();
    assert_eq!(
        (held.deletes_of_32(), records.len()),
        (1, 0),
        "the done held when the account signed out was never sent (DELETEs, held records \
         left); the record's holder and whether it reads as alive: {holders:?}"
    );
}

/// The other way: an Undo pressed after signing out deletes the record (under
/// the account the thread was held for), so the done is sent neither after signing back in
/// nor at the next start.
#[gpui::test]
fn an_undo_after_signing_out_is_kept_after_signing_back_in(cx: &mut TestAppContext) {
    let held = Held::new(1, Vec::new(), cx);
    held.inbox.update(cx, |inbox, cx| {
        inbox.hold_done(&[key("32")], Duration::from_secs(8), cx);
    });
    advance(cx, 1_000);
    held.sign_out(cx);
    held.inbox
        .update(cx, |inbox, cx| inbox.release_done(&[key("32")], cx));
    advance(cx, 9_000);
    assert!(
        held.data.pending_writes().unwrap().is_empty(),
        "the undone thread's record is deleted while signed out"
    );
    sign_in(&held.session, cx);
    advance(cx, 30_000);
    let listed = held
        .inbox
        .read_with(cx, |inbox, _| inbox.thread(&key("32")).is_some());
    assert!(listed, "the undone thread is listed again");
    assert_eq!(held.deletes_of_32(), 0, "and never marked done");
}
