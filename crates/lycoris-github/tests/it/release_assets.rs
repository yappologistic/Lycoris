//! The files of a release: an upload goes to the host's own uploads address with the token,
//! never to one an answer names; GitHub's refusals read as what to do; a broken upload's
//! leftovers are cleared; and a download follows its redirect without the token.

use std::sync::Arc;

use bytes::Bytes;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use lycoris_github::{
    ApiError, AssetError, AssetFile, AssetId, Client, Host, ManualClock, ReleaseId,
    ReplayTransport, RepoRef, Request, Scheduler, Secret, Settled, Transport as _, UploadSource,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::support::{TOKEN, assert_finished, run};

fn repo() -> RepoRef {
    RepoRef::new("octo-org", "hello-world")
}

fn over(host: &str, exchanges: Vec<Value>) -> (Client, Arc<ReplayTransport>) {
    let json = format!(r#"{{ "exchanges": {} }}"#, Value::Array(exchanges));
    let replay = Arc::new(ReplayTransport::from_json(&json).unwrap());
    let client = Client::new(
        Host::new(host).unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );
    (client, replay)
}

fn exchange(method: &str, url: &str, status: u16, body: Value) -> Value {
    let mut exchange = json!({ "request": { "method": method, "url": url },
                               "response": { "status": status } });
    exchange["response"]["body"] = body;
    exchange
}

fn asset(id: u64, name: &str, size: u64, state: &str) -> Value {
    json!({ "id": id, "name": name, "size": size, "state": state })
}

/// A source giving `pieces` one by one.
struct Pieces(Vec<&'static [u8]>);

impl UploadSource for Pieces {
    fn next_chunk(&mut self) -> std::io::Result<Option<Bytes>> {
        Ok((!self.0.is_empty()).then(|| Bytes::from_static(self.0.remove(0))))
    }
}

fn hello() -> Box<dyn UploadSource> {
    Box::new(Pieces(vec![b"hello ", b"world"]))
}

fn token_of(request: &Request) -> Option<&str> {
    request.headers().get(AUTHORIZATION)?.to_str().ok()
}

const UPLOADS: &str = "https://uploads.github.com/repos/octo-org/hello-world/releases/7/assets";
const ASSETS: &str = "https://api.github.com/repos/octo-org/hello-world/releases/7/assets";

#[test]
fn an_upload_goes_to_the_hosts_own_uploads_address_with_the_whole_file() {
    for (host, base) in [
        ("github.com", "https://uploads.github.com/"),
        ("octocorp.ghe.com", "https://uploads.octocorp.ghe.com/"),
        (
            "git.example.com:8443",
            "https://git.example.com:8443/api/uploads/",
        ),
    ] {
        let url =
            format!("{base}repos/octo-org/hello-world/releases/7/assets?name=my+app%26x.tar.gz");
        let stored = asset(31, "my.app.x.tar.gz", 11, "uploaded");
        let (client, replay) = over(host, vec![exchange("POST", &url, 201, stored)]);
        let file = AssetFile::new("my app&x.tar.gz", 11).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let hears = seen.clone();
        let stored = run(client.upload_release_asset(
            &repo(),
            ReleaseId(7),
            &file,
            hello(),
            Box::new(move |sent| hears.lock().push(sent)),
        ))
        .unwrap();

        assert_eq!(stored.name, "my.app.x.tar.gz", "the name GitHub kept");
        assert_eq!(*seen.lock(), [6, 11]);
        let requests = replay.requests();
        assert_eq!(requests[0].body_bytes().as_ref(), b"hello world");
        assert_eq!(requests[0].headers()[CONTENT_TYPE], "application/gzip");
        assert_eq!(token_of(&requests[0]), Some(&*format!("Bearer {TOKEN}")));
        assert_finished(&replay);
    }
}

#[test]
fn githubs_refusals_say_what_to_do() {
    let url = format!("{UPLOADS}?name=app.zip");
    let taken = json!({ "message": "Validation Failed", "errors": [
        { "resource": "ReleaseAsset", "code": "already_exists", "field": "name" }
    ] });
    for (status, body, expected) in [
        (
            422,
            taken,
            "This release already has a file named app.zip. Remove that one first, or rename \
             this file.",
        ),
        (
            404,
            json!({ "message": "Not Found" }),
            "GitHub didn't take the file: uploading needs write access, and the release must \
             still exist.",
        ),
        (
            403,
            json!({ "message": "Resource not accessible by personal access token" }),
            "GitHub didn't take the file: uploading needs write access, and the release must \
             still exist.",
        ),
        (
            502,
            json!({}),
            "GitHub had a problem taking the file. Try again.",
        ),
        // A 201 for an entry that holds nothing is no upload.
        (
            201,
            asset(31, "app.zip", 0, "starter"),
            "The upload failed: GitHub answered 201 Created.",
        ),
    ] {
        let (client, replay) = over("github.com", vec![exchange("POST", &url, status, body)]);
        let file = AssetFile::new("app.zip", 11).unwrap();
        let error = run(client.upload_release_asset(
            &repo(),
            ReleaseId(7),
            &file,
            hello(),
            Box::new(|_| {}),
        ))
        .unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert_finished(&replay);
    }
}

/// An upload answered with a redirect ends there: neither the token nor the file goes on.
#[test]
fn an_upload_never_follows_a_redirect() {
    let moved = json!({
        "request": { "method": "POST", "url": format!("{UPLOADS}?name=app.zip") },
        "response": { "status": 307, "headers": { "location": "https://uploads.example.net/x" } }
    });
    let (client, replay) = over("github.com", vec![moved]);
    let file = AssetFile::new("app.zip", 11).unwrap();
    let error =
        run(client.upload_release_asset(&repo(), ReleaseId(7), &file, hello(), Box::new(|_| {})))
            .unwrap_err();
    assert!(matches!(error, AssetError::Moved), "{error:?}");
    assert_eq!(replay.requests().len(), 1);
    assert_finished(&replay);
}

#[test]
fn a_file_that_cannot_be_read_to_its_end_is_not_sent() {
    struct Changed;
    impl UploadSource for Changed {
        fn next_chunk(&mut self) -> std::io::Result<Option<Bytes>> {
            Err(std::io::Error::other(
                "app.zip changed while it was uploading",
            ))
        }
    }
    let (client, replay) = over("github.com", Vec::new());
    let file = AssetFile::new("app.zip", 11).unwrap();
    let error = run(client.upload_release_asset(
        &repo(),
        ReleaseId(7),
        &file,
        Box::new(Changed),
        Box::new(|_| {}),
    ))
    .unwrap_err();
    assert_eq!(error.to_string(), "app.zip changed while it was uploading");
    assert_eq!(replay.requests().len(), 0);
}

#[test]
fn an_unfinished_upload_is_cleared_and_one_that_arrived_is_recognised() {
    let list = format!("{ASSETS}?per_page=100");
    let file = AssetFile::new("app.zip", 11).unwrap();
    let settled = |exchanges: Vec<Value>| {
        let (client, replay) = over("github.com", exchanges);
        let settled = run(client.settle_asset(&repo(), ReleaseId(7), &file)).unwrap();
        assert_finished(&replay);
        settled
    };
    let deleted = json!({
        "request": { "method": "DELETE",
            "url": "https://api.github.com/repos/octo-org/hello-world/releases/assets/31" },
        "response": { "status": 204 }
    });
    let other = asset(30, "notes.txt", 11, "uploaded");
    assert_eq!(
        settled(vec![exchange("GET", &list, 200, json!([other]))]),
        Settled::Free
    );
    assert_eq!(
        settled(vec![
            exchange(
                "GET",
                &list,
                200,
                json!([other, asset(31, "app.zip", 0, "starter")])
            ),
            deleted
        ]),
        Settled::Free,
        "the empty entry is deleted"
    );
    assert!(matches!(
        settled(vec![exchange("GET", &list, 200, json!([asset(31, "app.zip", 11, "uploaded")]))]),
        Settled::Arrived(stored) if stored.id == AssetId(31)
    ));
    assert_eq!(
        settled(vec![exchange(
            "GET",
            &list,
            200,
            json!([asset(31, "app.zip", 12, "uploaded")])
        )]),
        Settled::Taken,
        "another file is never deleted"
    );
}

/// The token goes to the API, also when the API redirects to itself (a renamed repository),
/// and never to the storage host a file really comes from, whatever the answer names.
#[test]
fn a_download_leaves_the_token_at_the_api() {
    let api = "https://api.github.com/repos/octo-org/hello-world/releases/assets/31";
    let renamed = "https://api.github.com/repositories/9/releases/assets/31";
    let redirect = |from: &str, to: &str| {
        json!({ "request": { "method": "GET", "url": from },
                "response": { "status": 302, "headers": { "location": to } } })
    };
    for storage in [
        "https://release-assets.githubusercontent.com/f?sig=abc",
        // Near misses of the API's own address.
        "https://api.github.com.example.net/f",
        "https://api.github.com:444/f",
    ] {
        let (client, replay) = over(
            "github.com",
            vec![
                redirect(api, renamed),
                redirect(renamed, storage),
                json!({ "request": { "method": "GET", "url": storage },
                        "response": { "status": 200, "body_text": "contents" } }),
            ],
        );
        let taken = Arc::new(Mutex::new(Vec::new()));
        let sink = taken.clone();
        let length = run(client.download_release_asset(
            &repo(),
            AssetId(31),
            Box::new(move |chunk: &[u8]| {
                sink.lock().extend_from_slice(chunk);
                Ok(())
            }),
            Box::new(|_| {}),
        ))
        .unwrap();
        assert_eq!((length, &**taken.lock()), (8, &b"contents"[..]));
        let requests = replay.requests();
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(token_of(&requests[0]), Some(&*bearer));
        assert_eq!(requests[0].headers()[ACCEPT], "application/octet-stream");
        assert_eq!(token_of(&requests[1]), Some(&*bearer));
        assert_eq!(token_of(&requests[2]), None, "{storage}");
        assert_finished(&replay);
    }

    let (client, replay) = over(
        "github.com",
        vec![redirect(
            api,
            "http://release-assets.githubusercontent.com/f",
        )],
    );
    let refused = run(client.download_release_asset(
        &repo(),
        AssetId(31),
        Box::new(|_: &[u8]| Ok(())),
        Box::new(|_| {}),
    ));
    assert!(matches!(refused, Err(ApiError::Http { .. })), "{refused:?}");
    assert_finished(&replay);
}

/// Never finishes an upload; everything else goes to the replay.
struct Endless(Arc<ReplayTransport>);
impl lycoris_github::Transport for Endless {
    fn send(
        &self,
        request: Request,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        self.0.send(request)
    }
    fn upload(
        &self,
        _: Request,
        _: Box<dyn UploadSource>,
        _: u64,
        _: lycoris_github::UploadProgressFn,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        Box::pin(std::future::pending())
    }
}

/// On a server whose uploads share the API's host, a comment does not wait for a large file.
#[test]
fn a_running_upload_does_not_hold_up_other_writes() {
    let base = "https://git.example.com/api";
    let upload = format!("{base}/uploads/x");
    let comment = format!("{base}/v3/comments");
    let replay = Arc::new(
        ReplayTransport::from_json(
            &json!({ "exchanges": [exchange("POST", &comment, 201, json!({}))] }).to_string(),
        )
        .unwrap(),
    );
    let scheduler = Scheduler::new(
        Arc::new(Endless(replay.clone())),
        ManualClock::starting_at(chrono::Utc::now()),
    );
    let post = |url: &str| Request::new(http::Method::POST, url.parse().unwrap(), "POST /x");
    let mut uploading = scheduler.upload(post(&upload), hello(), 11, Box::new(|_| {}));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(uploading.as_mut().poll(&mut context).is_pending());
    let answer = run(scheduler.send(post(&comment))).unwrap();
    assert_eq!(answer.status, http::StatusCode::CREATED);
    assert_finished(&replay);
}
