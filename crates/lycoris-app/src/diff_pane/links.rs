//! Where the diff menu's "Open on GitHub at this line" goes: the file's page at a commit,
//! scrolled to a line.

use std::fmt::Write as _;

use bstr::BStr;
use lycoris_git::{Oid, RemoteRepo};

/// `https://<host>/<owner>/<repo>/blob/<commit>/<path>#L<line>`, with every path segment
/// percent-encoded (RFC 3986: anything but unreserved characters), so spaces, `#`, `?` and
/// non-ASCII names survive. The commit is a full SHA, which GitHub resolves without a branch.
pub(crate) fn blob_url(remote: &RemoteRepo, commit: Oid, path: &BStr, line: u32) -> String {
    format!("{}#L{line}", file_url(remote, commit, path))
}

/// The file's page at a commit, at its top: [`blob_url`] without a line. Where a file
/// menu's "Open on GitHub" goes when no line is in question.
pub(crate) fn file_url(remote: &RemoteRepo, commit: Oid, path: &BStr) -> String {
    let encoded = path
        .split(|&byte| byte == b'/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/");
    format!(
        "https://{}/{}/{}/blob/{commit}/{encoded}",
        remote.host, remote.owner, remote.name
    )
}

/// One path segment with every byte outside RFC 3986's unreserved set as `%XX`.
fn encode_segment(segment: &[u8]) -> String {
    let mut out = String::with_capacity(segment.len());
    for &byte in segment {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".into(),
            owner: "octo".into(),
            name: "repo".into(),
        }
    }

    #[test]
    fn blob_urls_name_the_commit_path_and_line() {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        assert_eq!(
            blob_url(&remote(), oid, BStr::new("src/main.rs"), 42),
            format!("https://github.com/octo/repo/blob/{oid}/src/main.rs#L42")
        );
    }

    #[test]
    fn a_file_url_is_the_blob_url_without_a_line() {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        assert_eq!(
            file_url(&remote(), oid, BStr::new("docs/my notes.md")),
            format!("https://github.com/octo/repo/blob/{oid}/docs/my%20notes.md")
        );
    }

    #[test]
    fn path_segments_are_percent_encoded_but_slashes_kept() {
        let oid: Oid = "cd".repeat(20).parse().unwrap();
        assert_eq!(
            blob_url(&remote(), oid, BStr::new("docs/my notes#1?.md"), 1),
            format!("https://github.com/octo/repo/blob/{oid}/docs/my%20notes%231%3F.md#L1")
        );
        assert_eq!(
            blob_url(&remote(), oid, BStr::new("ü/a+b~c.txt"), 3),
            format!("https://github.com/octo/repo/blob/{oid}/%C3%BC/a%2Bb~c.txt#L3")
        );
    }
}
