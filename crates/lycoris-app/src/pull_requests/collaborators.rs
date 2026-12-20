//! The repository's GitHub collaborators: the reviewer picker's candidates and, as
//! [`CoAuthor`]s, the commit composer's co-author suggestions.
//!
//! The list lives in one app-wide [`Collaborators`] cache (on disk, refreshed from GitHub
//! once per run per repository). A collaborator becomes a co-author with GitHub's private
//! commit address, `<id>+<login>@users.noreply.github.com`, which GitHub attributes to the
//! account without revealing a real address. The address format is documented for
//! github.com only, so other hosts suggest no co-authors.

use gpui::{App, AppContext as _, Entity, Global, Task};
use lycoris_git::CoAuthor;
use lycoris_github::{GITHUB_COM, UserSummary};
use lycoris_state::{Collaborators, RepositoryModel};

use super::context::{GitHubRepo, github_repo};
use crate::AppState;

/// The app's collaborator cache.
struct Installed(Entity<Collaborators>);

impl Global for Installed {}

/// Creates the cache over the app's session and GitHub cache.
pub(super) fn install(cx: &mut App) {
    let state = AppState::global(cx);
    let (session, cache) = (state.session.clone(), state.cache.clone());
    let entity = cx.new(|_| Collaborators::new(session, cache));
    cx.set_global(Installed(entity));
}

/// The app's collaborator cache; views observe it to redraw when a refresh lands.
pub(crate) fn cache(cx: &App) -> Option<Entity<Collaborators>> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
}

/// The collaborators of `repo` (cached first; see [`Collaborators::load`]).
pub(crate) fn users(repo: &GitHubRepo, cx: &mut App) -> Task<Vec<UserSummary>> {
    let Some(cache) = cache(cx) else {
        return Task::ready(Vec::new());
    };
    cache.update(cx, |cache, cx| cache.load(&repo.host, &repo.repo, cx))
}

/// The GitHub collaborators of `model`'s repository as co-authors, cached first: at once
/// when the list is known or cached, else when GitHub answers. Empty without a GitHub
/// remote or an account for its host, on hosts other than github.com, and for users whose
/// id GitHub did not report.
pub fn collaborators(model: &Entity<RepositoryModel>, cx: &mut App) -> Task<Vec<CoAuthor>> {
    let Some(repo) = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| github_repo(snapshot))
    else {
        return Task::ready(Vec::new());
    };
    if !repo.has_account(cx) || repo.host != GITHUB_COM {
        return Task::ready(Vec::new());
    }
    let users = users(&repo, cx);
    cx.background_spawn(async move {
        users
            .await
            .iter()
            .filter_map(co_author)
            .collect::<Vec<CoAuthor>>()
    })
}

/// A github.com user as a co-author: their display name (else login) and private address.
fn co_author(user: &UserSummary) -> Option<CoAuthor> {
    let id = user.id?;
    let name = user
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| user.login.clone());
    Some(CoAuthor {
        name,
        email: format!("{id}+{}@users.noreply.github.com", user.login),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(login: &str, id: Option<u64>, name: Option<&str>) -> UserSummary {
        UserSummary {
            login: login.to_owned(),
            id,
            name: name.map(str::to_owned),
            avatar_url: String::new(),
        }
    }

    #[test]
    fn collaborators_become_co_authors_with_their_private_address() {
        assert_eq!(
            co_author(&user("monalisa", Some(2), Some("Mona Lisa"))),
            Some(CoAuthor {
                name: "Mona Lisa".to_owned(),
                email: "2+monalisa@users.noreply.github.com".to_owned(),
            })
        );
        assert_eq!(
            co_author(&user("hubot", Some(3), Some(" "))).map(|author| author.name),
            Some("hubot".to_owned())
        );
        assert_eq!(co_author(&user("ghost", None, None)), None);
    }
}
