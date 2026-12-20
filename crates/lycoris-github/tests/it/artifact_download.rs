//! Downloading an artifact: the one-minute redirect followed without the token, the
//! zip streamed into the caller's sink, an expired link asked for again once, and a removed
//! artifact reported as gone.

use std::sync::Arc;

use http::StatusCode;
use http::header::AUTHORIZATION;
use lycoris_github::{
    ApiError, DOWNLOAD_CHUNK, DownloadProgress, DownloadProgressFn, DownloadSink, RepoRef,
};
use parking_lot::Mutex;

use crate::support::{assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

/// What a download handed over: every chunk's length, the bytes (kept only when asked), and
/// each progress report.
#[derive(Default)]
struct Received {
    chunk_lens: Vec<usize>,
    bytes: Vec<u8>,
    progress: Vec<DownloadProgress>,
}

fn target(
    keep_bytes: bool,
) -> (
    Arc<Mutex<Received>>,
    Box<dyn DownloadSink>,
    DownloadProgressFn,
) {
    let received = Arc::new(Mutex::new(Received::default()));
    let (for_sink, for_progress) = (received.clone(), received.clone());
    let sink = Box::new(move |chunk: &[u8]| {
        let mut received = for_sink.lock();
        received.chunk_lens.push(chunk.len());
        if keep_bytes {
            received.bytes.extend_from_slice(chunk);
        }
        Ok(())
    });
    let progress = Box::new(move |report| for_progress.lock().progress.push(report));
    (received, sink, progress)
}

#[test]
fn the_zip_follows_the_redirect_without_the_token_and_lands_in_the_sink() {
    let (api, replay) = client("actions_artifact_download");
    let (received, sink, progress) = target(true);
    let length = run(api.download_artifact(&hello(), 501, sink, progress)).unwrap();
    let received = received.lock();
    assert_eq!(length, 22);
    // An empty zip archive: its end-of-central-directory record, byte for byte.
    let mut zip = vec![80, 75, 5, 6];
    zip.resize(22, 0);
    assert_eq!(received.bytes, zip);
    assert_eq!(
        received.progress.last().copied(),
        Some(DownloadProgress {
            received: 22,
            total: Some(22)
        })
    );

    let requests = replay.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].headers().contains_key(AUTHORIZATION));
    assert_eq!(
        requests[1].url().host_str(),
        Some("productionresultssa3.blob.core.windows.net")
    );
    assert!(
        !requests[1].headers().contains_key(AUTHORIZATION),
        "the token never goes to the blob host"
    );
    assert!(!requests[1].headers().contains_key("x-github-api-version"));
    assert_finished(&replay);
}

#[test]
fn an_expired_link_is_asked_for_again_once() {
    let (api, replay) = client("actions_artifact_expired_link");
    let (received, sink, progress) = target(true);
    let length = run(api.download_artifact(&hello(), 501, sink, progress)).unwrap();
    assert_eq!(length, 22);
    let received = received.lock();
    assert_eq!(
        received.bytes.len(),
        22,
        "only the served zip reached the sink"
    );
    assert_eq!(received.chunk_lens, [22], "the refusal's XML never did");
    let hosts: Vec<bool> = replay
        .requests()
        .iter()
        .map(|request| request.headers().contains_key(AUTHORIZATION))
        .collect();
    assert_eq!(hosts, [true, false, true, false]);
    assert_finished(&replay);
}

#[test]
fn a_link_refused_twice_is_the_answer_not_a_loop() {
    let (api, replay) = client("actions_artifact_link_refused_twice");
    let (received, sink, progress) = target(true);
    let result = run(api.download_artifact(&hello(), 501, sink, progress));
    assert!(
        matches!(&result, Err(ApiError::Http { status, .. }) if *status == StatusCode::FORBIDDEN),
        "{result:?}"
    );
    assert_eq!(received.lock().chunk_lens, Vec::<usize>::new());
    assert_eq!(replay.requests().len(), 4, "one new link, never a third");
    assert_finished(&replay);
}

#[test]
fn a_removed_artifact_is_gone() {
    let (api, replay) = client("actions_artifact_gone");
    let (received, sink, progress) = target(true);
    let result = run(api.download_artifact(&hello(), 502, sink, progress));
    assert!(
        matches!(&result, Err(ApiError::Http { status, message }) if *status == StatusCode::GONE
            && message.as_deref() == Some("Artifact has expired")),
        "{result:?}"
    );
    assert_eq!(received.lock().chunk_lens, Vec::<usize>::new());
    assert_finished(&replay);
}

/// Speed: a 64 MB artifact reaches the sink as many chunks, none larger than the
/// transport's slice, with a progress report per chunk and no size cap in the way: the body
/// never has to be whole in the caller's memory.
#[test]
fn a_64_mb_artifact_reaches_the_sink_in_chunks() {
    const SIZE: usize = 64 * 1024 * 1024;
    let (api, replay) = client("actions_artifact_large");
    let (received, sink, progress) = target(false);
    let length = run(api.download_artifact(&hello(), 503, sink, progress)).unwrap();
    assert_eq!(length, SIZE as u64);
    let received = received.lock();
    assert_eq!(received.chunk_lens.len(), SIZE / DOWNLOAD_CHUNK);
    assert!(received.chunk_lens.len() > 1);
    assert_eq!(received.chunk_lens.iter().max(), Some(&DOWNLOAD_CHUNK));
    assert_eq!(received.chunk_lens.iter().sum::<usize>(), SIZE);
    assert_eq!(received.progress.len(), received.chunk_lens.len());
    assert_eq!(
        received.progress.first().copied(),
        Some(DownloadProgress {
            received: DOWNLOAD_CHUNK as u64,
            total: Some(SIZE as u64)
        })
    );
    assert_finished(&replay);
}

#[test]
fn a_sink_that_fails_ends_the_download_with_its_error() {
    let (api, replay) = client("actions_artifact_large");
    let mut taken = 0;
    let sink = Box::new(move |_: &[u8]| {
        taken += 1;
        if taken > 2 {
            Err(std::io::Error::other("no space left on device"))
        } else {
            Ok(())
        }
    });
    let result = run(api.download_artifact(&hello(), 503, sink, Box::new(|_| {})));
    let Err(ApiError::Transport(error)) = &result else {
        panic!("{result:?}");
    };
    assert_eq!(
        error.sink_failure().map(ToString::to_string).as_deref(),
        Some("no space left on device")
    );
    assert_finished(&replay);
}
