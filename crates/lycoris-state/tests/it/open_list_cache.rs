//! A closed pull request must leave the cached Open list.
//!
//! The Open tab of a repository's pull requests (and the issue list, which caches the same
//! way) must not write its fetched rows with upserts only. A pull request that was cached as
//! open and has since closed is absent from the next fetch, so its row would stay `open` in
//! the `pulls` table. After a restart the Open tab renders it from the cache, and the REST
//! probe answers 304 (nothing changed since the fetch that left it out), so no refetch would
//! correct it.
//!
//! Rows come from the `pulls_list_open` fixture's first node; numbers are fictional.

use lycoris_git::RemoteRepo;
use lycoris_github::{CachedRow, FromBody, PullPage, PullRow};
use lycoris_state::{
    GitHubScope, PullList, PullListScope, PullTab, ReviewThreadsScope, ReviewThreadsValue,
};
use lycoris_store::CacheDb;

use crate::support::temp_paths;

/// The fixture's first pull request node, renumbered.
fn node(number: u64) -> serde_json::Value {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pulls_list_open.json"
    ))
    .unwrap();
    let exchange = fixture["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|exchange| exchange["request"]["url"] == "https://api.github.com/graphql")
        .unwrap();
    let body = match &exchange["response"]["body"] {
        serde_json::Value::Null => {
            serde_json::from_str(exchange["response"]["body_text"].as_str().unwrap()).unwrap()
        }
        body => body.clone(),
    };
    let mut node = body["data"]["repository"]["pullRequests"]["nodes"][0].clone();
    node["number"] = number.into();
    node["id"] = format!("PR_test{number}").into();
    node
}

fn list(numbers: &[u64]) -> PullList {
    let rows = numbers
        .iter()
        .map(|number| {
            let body = node(*number).to_string();
            CachedRow {
                row: PullRow::from_body(body.as_bytes()).unwrap(),
                body: body.into(),
            }
        })
        .collect();
    PullList::from_page(PullPage {
        rows,
        total: numbers.len() as u64,
        next: None,
    })
}

#[test]
fn a_pull_request_that_left_the_open_list_is_not_rendered_as_open_from_the_cache() {
    let (_root, paths) = temp_paths();
    let cache = CacheDb::open(&paths).unwrap();
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo-org".to_owned(),
        name: "hello".to_owned(),
    };
    let open = PullListScope::new(repo, PullTab::Open, "");

    // First session: #418 and #419 are open.
    open.write_cache(&cache, &list(&[418, 419])).unwrap();
    // Later: #418 was merged, so the Open tab's fetch lists only #419.
    open.write_cache(&cache, &list(&[419])).unwrap();

    // Next start: the Open tab renders the cache before any request.
    let cached = open.read_cache(&cache).unwrap().unwrap();
    let numbers: Vec<u64> = cached.rows.iter().map(|row| row.number).collect();
    // Fails today: [418, 419] (or [419, 418]); the merged #418 is still shown as open.
    assert_eq!(
        numbers,
        vec![419],
        "a closed pull request is rendered as open"
    );
}

/// What belongs to no item, or does not know its item's state, ages out: a filter typed once
/// and the review threads of a pull request looked at once used to stay in the cache for
/// ever, each a page of rows.
#[test]
fn searches_and_review_threads_age_out_of_the_cache() {
    let (_root, paths) = temp_paths();
    let cache = CacheDb::open(&paths).unwrap();
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo-org".to_owned(),
        name: "hello".to_owned(),
    };
    let search = PullListScope::new(repo.clone(), PullTab::Open, "label:bug");
    search.write_cache(&cache, &list(&[418])).unwrap();
    let threads = ReviewThreadsScope::new(repo, 418);
    threads
        .write_cache(&cache, &ReviewThreadsValue::default())
        .unwrap();
    let kept = |cache: &CacheDb| {
        [search.key(), threads.detail_key()].map(|key| cache.detail(&key).unwrap().is_some())
    };
    let days = |days| chrono::Utc::now() + chrono::TimeDelta::days(days);

    cache.evict(days(89)).unwrap();
    assert_eq!(
        kept(&cache),
        [true, true],
        "fetched within the last 90 days"
    );
    cache.evict(days(91)).unwrap();
    assert_eq!(kept(&cache), [false, false], "not fetched for 91 days");
}
