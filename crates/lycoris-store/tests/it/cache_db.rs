//! `CacheDb`: HTTP cache with compressed bodies, eviction, sync state, normalized GitHub rows
//! and the FTS5 search index.

use std::io::Read as _;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    CacheDb, CachedIssue, CachedNotification, CachedPull, CachedRepo, CachedRepoId, CachedResponse,
    CachedRun, Paths, SearchEntry, SyncState,
};

fn open() -> (tempfile::TempDir, Paths, CacheDb) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let db = CacheDb::open(&paths).unwrap();
    (root, paths, db)
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::seconds(1_765_000_000 + seconds)
}

fn response(seconds: i64, body: Option<&[u8]>) -> CachedResponse {
    CachedResponse {
        etag: Some("W/\"abc\"".to_owned()),
        last_modified: Some("Thu, 04 Dec 2026 10:00:00 GMT".to_owned()),
        fetched_at: at(seconds),
        status: 200,
        body: body.map(<[u8]>::to_vec),
    }
}

fn repo(db: &CacheDb, host: &str, name: &str) -> CachedRepoId {
    db.upsert_repo(&CachedRepo {
        host: host.to_owned(),
        owner: "octo".to_owned(),
        name: name.to_owned(),
        node_id: Some(format!("R_{name}")),
        json: format!("{{\"name\":\"{name}\"}}"),
        synced_at: at(0),
    })
    .unwrap()
}

fn pull(repo: CachedRepoId, number: u32, state: &str, updated: i64, head: &str) -> CachedPull {
    CachedPull {
        repo,
        number,
        node_id: Some(format!("PR_{number}")),
        state: state.to_owned(),
        is_draft: false,
        title: format!("Pull {number}"),
        author: Some("octo".to_owned()),
        head_ref: Some(head.to_owned()),
        head_oid: Some("0123abcd".to_owned()),
        updated_at: at(updated),
        review_decision: None,
        checks_state: Some("SUCCESS".to_owned()),
        list_json: format!("{{\"number\":{number}}}"),
    }
}

#[test]
fn opening_creates_a_migrated_wal_database_with_fts5() {
    let (_root, paths, db) = open();

    assert_eq!(db.path(), paths.cache_db_file());
    let raw = rusqlite::Connection::open(paths.cache_db_file()).unwrap();
    let version: u32 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let journal: String = raw
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!((version, journal.as_str()), (3, "wal"));
    let fts: String = raw
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'search_fts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(fts.contains("fts5"), "{fts}");
}

#[test]
fn responses_round_trip_with_their_validators() {
    let (_root, _paths, db) = open();
    let body = br#"[{"number":1,"title":"Fix the thing"}]"#;

    db.put_response(
        "https://api.github.com/repos/octo/a/pulls",
        &response(5, Some(body)),
    )
    .unwrap();

    let stored = db
        .get_response("https://api.github.com/repos/octo/a/pulls")
        .unwrap();
    assert_eq!(stored, Some(response(5, Some(body))));
    assert_eq!(
        db.get_response("https://api.github.com/other").unwrap(),
        None
    );
}

#[test]
fn bodies_are_stored_compressed() {
    let (_root, paths, db) = open();
    let body = br#"{"title":"Fix the thing","body":"repeat repeat repeat"}"#.repeat(200);

    db.put_response("https://api.github.com/big", &response(0, Some(&body)))
        .unwrap();

    let raw = rusqlite::Connection::open(paths.cache_db_file()).unwrap();
    let stored: Vec<u8> = raw
        .query_row(
            "SELECT body FROM http_cache WHERE url = 'https://api.github.com/big'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        stored.len() * 10 < body.len(),
        "{} bytes stored for {}",
        stored.len(),
        body.len()
    );
    let mut inflated = Vec::new();
    flate2::read::ZlibDecoder::new(stored.as_slice())
        .read_to_end(&mut inflated)
        .unwrap();
    assert_eq!(inflated, body);
}

#[test]
fn a_response_without_a_body_keeps_only_its_validators() {
    let (_root, _paths, db) = open();

    db.put_response("https://api.github.com/probe", &response(1, None))
        .unwrap();

    let stored = db
        .get_response("https://api.github.com/probe")
        .unwrap()
        .unwrap();
    assert_eq!(stored.body, None);
    assert_eq!(stored.etag.as_deref(), Some("W/\"abc\""));
}

#[test]
fn putting_again_replaces_the_response() {
    let (_root, _paths, db) = open();
    let url = "https://api.github.com/user";
    db.put_response(url, &response(1, Some(b"old"))).unwrap();

    let mut newer = response(2, Some(b"new"));
    newer.etag = Some("\"def\"".to_owned());
    db.put_response(url, &newer).unwrap();

    assert_eq!(db.get_response(url).unwrap(), Some(newer));
}

#[test]
fn eviction_drops_only_responses_older_than_the_cutoff() {
    let (_root, _paths, db) = open();
    db.put_response("https://api.github.com/old", &response(0, Some(b"old")))
        .unwrap();
    db.put_response(
        "https://api.github.com/revalidated",
        &response(0, Some(b"kept")),
    )
    .unwrap();
    db.put_response("https://api.github.com/new", &response(100, Some(b"new")))
        .unwrap();
    assert!(
        db.mark_revalidated("https://api.github.com/revalidated", at(90))
            .unwrap()
    );
    assert!(
        !db.mark_revalidated("https://api.github.com/missing", at(90))
            .unwrap()
    );

    let evicted = db.evict_responses(at(50)).unwrap();

    assert_eq!(evicted, 1);
    assert_eq!(db.get_response("https://api.github.com/old").unwrap(), None);
    let kept = db
        .get_response("https://api.github.com/revalidated")
        .unwrap()
        .unwrap();
    assert_eq!(kept.fetched_at, at(90));
    assert_eq!(
        kept.body.as_deref(),
        Some(b"kept".as_slice()),
        "revalidation keeps the body"
    );
    assert!(
        db.get_response("https://api.github.com/new")
            .unwrap()
            .is_some()
    );
}

#[test]
fn sync_state_round_trips_per_scope() {
    let (_root, _paths, db) = open();
    let state = SyncState {
        cursor: Some("Y3Vyc29y".to_owned()),
        etag: None,
        last_modified: Some("Wed, 03 Dec 2026 10:00:00 GMT".to_owned()),
        synced_at: at(7),
    };

    assert_eq!(db.sync_state("pulls:open:1").unwrap(), None);
    db.set_sync_state("pulls:open:1", &state).unwrap();
    let mut later = state.clone();
    later.cursor = None;
    later.synced_at = at(8);
    db.set_sync_state("pulls:open:2", &later).unwrap();

    assert_eq!(db.sync_state("pulls:open:1").unwrap(), Some(state));
    assert_eq!(db.sync_state("pulls:open:2").unwrap(), Some(later));
}

#[test]
fn forgetting_an_etag_keeps_the_rest_and_brings_nothing_back() {
    let (_root, _paths, db) = open();
    let state = SyncState {
        cursor: Some("Y3Vyc29y".to_owned()),
        etag: Some("W/\"1\"".to_owned()),
        last_modified: Some("Wed, 03 Dec 2026 10:00:00 GMT".to_owned()),
        synced_at: at(7),
    };
    db.set_sync_state("pulls:open:1", &state).unwrap();
    db.set_sync_state("pulls:open:2", &state).unwrap();

    db.forget_etag("pulls:open:1").unwrap();
    let unvouched = SyncState {
        etag: None,
        ..state.clone()
    };
    assert_eq!(db.sync_state("pulls:open:1").unwrap(), Some(unvouched));
    assert_eq!(db.sync_state("pulls:open:2").unwrap(), Some(state));

    db.clear().unwrap();
    db.forget_etag("pulls:open:1").unwrap();
    assert_eq!(db.sync_state("pulls:open:1").unwrap(), None);
}

#[test]
fn repositories_upsert_with_stable_ids() {
    let (_root, _paths, db) = open();
    let first = repo(&db, "github.com", "beta");
    repo(&db, "github.com", "Alpha");
    repo(&db, "github.example.com", "gamma");

    let mut updated = CachedRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "beta".to_owned(),
        node_id: None,
        json: "{\"name\":\"beta\",\"private\":true}".to_owned(),
        synced_at: at(9),
    };
    assert_eq!(db.upsert_repo(&updated).unwrap(), first);
    assert_eq!(
        db.repo_id("github.com", "octo", "beta").unwrap(),
        Some(first)
    );
    assert_eq!(db.repo_id("github.com", "octo", "nope").unwrap(), None);

    let listed = db.repos("github.com").unwrap();
    let names: Vec<_> = listed.iter().map(|(_, repo)| repo.name.as_str()).collect();
    assert_eq!(
        names,
        ["Alpha", "beta"],
        "case-insensitive order, one host only"
    );
    updated.node_id = None;
    assert_eq!(listed[1], (first, updated));
}

#[test]
fn pulls_filter_by_state_and_sort_by_update() {
    let (_root, _paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    db.upsert_pull(&pull(repo, 1, "open", 10, "feature"))
        .unwrap();
    db.upsert_pull(&pull(repo, 2, "closed", 30, "old")).unwrap();
    db.upsert_pull(&pull(repo, 3, "open", 20, "feature"))
        .unwrap();

    let open: Vec<u32> = db
        .pulls(repo, Some("open"))
        .unwrap()
        .iter()
        .map(|p| p.number)
        .collect();
    let all: Vec<u32> = db
        .pulls(repo, None)
        .unwrap()
        .iter()
        .map(|p| p.number)
        .collect();
    assert_eq!(open, [3, 1]);
    assert_eq!(all, [2, 3, 1]);

    let mut refreshed = pull(repo, 1, "open", 40, "feature");
    refreshed.title = "Renamed".to_owned();
    db.upsert_pull(&refreshed).unwrap();
    assert_eq!(db.pulls(repo, Some("open")).unwrap()[0], refreshed);

    let heads: Vec<u32> = db
        .pulls_for_head(repo, "feature")
        .unwrap()
        .iter()
        .map(|p| p.number)
        .collect();
    assert_eq!(heads, [1, 3]);
}

/// Cache files of earlier versions may hold pull request details, which nothing writes now.
#[test]
fn detail_eviction_spares_open_and_recent_pulls() {
    let (_root, paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    for (number, state, updated) in [(1, "closed", 0), (2, "open", 0), (3, "merged", 100)] {
        db.upsert_pull(&pull(repo, number, state, updated, "x"))
            .unwrap();
    }
    let raw = rusqlite::Connection::open(paths.cache_db_file()).unwrap();
    raw.execute(
        "UPDATE pulls SET detail_json = '{}', detail_synced_at = 0",
        [],
    )
    .unwrap();

    assert_eq!(db.evict_pull_details(at(50)).unwrap(), 1);

    let with_detail: Vec<u32> = raw
        .prepare("SELECT number FROM pulls WHERE detail_json IS NOT NULL ORDER BY number")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(with_detail, [2, 3]);
    assert_eq!(
        db.pulls(repo, None).unwrap().len(),
        3,
        "list rows stay for search"
    );
}

fn entry(host: &str, number: u32, title: &str, body: &str) -> SearchEntry {
    SearchEntry {
        host: host.to_owned(),
        kind: "pull".to_owned(),
        repo: "octo/lycoris".to_owned(),
        number,
        title: title.to_owned(),
        body: body.to_owned(),
    }
}

#[test]
fn full_text_search_matches_word_prefixes() {
    let (_root, _paths, db) = open();
    db.index_search(&entry("github.com", 1, "Fix staging of renamed files", ""))
        .unwrap();
    db.index_search(&entry(
        "github.com",
        2,
        "Faster history graph",
        "staging is untouched",
    ))
    .unwrap();
    db.index_search(&entry("github.com", 3, "Unrelated", "nothing here"))
        .unwrap();

    // Sorted: the order among equally ranked matches is unspecified.
    let numbers = |query: &str| {
        let mut numbers: Vec<u32> = db
            .search(query, 10)
            .unwrap()
            .iter()
            .map(|e| e.number)
            .collect();
        numbers.sort_unstable();
        numbers
    };

    assert_eq!(numbers("stag"), [1, 2]);
    assert_eq!(numbers("stag ren"), [1], "every word must match");
    assert_eq!(
        numbers("lycoris"),
        [1, 2, 3],
        "the repository name is searchable"
    );
    assert_eq!(numbers("   "), Vec::<u32>::new());
    assert_eq!(
        db.search("staging", 1).unwrap().len(),
        1,
        "the limit applies"
    );
}

#[test]
fn search_input_cannot_form_fts_operators() {
    let (_root, _paths, db) = open();
    db.index_search(&entry("github.com", 1, "Quote \"handling\" AND more", ""))
        .unwrap();

    for query in ["\"handling", "AND", "NEAR(", "title:", "-x", "*", "a OR"] {
        assert!(db.search(query, 10).is_ok(), "query {query:?} failed");
    }
    assert_eq!(db.search("\"handl", 10).unwrap().len(), 1);
}

#[test]
fn reindexing_an_item_replaces_its_entry() {
    let (_root, _paths, db) = open();
    db.index_search(&entry("github.com", 1, "Old title", ""))
        .unwrap();

    db.index_search(&entry("github.com", 1, "New title", ""))
        .unwrap();

    assert_eq!(
        db.search("title", 10).unwrap(),
        [entry("github.com", 1, "New title", "")]
    );
}

#[test]
fn clearing_a_host_removes_only_its_rows() {
    let (_root, _paths, db) = open();
    let public = repo(&db, "github.com", "a");
    let enterprise = repo(&db, "github.example.com", "b");
    db.upsert_pull(&pull(public, 1, "open", 0, "x")).unwrap();
    db.upsert_pull(&pull(enterprise, 2, "open", 0, "y"))
        .unwrap();
    db.put_response("https://api.github.com/user", &response(0, Some(b"me")))
        .unwrap();
    db.put_response(
        "https://github.example.com/api/v3/user",
        &response(0, Some(b"me")),
    )
    .unwrap();
    db.index_search(&entry("github.com", 1, "Public", ""))
        .unwrap();
    db.index_search(&entry("github.example.com", 2, "Enterprise", ""))
        .unwrap();

    db.clear_host("github.com").unwrap();

    assert_eq!(db.repo_id("github.com", "octo", "a").unwrap(), None);
    assert_eq!(db.pulls(public, None).unwrap(), []);
    assert_eq!(
        db.get_response("https://api.github.com/user").unwrap(),
        None
    );
    assert_eq!(db.search("public", 10).unwrap(), []);

    assert_eq!(db.pulls(enterprise, None).unwrap().len(), 1);
    assert!(
        db.get_response("https://github.example.com/api/v3/user")
            .unwrap()
            .is_some()
    );
    assert_eq!(db.search("enterprise", 10).unwrap().len(), 1);
}

#[test]
fn pruning_drops_only_rows_a_fresh_first_page_proves_have_left_the_list() {
    let (_root, _paths, db) = open();
    let a = repo(&db, "github.com", "a");
    let b = repo(&db, "github.com", "b");
    for cached in [
        pull(a, 1, "open", 10, "one"),
        pull(a, 2, "open", 20, "two"),
        pull(a, 3, "open", 30, "three"),
        pull(a, 4, "merged", 40, "four"),
        pull(b, 1, "open", 10, "other"),
    ] {
        db.upsert_pull(&cached).unwrap();
    }
    let numbers = |repo, state| {
        db.pulls(repo, state)
            .unwrap()
            .into_iter()
            .map(|pull| pull.number)
            .collect::<Vec<_>>()
    };

    // A page with more pages after it, oldest row updated at 20: #3 is newer and missing, so
    // it left; #1 is older, so it may be on a later page and stays.
    let gone = db.prune_pulls(a, &["open"], &[2], Some(at(20))).unwrap();
    assert_eq!(gone, 1);
    assert_eq!(numbers(a, Some("open")), [2, 1]);

    // A complete page: everything else in its states goes, other states and repositories stay.
    let gone = db.prune_pulls(a, &["open"], &[2], None).unwrap();
    assert_eq!(gone, 1);
    assert_eq!(numbers(a, None), [4, 2], "the merged row is another tab's");
    assert_eq!(
        numbers(b, None),
        [1],
        "another repository's rows are untouched"
    );

    // The closed tab covers closed and merged rows alike.
    let gone = db.prune_pulls(a, &["closed", "merged"], &[], None).unwrap();
    assert_eq!((gone, numbers(a, None)), (1, vec![2]));
}

#[test]
fn pruning_issues_follows_the_same_rule() {
    let (_root, _paths, db) = open();
    let a = repo(&db, "github.com", "a");
    let issue = |number: u32, state: &str, updated: i64| CachedIssue {
        repo: a,
        number,
        node_id: None,
        state: state.to_owned(),
        state_reason: None,
        title: format!("Issue {number}"),
        author: None,
        updated_at: at(updated),
        list_json: "{}".to_owned(),
    };
    db.upsert_issues(&[
        issue(1, "open", 10),
        issue(2, "open", 20),
        issue(3, "closed", 30),
    ])
    .unwrap();

    let gone = db.prune_issues(a, &["open"], &[1], None).unwrap();

    let left: Vec<u32> = db
        .issues(a, None)
        .unwrap()
        .into_iter()
        .map(|issue| issue.number)
        .collect();
    assert_eq!((gone, left), (1, vec![3, 1]));
}

/// A cache database SQLite cannot read as a database is moved aside with its log and a new
/// cache starts in its place, so the next launch has a cache on disk again; before, the file
/// stayed and every launch ran on a session-only cache.
#[test]
fn a_damaged_cache_db_is_set_aside_once_and_a_new_one_kept() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let file = paths.cache_db_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let garbage = vec![b'x'; 8192];
    std::fs::write(&file, &garbage).unwrap();
    let mut wal = file.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(&wal, b"old log").unwrap();

    let (cache, aside) = CacheDb::open_or_set_aside(&paths).unwrap();
    let aside = aside.expect("the damaged file was set aside");
    assert_eq!(std::fs::read(&aside).unwrap(), garbage, "kept as it was");
    let name = aside.file_name().unwrap().to_string_lossy().into_owned();
    let original = file.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(&format!("{original}.bad-")), "{name}");
    assert_ne!(
        std::fs::read(&wal).ok().as_deref(),
        Some(&b"old log"[..]),
        "the old log is never left beside the new database"
    );
    assert_eq!(cache.path(), file.as_path());
    cache
        .put_response("https://api.github.com/user", &response(0, Some(b"{}")))
        .unwrap();
    drop(cache);

    let (again, aside) = CacheDb::open_or_set_aside(&paths).unwrap();
    assert_eq!(aside, None, "the new cache opens as it is");
    assert!(
        again
            .get_response("https://api.github.com/user")
            .unwrap()
            .is_some(),
        "what was cached in the new database is kept"
    );
}

/// The file's `data_version` as another connection sees it: it moves whenever `db` changes
/// the file, and only then.
fn data_version(watcher: &rusqlite::Connection) -> i64 {
    watcher
        .pragma_query_value(None, "data_version", |row| row.get(0))
        .unwrap()
}

/// Most of a list read again did not change. Storing such rows used to write every one of them
/// (with its indexes) each time a list was refreshed.
#[test]
fn storing_a_list_again_as_it_is_writes_nothing() {
    let (_root, paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    let mut pulls: Vec<CachedPull> = (1..=50).map(|n| pull(repo, n, "open", 0, "x")).collect();
    let mut issues: Vec<CachedIssue> = (51..=100).map(|n| issue(repo, n, "open", 0)).collect();
    let mut threads: Vec<CachedNotification> = (0..50).map(notification).collect();
    let mut runs: Vec<CachedRun> = (0..50).map(|id| run(repo, id)).collect();
    let mut entries: Vec<SearchEntry> = (1..=50)
        .map(|n| entry("github.com", n, "Fix the widget", ""))
        .collect();
    let watcher = rusqlite::Connection::open(paths.cache_db_file()).unwrap();
    db.upsert_pulls(&pulls).unwrap();
    db.upsert_issues(&issues).unwrap();
    db.upsert_notifications(&threads).unwrap();
    db.upsert_runs(&runs).unwrap();
    db.index_search_batch(&entries).unwrap();

    let mut written = Vec::new();
    let mut before = data_version(&watcher);
    let mut check = |table: &'static str| {
        let now = data_version(&watcher);
        if now != before {
            written.push(table);
        }
        before = now;
    };
    db.upsert_pulls(&pulls).unwrap();
    check("pulls");
    db.upsert_issues(&issues).unwrap();
    check("issues");
    db.upsert_notifications(&threads).unwrap();
    check("notifications");
    db.upsert_runs(&runs).unwrap();
    check("workflow_runs");
    db.index_search_batch(&entries).unwrap();
    check("search_fts");
    assert!(written.is_empty(), "written again unchanged: {written:?}");

    // A change of any one column is stored, in each table.
    pulls[7].checks_state = None;
    db.upsert_pulls(&pulls).unwrap();
    assert!(db.pulls(repo, None).unwrap().contains(&pulls[7]));
    issues[7].state_reason = Some("completed".to_owned());
    db.upsert_issues(&issues).unwrap();
    assert!(db.issues(repo, None).unwrap().contains(&issues[7]));
    threads[7].unread = false;
    db.upsert_notifications(&threads).unwrap();
    assert!(
        db.notifications("github.com")
            .unwrap()
            .contains(&threads[7])
    );
    runs[7].conclusion = Some("failure".to_owned());
    db.upsert_runs(&runs).unwrap();
    assert!(db.runs(repo, 100).unwrap().contains(&runs[7]));
    entries[7].title = "Mend the gadget".to_owned();
    db.index_search_batch(&entries).unwrap();
    assert_eq!(db.search("gadget", 10).unwrap(), [entries[7].clone()]);
    assert_eq!(db.search("widget", 100).unwrap().len(), 49);
}

/// Of two entries for one item in a batch the last one stays, once, as when each is indexed
/// on its own.
#[test]
fn an_item_twice_in_a_batch_is_indexed_once() {
    let (_root, _paths, db) = open();
    let batch = [
        entry("github.com", 1, "Old title", ""),
        entry("github.com", 1, "New title", ""),
    ];
    for _ in 0..2 {
        db.index_search_batch(&batch).unwrap();
        assert_eq!(db.search("title", 10).unwrap(), [batch[1].clone()]);
    }
}

/// The newest rows of some states are the first rows of the whole list with those states.
#[test]
fn the_newest_rows_are_the_first_of_the_whole_list() {
    let (_root, _paths, db) = open();
    let this = repo(&db, "github.com", "a");
    let other = repo(&db, "github.com", "b");
    let states = ["open", "closed", "merged"];
    for n in 1..=90_u32 {
        let state = states[n as usize % 3];
        // Every third update time is shared, so ties are ordered too.
        let updated = i64::from(n * 7 % 30);
        db.upsert_pull(&pull(this, n, state, updated, "x")).unwrap();
        db.upsert_pull(&pull(other, n, state, 100, "x")).unwrap();
        let state = states[n as usize % 2];
        db.upsert_issues(&[issue(this, n + 100, state, updated)])
            .unwrap();
    }
    for wanted in [&["open"][..], &["closed", "merged"], &states] {
        for limit in [0, 1, 25, 1000] {
            let mut pulls = db.pulls(this, None).unwrap();
            pulls.retain(|pull| wanted.contains(&pull.state.as_str()));
            pulls.truncate(limit);
            assert_eq!(db.newest_pulls(this, wanted, limit).unwrap(), pulls);
            let mut issues = db.issues(this, None).unwrap();
            issues.retain(|issue| wanted.contains(&issue.state.as_str()));
            issues.truncate(limit);
            assert_eq!(db.newest_issues(this, wanted, limit).unwrap(), issues);
        }
    }
}

/// Completion gets every cached number of the repository, pull requests and issues together,
/// most recently updated first.
#[test]
fn references_are_the_numbers_and_titles_of_a_repository() {
    let (_root, _paths, db) = open();
    let this = repo(&db, "github.com", "a");
    let other = repo(&db, "github.com", "b");
    db.upsert_pulls(&[
        pull(this, 1, "merged", 10, "x"),
        pull(this, 4, "open", 40, "x"),
        pull(other, 9, "open", 90, "x"),
    ])
    .unwrap();
    db.upsert_issues(&[issue(this, 3, "open", 30), issue(this, 2, "closed", 50)])
        .unwrap();

    let found: Vec<(u32, String, bool)> = db
        .references(this)
        .unwrap()
        .into_iter()
        .map(|reference| (reference.number, reference.title, reference.is_pull))
        .collect();

    assert_eq!(
        found,
        [
            (2, "Issue 2".to_owned(), false),
            (4, "Pull 4".to_owned(), true),
            (3, "Issue 3".to_owned(), false),
            (1, "Pull 1".to_owned(), true),
        ]
    );
}

fn issue(repo: CachedRepoId, number: u32, state: &str, updated: i64) -> CachedIssue {
    CachedIssue {
        repo,
        number,
        node_id: None,
        state: state.to_owned(),
        state_reason: None,
        title: format!("Issue {number}"),
        author: Some("octo".to_owned()),
        updated_at: at(updated),
        list_json: format!("{{\"number\":{number}}}"),
    }
}

fn notification(id: u32) -> CachedNotification {
    CachedNotification {
        host: "github.com".to_owned(),
        id: id.to_string(),
        repo: "octo/a".to_owned(),
        subject_type: "Issue".to_owned(),
        subject_url: None,
        reason: "mention".to_owned(),
        unread: true,
        updated_at: at(i64::from(id)),
        json: "{}".to_owned(),
    }
}

fn run(repo: CachedRepoId, id: i64) -> CachedRun {
    CachedRun {
        repo,
        id,
        workflow_id: 1,
        head_branch: Some("main".to_owned()),
        event: "push".to_owned(),
        status: "completed".to_owned(),
        conclusion: None,
        actor: None,
        updated_at: at(id),
        json: "{}".to_owned(),
    }
}
