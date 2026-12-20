//! Repository metadata (revalidated with ETags), the user's repository list (paginated), and
//! publishing: the accounts a repository can be created under, and creating it.

use lycoris_github::{
    ApiError, Fetched, FromBody, NewRepo, Owner, OwnerKind, PageCursor, Permissions, Repo, RepoRef,
};

use crate::support::{assert_finished, client, run};

#[test]
fn repo_is_fetched_then_revalidated_for_free() {
    let (client, replay) = client("repo");

    let Fetched::Fresh { value, etag, body } = run(client.repo("cli", "cli", None)).unwrap() else {
        panic!("the first request has no ETag to revalidate");
    };
    assert_eq!(value.full_name, RepoRef::new("cli", "cli"));
    assert_eq!(value.id, 212_613_049);
    assert_eq!(value.default_branch, "trunk");
    assert!(!value.fork && !value.private && !value.archived);
    assert_eq!(value.parent, None);
    assert_eq!(value.clone_url, "https://github.com/cli/cli.git");
    assert_eq!(value.ssh_url, "git@github.com:cli/cli.git");
    assert_eq!(
        value.permissions,
        Some(Permissions {
            pull: true,
            ..Permissions::default()
        })
    );
    let etag = etag.expect("GitHub sends an ETag");
    assert_eq!(
        etag,
        r#"W/"c3bf5f97850140fb207d7cdfe960ab9e6ebc59436f50ee71b02bb7cff0a72c59""#
    );
    // The cached body decodes to the same model on the next start.
    assert_eq!(Repo::from_body(&body).unwrap(), value);

    let revalidated = run(client.repo("cli", "cli", Some(&etag))).unwrap();
    assert_eq!(revalidated, Fetched::NotModified);
    assert_finished(&replay);
}

#[test]
fn a_fork_names_its_parent() {
    let (client, replay) = client("repo_fork");
    let Fetched::Fresh { value, .. } =
        run(client.repo("zed-industries", "async-task", None)).unwrap()
    else {
        panic!("expected a fresh response");
    };
    assert!(value.fork);
    assert_eq!(value.parent, Some(RepoRef::new("smol-rs", "async-task")));
    assert_eq!(value.default_branch, "master");
    assert_finished(&replay);
}

#[test]
fn a_missing_repository_is_not_found() {
    let (client, replay) = client("repo_not_found");
    let error = run(client.repo("zed-industries", "tree-sitter", None)).unwrap_err();
    assert!(matches!(error, ApiError::NotFound), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn my_repos_follow_the_next_link_until_the_last_page() {
    let (client, replay) = client("my_repos");

    let first = run(client.my_repos(PageCursor::first())).unwrap();
    let names: Vec<String> = first
        .items
        .iter()
        .map(|repo| repo.full_name.to_string())
        .collect();
    assert_eq!(
        names,
        [
            "octocat/Spoon-Knife",
            "octocat/Hello-World",
            "octocat/linguist"
        ]
    );
    assert!(first.items[2].fork);
    assert_eq!(
        first.items[1].description.as_deref(),
        Some("My first repository on GitHub!")
    );
    assert_eq!(
        first.items[0].pushed_at.map(|at| at.to_rfc3339()),
        Some("2024-08-21T15:25:42+00:00".to_owned())
    );

    let next = first.next.expect("page 1 links to page 2");
    let second = run(client.my_repos(next)).unwrap();
    let names: Vec<String> = second
        .items
        .iter()
        .map(|repo| repo.full_name.to_string())
        .collect();
    assert_eq!(
        names,
        [
            "octocat/octocat.github.io",
            "octocat/git-consortium",
            "octocat/boysenberry-repo-1"
        ]
    );
    assert_eq!(second.items[0].description, None);
    assert_eq!(
        second.next, None,
        "the last page has only prev and first links"
    );
    assert_finished(&replay);
}

fn owners(list: &[Owner]) -> Vec<(&str, OwnerKind)> {
    list.iter()
        .map(|owner| (owner.login.as_str(), owner.kind))
        .collect()
}

#[test]
fn repo_owners_are_the_viewer_then_every_organisation_by_login() {
    let (client, replay) = client("repo_owners");
    let list = run(client.repo_owners()).unwrap();
    assert_eq!(
        owners(&list),
        [
            ("octocat", OwnerKind::User),
            ("acme-tools", OwnerKind::Organization),
            ("Github", OwnerKind::Organization),
            ("octo-org", OwnerKind::Organization),
        ],
        "the viewer first, then organisations from both pages, sorted case-insensitively"
    );
    assert_eq!(
        list[0].avatar_url,
        "https://avatars.githubusercontent.com/u/583231?v=4"
    );
    assert_eq!(
        list[3].avatar_url,
        "https://avatars.githubusercontent.com/u/6811672?v=4"
    );
    assert_finished(&replay);
}

#[test]
fn a_token_without_read_org_offers_the_viewer_alone() {
    let (client, replay) = client("repo_owners_no_org_scope");
    let list = run(client.repo_owners()).unwrap();
    assert_eq!(owners(&list), [("octocat", OwnerKind::User)]);
    assert_finished(&replay);
}

fn owner(login: &str, kind: OwnerKind) -> Owner {
    Owner {
        login: login.to_owned(),
        kind,
        avatar_url: String::new(),
    }
}

#[test]
fn create_repo_posts_to_the_user_endpoint_for_the_viewer() {
    let (client, replay) = client("create_repo_user");
    let new = NewRepo {
        name: "Hello-World".to_owned(),
        description: Some("This is your first repo!".to_owned()),
        private: true,
    };
    let repo = run(client.create_repo(&owner("octocat", OwnerKind::User), &new)).unwrap();
    assert_eq!(repo.full_name, RepoRef::new("octocat", "Hello-World"));
    assert!(repo.private);
    assert_eq!(repo.clone_url, "https://github.com/octocat/Hello-World.git");
    assert_eq!(repo.ssh_url, "git@github.com:octocat/Hello-World.git");
    assert_eq!(repo.default_branch, "main");
    assert_finished(&replay);
}

#[test]
fn create_repo_posts_to_the_organisation_endpoint_for_an_organisation() {
    let (client, replay) = client("create_repo_org");
    let new = NewRepo {
        name: "Hello-World".to_owned(),
        description: None,
        private: false,
    };
    let repo = run(client.create_repo(&owner("octo-org", OwnerKind::Organization), &new)).unwrap();
    assert_eq!(repo.full_name, RepoRef::new("octo-org", "Hello-World"));
    assert!(!repo.private);
    assert_finished(&replay);
}

#[test]
fn a_taken_name_is_a_validation_error_in_githubs_words() {
    let (client, replay) = client("create_repo_name_taken");
    let new = NewRepo {
        name: "Hello-World".to_owned(),
        description: None,
        private: true,
    };
    let error = run(client.create_repo(&owner("octocat", OwnerKind::User), &new)).unwrap_err();
    let ApiError::Validation { messages } = error else {
        panic!("expected a validation error, got {error:?}");
    };
    assert_eq!(messages, ["name already exists on this account"]);
    assert_finished(&replay);
}
