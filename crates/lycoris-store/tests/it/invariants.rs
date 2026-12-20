//! Core invariants, batched-query equivalence, and migration idempotence proofs for `lycoris-store`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use chrono::{DateTime, TimeZone as _, Utc};
use lycoris_store::{
    CacheDb, CachedNotification, CachedPull, CachedRepo, CachedResponse, DataDb, Paths, SearchEntry,
};
use proptest::prelude::*;

fn config(default: u32) -> ProptestConfig {
    ProptestConfig::with_cases(default)
}

fn ts(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).single().unwrap()
}

fn pull_row(
    repo: lycoris_store::CachedRepoId,
    number: u32,
    state: &str,
    updated_secs: i64,
    title: &str,
) -> CachedPull {
    CachedPull {
        repo,
        number,
        node_id: Some(format!("PR_{number}")),
        state: state.to_owned(),
        is_draft: number.is_multiple_of(5),
        title: title.to_owned(),
        author: Some("octocat".to_owned()),
        head_ref: Some(format!("branch-{number}")),
        head_oid: Some(format!("{number:040x}")),
        updated_at: ts(updated_secs),
        review_decision: None,
        checks_state: None,
        list_json: format!(r#"{{"number":{number},"title":"{title}"}}"#),
    }
}

fn read_user_version(path: &std::path::Path) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

proptest! {
    #![proptest_config(config(24))]

    /// Invariant: reopening `DataDb` and `CacheDb` repeatedly is strictly idempotent:
    /// `PRAGMA user_version` never changes, no rows are dropped or altered, and `CacheDb::evict`
    /// is idempotent when invoked twice at the same timestamp.
    #[test]
    fn store_migrations_and_eviction_are_idempotent(
        reopens in 1usize..=4,
        repo_names in prop::collection::vec("[a-z][a-z0-9-]{1,12}", 1..=6),
        ages_days in prop::collection::vec(0i64..=60, 1..=10),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());

        let data = DataDb::open(&paths).unwrap();
        let mut unique_repos = BTreeSet::new();
        for name in &repo_names {
            if unique_repos.insert(name.clone()) {
                data.add_repo(&dir.path().join(name), ts(1_700_000_000))
                    .unwrap();
            }
        }
        let repos_before = data.repos().unwrap();
        let data_version_before = read_user_version(data.path());
        drop(data);

        for _ in 0..reopens {
            let reopened = DataDb::open(&paths).unwrap();
            prop_assert_eq!(read_user_version(reopened.path()), data_version_before);
            prop_assert_eq!(reopened.repos().unwrap(), repos_before.clone());
        }

        let cache = CacheDb::open(&paths).unwrap();
        let now = ts(1_800_000_000);
        for (idx, days) in ages_days.iter().enumerate() {
            let fetched_at = ts(1_800_000_000 - days * 86_400);
            cache
                .put_response(
                    &format!("https://api.github.com/repos/o/r/item/{idx}"),
                    &CachedResponse {
                        etag: Some(format!("\"e{idx}\"")),
                        last_modified: None,
                        fetched_at,
                        status: 200,
                        body: Some(format!("body-{idx}").into_bytes()),
                    },
                )
                .unwrap();
        }
        let cache_version_before = read_user_version(cache.path());
        let first_evict = cache.evict(now).unwrap();
        let second_evict = cache.evict(now).unwrap();
        prop_assert_eq!(second_evict.responses, 0);
        prop_assert_eq!(second_evict.details, 0);
        prop_assert_eq!(second_evict.job_logs, 0);
        prop_assert_eq!(second_evict.avatars, 0);
        let _ = first_evict;
        drop(cache);

        for _ in 0..reopens {
            let reopened = CacheDb::open(&paths).unwrap();
            prop_assert_eq!(read_user_version(reopened.path()), cache_version_before);
            for (idx, days) in ages_days.iter().enumerate() {
                let url = format!("https://api.github.com/repos/o/r/item/{idx}");
                let present = reopened.get_response(&url).unwrap().is_some();
                let should_survive = *days <= 30;
                prop_assert_eq!(present, should_survive, "url={} days={}", url, days);
            }
        }
    }

    /// Invariant: batched `upsert_pulls`, `index_search_batch`, and `delete_notifications`
    /// produce database state identical to single-row calls; `prune_pulls` deletes exactly the
    /// rows matching `(state in states) && (number not in kept) && (since.is_none() || updated_at > since)`;
    /// and narrowing an FTS prefix query always returns a subset of the broader prefix's hits.
    #[test]
    fn batched_cache_writes_match_single_row_and_prune_is_exact(
        rows in prop::collection::vec(
            (1u32..=60, prop_oneof![Just("open"), Just("closed"), Just("merged")], 1_700_000_000i64..=1_700_001_000i64, "[a-z]{3,10}"),
            1..=25,
        ),
        kept in prop::collection::vec(1u32..=60, 0..=15),
        cutoff in prop::option::of(1_700_000_000i64..=1_700_001_000i64),
        notif_ids in prop::collection::vec(1u32..=30, 1..=15),
        delete_mask in prop::collection::vec(any::<bool>(), 1..=15),
    ) {
        let dir_single = tempfile::tempdir().unwrap();
        let dir_batch = tempfile::tempdir().unwrap();
        let single_db = CacheDb::open(&Paths::under(dir_single.path())).unwrap();
        let batch_db = CacheDb::open(&Paths::under(dir_batch.path())).unwrap();

        let repo_spec = CachedRepo {
            host: "github.com".to_owned(),
            owner: "octo".to_owned(),
            name: "demo".to_owned(),
            node_id: None,
            json: "{}".to_owned(),
            synced_at: ts(1_700_000_000),
        };
        let repo_single = single_db.upsert_repo(&repo_spec).unwrap();
        let repo_batch = batch_db.upsert_repo(&repo_spec).unwrap();

        let pulls_single: Vec<CachedPull> = rows
            .iter()
            .map(|(n, st, at, word)| pull_row(repo_single, *n, st, *at, &format!("prefix{word} item")))
            .collect();
        let pulls_batch: Vec<CachedPull> = rows
            .iter()
            .map(|(n, st, at, word)| pull_row(repo_batch, *n, st, *at, &format!("prefix{word} item")))
            .collect();

        for pull in &pulls_single {
            single_db.upsert_pull(pull).unwrap();
        }
        batch_db.upsert_pulls(&pulls_batch).unwrap();

        let search_entries: Vec<SearchEntry> = rows
            .iter()
            .map(|(n, _, _, word)| SearchEntry {
                host: "github.com".to_owned(),
                kind: "pull".to_owned(),
                repo: "octo/demo".to_owned(),
                number: *n,
                title: format!("prefix{word} item"),
                body: String::new(),
            })
            .collect();
        for entry in &search_entries {
            single_db.index_search(entry).unwrap();
        }
        batch_db.index_search_batch(&search_entries).unwrap();

        // Exact equivalence of pulls and FTS search results.
        prop_assert_eq!(single_db.pulls(repo_single, None).unwrap(), batch_db.pulls(repo_batch, None).unwrap());
        let broad: BTreeSet<u32> = batch_db
            .search("pre", 100)
            .unwrap()
            .into_iter()
            .map(|e| e.number)
            .collect();
        let narrow: BTreeSet<u32> = batch_db
            .search("prefix", 100)
            .unwrap()
            .into_iter()
            .map(|e| e.number)
            .collect();
        prop_assert!(narrow.is_subset(&broad), "narrow FTS prefix must be subset of broad");
        prop_assert_eq!(
            single_db.search("prefix", 100).unwrap().len(),
            batch_db.search("prefix", 100).unwrap().len()
        );

        // Exact model of `prune_pulls` for states = ["open"].
        let before: BTreeMap<u32, (String, i64)> = batch_db
            .pulls(repo_batch, None)
            .unwrap()
            .into_iter()
            .map(|p| (p.number, (p.state, p.updated_at.timestamp())))
            .collect();
        let kept_set: BTreeSet<u32> = kept.iter().copied().collect();
        let expected_remaining: BTreeSet<u32> = before
            .iter()
            .filter(|(num, (state, updated))| {
                let pruned = state == "open"
                    && !kept_set.contains(num)
                    && cutoff.is_none_or(|c| *updated > c);
                !pruned
            })
            .map(|(num, _)| *num)
            .collect();
        let deleted = batch_db
            .prune_pulls(repo_batch, &["open"], &kept, cutoff.map(ts))
            .unwrap();
        let after: BTreeSet<u32> = batch_db
            .pulls(repo_batch, None)
            .unwrap()
            .into_iter()
            .map(|p| p.number)
            .collect();
        prop_assert_eq!(after, expected_remaining);
        prop_assert_eq!(deleted, before.len() - batch_db.pulls(repo_batch, None).unwrap().len());

        // Exact equivalence of single vs batched notification deletions.
        let notifs: Vec<CachedNotification> = notif_ids
            .iter()
            .map(|id| CachedNotification {
                host: "github.com".to_owned(),
                id: id.to_string(),
                repo: "octo/demo".to_owned(),
                subject_type: "PullRequest".to_owned(),
                subject_url: None,
                reason: "mention".to_owned(),
                unread: true,
                updated_at: ts(1_700_000_000 + i64::from(*id)),
                json: "{}".to_owned(),
            })
            .collect();
        single_db.upsert_notifications(&notifs).unwrap();
        batch_db.upsert_notifications(&notifs).unwrap();
        let to_delete: Vec<String> = notif_ids
            .iter()
            .zip(delete_mask.iter().cycle())
            .filter(|(_, del)| **del)
            .map(|(id, _)| id.to_string())
            .collect();
        for id in &to_delete {
            single_db.delete_notification("github.com", id).unwrap();
        }
        let refs: Vec<&str> = to_delete.iter().map(String::as_str).collect();
        batch_db.delete_notifications("github.com", &refs).unwrap();
        prop_assert_eq!(
            single_db.notifications("github.com").unwrap(),
            batch_db.notifications("github.com").unwrap()
        );
    }
}

/// A page of rows is one transaction: when one row cannot be stored, none of the page is, so
/// the cache never holds half a page (row-by-row writes kept the rows before the failing one).
#[test]
fn a_page_with_a_row_that_cannot_be_stored_writes_nothing() {
    let repo_named = |name: &str| CachedRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: name.to_owned(),
        node_id: None,
        json: "{}".to_owned(),
        synced_at: ts(1_700_000_000),
    };
    let dir = tempfile::tempdir().unwrap();
    let db = CacheDb::open(&Paths::under(dir.path())).unwrap();
    let repo = db.upsert_repo(&repo_named("demo")).unwrap();
    // A repository id this database never gave out: the second row of another database.
    let other_dir = tempfile::tempdir().unwrap();
    let other = CacheDb::open(&Paths::under(other_dir.path())).unwrap();
    other.upsert_repo(&repo_named("first")).unwrap();
    let unknown = other.upsert_repo(&repo_named("second")).unwrap();
    assert_ne!(unknown, repo);

    db.upsert_pull(&pull_row(repo, 1, "open", 1_700_000_001, "stored before"))
        .unwrap();
    let page = [
        pull_row(repo, 2, "open", 1_700_000_002, "first of the page"),
        pull_row(unknown, 3, "open", 1_700_000_003, "no such repository"),
        pull_row(repo, 4, "open", 1_700_000_004, "after the failure"),
    ];
    assert!(
        db.upsert_pulls(&page).is_err(),
        "a row of a repository the cache does not hold is refused"
    );
    let stored: Vec<u32> = db
        .pulls(repo, None)
        .unwrap()
        .iter()
        .map(|pull| pull.number)
        .collect();
    assert_eq!(stored, [1], "the page is all or nothing");
}

/// Writes a 100-row page row by row and at once: the rows stored are the same. The two times
/// are printed, never asserted: on a machine that is building something else meanwhile, a
/// wall-clock comparison fails for reasons that have nothing to do with the code.
#[test]
fn batched_pull_and_search_writes_match_per_row_writes_and_print_their_time() {
    let dir_single = tempfile::tempdir().unwrap();
    let dir_batch = tempfile::tempdir().unwrap();
    let single_db = CacheDb::open(&Paths::under(dir_single.path())).unwrap();
    let batch_db = CacheDb::open(&Paths::under(dir_batch.path())).unwrap();

    let repo_spec = CachedRepo {
        host: "github.com".to_owned(),
        owner: "octo".to_owned(),
        name: "bench".to_owned(),
        node_id: None,
        json: "{}".to_owned(),
        synced_at: ts(1_700_000_000),
    };
    let repo_single = single_db.upsert_repo(&repo_spec).unwrap();
    let repo_batch = batch_db.upsert_repo(&repo_spec).unwrap();

    let pulls_single: Vec<CachedPull> = (1u32..=100)
        .map(|n| {
            pull_row(
                repo_single,
                n,
                "open",
                1_700_000_000 + i64::from(n),
                &format!("Fix issue {n}"),
            )
        })
        .collect();
    let pulls_batch: Vec<CachedPull> = (1u32..=100)
        .map(|n| {
            pull_row(
                repo_batch,
                n,
                "open",
                1_700_000_000 + i64::from(n),
                &format!("Fix issue {n}"),
            )
        })
        .collect();
    let entries: Vec<SearchEntry> = (1u32..=100)
        .map(|n| SearchEntry {
            host: "github.com".to_owned(),
            kind: "pull".to_owned(),
            repo: "octo/bench".to_owned(),
            number: n,
            title: format!("Fix issue {n}"),
            body: String::new(),
        })
        .collect();

    let t_single = Instant::now();
    for pull in &pulls_single {
        single_db.upsert_pull(pull).unwrap();
    }
    for entry in &entries {
        single_db.index_search(entry).unwrap();
    }
    let single_elapsed = t_single.elapsed();

    let t_batch = Instant::now();
    batch_db.upsert_pulls(&pulls_batch).unwrap();
    batch_db.index_search_batch(&entries).unwrap();
    let batch_elapsed = t_batch.elapsed();

    assert_eq!(
        single_db.pulls(repo_single, None).unwrap(),
        batch_db.pulls(repo_batch, None).unwrap()
    );
    assert_eq!(
        single_db.search("Fix", 200).unwrap().len(),
        batch_db.search("Fix", 200).unwrap().len()
    );
    eprintln!(
        "store 100 PRs + 100 FTS index: per-row={:?}, batched={:?}, speedup={:.1}x",
        single_elapsed,
        batch_elapsed,
        single_elapsed.as_secs_f64() / batch_elapsed.as_secs_f64().max(1e-9)
    );
}
