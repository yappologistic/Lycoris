//! Pasted GitHub links: which item of the repository a URL names.
//!
//! Recognized paths, after `https://<host>/<owner>/<repo>`:
//!
//! | Path | Item |
//! |---|---|
//! | `/pull/<n>` (and `/pull/<n>/files`, …) | pull request `n` |
//! | `/issues/<n>` | issue `n` |
//! | `/actions/runs/<id>` (and `…/job/<id>`) | the workflow run, at that job's log |
//! | `/commit/<sha>` | the commit |
//! | `/tree/<branch>` | the branch (slashes allowed) |
//! | `/blob/<ref>/<path>#L<n>` | the file, at line `n` when given |
//!
//! A ref in `/tree/` and `/blob/` may itself contain slashes, so the caller resolves the
//! ambiguity against the repository's branch and tag names ([`Link::Tree`] and [`Link::Blob`]
//! keep the raw rest of the path).

/// What a GitHub URL points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    /// A pull request by number.
    Pull(u64),
    /// An issue by number.
    Issue(u64),
    /// A workflow run, with the job whose log a `/job/<id>` link names.
    Run {
        /// The run's id.
        run: u64,
        /// The job's id.
        job: Option<u64>,
    },
    /// A commit by (possibly abbreviated) id.
    Commit(String),
    /// `/tree/<rest>`: a branch or tag name, which may contain slashes.
    Tree(String),
    /// `/blob/<rest>`: a ref, then a path; `line` from a `#L<n>` fragment.
    Blob {
        /// Everything after `/blob/`, without the fragment: `<ref>/<path>`.
        rest: String,
        /// The line of `#L12` or `#L12-L20` (the first).
        line: Option<u32>,
    },
}

/// A GitHub URL split into its repository and what it points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitHubUrl {
    /// The host, lower case.
    pub(crate) host: String,
    /// The owner, as written.
    pub(crate) owner: String,
    /// The repository name, as written, without `.git`.
    pub(crate) repo: String,
    /// What the URL names.
    pub(crate) link: Link,
}

/// Parses `text` as a link into a repository on a GitHub host (`https://` or `http://`, any
/// host: Enterprise hosts look the same). `None` for anything else.
pub(crate) fn parse(text: &str) -> Option<GitHubUrl> {
    let rest = text
        .trim()
        .strip_prefix("https://")
        .or_else(|| text.trim().strip_prefix("http://"))?;
    let (rest, fragment) = match rest.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (rest, None),
    };
    let rest = rest.split(['?']).next().unwrap_or(rest);
    let mut parts = rest.splitn(5, '/');
    let host = parts.next()?.to_ascii_lowercase();
    // `.` and `..` are no owner or name: the URL builder drops them, which would shift the
    // segments after them into the owner and name.
    let named = |part: &&str| !part.is_empty() && !matches!(*part, "." | "..");
    let owner = parts.next().filter(named)?.to_owned();
    let repo = Some(parts.next()?.trim_end_matches(".git"))
        .filter(named)?
        .to_owned();
    let kind = parts.next()?;
    let tail = parts.next().unwrap_or("").trim_end_matches('/');
    let link = match kind {
        "pull" => Link::Pull(tail.split('/').next()?.parse().ok()?),
        "issues" => Link::Issue(tail.split('/').next()?.parse().ok()?),
        "actions" => run_link(tail)?,
        "commit" => {
            let sha = tail.split('/').next()?;
            is_hex(sha).then(|| Link::Commit(sha.to_owned()))?
        }
        "tree" if !tail.is_empty() => Link::Tree(percent_decode(tail)),
        "blob" if tail.contains('/') => Link::Blob {
            rest: percent_decode(tail),
            line: fragment.and_then(line_fragment),
        },
        _ => return None,
    };
    Some(GitHubUrl {
        host,
        owner,
        repo,
        link,
    })
}

/// The run that `runs/<id>` or `runs/<id>/job/<id>` (what follows `/actions/`) names;
/// `None` for other Actions pages (a workflow's run list).
fn run_link(tail: &str) -> Option<Link> {
    let mut parts = tail.split('/');
    if parts.next()? != "runs" {
        return None;
    }
    let run = parts.next()?.parse().ok()?;
    let job = match (parts.next(), parts.next()) {
        (Some("job"), Some(job)) => Some(job.parse().ok()?),
        _ => None,
    };
    Some(Link::Run { run, job })
}

/// Whether `text` is 4 to 40 hexadecimal digits: an object id or a prefix of one.
pub(crate) fn is_hex(text: &str) -> bool {
    (4..=40).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The first line of a `L12` or `L12-L20` fragment.
fn line_fragment(fragment: &str) -> Option<u32> {
    let digits: String = fragment
        .strip_prefix('L')?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|&line| line > 0)
}

/// Decodes `%XX` escapes (GitHub encodes spaces and non-ASCII names in paths); malformed
/// escapes are kept as written.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        let (value, width) = escaped.map_or((byte, 1), |value| (value, 3));
        decoded.push(value);
        index += width;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Splits `/tree/` or `/blob/` `rest` into a ref and what follows it, choosing the longest
/// leading run of segments that `is_ref` accepts (so `feature/x/src/a.rs` with a branch
/// `feature/x` gives `("feature/x", "src/a.rs")`). Without a known ref the first segment is
/// taken as the ref.
pub(crate) fn split_ref(rest: &str, is_ref: impl Fn(&str) -> bool) -> (&str, &str) {
    let boundaries = rest
        .match_indices('/')
        .map(|(index, _)| index)
        .chain([rest.len()]);
    let mut best = None;
    for end in boundaries {
        if is_ref(&rest[..end]) {
            best = Some(end);
        }
    }
    let end = best.unwrap_or_else(|| rest.find('/').unwrap_or(rest.len()));
    (&rest[..end], rest[end..].trim_start_matches('/'))
}

/// `path` as a path inside the repository: `.` and empty segments dropped and each `..`
/// taking back the segment before it. `None` when it would leave the repository (a `..`
/// with nothing left to take back), names nothing, or holds a backslash or NUL, which a
/// GitHub path never does but a crafted link could. A pasted link's path is only ever
/// joined to the repository's directory after this.
pub(crate) fn repository_path(path: &str) -> Option<String> {
    if path.contains(['\\', '\0']) {
        return None;
    }
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop()?;
            }
            name => kept.push(name),
        }
    }
    (!kept.is_empty()).then(|| kept.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_paths_stay_inside_the_repository() {
        assert_eq!(
            repository_path("src/main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            repository_path("src/./bin/../main.rs").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(repository_path("//src//a.rs/").as_deref(), Some("src/a.rs"));
        for escaping in [
            "../etc/hosts",
            "../../etc/hosts",
            "src/../../etc/hosts",
            "a/b/../../..",
            "..",
            "",
            ".",
            "src/..",
            "src\\..\\..\\x",
            "a\0b",
        ] {
            assert_eq!(repository_path(escaping), None, "{escaping:?}");
        }
    }

    /// `.` and `..` are never an owner or a name, also once `.git` is cut off.
    #[test]
    fn dot_segments_are_no_owner_or_name() {
        for url in [
            "https://github.com/../user/actions/runs/1",
            "https://github.com/./user/pull/1",
            "https://github.com/ada/../pull/1",
            "https://github.com/ada/./issues/2",
            "https://github.com/ada/..git/pull/3",
            "https://github.com/ada/.git/pull/3",
        ] {
            assert!(parse(url).is_none(), "{url}");
        }
        assert!(parse("https://github.com/ada/.github/pull/3").is_some());
        assert!(parse("https://github.com/ada/widgets.git/pull/3").is_some());
    }

    #[track_caller]
    fn link(url: &str) -> Option<Link> {
        parse(url).map(|parsed| parsed.link)
    }

    #[test]
    fn pull_request_links_with_and_without_tabs() {
        let parsed = parse("https://github.com/Owner/Repo/pull/123").unwrap();
        assert_eq!(parsed.host, "github.com");
        assert_eq!(
            (parsed.owner.as_str(), parsed.repo.as_str()),
            ("Owner", "Repo")
        );
        assert_eq!(parsed.link, Link::Pull(123));
        assert_eq!(
            link("https://github.com/o/r/pull/7/files?w=1"),
            Some(Link::Pull(7))
        );
        assert_eq!(link("https://github.com/o/r/pull/x"), None);
    }

    #[test]
    fn commit_tree_and_blob_links() {
        assert_eq!(
            link("https://github.com/o/r/commit/0123abcd"),
            Some(Link::Commit("0123abcd".into()))
        );
        assert_eq!(link("https://github.com/o/r/commit/zzz"), None);
        assert_eq!(
            link("https://github.com/o/r/tree/feature/x"),
            Some(Link::Tree("feature/x".into()))
        );
        assert_eq!(
            link("https://ghe.example.com/o/r/blob/main/src/a%20b.rs#L12-L20"),
            Some(Link::Blob {
                rest: "main/src/a b.rs".into(),
                line: Some(12)
            })
        );
        assert_eq!(
            link("https://github.com/o/r/blob/main/README.md"),
            Some(Link::Blob {
                rest: "main/README.md".into(),
                line: None
            })
        );
    }

    #[test]
    fn issue_and_run_links() {
        assert_eq!(
            link("https://github.com/o/r/issues/4#issuecomment-1"),
            Some(Link::Issue(4))
        );
        assert_eq!(
            link("https://github.com/o/r/actions/runs/123"),
            Some(Link::Run {
                run: 123,
                job: None
            })
        );
        assert_eq!(
            link("https://github.com/o/r/actions/runs/123/job/456?pr=9"),
            Some(Link::Run {
                run: 123,
                job: Some(456)
            })
        );
        assert_eq!(
            link("https://github.com/o/r/actions/runs/123/attempts/2"),
            Some(Link::Run {
                run: 123,
                job: None
            })
        );
        assert_eq!(link("https://github.com/o/r/actions/runs/x"), None);
    }

    #[test]
    fn other_text_is_not_a_link() {
        assert_eq!(parse("github.com/o/r/pull/1"), None, "needs a scheme");
        assert_eq!(
            parse("https://github.com/o/r"),
            None,
            "the repository itself"
        );
        assert_eq!(
            parse("https://github.com/o/r/issues"),
            None,
            "the issue list"
        );
        assert_eq!(
            parse("https://github.com/o/r/actions/workflows/ci.yml"),
            None,
            "a workflow's runs"
        );
        assert_eq!(parse("main"), None);
    }

    #[test]
    fn refs_with_slashes_are_split_at_the_longest_known_ref() {
        let known = |name: &str| ["main", "feature/x"].contains(&name);
        assert_eq!(
            split_ref("feature/x/src/a.rs", known),
            ("feature/x", "src/a.rs")
        );
        assert_eq!(split_ref("main/src/a.rs", known), ("main", "src/a.rs"));
        assert_eq!(
            split_ref("v1.0/a.rs", known),
            ("v1.0", "a.rs"),
            "unknown: first segment"
        );
        assert_eq!(split_ref("feature/x", known), ("feature/x", ""));
    }

    #[test]
    fn object_ids_are_four_to_forty_hex_digits() {
        assert!(is_hex("abcd"));
        assert!(is_hex(&"f".repeat(40)));
        assert!(!is_hex("abc"));
        assert!(!is_hex("main"));
        assert!(!is_hex(&"f".repeat(41)));
    }
}
