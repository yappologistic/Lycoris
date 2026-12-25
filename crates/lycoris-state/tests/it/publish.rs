//! Publishing a local repository: over the replay transport, with a local bare
//! repository standing in for the URL GitHub hands back.

use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_git::PushOutcome;
use lycoris_github::{Host, NewRepo, Owner, OwnerKind, ReplayTransport, Secret};
use lycoris_state::{
    AccountStatus, PublishError, PublishRequest, Published, RepositoryModel, Session, publish,
};
use lycoris_store::{AccountKey, MemoryStore};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::support::{FakeGh, RepoServices, replay, session, viewer_exchange};

const TOKEN: &str = "ghp_FAKEpublishtoken";

fn repo_json(clone_url: &str) -> Value {
    json!({
        "id": 1_296_269,
        "node_id": "MDEwOlJlcG9zaXRvcnkxMjk2MjY5",
        "name": "hello",
        "owner": { "login": "octocat" },
        "private": true,
        "fork": false,
        "archived": false,
        "default_branch": "main",
        "html_url": "https://github.com/octocat/hello",
        "clone_url": clone_url,
        "ssh_url": "git@github.com:octocat/hello.git",
        "parent": null,
        "permissions": { "admin": true, "push": true, "pull": true }
    })
}

fn lookup(status: u16, body: Value) -> Value {
    let mut exchange = json!({
        "request": { "method": "GET", "url": "https://api.github.com/repos/octocat/hello" },
        "response": { "status": status }
    });
    exchange["response"]["body"] = body;
    exchange
}

fn create(status: u16, body: Value) -> Value {
    let mut exchange = json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/user/repos",
            "body": { "name": "hello", "private": true }
        },
        "response": { "status": status }
    });
    exchange["response"]["body"] = body;
    exchange
}

fn not_found() -> Value {
    json!({ "message": "Not Found" })
}

struct Fixture {
    local: TestRepo,
    services: RepoServices,
    model: Entity<RepositoryModel>,
    session: Entity<Session>,
    transport: Arc<ReplayTransport>,
    runtime: tempfile::TempDir,
}

/// A repository with one commit on `main`, open in a model, and a session signed in to
/// github.com whose transport serves `exchanges` after the profile check.
fn fixture(cx: &mut TestAppContext, exchanges: Vec<Value>) -> Fixture {
    let local = TestRepo::script("write README.md hello\ncommit First commit");
    let services = RepoServices::new(local.home(), cx);
    let model = services.open(local.path(), cx);
    let mut all = vec![viewer_exchange(TOKEN, "octocat")];
    all.extend(exchanges);
    let transport = replay(Value::Array(all));
    let (_, session) = session(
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
    Fixture {
        local,
        services,
        model,
        session,
        transport,
        runtime: tempfile::tempdir().unwrap(),
    }
}

fn request(fixture: &Fixture) -> PublishRequest {
    PublishRequest {
        host: "github.com".to_owned(),
        owner: Owner {
            login: "octocat".to_owned(),
            kind: OwnerKind::User,
            avatar_url: "https://avatars.githubusercontent.com/u/1?v=4".to_owned(),
        },
        repo: NewRepo {
            name: "hello".to_owned(),
            description: None,
            private: true,
        },
        remote: "origin".to_owned(),
        branch: "main".to_owned(),
        runtime_dir: fixture.runtime.path().to_owned(),
    }
}

fn run_publish(cx: &mut TestAppContext, fixture: &Fixture) -> Result<Published, PublishError> {
    let request = request(fixture);
    let task = cx.update(|cx| publish(&fixture.session, &fixture.model, request, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task)
}

fn remotes(repo: &TestRepo) -> String {
    repo.git(&["remote"])
}

#[gpui::test]
fn publishing_creates_the_repository_adds_origin_and_pushes_the_branch(cx: &mut TestAppContext) {
    let remote = TestRepo::new_bare();
    let url = remote.path().to_string_lossy().into_owned();
    let fixture = fixture(
        cx,
        vec![lookup(404, not_found()), create(201, repo_json(&url))],
    );

    let published = run_publish(cx, &fixture).unwrap();
    assert_eq!(published.repo.full_name.to_string(), "octocat/hello");
    assert!(
        matches!(published.push, PushOutcome::Pushed { .. }),
        "{:?}",
        published.push
    );

    assert_eq!(
        fixture.local.git(&["remote", "get-url", "origin"]).trim(),
        url
    );
    assert_eq!(
        remote.rev_parse("refs/heads/main"),
        fixture.local.rev_parse("HEAD")
    );
    assert_eq!(
        fixture
            .local
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"])
            .trim(),
        "origin/main"
    );
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert_eq!(fixture.services.notice_titles(cx), Vec::<String>::new());
}

#[gpui::test]
fn a_taken_name_is_a_field_error_before_anything_changes(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        vec![lookup(
            200,
            repo_json("https://github.com/octocat/hello.git"),
        )],
    );
    let error = run_publish(cx, &fixture).unwrap_err();
    assert!(
        matches!(&error, PublishError::NameTaken { owner, name } if owner == "octocat" && name == "hello"),
        "{error:?}"
    );
    assert_eq!(remotes(&fixture.local), "");
    // Nothing was created.
    assert_eq!(fixture.transport.unmatched(), Vec::<String>::new());
    assert!(
        fixture
            .transport
            .requests()
            .iter()
            .all(|request| request.method() == "GET")
    );
}

#[gpui::test]
fn a_name_taken_between_the_check_and_the_create_is_the_same_field_error(cx: &mut TestAppContext) {
    let fixture = fixture(
        cx,
        vec![
            lookup(404, not_found()),
            create(
                422,
                json!({
                    "message": "Repository creation failed.",
                    "errors": [{
                        "resource": "Repository",
                        "code": "custom",
                        "field": "name",
                        "message": "name already exists on this account"
                    }]
                }),
            ),
        ],
    );
    let error = run_publish(cx, &fixture).unwrap_err();
    assert!(matches!(error, PublishError::NameTaken { .. }), "{error:?}");
    assert_eq!(remotes(&fixture.local), "");
    assert_eq!(fixture.transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn an_existing_remote_stops_publishing_before_any_request(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Vec::new());
    fixture.local.git(&[
        "remote",
        "add",
        "origin",
        "https://example.com/elsewhere.git",
    ]);
    let sent_before = fixture.transport.requests().len();
    let error = run_publish(cx, &fixture).unwrap_err();
    assert!(
        matches!(&error, PublishError::RemoteExists { remote } if remote == "origin"),
        "{error:?}"
    );
    assert_eq!(fixture.transport.requests().len(), sent_before);
}

#[gpui::test]
fn publishing_needs_an_account_on_the_host(cx: &mut TestAppContext) {
    let fixture = fixture(cx, Vec::new());
    let mut request = request(&fixture);
    request.host = "ghe.example.com".to_owned();
    let task = cx.update(|cx| publish(&fixture.session, &fixture.model, request, cx));
    let error = cx.foreground_executor().block_test(task).unwrap_err();
    assert!(matches!(error, PublishError::NoAccount { .. }), "{error:?}");
    assert_eq!(remotes(&fixture.local), "");
}

/// The refusal is the old account's: the one that speaks for the host by then stays signed in.
#[gpui::test]
fn signing_out_while_publishing_does_not_sign_the_next_account_out(cx: &mut TestAppContext) {
    let next = "ghp_FAKEnextpublishtoken";
    let refused = json!({ "message": "Bad credentials" });
    let fixture = fixture(
        cx,
        vec![viewer_exchange(next, "hubot"), lookup(401, refused)],
    );
    let signed_in = fixture.session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(next.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_in).unwrap();

    let request = request(&fixture);
    let task = cx.update(|cx| publish(&fixture.session, &fixture.model, request, cx));
    let signed_out = fixture.session.update(cx, |session, cx| {
        session.sign_out(&AccountKey::new("github.com", "octocat"), None, cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_out);
    let error = cx.foreground_executor().block_test(task).unwrap_err();

    assert!(matches!(error, PublishError::Api(_)), "{error:?}");
    fixture.session.read_with(cx, |session, _| {
        let hubot = session.account(&AccountKey::new("github.com", "hubot"));
        assert_eq!(hubot.unwrap().status, AccountStatus::Active);
    });
}
