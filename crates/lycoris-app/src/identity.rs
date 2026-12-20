//! What GitHub will make of the identity on a commit: whether
//! the commit email links the commit to the account, whether a co-author is someone GitHub
//! knows, and whether the signing key is one GitHub verifies.
//!
//! The account is the one the active repository's pushes use: the account the
//! repository itself is bound to, else the one for its GitHub remote
//! ([`Session::account_for_hosted`](lycoris_state::Session::account_for_hosted)).
//! What GitHub knows about it comes from [`AccountIdentities`], asked once per account per run
//! at idle after the commit box is first used ([`load_at_idle`]); the checks here are pure
//! and read only what is in memory, so the commit box computes its notes in the frame.
//!
//! Every check stays silent when it does not know enough: no account, the list not read
//! (yet, or not this token's to read), a signing key it cannot name (a GPG key configured by
//! email address or short id, which only gpg can resolve). Nothing is uploaded or
//! changed except on a click (`Use <address>` writes the repository's `user.email`).

use std::time::Duration;

use gpui::{App, AppContext as _, Entity, Global, Task};
use lycoris_git::{CoAuthor, SigningKey};
use lycoris_github::{GpgKey, is_noreply};
use lycoris_state::{AccountIdentities, AccountIdentity};
use lycoris_store::AccountKey;

use crate::AppState;
use crate::sync::private_email::noreply_address;

/// How long after the Changes screen first shows the identity reads start: long enough that
/// they never compete with the screen's own first reads.
pub(crate) const IDLE_DELAY: Duration = Duration::from_secs(2);

/// The app's [`AccountIdentities`].
struct Identities(Entity<AccountIdentities>);

impl Global for Identities {}

/// Creates the identities model.
pub(crate) fn init(cx: &mut App) {
    let state = AppState::global(cx);
    let (session, activity) = (state.session.clone(), state.github.activity.clone());
    let model = cx.new(|_| AccountIdentities::new(session, activity));
    cx.set_global(Identities(model));
}

/// The identities model, once [`init`] ran.
pub(crate) fn model(cx: &App) -> Option<Entity<AccountIdentities>> {
    cx.try_global::<Identities>().map(|global| global.0.clone())
}

/// The account bound to the active repository's GitHub remote, with its numeric id: the
/// identity the checks compare with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bound {
    pub(crate) key: AccountKey,
    pub(crate) id: u64,
}

impl Bound {
    /// The account's noreply address on its host.
    pub(crate) fn noreply(&self) -> String {
        noreply_address(&self.key.host, self.id, &self.key.login)
    }
}

/// The account commits in the active repository are pushed as, if one is signed in. The
/// remote is the one the sync service lists pull requests for, so a branch never pushed
/// (no upstream to follow) is checked too: that is when a wrong address matters most.
///
/// The repository's own binding comes first. Two clones of one GitHub repository can be
/// bound to different accounts, and each pushes as its own: looking the account up by the
/// remote alone would check, and offer the noreply address of, whichever clone was bound
/// first.
pub(crate) fn bound_account(cx: &App) -> Option<Bound> {
    let state = AppState::global(cx);
    let sync = state.sync.read(cx);
    let (host, repo) = if let Some((host, repo)) = sync.open_pulls_repository() {
        (host.to_owned(), repo.clone())
    } else {
        let target = sync.target()?;
        (target.host.clone(), target.repo.clone())
    };
    let session = state.session.read(cx);
    let workspace = state.workspace.read(cx);
    let own = workspace
        .active(cx)
        .and_then(|model| workspace.account_binding(model.read(cx).id))
        .and_then(|key| session.account(key))
        .filter(|account| account.key.host.eq_ignore_ascii_case(&host));
    let account = own.or_else(|| session.account_for_hosted(&host, &repo))?;
    let viewer = account.viewer.as_ref()?;
    Some(Bound {
        key: account.key.clone(),
        id: viewer.id,
    })
}

/// Asks GitHub about `account` after [`IDLE_DELAY`], unless this run already did. Keep the
/// task: dropping it cancels the wait.
pub(crate) fn load_at_idle(account: AccountKey, cx: &mut App) -> Option<Task<()>> {
    let model = model(cx)?;
    if model.read(cx).identity(&account).is_some() {
        return None;
    }
    let timer = cx.background_executor().timer(IDLE_DELAY);
    Some(cx.spawn(async move |cx| {
        timer.await;
        model.update(cx, |model, cx| model.load(&account, cx));
    }))
}

/// The address to offer when `email` will not link commits to the account: its noreply
/// address. `None` when it will, or when that is not known (the emails are not read, or not
/// this token's to read).
pub(crate) fn unlinked_email(
    identity: Option<&AccountIdentity>,
    account: &Bound,
    email: &str,
) -> Option<String> {
    let email = email.trim();
    if email.is_empty() || is_noreply(email, &account.key.host) {
        return None;
    }
    let emails = identity?.emails.as_ref()?;
    let linked = emails
        .iter()
        .any(|known| known.verified && known.email.eq_ignore_ascii_case(email));
    (!linked).then(|| account.noreply())
}

/// Whether GitHub will show commits signed with `key` as Unverified: it is not among the
/// account's signing keys (a revoked or non-signing GPG key does not count). `false` when the
/// keys are not known, and for a GPG key configured as anything but a long id or a
/// fingerprint: which key an email address or a short id stands for is gpg's to say, so
/// the account's list cannot be compared with it.
pub(crate) fn unverified_signature(identity: Option<&AccountIdentity>, key: &SigningKey) -> bool {
    let Some(identity) = identity else {
        return false;
    };
    match key {
        SigningKey::OpenPgp(id) => {
            GpgKey::can_compare(id)
                && identity.gpg_keys.as_ref().is_some_and(|keys| {
                    !keys
                        .iter()
                        .any(|known| known.can_sign && !known.revoked && known.matches(id))
                })
        }
        SigningKey::Ssh(public) => identity
            .ssh_signing_keys
            .as_ref()
            .is_some_and(|keys| !keys.iter().any(|known| known.matches(public))),
    }
}

/// Whether GitHub will not recognise `co_author`: its address is no noreply address of
/// `host` and belongs to none of `known` (the branch's recent authors and the repository's
/// collaborators). Only asked when the collaborators are known, so a repository without
/// GitHub marks nobody.
pub(crate) fn unknown_co_author(co_author: &CoAuthor, known: &[CoAuthor], host: &str) -> bool {
    let email = co_author.email.trim();
    !is_noreply(email, host)
        && !known
            .iter()
            .any(|person| person.email.trim().eq_ignore_ascii_case(email))
}

#[cfg(test)]
mod tests {
    use lycoris_github::{AccountEmail, SshSigningKey};

    use super::*;

    fn ada() -> Bound {
        Bound {
            key: AccountKey::new("github.com", "ada"),
            id: 1,
        }
    }

    fn identity() -> AccountIdentity {
        AccountIdentity {
            emails: Some(vec![
                AccountEmail {
                    email: "ada@example.com".to_owned(),
                    verified: true,
                    primary: true,
                },
                AccountEmail {
                    email: "ada@work.example".to_owned(),
                    verified: false,
                    primary: false,
                },
            ]),
            gpg_keys: Some(vec![GpgKey {
                key_id: "3262EFF25BA0D270".to_owned(),
                subkey_ids: Vec::new(),
                can_sign: true,
                revoked: false,
            }]),
            ssh_signing_keys: Some(vec![SshSigningKey {
                key: "ssh-ed25519 AAAAkey".to_owned(),
                title: "laptop".to_owned(),
            }]),
        }
    }

    #[test]
    fn only_a_verified_or_noreply_email_links() {
        let known = identity();
        assert_eq!(
            unlinked_email(Some(&known), &ada(), "Ada@Example.com"),
            None
        );
        assert_eq!(
            unlinked_email(Some(&known), &ada(), "ada@work.example").as_deref(),
            Some("1+ada@users.noreply.github.com"),
            "unverified"
        );
        assert!(unlinked_email(Some(&known), &ada(), "ada@elsewhere.example").is_some());
        assert_eq!(
            unlinked_email(Some(&known), &ada(), "1+ada@users.noreply.github.com"),
            None
        );
        // The emails are not known (not read, or the token may not read them).
        let hidden = AccountIdentity {
            emails: None,
            ..identity()
        };
        assert_eq!(
            unlinked_email(Some(&hidden), &ada(), "x@elsewhere.example"),
            None
        );
        assert_eq!(unlinked_email(None, &ada(), "x@elsewhere.example"), None);
    }

    #[test]
    fn a_signing_key_missing_from_the_account_is_unverified() {
        let known = identity();
        let ssh = |key: &str| SigningKey::Ssh(key.to_owned());
        assert!(!unverified_signature(
            Some(&known),
            &ssh("ssh-ed25519 AAAAkey me@laptop")
        ));
        assert!(unverified_signature(
            Some(&known),
            &ssh("ssh-ed25519 AAAAother")
        ));
        let gpg = |id: &str| SigningKey::OpenPgp(id.to_owned());
        assert!(!unverified_signature(
            Some(&known),
            &gpg("0x3262EFF25BA0D270")
        ));
        assert!(unverified_signature(Some(&known), &gpg("1111222233334444")));
        assert!(!unverified_signature(None, &gpg("1111222233334444")));
        // A key named the way only gpg can resolve says nothing either way: the key it
        // stands for may well be the one on the account.
        for unnamed in ["ada@example.com", "5BA0D270", "0x5BA0D270", "Ada Lovelace"] {
            assert!(
                !unverified_signature(Some(&known), &gpg(unnamed)),
                "{unnamed}"
            );
        }
        let revoked = AccountIdentity {
            gpg_keys: Some(vec![GpgKey {
                revoked: true,
                ..identity().gpg_keys.unwrap().remove(0)
            }]),
            ..identity()
        };
        assert!(unverified_signature(
            Some(&revoked),
            &gpg("3262EFF25BA0D270")
        ));
    }

    #[test]
    fn a_co_author_is_known_by_address_or_noreply() {
        let person = |email: &str| CoAuthor {
            name: "X".to_owned(),
            email: email.to_owned(),
        };
        let known = [person("grace@example.com")];
        assert!(!unknown_co_author(
            &person("Grace@Example.com"),
            &known,
            "github.com"
        ));
        assert!(!unknown_co_author(
            &person("2+grace@users.noreply.github.com"),
            &known,
            "github.com"
        ));
        assert!(unknown_co_author(
            &person("mallory@example.com"),
            &known,
            "github.com"
        ));
    }
}
