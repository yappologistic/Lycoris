//! Pieces of git's network output shared by fetch, pull and push.

use bstr::ByteSlice as _;

use crate::Oid;

/// An object id from porcelain output; the all-zero id (a ref that did not or no longer
/// exists) is `None`, as is anything unreadable.
pub(super) fn optional_oid(text: &str) -> Option<Oid> {
    if text.bytes().all(|byte| byte == b'0') {
        return None;
    }
    text.parse().ok()
}

/// The messages the remote printed (`remote: …` lines on stderr), without the prefix and the
/// padding git adds to erase progress, and without progress lines. Leading and trailing empty
/// lines are dropped; empty lines inside are kept, since remotes use them as paragraph breaks.
pub(super) fn remote_messages(stderr: &[u8]) -> Vec<String> {
    let mut messages: Vec<String> = stderr
        .split(|&byte| byte == b'\n' || byte == b'\r')
        .filter_map(|segment| segment.strip_prefix(b"remote: "))
        .map(|line| line.to_str_lossy().trim_end().to_owned())
        .filter(|line| crate::parse_progress(line).is_none())
        .filter(|line| !is_pack_summary(line))
        .collect();
    while messages.last().is_some_and(String::is_empty) {
        messages.pop();
    }
    let leading = messages.iter().take_while(|line| line.is_empty()).count();
    messages.drain(..leading);
    messages
}

/// `Total 3 (delta 0), reused 0 (delta 0), pack-reused 0`: the remote's pack statistics, which
/// are progress rather than a message for the user.
fn is_pack_summary(line: &str) -> bool {
    line.starts_with("Total ") && line.contains("(delta ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_messages_skip_progress_and_padding() {
        let stderr = b"remote: Enumerating objects: 4, done.        \n\
            remote: Counting objects:  50% (2/4)        \rremote: Counting objects: 100% (4/4), done.        \n\
            remote: Total 3 (delta 0), reused 0 (delta 0), pack-reused 0 (from 0)        \n\
            remote: \n\
            remote: Create a pull request for 'topic' on GitHub by visiting:        \n\
            remote:      https://github.com/octocat/hello/pull/new/topic        \n\
            remote: \n\
            To https://github.com/octocat/hello.git\n";
        assert_eq!(
            remote_messages(stderr),
            [
                "Create a pull request for 'topic' on GitHub by visiting:",
                "     https://github.com/octocat/hello/pull/new/topic",
            ]
        );
    }

    #[test]
    fn zero_ids_are_absent() {
        assert_eq!(optional_oid(&"0".repeat(40)), None);
        assert!(optional_oid("9b090d80ffff22e8111bd11f2dad97788ca82a9d").is_some());
        assert_eq!(optional_oid("garbage"), None);
    }
}
