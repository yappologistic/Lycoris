//! Hover cards: the few facts shown when the pointer rests on `#123`,
//! `owner/repo#9` or `@login`: [`Client::hovercard_item`] and [`Client::hovercard_user`].
//!
//! [`Client::hovercard_item`] also answers the question a bare number leaves open: whether
//! `#123` is an issue or a pull request ([`ItemKind`]), which decides the screen a click on
//! the reference opens.
//!
//! Each call is one GraphQL read of cost 1. Callers ask once per item per run and keep the
//! answer; a missing item or user is [`ApiError::NotFound`].

use serde::{Deserialize, Serialize};

use crate::graphql::{GraphQlOperation, OperationKind};
use crate::issues::IssueState;
use crate::pulls::PullState;
use crate::repos::RepoRef;
use crate::timeline::{Actor, CloseReason};
use crate::{ApiError, Client};

/// Whether a numbered item is an issue or a pull request, with its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// An issue.
    Issue(IssueState),
    /// A pull request.
    PullRequest {
        /// Open, closed or merged.
        state: PullState,
        /// Whether it is a draft (only an open one can be).
        draft: bool,
    },
}

impl ItemKind {
    /// Whether the item is a pull request.
    pub fn is_pull_request(self) -> bool {
        matches!(self, ItemKind::PullRequest { .. })
    }
}

/// An issue or pull request as a hover card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemCard {
    /// The repository it is in.
    pub repo: RepoRef,
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Issue or pull request, and its state.
    pub kind: ItemKind,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
}

/// A user as a hover card shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCard {
    /// The login (`monalisa`).
    pub login: String,
    /// The display name, when the user set one.
    pub name: Option<String>,
    /// The company from the profile, when set.
    pub company: Option<String>,
    /// The avatar, 64 pixels square.
    pub avatar_url: String,
}

/// `HovercardItem` (`graphql/hovercard_item.graphql`).
struct HovercardItem;

#[derive(Serialize)]
struct ItemVariables {
    owner: String,
    name: String,
    number: u64,
}

#[derive(Deserialize)]
struct ItemData {
    repository: Option<ItemRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemRepository {
    issue_or_pull_request: Option<WireItem>,
}

/// The union's two members, told apart by `__typename`.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireItem {
    Issue(WireIssue),
    PullRequest(WirePull),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireIssue {
    number: u64,
    title: String,
    issue_state: WireIssueState,
    state_reason: Option<CloseReason>,
    author: Option<Actor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePull {
    number: u64,
    title: String,
    pull_state: WirePullState,
    is_draft: bool,
    author: Option<Actor>,
}

/// GraphQL's `IssueState`. An unknown state reads as closed, like the other state mappings
/// of this crate.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireIssueState {
    Open,
    #[serde(other)]
    Closed,
}

/// GraphQL's `PullRequestState`. An unknown state reads as closed.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WirePullState {
    Open,
    Merged,
    #[serde(other)]
    Closed,
}

impl GraphQlOperation for HovercardItem {
    const NAME: &'static str = "HovercardItem";
    const DOCUMENT: &'static str = include_str!("graphql/hovercard_item.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ItemVariables;
    type Data = ItemData;
}

/// `HovercardUser` (`graphql/hovercard_user.graphql`).
struct HovercardUser;

#[derive(Serialize)]
struct UserVariables {
    login: String,
}

#[derive(Deserialize)]
struct UserData {
    user: Option<WireUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUser {
    login: String,
    name: Option<String>,
    company: Option<String>,
    #[serde(default)]
    avatar_url: String,
}

impl GraphQlOperation for HovercardUser {
    const NAME: &'static str = "HovercardUser";
    const DOCUMENT: &'static str = include_str!("graphql/hovercard_user.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = UserVariables;
    type Data = UserData;
}

/// A profile field as shown: trimmed, and `None` when nothing is left.
fn shown(text: Option<String>) -> Option<String> {
    let text = text?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

impl Client {
    /// The issue or pull request `number` of `repo`: its title, author, state and which of
    /// the two it is. [`ApiError::NotFound`] when the repository has no such number or the
    /// account cannot see it.
    #[tracing::instrument(skip_all)]
    pub async fn hovercard_item(&self, repo: &RepoRef, number: u64) -> Result<ItemCard, ApiError> {
        let variables = ItemVariables {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            number,
        };
        let data = self.graphql::<HovercardItem>(&variables).await?;
        let item = data
            .repository
            .and_then(|repository| repository.issue_or_pull_request)
            .ok_or(ApiError::NotFound)?;
        Ok(match item {
            WireItem::Issue(issue) => ItemCard {
                repo: repo.clone(),
                number: issue.number,
                title: issue.title,
                kind: ItemKind::Issue(match issue.issue_state {
                    WireIssueState::Open => IssueState::Open,
                    WireIssueState::Closed => IssueState::Closed(
                        issue
                            .state_reason
                            .filter(|reason| !matches!(reason, CloseReason::Reopened)),
                    ),
                }),
                author: issue.author,
            },
            WireItem::PullRequest(pull) => {
                let state = match pull.pull_state {
                    WirePullState::Open => PullState::Open,
                    WirePullState::Merged => PullState::Merged,
                    WirePullState::Closed => PullState::Closed,
                };
                ItemCard {
                    repo: repo.clone(),
                    number: pull.number,
                    title: pull.title,
                    kind: ItemKind::PullRequest {
                        state,
                        draft: pull.is_draft && state == PullState::Open,
                    },
                    author: pull.author,
                }
            }
        })
    }

    /// The user `login`: display name, company and avatar. [`ApiError::NotFound`] for a
    /// login that is not a user (an organisation, a bot, a deleted account).
    #[tracing::instrument(skip_all)]
    pub async fn hovercard_user(&self, login: &str) -> Result<UserCard, ApiError> {
        let variables = UserVariables {
            login: login.to_owned(),
        };
        let data = self.graphql::<HovercardUser>(&variables).await?;
        let user = data.user.ok_or(ApiError::NotFound)?;
        Ok(UserCard {
            login: user.login,
            name: shown(user.name),
            company: shown(user.company),
            avatar_url: user.avatar_url,
        })
    }
}
