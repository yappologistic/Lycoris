//! Attaching a file to a comment through GitHub's attachment service: the exact
//! request gh sends, each failure read as "Open on GitHub to attach", a timeout, and an
//! Enterprise Server refused without a request. Fixtures cite gh's source (`uploads_*.json`).

use std::sync::Arc;

use bytes::Bytes;
use futures::future::BoxFuture;
use lycoris_github::{
    AttachmentFile, AttachmentKind, Client, Host, ReplayTransport, Request, Response, Secret,
    Transport, TransportError, UploadError,
};

use crate::support::{TOKEN, assert_finished, client, run};

const REPOSITORY_ID: u64 = 212_613_049;

/// A PNG's first bytes: the signature, then the start of an IHDR chunk.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

#[expect(
    clippy::unwrap_used,
    reason = "a name and bytes the upload service accepts"
)]
fn screenshot() -> AttachmentFile {
    AttachmentFile::new("shots/Screen Shot.png", Bytes::from_static(PNG)).unwrap()
}

#[test]
fn an_image_is_posted_with_gh_s_exact_query_headers_and_body() {
    let (client, replay) = client("uploads_image");
    let attachment = run(client.upload_attachment(REPOSITORY_ID, &screenshot())).unwrap();
    assert_eq!(
        attachment.url,
        "https://github.com/user-attachments/assets/2f0c6b3e-8d7a-4c1e-9a51-0d6f2b7c4e11"
    );
    assert_eq!(attachment.kind, AttachmentKind::Image);
    assert_eq!(
        attachment.markdown(),
        "![Screen Shot](https://github.com/user-attachments/assets/2f0c6b3e-8d7a-4c1e-9a51-0d6f2b7c4e11)"
    );

    let requests = replay.requests();
    let sent = &requests[0];
    assert_eq!(sent.method(), "POST");
    assert_eq!(
        sent.url().as_str(),
        "https://uploads.github.com/user-attachments/assets?name=Screen+Shot.png&content_type=image%2Fpng&repository_id=212613049"
    );
    let query: Vec<(String, String)> = sent.url().query_pairs().into_owned().collect();
    assert_eq!(
        query,
        [
            ("name".to_owned(), "Screen Shot.png".to_owned()),
            ("content_type".to_owned(), "image/png".to_owned()),
            ("repository_id".to_owned(), "212613049".to_owned()),
        ]
    );
    assert_eq!(
        sent.body_bytes().as_ref(),
        PNG,
        "the body is the file, unchanged"
    );
    let headers = sent.headers();
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["accept"], "application/vnd.github+json");
    assert_eq!(
        headers["authorization"].to_str().unwrap(),
        format!("Bearer {TOKEN}")
    );
    assert_finished(&replay);
}

#[test]
fn every_failure_keeps_the_text_and_says_open_on_github() {
    let (client, replay) = client("uploads_failures");
    let file = screenshot();
    let mut errors = Vec::new();
    for _ in 0..5 {
        errors.push(run(client.upload_attachment(REPOSITORY_ID, &file)).unwrap_err());
    }
    assert!(
        matches!(errors[0], UploadError::NoWriteAccess),
        "{:?}",
        errors[0]
    );
    assert!(
        matches!(&errors[1], UploadError::Refused { message: Some(message) } if message == "File type is not supported"),
        "{:?}",
        errors[1]
    );
    assert!(
        matches!(
            errors[2],
            UploadError::RateLimited {
                retry_after: Some(wait)
            } if wait.as_secs() == 30
        ),
        "{:?}",
        errors[2]
    );
    assert!(
        matches!(errors[3], UploadError::Failed(_)),
        "{:?}",
        errors[3]
    );
    assert!(
        matches!(errors[4], UploadError::Failed(_)),
        "{:?}",
        errors[4]
    );
    for error in &errors {
        assert!(
            error.to_string().ends_with("Open on GitHub to attach."),
            "{error}"
        );
    }
    assert_eq!(
        errors[1].to_string(),
        "GitHub refused the file: File type is not supported. Open on GitHub to attach."
    );
    assert_finished(&replay);
}

/// A transport whose every request times out.
struct TimesOut;

impl Transport for TimesOut {
    fn send(&self, _: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        Box::pin(async { Err(TransportError::Timeout("no answer in 30 s".into())) })
    }
}

#[test]
fn a_timeout_says_open_on_github() {
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        Arc::new(TimesOut),
    );
    let error = run(client.upload_attachment(REPOSITORY_ID, &screenshot())).unwrap_err();
    assert!(matches!(error, UploadError::Failed(_)), "{error:?}");
    assert_eq!(
        error.to_string(),
        "Couldn't upload the file. Open on GitHub to attach."
    );
}

#[test]
fn an_enterprise_server_is_refused_without_a_request() {
    let replay = Arc::new(ReplayTransport::new(Vec::new()));
    let client = Client::new(
        Host::new("ghe.example.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        replay.clone(),
    );
    let error = run(client.upload_attachment(REPOSITORY_ID, &screenshot())).unwrap_err();
    assert!(matches!(error, UploadError::Unsupported), "{error:?}");
    assert!(replay.requests().is_empty());
}
