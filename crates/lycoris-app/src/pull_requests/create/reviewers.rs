//! The reviewer picker of the create dialog: the people asked to review, and a filter
//! field over the repository's collaborators.
//!
//! Candidates come from the collaborator cache at once (see [`Collaborators`]); typing also
//! asks GitHub for matches beyond the cached first page. The author is never offered: GitHub
//! refuses a review request for the pull request's author.
//!
//! Enter with a query adds the first candidate and Esc with a query clears it; both keys stop
//! there, so they never create the pull request or close the dialog. With an empty field they
//! go on to the dialog.
//!
//! [`Collaborators`]: lycoris_state::Collaborators

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::UserSummary;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Avatar, AvatarSize, IconButton, IconButtonSize, ListRow, StyledExt as _, Surface, TextInput,
    TextInputEvent, text_actions,
};

use crate::AppState;
use crate::pull_requests::collaborators;
use crate::pull_requests::context::GitHubRepo;

/// The most candidates listed under the field.
const SHOWN: usize = 5;

/// Picks the reviewers of a new pull request.
pub(crate) struct ReviewerPicker {
    github: GitHubRepo,
    /// The signed-in user: the author, who cannot review.
    viewer: Option<String>,
    input: Entity<TextInput>,
    selected: Vec<UserSummary>,
    /// GitHub's matches for the current query.
    searched: Vec<UserSummary>,
    search: Option<Task<()>>,
    focused: bool,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ReviewerPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewerPicker")
            .field("selected", &self.selected.len())
            .finish_non_exhaustive()
    }
}

impl ReviewerPicker {
    /// A picker over `github`'s collaborators, loading them when they are not known yet.
    pub(crate) fn new(github: GitHubRepo, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Add reviewers")
        });
        let viewer = AppState::global(cx)
            .session
            .read(cx)
            .account_for_hosted(&github.host, &github.repo)
            .map(|account| account.key.login.clone());
        let mut subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input)];
        if let Some(cache) = collaborators::cache(cx) {
            subscriptions.push(cx.observe(&cache, |_, _, cx| cx.notify()));
        }
        collaborators::users(&github, cx).detach();
        ReviewerPicker {
            github,
            viewer,
            input,
            selected: Vec::new(),
            searched: Vec::new(),
            search: None,
            focused: false,
            _subscriptions: subscriptions,
        }
    }

    /// The logins asked to review.
    pub(crate) fn logins(&self) -> Vec<String> {
        self.selected
            .iter()
            .map(|user| user.login.clone())
            .collect()
    }

    /// The filter field.
    pub(crate) fn input(&self) -> &Entity<TextInput> {
        &self.input
    }

    /// The candidates matching the query: cached collaborators and GitHub's matches, neither
    /// already picked nor the author.
    pub(crate) fn candidates(&self, cx: &App) -> Vec<UserSummary> {
        let query = self.input.read(cx).text().trim().to_lowercase();
        let cached = collaborators::cache(cx).map_or_else(Vec::new, |cache| {
            cache
                .read(cx)
                .users(&self.github.host, &self.github.repo, cx)
                .to_vec()
        });
        let mut candidates: Vec<UserSummary> = Vec::new();
        for user in cached.into_iter().chain(self.searched.iter().cloned()) {
            let taken = candidates.iter().any(|known| known.login == user.login)
                || self.selected.iter().any(|known| known.login == user.login)
                || self.viewer.as_deref() == Some(user.login.as_str());
            if !taken && matches(&user, &query) {
                candidates.push(user);
            }
        }
        candidates.truncate(SHOWN);
        candidates
    }

    /// Adds `user` and clears the query.
    pub(crate) fn add(
        &mut self,
        user: UserSummary,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.selected.push(user);
        self.searched.clear();
        self.search = None;
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Whether the filter field is empty (or only spaces).
    fn query_is_empty(&self, cx: &App) -> bool {
        self.input.read(cx).text().trim().is_empty()
    }

    /// Enter in the field: with a query, adds the first candidate (if any) and keeps the key
    /// from the dialog, which would create the pull request; an empty field lets it through.
    fn on_confirm(
        &mut self,
        _: &text_actions::Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.query_is_empty(cx) {
            cx.propagate();
            return;
        }
        if let Some(first) = self.candidates(cx).into_iter().next() {
            self.add(first, window, cx);
        }
    }

    /// Esc in the field: clears the query and keeps the key from the dialog; an empty field
    /// lets it through, so Esc closes the dialog.
    fn on_cancel(&mut self, _: &text_actions::Cancel, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.query_is_empty(cx) {
            cx.propagate();
            return;
        }
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.searched.clear();
        self.search = None;
        cx.notify();
    }

    fn remove(&mut self, login: &str, cx: &mut Context<'_, Self>) {
        self.selected.retain(|user| user.login != login);
        cx.notify();
    }

    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => self.search_github(cx),
            TextInputEvent::Focused => self.focused = true,
            TextInputEvent::Blurred => self.focused = false,
            // Enter and Esc are actions handled around the field (`on_confirm`, `on_cancel`).
            TextInputEvent::Confirmed | TextInputEvent::Cancelled => {}
        }
        cx.notify();
    }

    /// Asks GitHub for collaborators matching the query; the latest query wins.
    fn search_github(&mut self, cx: &mut Context<'_, Self>) {
        let query = self.input.read(cx).text().trim().to_owned();
        let Some(cache) = collaborators::cache(cx).filter(|_| !query.is_empty()) else {
            self.searched.clear();
            self.search = None;
            return;
        };
        let task = cache.update(cx, |cache, cx| {
            cache.search(&self.github.host, &self.github.repo, &query, cx)
        });
        self.search = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            this.update(cx, |this, cx| {
                this.searched = found;
                cx.notify();
            })
            .ok();
        }));
    }
}

/// Whether `user`'s login or name contains `query` (lower case; empty matches everyone).
fn matches(user: &UserSummary, query: &str) -> bool {
    query.is_empty()
        || user.login.to_lowercase().contains(query)
        || user
            .name
            .as_deref()
            .is_some_and(|name| name.to_lowercase().contains(query))
}

impl Focusable for ReviewerPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for ReviewerPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let candidates = if self.focused {
            self.candidates(cx)
        } else {
            Vec::new()
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_secondary)
                    .child("Reviewers"),
            )
            .when(!self.selected.is_empty(), |column| {
                column.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(self.selected.iter().map(|user| {
                            let login = user.login.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .pl_1()
                                .rounded_md()
                                .bg(colors.bg_inset)
                                .child(
                                    Avatar::new(user.login.clone())
                                        .image(user.avatar_url.clone())
                                        .size(AvatarSize::Xs),
                                )
                                .child(
                                    div()
                                        .type_style(typography.sm())
                                        .text_color(colors.text_primary)
                                        .child(user.login.clone()),
                                )
                                .child(
                                    IconButton::new(
                                        SharedString::from(format!("remove-reviewer-{login}")),
                                        IconName::X,
                                    )
                                    .size(IconButtonSize::Sm)
                                    .tooltip(format!("Remove {login}"), None)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.remove(&login, cx);
                                        },
                                    )),
                                )
                        })),
                )
            })
            .child(
                div()
                    .on_action(cx.listener(Self::on_confirm))
                    .on_action(cx.listener(Self::on_cancel))
                    .child(self.input.clone()),
            )
            .when(!candidates.is_empty(), |column| {
                column.child(
                    div()
                        .flex()
                        .flex_col()
                        .children(candidates.into_iter().map(|user| {
                            let row = ListRow::new(SharedString::from(format!(
                                "reviewer-{}",
                                user.login
                            )))
                            .leading(
                                Avatar::new(user.login.clone())
                                    .image(user.avatar_url.clone())
                                    .size(AvatarSize::Sm),
                            )
                            .label(user.login.clone());
                            let row = match user.name.clone() {
                                Some(name) => row.secondary(name),
                                None => row,
                            };
                            row.on_click(cx.listener(move |this, _, window, cx| {
                                this.add(user.clone(), window, cx);
                            }))
                        })),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_match_by_login_or_name_ignoring_case() {
        let mona = UserSummary {
            login: "monalisa".to_owned(),
            id: Some(2),
            name: Some("Mona Lisa".to_owned()),
            avatar_url: String::new(),
        };
        assert!(matches(&mona, ""));
        assert!(matches(&mona, "lisa"));
        assert!(matches(&mona, "mona l"));
        assert!(!matches(&mona, "octo"));
    }
}
