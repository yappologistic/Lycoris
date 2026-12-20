//! The blame sheet's permalink (`Ctrl+Alt+C`): the file's page on GitHub at the blamed
//! commit, with the selected lines.
//!
//! The link always names the commit, never a branch: it keeps pointing at these lines
//! whatever is pushed later. A commit that no remote branch has yet gives a link that works
//! only after a push, which the toast says.

use std::fmt::Write as _;
use std::ops::RangeInclusive;

use bstr::BStr;
use lycoris_git::{Oid, RemoteRepo};

/// The toast after copying a link to a commit the remote has.
pub(crate) const COPIED: &str = "Copied the link to these lines";

/// The toast after copying a link to a commit that is not on any remote branch.
pub(crate) const COPIED_NOT_PUSHED: &str =
    "Copied the link. Not on GitHub yet; the link works after you push";

/// `https://<host>/<owner>/<name>/blob/<commit>/<path>#L<first>[-L<last>]` for 1-based
/// `lines` (both ends included), with every path segment percent-encoded (RFC 3986: anything
/// but unreserved characters).
pub(crate) fn permalink(
    remote: &RemoteRepo,
    commit: Oid,
    path: &BStr,
    lines: &RangeInclusive<u32>,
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
    let _ = write!(url, "#L{}", lines.start());
    if lines.end() > lines.start() {
        let _ = write!(url, "-L{}", lines.end());
    }
    url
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
    fn the_link_names_the_full_commit_and_the_line_range() {
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        assert_eq!(
            permalink(&remote(), oid, BStr::new("src/main.rs"), &(12..=18)),
            format!("https://github.com/octo/repo/blob/{oid}/src/main.rs#L12-L18")
        );
        assert_eq!(
            permalink(&remote(), oid, BStr::new("src/main.rs"), &(7..=7)),
            format!("https://github.com/octo/repo/blob/{oid}/src/main.rs#L7")
        );
    }

    #[test]
    fn path_segments_are_encoded_and_slashes_kept() {
        let oid: Oid = "cd".repeat(20).parse().unwrap();
        assert_eq!(
            permalink(&remote(), oid, BStr::new("docs/my notes#1?.md"), &(1..=2)),
            format!("https://github.com/octo/repo/blob/{oid}/docs/my%20notes%231%3F.md#L1-L2")
        );
        let enterprise = RemoteRepo {
            host: "git.example.invalid".into(),
            owner: "team".into(),
            name: "tool".into(),
        };
        assert_eq!(
            permalink(&enterprise, oid, BStr::new("ü.txt"), &(3..=3)),
            format!("https://git.example.invalid/team/tool/blob/{oid}/%C3%BC.txt#L3")
        );
    }
}
