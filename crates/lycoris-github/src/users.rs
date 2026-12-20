//! Users: the signed-in [`Viewer`] with its token [`Scopes`], and [`UserSummary`] for pickers.

use serde::Deserialize;

use crate::Client;
use crate::error::ApiError;

/// The account a token belongs to (`GET /user`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// The login (`octocat`).
    pub login: String,
    /// The numeric user id, stable across renames.
    pub id: u64,
    /// The display name, when the user set one.
    pub name: Option<String>,
    /// The avatar image URL.
    pub avatar_url: String,
    /// The token's OAuth scopes (`X-OAuth-Scopes`). `None` for tokens without classic scopes:
    /// fine-grained personal access tokens and GitHub App tokens.
    pub scopes: Option<Scopes>,
}

/// The OAuth scopes granted to a classic token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scopes(Vec<String>);

impl Scopes {
    /// Parses the comma-separated `X-OAuth-Scopes` value. An empty value means a token with no
    /// scopes (public read access only).
    pub fn parse(header: &str) -> Scopes {
        Scopes(
            header
                .split(',')
                .map(str::trim)
                .filter(|scope| !scope.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// The scopes as GitHub listed them.
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    /// Whether the token may act with `scope`, directly or through a parent scope (`repo`
    /// covers `public_repo` and `repo:status`, for example). Pushing workflow files needs
    /// `workflow`, which nothing implies.
    pub fn grants(&self, scope: &str) -> bool {
        self.0
            .iter()
            .any(|granted| granted == scope || implied_by(granted).contains(&scope))
    }
}

/// The scopes a granted scope implies, from GitHub's "Scopes for OAuth apps" page.
fn implied_by(scope: &str) -> &'static [&'static str] {
    match scope {
        "repo" => &[
            "repo:status",
            "repo_deployment",
            "public_repo",
            "repo:invite",
            "security_events",
        ],
        "admin:org" => &["write:org", "read:org"],
        "write:org" => &["read:org"],
        "admin:public_key" => &["write:public_key", "read:public_key"],
        "write:public_key" => &["read:public_key"],
        "admin:repo_hook" => &["write:repo_hook", "read:repo_hook"],
        "write:repo_hook" => &["read:repo_hook"],
        "admin:gpg_key" => &["write:gpg_key", "read:gpg_key"],
        "write:gpg_key" => &["read:gpg_key"],
        "user" => &["read:user", "user:email", "user:follow"],
        "write:packages" => &["read:packages"],
        "project" => &["read:project"],
        _ => &[],
    }
}

/// A user in a list, such as the reviewer picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSummary {
    /// The login.
    pub login: String,
    /// The numeric user id, stable across renames; it forms the user's private commit email
    /// (`<id>+<login>@users.noreply.github.com`). `None` when GitHub does not report it.
    pub id: Option<u64>,
    /// The display name, when the user set one.
    pub name: Option<String>,
    /// The avatar image URL.
    pub avatar_url: String,
}

#[derive(Deserialize)]
struct RestUser {
    login: String,
    id: u64,
    name: Option<String>,
    avatar_url: String,
}

impl Client {
    /// The account the token belongs to, with its scopes. This is how a pasted token or a `gh`
    /// session is validated, and a 401 here means the token is dead.
    #[tracing::instrument(skip_all)]
    pub async fn viewer(&self) -> Result<Viewer, ApiError> {
        const ROUTE: &str = "GET /user";
        let (user, response) = self
            .get_json::<RestUser>(self.rest_url(&["user"]), ROUTE)
            .await?;
        let scopes = response
            .headers
            .get("x-oauth-scopes")
            .and_then(|value| value.to_str().ok())
            .map(Scopes::parse);
        Ok(Viewer {
            login: user.login,
            id: user.id,
            name: user.name,
            avatar_url: user.avatar_url,
            scopes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Scopes;

    #[test]
    fn scopes_parse_and_imply() {
        let scopes = Scopes::parse("gist, read:org, repo, workflow");
        assert_eq!(scopes.as_slice(), ["gist", "read:org", "repo", "workflow"]);
        assert!(scopes.grants("workflow"));
        assert!(scopes.grants("public_repo"));
        assert!(scopes.grants("read:org"));
        assert!(!scopes.grants("write:org"));
        assert!(!scopes.grants("user:email"));

        let narrow = Scopes::parse("public_repo");
        assert!(!narrow.grants("repo"));
        assert!(!narrow.grants("workflow"));
        assert_eq!(Scopes::parse("").as_slice(), [] as [String; 0]);
        assert!(Scopes::parse("admin:org").grants("read:org"));
    }
}
