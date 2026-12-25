//! `DraftStore`: drafts live in memory, reach SQLite only after typing stops (or on clear and
//! quit), come back in a new store on the same database, and never overwrite what was typed or
//! cleared while the stored drafts were still loading.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_state::{
    CommitDraft, CommitMessage, DRAFT_SAVE_DELAY, Draft, DraftItem, DraftKey, DraftSlot,
    DraftStore, GitHubDraftKey, ReleaseDraft,
};
use lycoris_store::{AccountKey, DataDb, DraftChange, DraftRowKey, ItemDraftKey, Paths};

use crate::support::{advance, temp_paths};

fn key(item: DraftItem, slot: DraftSlot) -> DraftKey {
    DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "octocat".into(),
        },
        repo: RemoteRepo {
            host: "github.com".into(),
            owner: "octo".into(),
            name: "hello".into(),
        },
        item,
        slot,
    })
}

fn comment(number: u64) -> DraftKey {
    key(DraftItem::Pull(number), DraftSlot::Comment)
}

fn open_db(paths: &Paths) -> Arc<DataDb> {
    Arc::new(DataDb::open(paths).unwrap())
}

/// A store over `db` whose stored drafts have been read.
fn store(db: &Arc<DataDb>, cx: &mut TestAppContext) -> Entity<DraftStore> {
    let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
    cx.run_until_parked();
    assert!(store.read_with(cx, |store, _| store.is_loaded()));
    store
}

fn set(store: &Entity<DraftStore>, key: &DraftKey, draft: Draft, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| store.set(key.clone(), draft, cx));
}

fn get(store: &Entity<DraftStore>, key: &DraftKey, cx: &mut TestAppContext) -> Option<Draft> {
    store.read_with(cx, |store, _| store.get(key).cloned())
}

/// The bodies stored in the database, read directly.
fn stored_rows(db: &DataDb) -> usize {
    db.drafts().unwrap().len()
}

/// Speed guard: typing never touches SQLite. Fifty keystrokes ten milliseconds apart
/// write nothing; one write lands once the user has stopped for the save delay. While idle no
/// save is scheduled.
#[gpui::test]
fn fifty_keystrokes_write_nothing_until_typing_stops(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let store = store(&db, cx);
    let key = comment(1);
    assert!(!store.read_with(cx, |store, _| store.is_save_scheduled()));

    let mut typed = String::new();
    for index in 0..50 {
        typed.push(char::from(b'a' + u8::try_from(index % 26).unwrap()));
        set(&store, &key, Draft::text(typed.clone()), cx);
        advance(cx, 10);
    }

    assert_eq!(store.read_with(cx, |store, _| store.writes()), 0);
    assert_eq!(stored_rows(&db), 0, "nothing reached the database");
    assert!(store.read_with(cx, |store, _| store.is_save_scheduled()));

    advance(cx, u64::try_from(DRAFT_SAVE_DELAY.as_millis()).unwrap());

    assert_eq!(store.read_with(cx, |store, _| store.writes()), 1);
    assert!(
        !store.read_with(cx, |store, _| store.is_save_scheduled()),
        "no timer once saved"
    );
    let reopened = store_in_new_app(&paths, cx);
    assert_eq!(get(&reopened, &key, cx), Some(Draft::text(typed)));
}

/// A new store on the same database: what a restart sees.
fn store_in_new_app(paths: &Paths, cx: &mut TestAppContext) -> Entity<DraftStore> {
    let db = open_db(paths);
    store(&db, cx)
}

/// Every kind of key and draft comes back after a restart exactly as it was kept.
#[gpui::test]
fn every_kind_of_draft_survives_a_restart(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let repo = db
        .add_repo(std::path::Path::new("/src/hello"), Utc::now())
        .unwrap();
    let store = store(&db, cx);
    let drafts = [
        (comment(12), Draft::text("Looks good")),
        (
            key(DraftItem::Issue(4), DraftSlot::Reply("PRRT_kwDO".into())),
            Draft::text("Agreed"),
        ),
        (
            key(DraftItem::Pull(12), DraftSlot::ReviewSummary),
            Draft::text("Two nits"),
        ),
        (
            key(DraftItem::NewRelease, DraftSlot::Comment),
            Draft::Release(ReleaseDraft {
                tag: "v2.0.0".into(),
                prerelease: true,
                ..ReleaseDraft::default()
            }),
        ),
        (
            key(DraftItem::Release(7), DraftSlot::Comment),
            Draft::Release(ReleaseDraft {
                notes: "Faster".into(),
                ..ReleaseDraft::default()
            }),
        ),
        (
            key(DraftItem::NewIssue, DraftSlot::Comment),
            Draft::Titled {
                title: "Crash on start".into(),
                body: "Steps:".into(),
            },
        ),
        (
            key(
                DraftItem::NewPull {
                    head: "feature/x...y".into(),
                },
                DraftSlot::Comment,
            ),
            Draft::Titled {
                title: "Add x".into(),
                body: String::new(),
            },
        ),
        (
            key(
                DraftItem::Pull(7),
                DraftSlot::NewThread {
                    path: "src/a/b.rs".into(),
                    line: 40,
                    start_line: Some(38),
                    right: true,
                    commits: None,
                },
            ),
            Draft::text("Off by one?"),
        ),
        (
            key(
                DraftItem::Pull(7),
                DraftSlot::NewThread {
                    path: "src/a/b.rs".into(),
                    line: 40,
                    start_line: Some(38),
                    right: true,
                    commits: Some("since:1a2b3c".into()),
                },
            ),
            Draft::text("The same lines, seen since the last review"),
        ),
        (
            key(
                DraftItem::Pull(7),
                DraftSlot::NewThread {
                    path: "README.md".into(),
                    line: 3,
                    start_line: None,
                    right: false,
                    commits: None,
                },
            ),
            Draft::text("Typo"),
        ),
        (
            DraftKey::Commit(repo),
            Draft::Commit(CommitDraft {
                summary: "Fix the parser".into(),
                description: "It skipped tabs.".into(),
                amend: true,
                amend_of: Some("0123456789012345678901234567890123456789".into()),
                co_authors: vec!["Ada <ada@example.com>".into()],
                set_aside: vec![
                    CommitMessage::default(),
                    CommitMessage {
                        summary: "Skip tabs".into(),
                        description: "As the docs say.".into(),
                        co_authors: vec!["Grace <grace@example.com>".into()],
                    },
                ],
            }),
        ),
    ];
    for (key, draft) in &drafts {
        set(&store, key, draft.clone(), cx);
    }
    store.update(cx, DraftStore::save_now);
    cx.run_until_parked();

    let reopened = store_in_new_app(&paths, cx);

    for (key, draft) in &drafts {
        assert_eq!(get(&reopened, key, cx).as_ref(), Some(draft), "{key:?}");
    }
    assert_eq!(stored_rows(&db), drafts.len());
}

/// Sending clears the draft at once, without waiting for the save delay, and a restart does
/// not bring it back. Emptying the text is the user removing it too.
#[gpui::test]
fn a_sent_draft_is_cleared_at_once_and_stays_cleared(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let store = store(&db, cx);
    let sent = comment(1);
    let emptied = comment(2);
    set(&store, &sent, Draft::text("ship it"), cx);
    set(&store, &emptied, Draft::text("draft"), cx);
    store.update(cx, DraftStore::save_now);
    cx.run_until_parked();
    assert_eq!(stored_rows(&db), 2);

    store.update(cx, |store, cx| store.clear(&sent, cx));
    cx.run_until_parked();

    assert_eq!(get(&store, &sent, cx), None);
    assert_eq!(
        stored_rows(&db),
        1,
        "the clear reached the database at once"
    );
    set(&store, &emptied, Draft::text("  "), cx);
    advance(cx, u64::try_from(DRAFT_SAVE_DELAY.as_millis()).unwrap());
    assert_eq!(stored_rows(&db), 0);
    let reopened = store_in_new_app(&paths, cx);
    assert_eq!(get(&reopened, &sent, cx), None);
    assert_eq!(get(&reopened, &emptied, cx), None);
}

/// Quitting writes what the save delay had not written yet.
#[gpui::test]
fn quitting_writes_the_unsaved_drafts(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let store = store(&db, cx);
    set(&store, &comment(1), Draft::text("half a thought"), cx);
    assert_eq!(stored_rows(&db), 0);

    cx.update(gpui::App::shutdown);

    let rows = db.drafts().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].record,
        br#"{"kind":"text","body":"half a thought"}"#
    );
}

fn row_of(key: &DraftKey) -> DraftRowKey {
    let DraftKey::GitHub(key) = key else {
        panic!("only GitHub keys here")
    };
    let DraftItem::Pull(number) = key.item else {
        panic!("only pull requests here")
    };
    DraftRowKey::Item(ItemDraftKey {
        account: key.account.clone(),
        host: key.repo.host.clone(),
        owner: key.repo.owner.clone(),
        name: key.repo.name.clone(),
        item: format!("pull/{number}"),
        thread: String::new(),
    })
}

fn long_ago() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

fn store_row(db: &DataDb, key: &DraftKey, at: DateTime<Utc>) {
    db.write_drafts(&[DraftChange::Save {
        key: &row_of(key),
        record: br#"{"kind":"text","body":"stored"}"#,
        updated_at: at,
    }])
    .unwrap();
}

/// What the user types before the stored drafts are read wins over the stored copy; the
/// other stored drafts still arrive.
#[gpui::test]
fn typing_before_the_read_lands_wins(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let typed = comment(1);
    let untouched = comment(3);
    store_row(&db, &typed, long_ago());
    store_row(&db, &untouched, long_ago());

    let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
    assert!(
        !store.read_with(cx, |store, _| store.is_loaded()),
        "the read is still running"
    );
    set(&store, &typed, Draft::text("typed now"), cx);
    cx.run_until_parked();

    assert!(store.read_with(cx, |store, _| store.is_loaded()));
    assert_eq!(get(&store, &typed, cx), Some(Draft::text("typed now")));
    assert_eq!(get(&store, &untouched, cx), Some(Draft::text("stored")));
}

/// A draft cleared before the stored drafts are read does not come back with them, even when
/// its row outlives the delete (here: a row stamped later than the clear, as another instance
/// would leave it).
#[gpui::test]
fn clearing_before_the_read_lands_is_kept(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    let cleared = comment(2);
    store_row(&db, &cleared, Utc::now() + chrono::Duration::days(1));

    let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
    assert!(!store.read_with(cx, |store, _| store.is_loaded()));
    store.update(cx, |store, cx| store.clear(&cleared, cx));
    cx.run_until_parked();

    assert!(store.read_with(cx, |store, _| store.is_loaded()));
    assert_eq!(get(&store, &cleared, cx), None);
}

/// Two instances on one database (two stores here) never lose each other's drafts: each
/// writes only the rows it changed.
#[gpui::test]
fn two_instances_keep_each_others_drafts(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let first_db = open_db(&paths);
    let second_db = open_db(&paths);
    let first = store(&first_db, cx);
    let second = store(&second_db, cx);

    set(&first, &comment(1), Draft::text("from the first"), cx);
    set(&second, &comment(2), Draft::text("from the second"), cx);
    first.update(cx, DraftStore::save_now);
    second.update(cx, DraftStore::save_now);
    cx.run_until_parked();
    // The first sends its draft; the second's row must stay.
    first.update(cx, |store, cx| store.clear(&comment(1), cx));
    cx.run_until_parked();

    let reopened = store_in_new_app(&paths, cx);
    assert_eq!(get(&reopened, &comment(1), cx), None);
    assert_eq!(
        get(&reopened, &comment(2), cx),
        Some(Draft::text("from the second"))
    );
}

/// A draft written while the computer's clock ran a day ahead, which has been set right since.
fn draft_from_tomorrow(db: &DataDb, body: &str) {
    stored_draft(db, body, Utc::now() + chrono::TimeDelta::days(1));
}

/// The draft of `comment(1)` in the database, saved at `at`.
fn stored_draft(db: &DataDb, body: &str, at: DateTime<Utc>) {
    let key = DraftRowKey::Item(ItemDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "octocat".into(),
        },
        host: "github.com".into(),
        owner: "octo".into(),
        name: "hello".into(),
        item: "pull/1".into(),
        thread: String::new(),
    });
    let record = serde_json::to_vec(&Draft::text(body)).unwrap();
    db.write_drafts(&[DraftChange::Save {
        key: &key,
        record: &record,
        updated_at: at,
    }])
    .unwrap();
}

#[gpui::test]
fn text_typed_after_the_clock_was_set_back_is_saved(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let db = open_db(&paths);
    draft_from_tomorrow(&db, "before");
    let store = store(&db, cx);
    let key = comment(1);
    assert_eq!(get(&store, &key, cx), Some(Draft::text("before")));

    set(&store, &key, Draft::text("before and after"), cx);
    store.update(cx, DraftStore::save_now);
    cx.run_until_parked();

    let reopened = store_in_new_app(&paths, cx);
    assert_eq!(
        get(&reopened, &key, cx),
        Some(Draft::text("before and after"))
    );
}

#[gpui::test]
fn a_draft_sent_or_emptied_after_the_clock_was_set_back_does_not_return(cx: &mut TestAppContext) {
    for sent in [true, false] {
        let (_root, paths) = temp_paths();
        let db = open_db(&paths);
        draft_from_tomorrow(&db, "sent already");
        let store = store(&db, cx);
        let key = comment(1);
        if sent {
            store.update(cx, |store, cx| store.clear(&key, cx));
        } else {
            set(&store, &key, Draft::text(""), cx);
            store.update(cx, DraftStore::save_now);
        }
        cx.run_until_parked();

        let reopened = store_in_new_app(&paths, cx);
        assert_eq!(get(&reopened, &key, cx), None, "sent: {sent}");
    }
}

/// The same in the first moments, before the stored drafts were read.
#[gpui::test]
fn a_change_before_the_drafts_are_read_wins_after_the_clock_was_set_back(cx: &mut TestAppContext) {
    for typed in [None, Some(Draft::text("typed since"))] {
        let (_root, paths) = temp_paths();
        let db = open_db(&paths);
        draft_from_tomorrow(&db, "stored");
        let key = comment(1);
        let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
        store.update(cx, |store, cx| {
            assert!(!store.is_loaded());
            match typed.clone() {
                None => store.clear(&key, cx),
                Some(draft) => {
                    store.set(key.clone(), draft, cx);
                    store.save_now(cx);
                }
            }
        });
        cx.run_until_parked();
        cx.executor().advance_clock(DRAFT_SAVE_DELAY);
        cx.run_until_parked();

        let reopened = store_in_new_app(&paths, cx);
        assert_eq!(get(&reopened, &key, cx), typed);
    }
}

/// What another window saved after a change made in those first moments is newer, and stays.
#[gpui::test]
fn another_windows_later_draft_outlives_a_change_before_the_drafts_are_read(
    cx: &mut TestAppContext,
) {
    for typed in [None, Some(Draft::text("typed before"))] {
        let (_root, paths) = temp_paths();
        let db = open_db(&paths);
        let key = comment(1);
        let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
        store.update(cx, |store, cx| match typed {
            None => store.clear(&key, cx),
            Some(draft) => store.set(key.clone(), draft, cx),
        });
        #[expect(
            clippy::disallowed_methods,
            reason = "drafts carry the real time in milliseconds; the test clock does not move it"
        )]
        std::thread::sleep(std::time::Duration::from_millis(5));
        stored_draft(&db, "the other window's", Utc::now());
        cx.run_until_parked();
        cx.executor().advance_clock(DRAFT_SAVE_DELAY);
        cx.run_until_parked();

        let reopened = store_in_new_app(&paths, cx);
        assert_eq!(
            get(&reopened, &key, cx),
            Some(Draft::text("the other window's"))
        );
    }
}

/// A kept draft of an existing release gives back what was typed, and nothing else: a field
/// left alone and the state of the release are as they are on GitHub now.
#[test]
fn a_release_draft_gives_back_only_what_was_typed() {
    let form = |title: &str, notes: &str, draft: bool| ReleaseDraft {
        tag: "v1".into(),
        title: title.into(),
        notes: notes.into(),
        draft,
        ..ReleaseDraft::default()
    };
    let typed = ReleaseDraft {
        opened: Some(Box::new(form("One", "Notes", true))),
        ..form("Two", "Notes", true)
    };

    let (same, conflict) = typed.clone().brought_up_to(&form("One", "Notes", true));
    assert_eq!((same, conflict), (typed.clone(), false));

    // Published and with other notes since.
    let now = form("One", "Rewritten", false);
    let (merged, conflict) = typed.clone().brought_up_to(&now);
    assert!(!conflict);
    let expected = ReleaseDraft {
        opened: Some(Box::new(now)),
        ..form("Two", "Rewritten", false)
    };
    assert_eq!(merged, expected);
    assert_eq!(
        merged.brought_up_to(&form("One", "Again", false)).0.notes,
        "Again",
        "kept and brought up to date a second time"
    );

    // The title typed was changed on GitHub too: said each time until it is settled.
    let now = form("Three", "Notes", true);
    let (merged, conflict) = typed.clone().brought_up_to(&now);
    assert!(conflict);
    assert_eq!(merged.title, "Two");
    assert!(merged.brought_up_to(&now).1);

    // GitHub has what was typed.
    let now = form("Two", "Notes", false);
    let (merged, conflict) = typed.brought_up_to(&now);
    assert_eq!((merged.opened.as_deref(), conflict), (Some(&now), false));
    assert_eq!(
        ReleaseDraft {
            opened: None,
            ..merged
        },
        now
    );

    // Turned into a draft in the form, but public: it stays public.
    let turned = ReleaseDraft {
        opened: Some(Box::new(form("One", "", false))),
        ..form("Two", "", true)
    };
    assert!(!turned.brought_up_to(&form("One", "", false)).0.draft);
}
