//! Web addresses on a GitHub host that Lycoris can show itself: a click on a link in a
//! comment opens the pull request, issue, commit of a pull request or workflow run in the
//! app, and only everything else in the browser.
//!
//! [`parse`] reads an address without knowing any account; [`open`] acts on it when the
//! session has an account for its host, and hands every other address to the browser.
//!
//! `…/issues/123` is what `#123` links to, and GitHub answers it for a pull request too.
//! Which one it is comes from what the app already knows (`hovercards::known_item`: a list
//! row, an open detail, an earlier answer), else from one read; the item then opens in its
//! own screen. When GitHub does not know the number either, the browser opens the address.

use gpui::{App, Global, Task, Window};
use lycoris_git::RemoteRepo;
use lycoris_state::Known;

use crate::pull_requests::OpenPullRequest;
use crate::screens::actions::OpenRun;
use crate::screens::issues::OpenIssue;
use crate::screens::pull_requests::detail::files::OpenPullCommit;
use crate::{AppState, github_status, hovercards};

/// What a web address on a GitHub host names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// `…/pull/<number>`, with the commit of `…/pull/<number>/commits/<sha>`.
    PullRequest {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The pull request's number.
        number: u64,
        /// The commit to show in its Files tab (a full id), when the address names one.
        commit: Option<String>,
    },
    /// `…/issues/<number>`: an issue, or a pull request (GitHub redirects its number).
    Item {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The number.
        number: u64,
    },
    /// `…/actions/runs/<id>`, with the job of `…/job/<id>`.
    Run {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The workflow run.
        run_id: u64,
        /// The job whose log to open.
        job_id: Option<u64>,
    },
    /// `…/commit/<sha>`: a commit of the repository.
    Commit {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The commit's id as the address has it (7 to 40 hexadecimal digits).
        sha: String,
    },
    /// `https://<host>/<login>`: a user's or organisation's page.
    User {
        /// The host.
        host: String,
        /// The login.
        login: String,
    },
}

impl Target {
    /// The host the address is on.
    pub(crate) fn host(&self) -> &str {
        match self {
            Target::PullRequest { repo, .. }
            | Target::Item { repo, .. }
            | Target::Run { repo, .. }
            | Target::Commit { repo, .. } => &repo.host,
            Target::User { host, .. } => host,
        }
    }
}

/// First path segments that are GitHub's own pages, never a login.
const RESERVED: &[&str] = &[
    "about",
    "account",
    "apps",
    "codespaces",
    "collections",
    "contact",
    "customer-stories",
    "dashboard",
    "enterprise",
    "events",
    "explore",
    "features",
    "gist",
    "issues",
    "join",
    "login",
    "logout",
    "marketplace",
    "new",
    "notifications",
    "organizations",
    "orgs",
    "pricing",
    "pulls",
    "search",
    "security",
    "sessions",
    "settings",
    "signup",
    "site",
    "sponsors",
    "stars",
    "team",
    "topics",
    "trending",
    "users",
    "watching",
];

/// What `url` names, when it is an `https` address of one of the shapes above; `None` for
/// every other address (another page of the repository, another site, another scheme).
/// A query and a fragment are ignored (`…/pull/7#issuecomment-1` names pull request 7).
pub(crate) fn parse(url: &str) -> Option<Target> {
    let rest = url.strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next()?;
    let mut segments = rest.split('/').filter(|segment| !segment.is_empty());
    let host = segments.next()?.to_ascii_lowercase();
    // `.` and `..` are no owner or name: the URL builder drops them, which would shift the
    // segments after them into the owner and name.
    let valid = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && !part.contains('%')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let owner = segments.next()?;
    let Some(name) = segments.next() else {
        let is_login = owner.len() <= 39
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !RESERVED.contains(&owner.to_ascii_lowercase().as_str());
        return is_login.then(|| Target::User {
            host,
            login: owner.to_owned(),
        });
    };
    if !valid(owner) || !valid(name) || host.contains('@') || host.contains(':') {
        return None;
    }
    let repo = RemoteRepo {
        host,
        owner: owner.to_owned(),
        name: name.to_owned(),
    };
    let number = |text: &str| text.parse::<u64>().ok().filter(|number| *number > 0);
    let is_sha = |text: &str, least: usize| {
        (least..=40).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit())
    };
    let rest: Vec<&str> = segments.collect();
    match rest.as_slice() {
        // GitHub writes a pull request's commit as `commits/<sha>` and, in the newer
        // files view, `changes/<sha>`.
        ["pull", n, "commits" | "changes", sha] if is_sha(sha, 40) => Some(Target::PullRequest {
            repo,
            number: number(n)?,
            commit: Some(sha.to_ascii_lowercase()),
        }),
        // The pull request itself, or another of its pages (files, checks, commits).
        ["pull", n, ..] => Some(Target::PullRequest {
            repo,
            number: number(n)?,
            commit: None,
        }),
        ["issues", n] => Some(Target::Item {
            repo,
            number: number(n)?,
        }),
        ["actions", "runs", id] | ["actions", "runs", id, "attempts", _] => Some(Target::Run {
            repo,
            run_id: number(id)?,
            job_id: None,
        }),
        ["actions", "runs", id, "job", job] => Some(Target::Run {
            repo,
            run_id: number(id)?,
            job_id: Some(number(job)?),
        }),
        ["commit", sha] if is_sha(sha, 7) => Some(Target::Commit {
            repo,
            sha: sha.to_ascii_lowercase(),
        }),
        _ => None,
    }
}

/// The lookup of the last clicked reference whose kind was not known (latest wins).
struct Resolving {
    /// Dropped, and so cancelled, when a later click replaces it.
    _lookup: Task<()>,
}

impl Global for Resolving {}

/// Whether the session has an account for `host`: only then can the app show its items.
fn has_account(host: &str, cx: &App) -> bool {
    AppState::global(cx)
        .session
        .read(cx)
        .account_for_host(host)
        .is_some()
}

/// Opens `url`: in the app when it names a pull request, an issue, a commit of a pull
/// request or a workflow run on a host with an account, else in the browser.
pub(crate) fn open(url: &str, window: &mut Window, cx: &mut App) {
    let target = parse(url).filter(|target| has_account(target.host(), cx));
    match target {
        Some(Target::PullRequest {
            repo,
            number,
            commit: None,
        }) => window.dispatch_action(Box::new(OpenPullRequest { repo, number }), cx),
        Some(Target::PullRequest {
            repo,
            number,
            commit: Some(oid),
        }) => window.dispatch_action(Box::new(OpenPullCommit { repo, number, oid }), cx),
        Some(Target::Item { repo, number }) => open_item(repo, number, url, cx),
        Some(Target::Run {
            repo,
            run_id,
            job_id,
        }) => window.dispatch_action(
            Box::new(OpenRun {
                repo,
                run_id,
                job_id,
            }),
            cx,
        ),
        Some(Target::Commit { .. } | Target::User { .. }) | None => {
            github_status::open_web(url, cx);
        }
    }
}

/// Opens item `number` of `repo` in the screen of its kind: at once when the kind is known,
/// else after one read; `url` in the browser when GitHub has no such item (or cannot be
/// asked).
fn open_item(repo: RemoteRepo, number: u64, url: &str, cx: &mut App) {
    let show = move |repo: RemoteRepo, is_pull: bool, cx: &mut App| {
        if is_pull {
            cx.dispatch_action(&OpenPullRequest { repo, number });
        } else {
            cx.dispatch_action(&OpenIssue { repo, number });
        }
    };
    match hovercards::known_item(&repo, number, cx) {
        Some(Known::Card(card)) => show(repo, card.kind.is_pull_request(), cx),
        Some(Known::Missing) => github_status::open_web(url, cx),
        None => {
            let read = hovercards::load_item(&repo, number, cx);
            let url = url.to_owned();
            let task = cx.spawn(async move |cx| {
                let card = read.await;
                cx.update(|cx| match card {
                    Some(card) => show(repo, card.kind.is_pull_request(), cx),
                    None => github_status::open_web(&url, cx),
                });
            });
            cx.set_global(Resolving { _lookup: task });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".into(),
            owner: "Ada".into(),
            name: "widgets.rs".into(),
        }
    }

    const BASE: &str = "https://GitHub.com/Ada/widgets.rs";

    /// `.` and `..` are never an owner or a name: `github.com/../user/actions/runs/1` would
    /// otherwise ask for the repository `user/actions`.
    #[test]
    fn dot_segments_are_no_owner_or_name() {
        for url in [
            "https://github.com/../user/actions/runs/1",
            "https://github.com/./user/pull/1",
            "https://github.com/Ada/../pull/1",
            "https://github.com/Ada/./issues/2",
            "https://github.com/../..",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
        assert!(parse("https://github.com/Ada/widgets.rs/pull/1").is_some());
        assert!(parse("https://github.com/Ada/.github/pull/1").is_some());
    }

    #[test]
    fn pull_request_addresses_name_the_pull_request_and_its_commit() {
        let pull = |commit: Option<&str>| Target::PullRequest {
            repo: repo(),
            number: 7,
            commit: commit.map(str::to_owned),
        };
        let sha = "EB1E0F751ABCEB1E0F751ABCEB1E0F751ABCEB1E";
        assert_eq!(parse(&format!("{BASE}/pull/7")), Some(pull(None)));
        assert_eq!(parse(&format!("{BASE}/pull/7/")), Some(pull(None)));
        assert_eq!(
            parse(&format!("{BASE}/pull/7#issuecomment-99")),
            Some(pull(None))
        );
        assert_eq!(parse(&format!("{BASE}/pull/7/files?w=1")), Some(pull(None)));
        assert_eq!(
            parse(&format!("{BASE}/pull/7/commits/{sha}")),
            Some(pull(Some(&sha.to_ascii_lowercase())))
        );
        assert_eq!(
            parse(&format!("{BASE}/pull/7/changes/{sha}")),
            Some(pull(Some(&sha.to_ascii_lowercase())))
        );
        // A short id cannot be opened as a commit; the pull request can.
        assert_eq!(
            parse(&format!("{BASE}/pull/7/commits/eb1e0f7")),
            Some(pull(None))
        );
    }

    #[test]
    fn issue_run_commit_and_user_addresses_are_told_apart() {
        assert_eq!(
            parse(&format!("{BASE}/issues/12#issuecomment-1")),
            Some(Target::Item {
                repo: repo(),
                number: 12
            })
        );
        assert_eq!(
            parse(&format!("{BASE}/actions/runs/900/job/31")),
            Some(Target::Run {
                repo: repo(),
                run_id: 900,
                job_id: Some(31)
            })
        );
        assert_eq!(
            parse(&format!("{BASE}/actions/runs/900/attempts/2")),
            Some(Target::Run {
                repo: repo(),
                run_id: 900,
                job_id: None
            })
        );
        assert_eq!(
            parse(&format!("{BASE}/commit/EB1E0F7")),
            Some(Target::Commit {
                repo: repo(),
                sha: "eb1e0f7".into()
            })
        );
        assert_eq!(
            parse("https://github.com/mona"),
            Some(Target::User {
                host: "github.com".into(),
                login: "mona".into()
            })
        );
    }

    #[test]
    fn everything_else_is_left_to_the_browser() {
        for other in [
            "http://github.com/Ada/widgets.rs/pull/7",
            "https://github.com/Ada/widgets.rs/pull/0",
            "https://github.com/Ada/widgets.rs/pull/x",
            "https://github.com/Ada/widgets.rs/issues",
            "https://github.com/Ada/widgets.rs/issues/12/linked",
            "https://github.com/Ada/widgets.rs/compare/main...fix",
            "https://github.com/Ada/widgets.rs/blob/main/src/lib.rs",
            "https://github.com/Ada/widgets.rs/commit/xyz1234",
            "https://github.com/Ada/widgets.rs",
            "https://github.com/settings",
            "https://github.com/orgs/ada/teams/core",
            "https://github.com/Ada/wid%67ets/pull/7",
            "https://user@github.com/Ada/widgets.rs/pull/7",
            "https://github.com",
            "mailto:ada@example.com",
            "/Ada/widgets.rs/pull/7",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }
}
