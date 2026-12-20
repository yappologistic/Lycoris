//! One side of a binary file through the contents API: raw bytes under a cap, a file over
//! the cap refused without reading on, a size alone through the object media type, and a
//! missing path. Each request names its media type in `Accept`.

use lycoris_github::{ApiError, RawFile, RepoRef};

use crate::support::{self, assert_finished, run};

const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const OLD: &str = "c3f1a7e2d4b5968a0b1c2d3e4f5a6b7c8d9e0f1a";

#[test]
fn raw_bytes_come_under_a_cap_and_sizes_come_alone() {
    let (client, replay) = support::client("raw_file");
    let repo = RepoRef::new("octocat", "Hello-World");

    let logo = run(client.raw_file(&repo, HEAD, "assets/logo mark.png", 1024)).unwrap();
    let RawFile::Bytes(bytes) = logo else {
        panic!("the PNG fits: {logo:?}");
    };
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "the file's own bytes"
    );

    let huge = run(client.raw_file(&repo, OLD, "assets/huge.png", 16)).unwrap();
    assert_eq!(huge, RawFile::TooLarge);

    let size = run(client.file_size(&repo, HEAD, "media/demo.mp4")).unwrap();
    assert_eq!(size, 5_242_880);

    let gone = run(client.raw_file(&repo, HEAD, "assets/gone.png", 1024)).unwrap_err();
    assert!(matches!(gone, ApiError::NotFound), "{gone:?}");

    assert_finished(&replay);
    let accepts: Vec<_> = replay
        .requests()
        .iter()
        .map(|request| {
            request
                .headers()
                .get(http::header::ACCEPT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(
        accepts,
        [
            "application/vnd.github.raw+json",
            "application/vnd.github.raw+json",
            "application/vnd.github.object+json",
            "application/vnd.github.raw+json",
        ]
    );
    assert!(
        replay
            .requests()
            .iter()
            .all(|request| request.body_bytes().is_empty()),
        "GETs carry no body"
    );
}

/// A path no git tree can hold (an empty segment, `.` or `..`) is not found without a
/// request, for the bytes and for the size alike: the URL builder would drop the segment
/// and read another file.
#[test]
fn a_path_with_an_empty_or_dot_segment_asks_for_nothing() {
    let replay = std::sync::Arc::new(
        lycoris_github::ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap(),
    );
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new(support::TOKEN.to_owned()),
        replay.clone(),
    );
    let repo = RepoRef::new("octocat", "Hello-World");
    for path in [
        "",
        "docs//shot.png",
        "docs/shot.png/",
        "docs/./shot.png",
        "../shot.png",
    ] {
        assert!(
            matches!(
                run(client.raw_file(&repo, HEAD, path, 1024)),
                Err(ApiError::NotFound)
            ),
            "{path:?}"
        );
        assert!(
            matches!(
                run(client.file_size(&repo, HEAD, path)),
                Err(ApiError::NotFound)
            ),
            "{path:?}"
        );
    }
    assert!(replay.requests().is_empty(), "{:?}", replay.requests());
}
