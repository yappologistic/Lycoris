//! Path segments in REST URLs: a workflow file, a raw file or a repository owner or name
//! with a `..` segment is refused before any request.

use std::sync::Arc;

use lycoris_github::{Client, Host, ReplayTransport, RepoRef, Secret};

use crate::support::{TOKEN, run};

fn empty_client() -> (Client, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
    let host = Host::new("github.com").unwrap();
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    (client, replay)
}

#[test]
fn workflow_file_rejects_dotdot_segments() {
    let (client, replay) = empty_client();
    let repo = RepoRef::new("octocat", "Hello-World");
    let _ = run(client.workflow_file(&repo, "../../../../user"));
    let paths: Vec<String> = replay
        .requests()
        .iter()
        .map(|req| req.url().path().to_owned())
        .collect();
    assert!(
        paths.is_empty(),
        "workflow_file must reject `.`/`..`/empty path segments before sending a request (like file_at), but sent: {paths:?}"
    );
}

#[test]
fn raw_file_rejects_dotdot_segments() {
    let (client, replay) = empty_client();
    let repo = RepoRef::new("octocat", "Hello-World");
    let _ = run(client.raw_file(&repo, "abc1234", "../../../../user", 1024));
    let paths: Vec<String> = replay
        .requests()
        .iter()
        .map(|req| req.url().path().to_owned())
        .collect();
    assert!(
        paths.is_empty(),
        "raw_file must reject `.`/`..`/empty path segments before sending a request (like file_at), but sent: {paths:?}"
    );
}

#[test]
fn rest_client_rejects_dotdot_repo_owner_or_name() {
    let (client, replay) = empty_client();
    let repo = RepoRef::new("..", "user");
    let _ = run(client.workflow_run(&repo, 1, None));
    let paths: Vec<String> = replay
        .requests()
        .iter()
        .map(|req| req.url().path().to_owned())
        .collect();
    assert!(
        paths.is_empty(),
        "REST client must reject `.`/`..` in repo owner/name instead of silently dropping them and shifting path segments, but sent: {paths:?}"
    );
}
