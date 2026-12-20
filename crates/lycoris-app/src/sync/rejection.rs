//! A refused push as a banner with the next step.
//!
//! The engine classifies the refusal ([`RejectReason`]); this module turns it into plain
//! words and the button that helps: Pull for a remote that moved on (with "Replace anyway…"
//! when a force push met commits never integrated locally; "Force push…" instead when the
//! branch pulls from somewhere else, as in a fork), Fetch for a stale lease, Sign in
//! again for a token without the `workflow` scope, Open for the page GitHub links to (a
//! rule), for detected secrets the list of them with "Remove from commits" and "Bypass…"
//! (`super::push_protection`), and for a refused private email address "Use my noreply
//! address" with "Fix the refused commits" (`super::private_email`). git's and the remote's
//! raw output stay behind "Details".
//!
//! The banner is scoped to the repository and replaced by the next push's outcome; the stale
//! lease banner also goes once a fetch moves the remote-tracking branch it was about, and a
//! banner whose next step is Pull goes once a pull brings the remote's commits in.

use lycoris_git::{HookSide, RejectReason, detected_secrets};
use lycoris_state::{NewNotice, NoticeAction, NoticeCenter, Placement};
use lycoris_store::{AccountKey, RepoId};

use super::push_protection;

/// The name of the custom notice action that pulls the current branch.
pub(crate) const PULL_ACTION: &str = "Pull";

/// The name of the custom notice action that fetches the repository.
pub(crate) const FETCH_ACTION: &str = "Fetch";

/// The name of the custom notice action that opens the explicit "replace the commits you
/// haven't integrated" confirmation.
pub(crate) const REPLACE_ACTION: &str = "Replace anyway…";

/// The name of the custom notice action that opens the force-push review, for a refused push
/// that no pull can answer.
pub(crate) const FORCE_PUSH_ACTION: &str = "Force push…";

/// The name of the custom notice action that sets this repository's commit address to the
/// account's noreply address, after asking.
pub(crate) const NOREPLY_ACTION: &str = "Use my noreply address";

/// The name of the custom notice action that re-authors the commits GitHub refused for
/// their private email address.
pub(crate) const FIX_COMMITS_ACTION: &str = "Fix the refused commits";

/// The banner title prefix every push rejection shares, so the next push can clear the
/// previous one.
const TITLE_PREFIX: &str = "Push rejected";

/// The banner title of a push refused for a private email address (GH007).
pub(crate) const PRIVATE_EMAIL_TITLE: &str =
    "GitHub refused the push because a commit uses your private email.";

/// What the banner needs besides the reason.
#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    /// The remote the push went to (`origin`).
    pub(crate) remote: String,
    /// The account bound to the remote's host, for "Sign in again".
    pub(crate) account: Option<AccountKey>,
    /// The push was a force push with lease: a remote that moved refused the lease.
    pub(crate) forced: bool,
}

/// The banner for a push `reason` refused.
pub(crate) fn notice(reason: &RejectReason, context: &Context) -> NewNotice {
    let remote = &context.remote;
    let banner = |title: String| NewNotice::error(title).placement(Placement::Banner);
    match reason {
        RejectReason::NonFastForward if context.forced => banner(format!(
            "{TITLE_PREFIX}: {remote} changed since your last fetch. Fetch and look at the new \
             commits before forcing."
        ))
        .action(NoticeAction::Custom(FETCH_ACTION.into())),
        RejectReason::NonFastForward => banner(format!(
            "{TITLE_PREFIX}: {remote} has commits you don't have. Pull, then push again."
        ))
        .primary(NoticeAction::Custom(PULL_ACTION.into())),
        RejectReason::Unintegrated { commits } => banner(format!(
            "{TITLE_PREFIX}: {remote} has commits you haven't integrated. Pull them, or \
             replace them on purpose."
        ))
        .detail(super::force_push::replaced_detail(commits))
        .primary(NoticeAction::Custom(PULL_ACTION.into()))
        .action(NoticeAction::Custom(REPLACE_ACTION.into())),
        RejectReason::WorkflowScope => {
            let notice = banner(format!(
                "{TITLE_PREFIX}: pushing workflow files needs the workflow permission."
            ));
            match &context.account {
                Some(account) => notice.action(NoticeAction::SignIn(account.clone())),
                None => notice,
            }
        }
        RejectReason::Protected { message } => with_link(
            banner(format!(
                "{TITLE_PREFIX}: a branch rule on {remote} refuses this change."
            ))
            .detail(message.clone()),
            message,
        ),
        RejectReason::PushProtection { message } => {
            let title = format!("{TITLE_PREFIX}: {remote} found a secret in the pushed commits.");
            let secrets = detected_secrets(message);
            if secrets.is_empty() {
                // A report this app cannot read: GitHub's own words and its link.
                with_link(banner(title).detail(message.clone()), message)
            } else {
                let notice = banner(title)
                    .detail(push_protection::panel(&secrets))
                    .primary(NoticeAction::Custom(push_protection::REMOVE_ACTION.into()));
                if push_protection::can_bypass(&secrets) {
                    notice.action(NoticeAction::Custom(push_protection::BYPASS_ACTION.into()))
                } else {
                    with_link(notice, message)
                }
            }
        }
        RejectReason::PrivateEmail { message } => banner(PRIVATE_EMAIL_TITLE.to_owned())
            .detail(message.clone())
            .primary(NoticeAction::Custom(NOREPLY_ACTION.into()))
            .action(NoticeAction::Custom(FIX_COMMITS_ACTION.into())),
        RejectReason::Hook {
            side: HookSide::Local,
            output,
        } => banner(format!("{TITLE_PREFIX}: the pre-push hook failed."))
            .detail(output.clone())
            .action(NoticeAction::CopyDetails),
        RejectReason::Hook {
            side: HookSide::Remote,
            output,
        } => banner(format!("{TITLE_PREFIX}: a hook on {remote} refused it."))
            .detail(output.clone())
            .action(NoticeAction::CopyDetails),
        RejectReason::Other { output } => banner(format!("{TITLE_PREFIX} by {remote}."))
            .detail(output.clone())
            .action(NoticeAction::CopyDetails),
    }
}

/// Adds an Open button for the first web link in the remote's `message` (the rule or the
/// unblock page GitHub prints), or Copy details when it has none.
fn with_link(notice: NewNotice, message: &str) -> NewNotice {
    match first_link(message) {
        Some(url) => notice.action(NoticeAction::Open(url.into())),
        None => notice.action(NoticeAction::CopyDetails),
    }
}

/// The first `https://` link in `text`, without trailing punctuation.
fn first_link(text: &str) -> Option<&str> {
    let start = text.find("https://")?;
    let rest = &text[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')'))
        .unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(['.', ',', ';', ':']))
}

/// Posts the banner for `reason` in repository `repo`, replacing an earlier push rejection.
pub(crate) fn post(
    notices: &mut NoticeCenter,
    repo: RepoId,
    reason: &RejectReason,
    context: &Context,
    cx: &mut gpui::Context<'_, NoticeCenter>,
) {
    clear(notices, repo, cx);
    if let RejectReason::PushProtection { message } = reason {
        push_protection::remember(repo, detected_secrets(message), cx);
    }
    notices.post(notice(reason, context).scope(repo), cx);
}

/// Posts the banner for a push that `destination` on `remote` refused because it has commits
/// the local branch lacks, when the local branch pulls from another branch (one in a fork
/// that follows the original repository). A pull brings in nothing of what is there, so the
/// next step is the force-push review: what is there is usually the branch's own earlier
/// commits, rewritten since.
pub(crate) fn post_apart(
    notices: &mut NoticeCenter,
    repo: RepoId,
    destination: &str,
    remote: &str,
    cx: &mut gpui::Context<'_, NoticeCenter>,
) {
    clear(notices, repo, cx);
    let notice = NewNotice::error(format!(
        "{TITLE_PREFIX}: {destination} on {remote} has commits you don't have, and this branch \
         doesn't pull from it. Review them, then force push to replace them."
    ))
    .placement(Placement::Banner)
    .action(NoticeAction::Custom(FORCE_PUSH_ACTION.into()));
    notices.post(notice.scope(repo), cx);
}

/// Dismisses the push-rejection banners of `repo`: the push they were about went through or
/// was replaced.
pub(crate) fn clear(
    notices: &mut NoticeCenter,
    repo: RepoId,
    cx: &mut gpui::Context<'_, NoticeCenter>,
) {
    notices.dismiss_where(
        |notice| {
            notice.scope == Some(repo)
                && notice.placement == Placement::Banner
                && (notice.title.starts_with(TITLE_PREFIX)
                    || notice.title.as_ref() == PRIVATE_EMAIL_TITLE)
        },
        cx,
    );
}

/// Dismisses `repo`'s push-rejection banners whose next step was Pull ("has commits you don't
/// have", "has commits you haven't integrated"): a pull brought those commits in (or stopped
/// on their conflicts, whose own banner now says what to do), so the advice is out of date.
/// Other refusals (a rule, a secret, a hook) stay: a pull does not answer them.
pub(crate) fn clear_answered_by_pull(
    notices: &mut NoticeCenter,
    repo: RepoId,
    cx: &mut gpui::Context<'_, NoticeCenter>,
) {
    let pull = NoticeAction::Custom(PULL_ACTION.into());
    notices.dismiss_where(
        |notice| {
            notice.scope == Some(repo)
                && notice.placement == Placement::Banner
                && notice.title.starts_with(TITLE_PREFIX)
                && notice.actions.contains(&pull)
        },
        cx,
    );
}

/// The banner title prefix of a remote that can't be found, so a later fetch can clear it.
const GONE_PREFIX: &str = "Couldn't find ";

/// A fetch in `repo` failed with `error`. When a remote's repository is gone (deleted,
/// renamed away or made private), says so calmly, once: a warning banner that names the
/// remote and what may have happened, with git's words behind "Details". Auto-fetch then
/// keeps failing quietly; the banner is not posted again while it shows.
pub(crate) fn remote_gone(repo: RepoId, error: &lycoris_git::GitError, cx: &mut gpui::App) {
    let gone = lycoris_git::remotes_gone(error);
    if gone.is_empty() {
        return;
    }
    let named: Vec<&str> = gone
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty())
        .collect();
    let title = if named.is_empty() {
        format!(
            "{GONE_PREFIX}a remote of this repository. It may have been deleted, renamed or made private."
        )
    } else {
        format!(
            "{GONE_PREFIX}{} any more. It may have been deleted, renamed or made private.",
            named.join(", ")
        )
    };
    let notices = crate::AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        let shown = notices.notices().iter().any(|notice| {
            notice.scope == Some(repo)
                && notice.placement == Placement::Banner
                && notice.title.starts_with(GONE_PREFIX)
        });
        if !shown {
            notices.post(
                NewNotice::warning(title)
                    .placement(Placement::Banner)
                    .detail(error.to_string())
                    .action(NoticeAction::CopyDetails)
                    .scope(repo),
                cx,
            );
        }
    });
}

/// A fetch in `repo` went through: the "couldn't find a remote" banner is out of date.
pub(crate) fn remote_back(repo: RepoId, cx: &mut gpui::App) {
    let notices = crate::AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        notices.dismiss_where(
            |notice| {
                notice.scope == Some(repo)
                    && notice.placement == Placement::Banner
                    && notice.title.starts_with(GONE_PREFIX)
            },
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use lycoris_state::{Notice, Severity};

    fn context() -> Context {
        Context {
            remote: "origin".into(),
            account: Some(AccountKey {
                host: "github.com".into(),
                login: "someone".into(),
            }),
            forced: false,
        }
    }

    /// Two repository ids from a real app database (ids exist only through it), and the
    /// directory that holds it.
    fn repo_ids() -> (tempfile::TempDir, RepoId, RepoId) {
        let dir = tempfile::tempdir().unwrap();
        let db = lycoris_store::DataDb::open(&lycoris_store::Paths::under(dir.path())).unwrap();
        let now = chrono::Utc::now();
        let first = db.add_repo(&dir.path().join("a"), now).unwrap();
        let second = db.add_repo(&dir.path().join("b"), now).unwrap();
        (dir, first, second)
    }

    /// Posts the banner for `reason` through a real notice centre and reads it back.
    fn shown(reason: &RejectReason, cx: &mut TestAppContext) -> Notice {
        let (_dir, repo, _) = repo_ids();
        let center = cx.new(|_| NoticeCenter::new());
        center.update(cx, |center, cx| {
            post(center, repo, reason, &context(), cx);
        });
        center.read_with(cx, |center, _| {
            let [notice] = center.notices() else {
                panic!("one banner expected, got {:?}", center.notices());
            };
            assert_eq!(notice.severity, Severity::Error);
            assert_eq!(notice.placement, Placement::Banner);
            assert_eq!(notice.scope, Some(repo));
            notice.clone()
        })
    }

    #[gpui::test]
    fn each_reason_gets_its_next_step(cx: &mut TestAppContext) {
        let notice = shown(&RejectReason::NonFastForward, cx);
        assert_eq!(
            notice.title.as_ref(),
            "Push rejected: origin has commits you don't have. Pull, then push again."
        );
        assert_eq!(notice.actions, [NoticeAction::Custom(PULL_ACTION.into())]);
        assert!(
            notice.primary,
            "Pull is the next step, drawn first and filled"
        );

        let commits = vec![lycoris_git::UnintegratedCommit {
            oid: "ab".repeat(20).parse().unwrap(),
            summary: "Address review nit".into(),
            author: "Ada".into(),
        }];
        let notice = shown(&RejectReason::Unintegrated { commits }, cx);
        assert!(
            notice.title.contains("commits you haven't integrated"),
            "{}",
            notice.title
        );
        assert!(notice.primary);
        assert_eq!(
            notice.actions,
            [
                NoticeAction::Custom(PULL_ACTION.into()),
                NoticeAction::Custom(REPLACE_ACTION.into())
            ]
        );
        assert_eq!(notice.detail.as_deref(), Some("abababa Address review nit"));

        let forced = Context {
            forced: true,
            ..context()
        };
        let (_dir, repo, _) = repo_ids();
        let center = cx.new(|_| NoticeCenter::new());
        center.update(cx, |center, cx| {
            post(center, repo, &RejectReason::NonFastForward, &forced, cx);
        });
        center.read_with(cx, |center, _| {
            let notice = &center.notices()[0];
            assert!(
                notice.title.contains("changed since your last fetch"),
                "{}",
                notice.title
            );
            assert_eq!(notice.actions, [NoticeAction::Custom(FETCH_ACTION.into())]);
        });

        let notice = shown(&RejectReason::WorkflowScope, cx);
        assert!(
            notice.title.contains("workflow permission"),
            "{}",
            notice.title
        );
        assert_eq!(
            notice.actions,
            [NoticeAction::SignIn(context().account.unwrap())]
        );

        let message = "error: GH013: Repository rule violations found for refs/heads/main.\n\
                       Review all repository rules at https://github.com/o/r/rules?ref=main.";
        let notice = shown(
            &RejectReason::Protected {
                message: message.into(),
            },
            cx,
        );
        assert!(notice.title.contains("branch rule"), "{}", notice.title);
        assert_eq!(
            notice.actions,
            [NoticeAction::Open(
                "https://github.com/o/r/rules?ref=main".into()
            )]
        );
        assert!(notice.detail.unwrap().contains("GH013"));

        let notice = shown(
            &RejectReason::Hook {
                side: HookSide::Local,
                output: "nope".into(),
            },
            cx,
        );
        assert_eq!(notice.actions, [NoticeAction::CopyDetails]);
        assert_eq!(notice.detail.as_deref(), Some("nope"));
    }

    #[gpui::test]
    fn a_new_rejection_replaces_the_previous_one(cx: &mut TestAppContext) {
        let (_dir, one, two) = repo_ids();
        let center = cx.new(|_| NoticeCenter::new());
        center.update(cx, |center, cx| {
            post(center, one, &RejectReason::NonFastForward, &context(), cx);
            post(center, two, &RejectReason::NonFastForward, &context(), cx);
            post(center, one, &RejectReason::WorkflowScope, &context(), cx);
        });
        let scopes = center.read_with(cx, |center, _| {
            center
                .notices()
                .iter()
                .map(|notice| (notice.scope, notice.title.contains("workflow")))
                .collect::<Vec<_>>()
        });
        assert_eq!(scopes, [(Some(two), false), (Some(one), true)]);
        center.update(cx, |center, cx| clear(center, one, cx));
        assert_eq!(center.read_with(cx, |center, _| center.notices().len()), 1);
    }

    #[test]
    fn links_lose_trailing_punctuation() {
        assert_eq!(
            first_link("see https://github.com/o/r/security/secret-scanning/unblock-secret/2x."),
            Some("https://github.com/o/r/security/secret-scanning/unblock-secret/2x")
        );
        assert_eq!(
            first_link("(https://example.com/a)"),
            Some("https://example.com/a")
        );
        assert_eq!(first_link("no link here"), None);
    }
}
