//! `CacheDb`: HTTP cache with compressed bodies, eviction, sync state, normalized GitHub rows
//! and the FTS5 search index.

use std::io::Read as _;

use chrono::{DateTime, Duration, Utc};
use lycoris_store::{
    CacheDb, CachedPull, CachedRepo, CachedRepoId, CachedResponse, Paths, SearchEntry, SyncState,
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
fn pulls_filter_by_state_sort_by_update_and_keep_their_detail() {
    let (_root, _paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    db.upsert_pull(&pull(repo, 1, "open", 10, "feature"))
        .unwrap();
    db.upsert_pull(&pull(repo, 2, "closed", 30, "old")).unwrap();
    db.upsert_pull(&pull(repo, 3, "open", 20, "feature"))
        .unwrap();
    assert!(
        db.set_pull_detail(repo, 1, "{\"body\":\"details\"}", at(11))
            .unwrap()
    );
    assert!(!db.set_pull_detail(repo, 99, "{}", at(11)).unwrap());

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
    assert_eq!(
        db.pull_detail(repo, 1).unwrap(),
        Some(("{\"body\":\"details\"}".to_owned(), at(11))),
        "a list refresh keeps the detail"
    );
    assert_eq!(db.pull_detail(repo, 3).unwrap(), None);

    let heads: Vec<u32> = db
        .pulls_for_head(repo, "feature")
        .unwrap()
        .iter()
        .map(|p| p.number)
        .collect();
    assert_eq!(heads, [1, 3]);
}

#[test]
fn detail_eviction_spares_open_and_recent_pulls() {
    let (_root, _paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    for (number, state, updated) in [(1, "closed", 0), (2, "open", 0), (3, "merged", 100)] {
        db.upsert_pull(&pull(repo, number, state, updated, "x"))
            .unwrap();
        db.set_pull_detail(repo, number, "{}", at(updated)).unwrap();
    }

    assert_eq!(db.evict_pull_details(at(50)).unwrap(), 1);

    assert_eq!(db.pull_detail(repo, 1).unwrap(), None);
    assert!(db.pull_detail(repo, 2).unwrap().is_some());
    assert!(db.pull_detail(repo, 3).unwrap().is_some());
    assert_eq!(
        db.pulls(repo, None).unwrap().len(),
        3,
        "list rows stay for search"
    );
}

#[test]
fn check_runs_are_replaced_per_head_commit() {
    let (_root, _paths, db) = open();
    let repo = repo(&db, "github.com", "a");
    db.replace_check_runs(
        repo,
        "aaa",
        &[(2, "{\"b\":1}".to_owned()), (1, "{\"a\":1}".to_owned())],
    )
    .unwrap();
    db.replace_check_runs(repo, "bbb", &[(3, "{}".to_owned())])
        .unwrap();

    db.replace_check_runs(repo, "aaa", &[(1, "{\"a\":2}".to_owned())])
        .unwrap();

    assert_eq!(
        db.check_runs(repo, "aaa").unwrap(),
        [(1, "{\"a\":2}".to_owned())]
    );
    assert_eq!(db.check_runs(repo, "bbb").unwrap(), [(3, "{}".to_owned())]);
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
    db.replace_check_runs(public, "aaa", &[(1, "{}".to_owned())])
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
    assert_eq!(db.check_runs(public, "aaa").unwrap(), []);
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
    let issue = |number: u32, state: &str, updated: i64| lycoris_store::CachedIssue {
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
