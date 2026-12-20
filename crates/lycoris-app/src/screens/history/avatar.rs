//! Authors' pictures in History (rows show the author's avatar), resolved from the
//! commit email when the repository's remote is on github.com; initials otherwise.
//!
//! - `<id>+<login>@users.noreply.github.com` → `avatars.githubusercontent.com/u/<id>`
//! - `<login>@users.noreply.github.com` → `avatars.githubusercontent.com/<login>`
//! - any other address → `avatars.githubusercontent.com/u/e?email=<address>`. That endpoint
//!   is unofficial (undocumented; a widely used desktop client relies on it). It answers an
//!   address GitHub does not know with a generated picture, and when it fails the initials
//!   stay, so nothing depends on it.
//!
//! Every URL asks for the avatar's size in device pixels (`s=`), so a high-density display gets a
//! sharp picture. Images load through the app's `AvatarClient` (disk cache, size-capped) when
//! an avatar is drawn, so only visible rows ask; the initials show while loading and on
//! failure, in the same box. An address GitHub does not know gets the initials too: the client
//! reads GitHub's generated picture as "no avatar". [`Avatars`] keeps each email's URL, so a
//! frame only looks them up.
//!
//! Decoded pictures are kept in the app's one avatar cache ([`images`],
//! `crate::avatar_images`), a [`BoundedImageCache`] with a byte budget: scrolling through
//! thousands of authors holds only the pictures drawn most recently. A picture that failed to
//! load (offline, a server error) is asked again after a wait when it is next drawn.
//!
//! Privacy: commit emails are sent to avatars.githubusercontent.com
//! only for repositories hosted on github.com, which already has those commits and emails.
//! A repository elsewhere, or on a GitHub Enterprise host, sends nothing. Where the repository
//! lives is decided by one remote ([`shows_pictures`]): the one the current branch tracks,
//! else `origin`, else the only remote. When that remote's URL cannot be read, no other remote
//! is asked: a mirror's `origin` beside a github.com `upstream` holds commits GitHub never saw.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::http_client::Url;
use gpui::{App, Entity, Pixels, SharedString};
use lycoris_git::{Remote, Upstream};
use lycoris_ui::BoundedImageCache;

/// The host whose repositories show pictures.
const GITHUB_HOST: &str = "github.com";
/// Where the pictures come from.
const AVATARS: &str = "https://avatars.githubusercontent.com";
/// The domain of GitHub's private commit addresses.
const NOREPLY: &str = "@users.noreply.github.com";
/// The longest GitHub login.
const MAX_LOGIN: usize = 39;

/// The cache every author picture in History draws through: the one every avatar in the app
/// shares.
pub(crate) fn images(cx: &mut App) -> Entity<BoundedImageCache> {
    crate::avatar_images::images(cx)
}

/// The picture of the author with `email`, `px` device pixels square; `None` for an address
/// with nothing to look up.
pub(crate) fn avatar_url(email: &str, px: u32) -> Option<String> {
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        return None;
    }
    let lower = email.to_ascii_lowercase();
    if let Some(local) = lower.strip_suffix(NOREPLY) {
        match local.split_once('+') {
            Some((id, _)) if !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) => {
                return Some(format!("{AVATARS}/u/{id}?s={px}"));
            }
            None if is_login(local) => return Some(format!("{AVATARS}/{local}?s={px}")),
            // A private address in a shape GitHub does not hand out: ask by email.
            _ => {}
        }
    }
    let mut url = Url::parse(&format!("{AVATARS}/u/e")).ok()?;
    url.query_pairs_mut()
        .append_pair("email", email)
        .append_pair("s", &px.to_string());
    Some(url.into())
}

/// Whether `text` could be a GitHub login: letters, digits and single inner hyphens.
fn is_login(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LOGIN
        && !text.starts_with('-')
        && !text.ends_with('-')
        && !text.contains("--")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Whether the repository lives on github.com, whose pictures History shows: decided by the
/// remote `tracked` (the current branch's upstream) belongs to, else `origin`, else the only
/// remote. When that remote's URL does not parse or names another host, no other remote is
/// asked (see the module docs).
pub(crate) fn shows_pictures(remotes: &[Remote], tracked: Option<&Upstream>) -> bool {
    let chosen = tracked
        .and_then(|upstream| tracking_remote(remotes, upstream))
        .or_else(|| remotes.iter().find(|remote| remote.name == "origin"))
        .or(match remotes {
            [only] => Some(only),
            _ => None,
        });
    chosen
        .map(|remote| {
            if remote.fetch_url.is_empty() {
                &remote.push_url
            } else {
                &remote.fetch_url
            }
        })
        .and_then(|url| lycoris_git::parse_remote_url(url.as_ref()))
        .is_some_and(|repo| repo.host.eq_ignore_ascii_case(GITHUB_HOST))
}

/// The remote whose tracking refs hold `upstream` (`refs/remotes/<remote>/…`); the longest
/// name wins, as remote names may contain `/`.
fn tracking_remote<'a>(remotes: &'a [Remote], upstream: &Upstream) -> Option<&'a Remote> {
    let tracking = upstream.full_name.strip_prefix(b"refs/remotes/")?;
    remotes
        .iter()
        .filter(|remote| {
            tracking
                .strip_prefix(remote.name.as_bytes())
                .is_some_and(|rest| rest.first() == Some(&b'/'))
        })
        .max_by_key(|remote| remote.name.len())
}

/// Each author email's picture URL for one repository and one size, made once.
#[derive(Debug, Default)]
pub(crate) struct Avatars {
    /// The remotes [`Avatars::enabled`] was decided from (compared by pointer), with the
    /// current branch's upstream.
    remotes: Option<Arc<Vec<Remote>>>,
    tracked: Option<Upstream>,
    enabled: bool,
    px: u32,
    /// Filled while rows are drawn, which only borrow the list.
    urls: RefCell<HashMap<BString, Option<SharedString>>>,
}

impl Avatars {
    /// Takes the repository's `remotes` and current upstream (`tracked`), and an avatar of
    /// `side` at `scale`; forgets every URL when any of them changed.
    pub(crate) fn update(
        &mut self,
        remotes: Option<&Arc<Vec<Remote>>>,
        tracked: Option<&Upstream>,
        side: Pixels,
        scale: f32,
    ) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "an avatar is a few dozen positive pixels"
        )]
        let px = (f32::from(side) * scale).ceil() as u32;
        let same_remotes = match (&self.remotes, remotes) {
            (Some(known), Some(remotes)) => Arc::ptr_eq(known, remotes),
            (None, None) => true,
            _ => false,
        };
        if same_remotes && self.tracked.as_ref() == tracked && px == self.px {
            return;
        }
        self.enabled = remotes.is_some_and(|remotes| shows_pictures(remotes, tracked));
        self.remotes = remotes.cloned();
        self.tracked = tracked.cloned();
        self.px = px;
        self.urls.get_mut().clear();
    }

    /// The picture for `email`, or `None` (initials) when the repository shows none.
    pub(crate) fn url(&self, email: &[u8]) -> Option<SharedString> {
        if !self.enabled {
            return None;
        }
        if let Some(url) = self.urls.borrow().get(email) {
            return url.clone();
        }
        let url = avatar_url(&email.to_str_lossy(), self.px).map(SharedString::from);
        self.urls
            .borrow_mut()
            .insert(BString::from(email), url.clone());
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_name_the_account() {
        assert_eq!(
            avatar_url("583231+octocat@users.noreply.github.com", 32).as_deref(),
            Some("https://avatars.githubusercontent.com/u/583231?s=32")
        );
        assert_eq!(
            avatar_url("Octo-Cat@Users.NoReply.GitHub.com", 48).as_deref(),
            Some("https://avatars.githubusercontent.com/octo-cat?s=48"),
            "the older form, any case"
        );
    }

    #[test]
    fn other_addresses_are_looked_up_by_email_encoded() {
        assert_eq!(
            avatar_url(" ada+lists@example.com ", 32).as_deref(),
            Some("https://avatars.githubusercontent.com/u/e?email=ada%2Blists%40example.com&s=32")
        );
        assert_eq!(
            avatar_url("x+y@users.noreply.github.com", 16).as_deref(),
            Some(
                "https://avatars.githubusercontent.com/u/e?email=x%2By%40users.noreply.github.com&s=16"
            ),
            "a private address whose id is not a number"
        );
        assert_eq!(
            avatar_url("--bad--@users.noreply.github.com", 16).as_deref(),
            Some(
                "https://avatars.githubusercontent.com/u/e?email=--bad--%40users.noreply.github.com&s=16"
            )
        );
        assert_eq!(avatar_url("", 16), None);
        assert_eq!(avatar_url("not an address", 16), None);
    }

    fn remote(url: &str) -> Remote {
        named("origin", url)
    }

    fn named(name: &str, url: &str) -> Remote {
        Remote {
            name: name.into(),
            fetch_url: url.into(),
            push_url: url.into(),
        }
    }

    fn tracking(full_name: &str) -> Upstream {
        Upstream {
            name: full_name.trim_start_matches("refs/remotes/").into(),
            full_name: full_name.into(),
            state: lycoris_git::UpstreamState::Gone,
        }
    }

    #[test]
    fn only_github_com_repositories_show_pictures() {
        assert!(shows_pictures(
            &[remote("https://github.com/o/r.git")],
            None
        ));
        assert!(shows_pictures(&[remote("git@github.com:o/r.git")], None));
        assert!(!shows_pictures(
            &[remote("https://gitlab.com/o/r.git")],
            None
        ));
        assert!(!shows_pictures(
            &[remote("https://github.example.com/o/r.git")],
            None
        ));
        assert!(!shows_pictures(&[], None));
        assert!(
            shows_pictures(&[named("hub", "https://github.com/o/r.git")], None),
            "the only remote, whatever its name"
        );
    }

    #[test]
    fn an_unreadable_origin_never_falls_through_to_another_remote() {
        let mirror_and_github = [
            remote("file:///srv/mirror.git"),
            named("upstream", "https://github.com/o/r.git"),
        ];
        assert!(!shows_pictures(&mirror_and_github, None));
        let elsewhere_and_github = [
            remote("https://bitbucket.example/team/sub/r.git"),
            named("upstream", "https://github.com/o/r.git"),
        ];
        assert!(!shows_pictures(&elsewhere_and_github, None));
        let no_origin = [
            named("mirror", "file:///srv/mirror.git"),
            named("upstream", "https://github.com/o/r.git"),
        ];
        assert!(
            !shows_pictures(&no_origin, None),
            "two remotes, none tracked, no origin: nothing"
        );
    }

    #[test]
    fn the_tracked_remote_decides_before_origin() {
        let remotes = [
            remote("https://gitlab.com/o/r.git"),
            named("team/hub", "https://github.com/o/r.git"),
            named("team", "file:///srv/mirror.git"),
        ];
        assert!(shows_pictures(
            &remotes,
            Some(&tracking("refs/remotes/team/hub/main"))
        ));
        assert!(
            !shows_pictures(&remotes, Some(&tracking("refs/remotes/team/main"))),
            "the tracked mirror decides; github.com is not asked"
        );
        assert!(!shows_pictures(&remotes, None), "origin is on gitlab.com");
        let github_origin = [
            remote("https://github.com/o/r.git"),
            named("mirror", "file:///srv/mirror.git"),
        ];
        assert!(
            !shows_pictures(&github_origin, Some(&tracking("refs/remotes/mirror/main"))),
            "a branch tracking the mirror shows no pictures, even with origin on github.com"
        );
    }

    #[test]
    fn urls_follow_the_repository_and_the_scale() {
        let github = Arc::new(vec![remote("https://github.com/o/r.git")]);
        let elsewhere = Arc::new(vec![remote("https://gitlab.com/o/r.git")]);
        let mut avatars = Avatars::default();
        avatars.update(Some(&github), None, gpui::px(16.), 2.);
        assert_eq!(
            avatars.url(b"1+a@users.noreply.github.com").as_deref(),
            Some("https://avatars.githubusercontent.com/u/1?s=32")
        );
        avatars.update(Some(&github), None, gpui::px(16.), 1.);
        assert_eq!(
            avatars.url(b"1+a@users.noreply.github.com").as_deref(),
            Some("https://avatars.githubusercontent.com/u/1?s=16")
        );
        avatars.update(Some(&elsewhere), None, gpui::px(16.), 1.);
        assert_eq!(avatars.url(b"1+a@users.noreply.github.com"), None);
        avatars.update(None, None, gpui::px(16.), 1.);
        assert_eq!(avatars.url(b"1+a@users.noreply.github.com"), None);
    }
}
