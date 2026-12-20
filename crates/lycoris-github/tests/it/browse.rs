//! What the Code and Releases screens read from GitHub: a repository's About facts, its top
//! contributors, its README when the clone has none to show, and its releases.

use lycoris_github::{
    ApiError, ArchiveFormat, Contributors, Fetched, FromBody as _, ReleasesPage, RepoAbout, RepoRef,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

const COMMIT: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

#[test]
fn the_about_facts_of_a_repository_come_in_one_request_and_restore_from_their_body() {
    let (client, replay) = client("about_repository");

    let (about, body) = run(client.repo_about(&RepoRef::new("octo-org", "hello-world"))).unwrap();
    assert_eq!(
        about,
        RepoAbout {
            description: Some("A small greeting service".to_owned()),
            homepage: Some("https://hello.example.com".to_owned()),
            topics: vec!["rust".to_owned(), "greeting".to_owned(), "cli".to_owned()],
            stars: 1280,
            forks: 96,
            watchers: 41,
            license: Some("MIT".to_owned()),
            default_branch: Some("main".to_owned()),
            archived: false,
        },
        "the description is trimmed and the null topic is skipped"
    );
    assert_eq!(
        RepoAbout::from_body(&body).unwrap(),
        about,
        "the cached body restores the same facts"
    );
    let sent: Value = serde_json::from_slice(replay.requests()[0].body_bytes()).unwrap();
    assert_eq!(sent["operationName"], "RepositoryAbout");
    assert_eq!(
        sent["variables"],
        json!({ "owner": "octo-org", "name": "hello-world" })
    );

    // Unset facts are absent, not empty strings; an unidentified licence goes by its name.
    let (bare, _) = run(client.repo_about(&RepoRef::new("octo-org", "bare"))).unwrap();
    assert_eq!(
        bare,
        RepoAbout {
            watchers: 1,
            license: Some("Other".to_owned()),
            archived: true,
            ..RepoAbout::default()
        }
    );

    let missing = run(client.repo_about(&RepoRef::new("octo-org", "secret")));
    assert!(matches!(missing, Err(ApiError::NotFound)), "{missing:?}");
    assert_eq!(replay.requests().len(), 3, "one round trip each");
    assert_finished(&replay);
}

#[test]
fn contributors_are_read_once_and_then_cost_a_304() {
    let (client, replay) = client("about_contributors");
    let repo = RepoRef::new("octo-org", "hello-world");

    let Fetched::Fresh { value, etag, body } = run(client.contributors(&repo, None)).unwrap()
    else {
        panic!("the first read has nothing to compare with");
    };
    let listed: Vec<(&str, u64)> = value
        .0
        .iter()
        .map(|contributor| (contributor.login.as_str(), contributor.contributions))
        .collect();
    assert_eq!(
        listed,
        [("monalisa", 412), ("hubot", 97), ("octocat", 3)],
        "GitHub's order; the anonymous contributor has no login and is left out"
    );
    assert_eq!(
        value.0[0].avatar_url,
        "https://avatars.githubusercontent.com/u/2?v=4"
    );
    assert_eq!(Contributors::from_body(&body).unwrap(), value);
    assert_eq!(etag.as_deref(), Some("W/\"contributors-1\""));

    let again = run(client.contributors(&repo, etag.as_deref())).unwrap();
    assert_eq!(again, Fetched::NotModified);
    let requests = replay.requests();
    assert_eq!(
        requests[1].url().query(),
        Some("per_page=12"),
        "only the avatars that are shown are asked for"
    );

    // An empty repository: 204 without a body.
    let empty = run(client.contributors(&RepoRef::new("octo-org", "empty"), None)).unwrap();
    assert!(
        matches!(&empty, Fetched::Fresh { value, .. } if value.0.is_empty()),
        "{empty:?}"
    );
    assert_finished(&replay);
}

#[test]
fn the_readme_comes_raw_at_the_commit_and_a_repository_without_one_is_none() {
    let (client, replay) = client("contents_readme");
    let repo = RepoRef::new("octo-org", "hello-world");

    let readme = run(client.readme(&repo, Some(COMMIT))).unwrap();
    assert_eq!(
        readme.as_deref(),
        Some(
            b"# Hello World\n\nA small greeting service.\n\n- says hello\n- says goodbye\n"
                .as_slice()
        )
    );
    let none = run(client.readme(&RepoRef::new("octo-org", "bare"), Some(COMMIT))).unwrap();
    assert_eq!(none, None, "GitHub's 404 means there is no README");
    let default = run(client.readme(&repo, None)).unwrap();
    assert_eq!(default.as_deref(), Some(b"# Hello World\n".as_slice()));

    let requests = replay.requests();
    assert_eq!(
        requests[0].url().query(),
        Some(format!("ref={COMMIT}").as_str())
    );
    assert_eq!(requests[2].url().query(), None);
    assert_finished(&replay);
}

#[test]
fn releases_come_a_page_at_a_time_newest_first_with_notes_marks_and_assets() {
    let (client, replay) = client("releases_list");
    let repo = RepoRef::new("octo-org", "hello-world");

    let (page, body) = run(client.releases(&repo, None)).unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.next.as_deref(), Some("Y3Vyc29yOjQ="));
    let heads: Vec<(&str, &str, bool, bool, bool)> = page
        .releases
        .iter()
        .map(|release| {
            (
                release.title(),
                release.tag.as_str(),
                release.is_latest,
                release.is_prerelease,
                release.is_draft,
            )
        })
        .collect();
    assert_eq!(
        heads,
        [
            ("2.1.0 release candidate", "v2.1.0-rc.1", false, true, false),
            ("Hello 2.0", "v2.0.0", true, false, false),
            ("next", "next", false, false, true),
            ("release/1.0", "release/1.0", false, false, false),
        ],
        "the null node is skipped; a release without a title goes by its tag"
    );
    let ids: Vec<Option<u64>> = page
        .releases
        .iter()
        .map(|release| release.id.map(|id| id.0))
        .collect();
    assert_eq!(
        ids,
        [Some(2110), Some(2000), None, None],
        "the REST id edits address; absent (an older cached list) it is none"
    );

    let latest = &page.releases[1];
    assert!(
        latest
            .notes
            .as_deref()
            .unwrap()
            .starts_with("## What's new")
    );
    assert_eq!(latest.author.as_deref(), Some("monalisa"));
    assert_eq!(latest.commit.as_deref(), Some(COMMIT));
    let assets: Vec<(&str, u64, u64)> = latest
        .assets
        .iter()
        .map(|asset| (asset.name.as_str(), asset.size, asset.downloads))
        .collect();
    assert_eq!(
        assets,
        [
            ("hello-2.0.0-x86_64-linux.tar.gz", 4_801_024, 1532),
            ("hello-2.0.0-aarch64-linux.tar.gz", 4_650_112, 208),
            ("SHA256SUMS", 182, 95),
        ]
    );
    assert!(latest.more_assets, "61 assets, 3 read");
    assert_eq!(
        latest.assets[0].url,
        "https://github.com/octo-org/hello-world/releases/download/v2.0.0/hello-2.0.0-x86_64-linux.tar.gz"
    );
    assert_eq!(
        latest
            .source_archive("github.com", &repo, ArchiveFormat::TarGz)
            .as_deref(),
        Some("https://github.com/octo-org/hello-world/archive/refs/tags/v2.0.0.tar.gz")
    );

    // A draft: no title, notes, author, commit or publication date, and no archive yet.
    let draft = &page.releases[2];
    assert_eq!(
        (&draft.name, &draft.notes, &draft.author, &draft.commit),
        (&None, &None, &None, &None)
    );
    assert_eq!(draft.published_at, None);
    assert_eq!(draft.date(), draft.created_at);
    assert_eq!(
        draft.source_archive("github.com", &repo, ArchiveFormat::Zip),
        None
    );
    // A tag with a slash keeps it in the archive's path.
    assert_eq!(
        page.releases[3]
            .source_archive("github.com", &repo, ArchiveFormat::Zip)
            .as_deref(),
        Some("https://github.com/octo-org/hello-world/archive/refs/tags/release/1.0.zip")
    );
    assert_eq!(
        ReleasesPage::from_body(&body).unwrap(),
        page,
        "the cached body restores the same page"
    );

    let (older, _) = run(client.releases(&repo, page.next.as_deref())).unwrap();
    assert_eq!(older.releases.len(), 1);
    assert_eq!(older.releases[0].tag, "v0.9.0");
    assert_eq!(
        older.next, None,
        "the last page has no cursor to go on from"
    );

    let sent: Vec<Value> = replay
        .requests()
        .iter()
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap())
        .collect();
    assert_eq!(sent[0]["operationName"], "Releases");
    assert_eq!(
        sent[0]["variables"],
        json!({ "owner": "octo-org", "name": "hello-world", "after": null })
    );
    assert_eq!(sent[1]["variables"]["after"], "Y3Vyc29yOjQ=");

    let missing = run(client.releases(&RepoRef::new("octo-org", "secret"), None));
    assert!(matches!(missing, Err(ApiError::NotFound)), "{missing:?}");
    assert_finished(&replay);
}

#[test]
fn a_markdown_file_comes_rendered_with_its_images_behind_the_proxy() {
    let (client, replay) = client("contents_rendered");
    let repo = RepoRef::new("octo-org", "hello-world");

    let html = run(client.rendered_file(&repo, "docs/Getting started.md", COMMIT))
        .unwrap()
        .expect("GitHub renders it");
    assert!(
        html.contains(
            r#"data-canonical-src="https://img.shields.io/badge/License-MIT-yellow.svg""#
        ),
        "{html}"
    );
    assert!(html.contains(r#"<img src="https://camo.githubusercontent.com/"#));
    let unpushed = "1111111111111111111111111111111111111111";
    let missing = run(client.rendered_file(&repo, "docs/Getting started.md", unpushed)).unwrap();
    assert_eq!(missing, None, "a commit GitHub does not have");
    assert_finished(&replay);
}
