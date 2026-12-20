//! Web addresses on a GitHub host: a pull request, a branch's tree, a comparison.
//!
//! Branch names go into the path percent-encoded, keeping `/` (GitHub reads
//! `feature/login` in `tree/feature/login` as one branch name), so names with spaces,
//! `#`, `?` or non-ASCII characters still land on the right page.

use std::fmt::Write as _;

use lycoris_git::RemoteRepo;
use lycoris_github::RepoRef;

/// `https://<host>/<owner>/<name>`.
pub(crate) fn repository(host: &str, repo: &RepoRef) -> String {
    format!(
        "https://{host}/{}/{}",
        encode(&repo.owner),
        encode(&repo.name)
    )
}

/// The branch's files: `…/tree/<branch>`.
pub(crate) fn tree(host: &str, repo: &RepoRef, branch: &str) -> String {
    format!("{}/tree/{}", repository(host, repo), encode(branch))
}

/// The comparison GitHub offers to open a pull request from: `…/compare/<base>...<head>`.
/// `head` is `branch`, or `owner:branch` for a branch in a fork.
pub(crate) fn compare(host: &str, repo: &RepoRef, base: &str, head: &str) -> String {
    format!(
        "{}/compare/{}...{}",
        repository(host, repo),
        encode(base),
        encode(head)
    )
}

/// The comparison of `head` with the repository's default branch, which GitHub picks:
/// `…/compare/<head>`.
pub(crate) fn compare_with_default(host: &str, repo: &RepoRef, head: &str) -> String {
    format!("{}/compare/{}", repository(host, repo), encode(head))
}

/// The repository and number of a pull request's page,
/// `https://<host>/<owner>/<name>/pull/<number>`, or `None` for any other address.
pub(crate) fn parse_pull(url: &str) -> Option<(RemoteRepo, u64)> {
    let rest = url.strip_prefix("https://")?;
    let mut parts = rest.split('/');
    let (host, owner, name) = (parts.next()?, parts.next()?, parts.next()?);
    let (Some("pull"), Some(number), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let number = number.parse().ok().filter(|number| *number > 0)?;
    let valid = |part: &str| !part.is_empty() && !part.contains(['?', '#', '%']);
    (valid(host) && valid(owner) && valid(name)).then(|| {
        let repo = RemoteRepo {
            host: host.to_ascii_lowercase(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        };
        (repo, number)
    })
}

/// Percent-encodes everything but unreserved characters (RFC 3986), `/` and `:` (which
/// separates a fork's owner from its branch in a comparison).
fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_requests_page_names_its_repository_and_number() {
        let (repo, number) =
            parse_pull("https://github.com/octocat/Hello-World/pull/1347").unwrap();
        assert_eq!(
            (
                repo.host.as_str(),
                repo.owner.as_str(),
                repo.name.as_str(),
                number
            ),
            ("github.com", "octocat", "Hello-World", 1347)
        );
        for other in [
            "https://github.com/octocat/Hello-World/issues/1",
            "https://github.com/octocat/Hello-World/pull/1347/files",
            "https://github.com/octocat/Hello-World/pull/x",
            "http://github.com/octocat/Hello-World/pull/1",
            "https://github.com/octocat/Hello-World/pull/0",
        ] {
            assert_eq!(parse_pull(other), None, "{other}");
        }
    }

    #[test]
    fn branch_names_are_percent_encoded_but_keep_their_slashes() {
        let repo = RepoRef::new("ada", "widgets");
        assert_eq!(
            tree("github.com", &repo, "feature/löwe #2"),
            "https://github.com/ada/widgets/tree/feature/l%C3%B6we%20%232"
        );
        assert_eq!(
            compare("github.com", &repo, "main", "bob:fix?x"),
            "https://github.com/ada/widgets/compare/main...bob:fix%3Fx"
        );
    }
}
