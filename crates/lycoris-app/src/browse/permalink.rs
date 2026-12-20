//! The file viewer's permalink (`Ctrl+Alt+C`): the file's page on GitHub at the shown
//! commit, with the selected lines when there are some.
//!
//! The link always names the full commit id, never a branch: it keeps pointing at these
//! lines whatever is pushed later. A commit no remote branch has yet gives a
//! link that works only after a push, which the toast says. The same shape and wording as
//! the blame sheet's link.

use std::fmt::Write as _;
use std::ops::RangeInclusive;

use bstr::BStr;
use lycoris_git::{Oid, RemoteRepo};

/// The toast after copying a link to a commit the remote has.
pub(crate) const COPIED: &str = "Copied the link to this file";

/// The toast after copying a link to a commit that is not on any remote branch.
pub(crate) const COPIED_NOT_PUSHED: &str =
    "Copied the link. Not on GitHub yet; the link works after you push";

/// `https://<host>/<owner>/<name>/blob/<commit>/<path>[#L<first>[-L<last>]]` for 1-based
/// `lines` (both ends included), with every path segment percent-encoded (RFC 3986:
/// anything but unreserved characters).
pub(crate) fn blob_link(
    remote: &RemoteRepo,
    commit: Oid,
    path: &BStr,
    lines: Option<&RangeInclusive<u32>>,
) -> String {
    let mut url = format!(
        "https://{}/{}/{}/blob/{commit}",
        remote.host, remote.owner, remote.name
    );
    for segment in path.split(|&byte| byte == b'/') {
        url.push('/');
        for &byte in segment {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                url.push(char::from(byte));
            } else {
                // Writing to a `String` cannot fail.
                let _ = write!(url, "%{byte:02X}");
            }
        }
    }
    if let Some(lines) = lines {
        let _ = write!(url, "#L{}", lines.start());
        if lines.end() > lines.start() {
            let _ = write!(url, "-L{}", lines.end());
        }
    }
    url
}

/// `https://<host>/<owner>/<name>/tree/<commit>`: the page of a commit's files on GitHub,
/// which is what the Code screen shows while no file is open.
pub(crate) fn tree_link(remote: &RemoteRepo, commit: Oid) -> String {
    format!(
        "https://{}/{}/{}/tree/{commit}",
        remote.host, remote.owner, remote.name
    )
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
    fn the_link_names_the_full_commit_and_the_lines() {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        assert_eq!(
            blob_link(&remote(), oid, BStr::new("src/main.rs"), Some(&(12..=18))),
            format!("https://github.com/octo/repo/blob/{oid}/src/main.rs#L12-L18")
        );
        assert_eq!(
            blob_link(&remote(), oid, BStr::new("src/main.rs"), Some(&(7..=7))),
            format!("https://github.com/octo/repo/blob/{oid}/src/main.rs#L7")
        );
        assert_eq!(
            blob_link(&remote(), oid, BStr::new("logo.png"), None),
            format!("https://github.com/octo/repo/blob/{oid}/logo.png")
        );
    }

    #[test]
    fn path_segments_are_encoded_and_slashes_kept() {
        let oid: Oid = "cd".repeat(20).parse().unwrap();
        assert_eq!(
            blob_link(
                &remote(),
                oid,
                BStr::new("docs/my notes#1?.md"),
                Some(&(1..=2))
            ),
            format!("https://github.com/octo/repo/blob/{oid}/docs/my%20notes%231%3F.md#L1-L2")
        );
    }
}
