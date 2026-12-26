//! The search lists behind the metadata column's pencil buttons, also used by the create
//! dialogs: [`PeoplePicker`] (reviewers, assignees), [`LabelPicker`] and [`MilestonePicker`];
//! and [`BasePicker`], behind a pull request's base branch in its header.
//!
//! As the reviewer picker, [`PeoplePicker`] also lists the people GitHub suggests
//! right after those already picked, saying why, and the repository's teams, whose picks it
//! reports as [`TeamPickerEvent`]s.
//!
//! Each is a filter field over a list in a popover. The first row is highlighted;
//! ↑/↓ move, Enter toggles the highlighted row and Esc (or a click outside) reports
//! `Dismissed`. Pickers never write: they keep the selection ([`PeoplePicker::selected`] and
//! the like) and report every change as an event, so a dialog can gather values until it
//! submits and the sidebar can send one write per change.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, Label, Milestone, RepoRef, SuggestedReviewer, TeamSummary, UserSummary,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::label_color;
use lycoris_ui::{
    Avatar, AvatarSize, Icon, LazyRow, ListRow, StyledExt as _, Surface, TextInput, TextInputEvent,
    text_actions,
};

use super::repo_meta::{self, Loaded};
use crate::pull_requests::collaborators;

/// One row of a picker.
pub(super) struct Choice {
    pub(super) id: SharedString,
    pub(super) leading: Option<gpui::AnyElement>,
    pub(super) label: SharedString,
    pub(super) secondary: Option<SharedString>,
    pub(super) checked: bool,
}

/// The highlighted row of a picker. Its list scrolls to keep it in view, and it stays on its
/// row when the rows around it change: what GitHub answers meanwhile, or a pick that moves to
/// the top, must not put another row under Enter.
#[derive(Default)]
pub(super) struct Highlight {
    /// The row's position; `None` when the row is gone, so that Enter takes no other one.
    index: Option<usize>,
    /// The row's id ([`Choice::id`]) as last drawn.
    id: Option<SharedString>,
    scroll: ScrollHandle,
}

impl Highlight {
    /// The row's position.
    pub(super) fn index(&self) -> Option<usize> {
        self.index
    }

    /// Goes to the first row: the filter changed.
    pub(super) fn reset(&mut self) {
        self.set(0);
    }

    fn set(&mut self, index: usize) {
        self.index = Some(index);
        self.id = None;
        self.scroll.scroll_to_item(index);
    }

    /// Finds the highlighted row again among the rows about to be drawn.
    pub(super) fn follow(&mut self, choices: &[Choice]) {
        if let Some(id) = &self.id {
            let found = choices.iter().position(|choice| choice.id == *id);
            match found {
                Some(index) if Some(index) != self.index => self.set(index),
                Some(_) => {}
                None => {
                    self.index = None;
                    return;
                }
            }
        }
        let last = choices.len().saturating_sub(1);
        let index = self.index.unwrap_or(0).min(last);
        self.index = Some(index);
        self.id = choices.get(index).map(|choice| choice.id.clone());
    }
}

/// What a picker's frame shows under the field when it has no rows.
fn status_text<T>(loaded: &Loaded<T>, empty: &'static str) -> SharedString {
    match loaded {
        Loaded::Unknown | Loaded::Loading => "Loading…".into(),
        Loaded::Failed(message) => message.clone().into(),
        Loaded::Ready(_) => empty.into(),
    }
}

/// Whether `text` contains `query` (lower case; empty matches everything).
pub(super) fn matches(text: &str, query: &str) -> bool {
    query.is_empty() || text.to_lowercase().contains(query)
}

/// Draws a picker: the title, the filter field and the rows (scrolling past
/// [`metrics::CONVERSATION_PICKER_LIST_HEIGHT`]), or `empty` when there are none.
pub(super) fn frame<V: 'static>(
    id: &'static str,
    title: &'static str,
    input: &Entity<TextInput>,
    choices: Vec<Choice>,
    highlight: &Highlight,
    empty: Option<SharedString>,
    on_pick: impl Fn(&mut V, usize, &mut Window, &mut Context<'_, V>) + Clone + 'static,
    cx: &mut Context<'_, V>,
) -> impl IntoElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let row_height = theme.list_row_height();
    let count = choices.len();
    let highlighted = highlight.index;
    div()
        .id(id)
        .w(metrics::CONVERSATION_PICKER_WIDTH)
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .px_1()
                .type_style(typography.sm_medium())
                .text_color(colors.text_secondary)
                .child(title),
        )
        .child(input.clone())
        .child(
            div()
                .id("picker-rows")
                .debug_selector(|| "picker-rows".into())
                .max_h(metrics::CONVERSATION_PICKER_LIST_HEIGHT)
                .overflow_y_scroll()
                .track_scroll(&highlight.scroll)
                .flex()
                .flex_col()
                .children(choices.into_iter().enumerate().map(|(index, choice)| {
                    let selector = choice.id.to_string();
                    let cursor = Some(index) == highlighted;
                    let on_pick = on_pick.clone();
                    let view = cx.entity();
                    let row = LazyRow::new(row_height, move |_, cx| {
                        let row = choice_row(choice, cursor, cx);
                        Some(view.update(cx, |_, cx| {
                            row.on_click(cx.listener(move |this, _, window, cx| {
                                on_pick(this, index, window, cx);
                            }))
                        }))
                    });
                    div()
                        .debug_selector(move || selector)
                        .flex_none()
                        .child(row)
                }))
                .when(count == 0, |rows| {
                    rows.when_some(empty, |rows, empty| {
                        rows.child(
                            div()
                                .px_2()
                                .py_1()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(empty),
                        )
                    })
                }),
        )
}

/// The row of `choice`, with the keyboard's highlight when `cursor`.
fn choice_row(choice: Choice, cursor: bool, cx: &App) -> ListRow {
    let accent = cx.theme().colors.accent_text;
    let mut row = ListRow::new(choice.id.clone())
        .debug_selector(|| format!("{}-row", choice.id))
        .surface(Surface::Raised)
        .cursor(cursor)
        .label(choice.label)
        .trailing(div().when(choice.checked, |cell| {
            cell.child(
                Icon::new(IconName::Check)
                    .size(metrics::ICON_SM)
                    .color(accent),
            )
        }));
    if let Some(leading) = choice.leading {
        row = row.leading(leading);
    }
    if let Some(secondary) = choice.secondary {
        row = row.secondary(secondary);
    }
    row
}

/// Moves `highlight` for ↑/↓ within `count` rows; true when the key was one of them.
pub(super) fn move_highlight(
    event: &KeyDownEvent,
    highlight: &mut Highlight,
    count: usize,
) -> bool {
    if count == 0 {
        return false;
    }
    match (event.keystroke.key.as_str(), highlight.index) {
        ("down", Some(index)) => highlight.set((index + 1) % count),
        ("up", Some(index)) => highlight.set((index + count - 1) % count),
        ("down", None) => highlight.set(0),
        ("up", None) => highlight.set(count - 1),
        _ => return false,
    }
    true
}

pub(super) fn filter_field(
    placeholder: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextInput> {
    let placeholder = placeholder.to_owned();
    cx.new(|cx| {
        TextInput::new(window, cx)
            .surface(Surface::Raised)
            .placeholder(placeholder)
            .search()
    })
}

/// What a [`PeoplePicker`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeoplePickerEvent {
    /// Someone was picked.
    Added(Actor),
    /// Someone was unpicked.
    Removed(Actor),
    /// Esc or a click outside: the host closes the popover.
    Dismissed,
}

/// What a [`PeoplePicker`] offering teams reports about them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeamPickerEvent {
    /// A team was picked.
    Added(TeamSummary),
    /// A team was unpicked.
    Removed(TeamSummary),
}

/// One row of a [`PeoplePicker`].
enum PeopleRow {
    Person {
        actor: Actor,
        /// The name, or why GitHub suggests them.
        secondary: Option<String>,
        checked: bool,
    },
    Team {
        team: TeamSummary,
        checked: bool,
    },
}

/// Picks people among a repository's collaborators: reviewers or assignees.
pub struct PeoplePicker {
    repo: RemoteRepo,
    title: &'static str,
    input: Entity<TextInput>,
    selected: Vec<Actor>,
    /// Logins never offered (the author, who cannot review their own pull request).
    excluded: Vec<String>,
    /// The people GitHub suggests, offered first after the picked ones.
    suggested: Vec<SuggestedReviewer>,
    /// The slugs of the teams picked, when teams are offered at all.
    teams: Option<Vec<String>>,
    searched: Vec<UserSummary>,
    search: Option<Task<()>>,
    highlight: Highlight,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PeoplePickerEvent> for PeoplePicker {}
impl EventEmitter<TeamPickerEvent> for PeoplePicker {}

impl std::fmt::Debug for PeoplePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeoplePicker")
            .field("title", &self.title)
            .field("selected", &self.selected.len())
            .finish_non_exhaustive()
    }
}

impl PeoplePicker {
    /// A picker titled `title` ("Reviewers", "Assignees") over `repo`'s collaborators, with
    /// `selected` checked, loading the collaborators when they are not known yet.
    pub fn new(
        repo: RemoteRepo,
        title: &'static str,
        selected: Vec<Actor>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = filter_field("Filter people", window, cx);
        let mut subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input)];
        if let Some(cache) = collaborators::cache(cx) {
            subscriptions.push(cx.observe(&cache, |_, _, cx| cx.notify()));
            let repo_ref = RepoRef::new(&repo.owner, &repo.name);
            cache
                .update(cx, |cache, cx| cache.load(&repo.host, &repo_ref, cx))
                .detach();
        }
        Self {
            repo,
            title,
            input,
            selected,
            excluded: Vec::new(),
            suggested: Vec::new(),
            teams: None,
            searched: Vec::new(),
            search: None,
            highlight: Highlight::default(),
            _subscriptions: subscriptions,
        }
    }

    /// Never offers `logins` (the author for reviewers).
    #[must_use]
    pub fn excluding(mut self, logins: Vec<String>) -> Self {
        self.excluded = logins;
        self
    }

    /// Offers `suggested` right after the people picked, each saying why GitHub suggests
    /// them (the reviewer picker).
    #[must_use]
    pub fn suggesting(mut self, suggested: Vec<SuggestedReviewer>) -> Self {
        self.suggested = suggested;
        self
    }

    /// Offers the repository's teams too, the slugs `selected` checked, reading them the
    /// first time (the reviewer picker).
    #[must_use]
    pub fn with_teams(mut self, selected: Vec<String>, cx: &mut App) -> Self {
        repo_meta::load_teams(&self.repo, cx);
        self.teams = Some(selected);
        self
    }

    /// The people picked.
    pub fn selected(&self) -> &[Actor] {
        &self.selected
    }

    /// The rows: the picked people and teams first, then the people GitHub suggests, the
    /// teams and the collaborators matching the filter.
    fn people(&self, cx: &App) -> Vec<PeopleRow> {
        let query = self.input.read(cx).text().trim().to_lowercase();
        let mut rows: Vec<PeopleRow> = self
            .selected
            .iter()
            .filter(|actor| matches(&actor.login, &query))
            .map(|actor| PeopleRow::Person {
                actor: actor.clone(),
                secondary: None,
                checked: true,
            })
            .collect();
        let teams = match (&self.teams, repo_meta::teams(&self.repo, cx)) {
            (Some(_), Loaded::Ready(teams)) => teams,
            _ => Vec::new(),
        };
        let picked_team = |team: &TeamSummary| {
            self.teams
                .as_ref()
                .is_some_and(|picked| picked.contains(&team.slug))
        };
        let team_found =
            |team: &TeamSummary| matches(&team.name, &query) || matches(&team.slug, &query);
        rows.extend(
            teams
                .iter()
                .filter(|team| picked_team(team) && team_found(team))
                .map(|team| PeopleRow::Team {
                    team: team.clone(),
                    checked: true,
                }),
        );
        let taken = |rows: &[PeopleRow], login: &str| {
            self.excluded.iter().any(|excluded| excluded == login)
                || rows.iter().any(|row| match row {
                    PeopleRow::Person { actor, .. } => actor.login == login,
                    PeopleRow::Team { .. } => false,
                })
        };
        for suggested in &self.suggested {
            let login = &suggested.reviewer.login;
            if !taken(&rows, login) && matches(login, &query) {
                let why = if suggested.author {
                    "Suggested: wrote some of these lines"
                } else {
                    "Suggested: commented on these lines"
                };
                rows.push(PeopleRow::Person {
                    actor: suggested.reviewer.clone(),
                    secondary: Some(why.to_owned()),
                    checked: false,
                });
            }
        }
        rows.extend(
            teams
                .iter()
                .filter(|team| !picked_team(team) && team_found(team))
                .map(|team| PeopleRow::Team {
                    team: team.clone(),
                    checked: false,
                }),
        );
        let repo_ref = RepoRef::new(&self.repo.owner, &self.repo.name);
        let cached = collaborators::cache(cx).map_or_else(Vec::new, |cache| {
            cache
                .read(cx)
                .users(&self.repo.host, &repo_ref, cx)
                .to_vec()
        });
        for user in cached.into_iter().chain(self.searched.iter().cloned()) {
            let found = matches(&user.login, &query)
                || user
                    .name
                    .as_deref()
                    .is_some_and(|name| matches(name, &query));
            if !taken(&rows, &user.login) && found {
                rows.push(PeopleRow::Person {
                    actor: Actor {
                        login: user.login,
                        avatar_url: user.avatar_url,
                        is_bot: false,
                    },
                    secondary: user.name,
                    checked: false,
                });
            }
        }
        rows
    }

    fn toggle(&mut self, index: usize, _: &mut Window, cx: &mut Context<'_, Self>) {
        match self.people(cx).into_iter().nth(index) {
            Some(PeopleRow::Person { actor, checked, .. }) => {
                if checked {
                    self.selected.retain(|known| known.login != actor.login);
                    cx.emit(PeoplePickerEvent::Removed(actor));
                } else {
                    self.selected.push(actor.clone());
                    cx.emit(PeoplePickerEvent::Added(actor));
                }
            }
            Some(PeopleRow::Team { team, checked }) => {
                let picked = self.teams.get_or_insert_with(Vec::new);
                if checked {
                    picked.retain(|slug| *slug != team.slug);
                    cx.emit(TeamPickerEvent::Removed(team));
                } else {
                    picked.push(team.slug.clone());
                    cx.emit(TeamPickerEvent::Added(team));
                }
            }
            None => return,
        }
        cx.notify();
    }

    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if *event == TextInputEvent::Changed {
            self.highlight.reset();
            self.search_github(cx);
            cx.notify();
        }
    }

    /// Asks GitHub for collaborators matching the filter beyond the cached page; the latest
    /// filter wins.
    fn search_github(&mut self, cx: &mut Context<'_, Self>) {
        let query = self.input.read(cx).text().trim().to_owned();
        let Some(cache) = collaborators::cache(cx).filter(|_| !query.is_empty()) else {
            self.searched.clear();
            self.search = None;
            return;
        };
        let repo_ref = RepoRef::new(&self.repo.owner, &self.repo.name);
        let task = cache.update(cx, |cache, cx| {
            cache.search(&self.repo.host, &repo_ref, &query, cx)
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

    fn on_confirm(
        &mut self,
        _: &text_actions::Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(index) = self.highlight.index() {
            self.toggle(index, window, cx);
        }
    }

    #[expect(clippy::unused_self, reason = "an action listener takes the view")]
    fn on_cancel(&mut self, _: &text_actions::Cancel, _: &mut Window, cx: &mut Context<'_, Self>) {
        cx.emit(PeoplePickerEvent::Dismissed);
    }
}

impl Focusable for PeoplePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PeoplePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let people = self.people(cx);
        let count = people.len();
        let choices: Vec<Choice> = people
            .into_iter()
            .map(|row| match row {
                PeopleRow::Person {
                    actor,
                    secondary,
                    checked,
                } => {
                    let avatar = Avatar::new(actor.login.clone()).size(AvatarSize::Sm);
                    let avatar = if actor.avatar_url.is_empty() {
                        avatar
                    } else {
                        avatar.image(SharedString::from(actor.avatar_url.clone()))
                    };
                    Choice {
                        id: format!("person-{}", actor.login).into(),
                        leading: Some(avatar.into_any_element()),
                        label: actor.login.into(),
                        secondary: secondary.map(Into::into),
                        checked,
                    }
                }
                PeopleRow::Team { team, checked } => Choice {
                    id: format!("team-{}", team.slug).into(),
                    leading: Some(
                        Avatar::new(team.name.clone())
                            .size(AvatarSize::Sm)
                            .into_any_element(),
                    ),
                    label: team.name.into(),
                    secondary: Some(format!("Team {}/{}", self.repo.owner, team.slug).into()),
                    checked,
                },
            })
            .collect();
        self.highlight.follow(&choices);
        div()
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_cancel))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if move_highlight(event, &mut this.highlight, count) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PeoplePickerEvent::Dismissed)))
            .child(frame(
                "people-picker",
                self.title,
                &self.input,
                choices,
                &self.highlight,
                Some("No one matches.".into()),
                |this: &mut Self, index, window, cx| this.toggle(index, window, cx),
                cx,
            ))
    }
}

/// What a [`LabelPicker`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LabelPickerEvent {
    /// A label was picked.
    Added(Label),
    /// A label was unpicked.
    Removed(Label),
    /// Esc or a click outside.
    Dismissed,
}

/// Picks labels among a repository's labels (read from GitHub once per run).
pub struct LabelPicker {
    repo: RemoteRepo,
    input: Entity<TextInput>,
    selected: Vec<Label>,
    highlight: Highlight,
    _subscription: Subscription,
}

impl EventEmitter<LabelPickerEvent> for LabelPicker {}

impl std::fmt::Debug for LabelPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LabelPicker")
            .field("selected", &self.selected.len())
            .finish_non_exhaustive()
    }
}

impl LabelPicker {
    /// A picker over `repo`'s labels with `selected` checked; loads the labels.
    pub fn new(
        repo: RemoteRepo,
        selected: Vec<Label>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = filter_field("Filter labels", window, cx);
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, event, _, cx| {
            if *event == TextInputEvent::Changed {
                this.highlight.reset();
                cx.notify();
            }
        });
        repo_meta::load_labels(&repo, false, cx);
        Self {
            repo,
            input,
            selected,
            highlight: Highlight::default(),
            _subscription: subscription,
        }
    }

    /// The labels picked.
    pub fn selected(&self) -> &[Label] {
        &self.selected
    }

    /// The rows: every label matching the filter (by name or description), picked ones
    /// checked; picked labels the repository no longer lists come first.
    fn labels(&self, cx: &App) -> Vec<(Label, bool)> {
        let query = self.input.read(cx).text().trim().to_lowercase();
        let all = match repo_meta::labels(&self.repo, cx) {
            Loaded::Ready(labels) => labels,
            _ => Vec::new(),
        };
        let mut rows: Vec<(Label, bool)> = self
            .selected
            .iter()
            .filter(|label| !all.iter().any(|known| known.name == label.name))
            .map(|label| (label.clone(), true))
            .collect();
        rows.extend(all.into_iter().map(|label| {
            let checked = self.selected.iter().any(|known| known.name == label.name);
            (label, checked)
        }));
        rows.retain(|(label, _)| {
            matches(&label.name, &query)
                || label
                    .description
                    .as_deref()
                    .is_some_and(|text| matches(text, &query))
        });
        rows
    }

    fn toggle(&mut self, index: usize, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((label, checked)) = self.labels(cx).into_iter().nth(index) else {
            return;
        };
        if checked {
            self.selected.retain(|known| known.name != label.name);
            cx.emit(LabelPickerEvent::Removed(label));
        } else {
            self.selected.push(label.clone());
            cx.emit(LabelPickerEvent::Added(label));
        }
        cx.notify();
    }
}

impl Focusable for LabelPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for LabelPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let labels = self.labels(cx);
        let count = labels.len();
        let empty = Some(status_text(
            &repo_meta::labels(&self.repo, cx),
            "No labels match.",
        ));
        let choices: Vec<Choice> = labels
            .into_iter()
            .map(|(label, checked)| {
                let dot = div()
                    .size(metrics::LABEL_DOT)
                    .rounded_full()
                    .bg(label_color(&label.color).unwrap_or(colors.state_neutral));
                Choice {
                    id: format!("label-{}", label.name).into(),
                    leading: Some(dot.into_any_element()),
                    label: label.name.into(),
                    secondary: label.description.map(Into::into),
                    checked,
                }
            })
            .collect();
        self.highlight.follow(&choices);
        div()
            .on_action(
                cx.listener(|this: &mut Self, _: &text_actions::Confirm, window, cx| {
                    if let Some(index) = this.highlight.index() {
                        this.toggle(index, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|_, _: &text_actions::Cancel, _, cx| {
                cx.emit(LabelPickerEvent::Dismissed);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if move_highlight(event, &mut this.highlight, count) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(LabelPickerEvent::Dismissed)))
            .child(frame(
                "label-picker",
                "Labels",
                &self.input,
                choices,
                &self.highlight,
                empty,
                |this: &mut Self, index, window, cx| this.toggle(index, window, cx),
                cx,
            ))
    }
}

/// What a [`MilestonePicker`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MilestonePickerEvent {
    /// A milestone was chosen, or `None` for no milestone.
    Chose(Option<Milestone>),
    /// Esc or a click outside.
    Dismissed,
}

/// The row that takes the milestone away.
const NO_MILESTONE: &str = "No milestone";

/// Picks one of a repository's open milestones, or none.
pub struct MilestonePicker {
    repo: RemoteRepo,
    input: Entity<TextInput>,
    selected: Option<Milestone>,
    highlight: Highlight,
    _subscription: Subscription,
}

impl EventEmitter<MilestonePickerEvent> for MilestonePicker {}

impl std::fmt::Debug for MilestonePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MilestonePicker")
            .field("selected", &self.selected.as_ref().map(|m| m.number))
            .finish_non_exhaustive()
    }
}

impl MilestonePicker {
    /// A picker over `repo`'s open milestones with `selected` checked; loads them.
    pub fn new(
        repo: RemoteRepo,
        selected: Option<Milestone>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = filter_field("Filter milestones", window, cx);
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, event, _, cx| {
            if *event == TextInputEvent::Changed {
                this.highlight.reset();
                cx.notify();
            }
        });
        repo_meta::load_milestones(&repo, false, cx);
        Self {
            repo,
            input,
            selected,
            highlight: Highlight::default(),
            _subscription: subscription,
        }
    }

    /// The milestone chosen.
    pub fn selected(&self) -> Option<&Milestone> {
        self.selected.as_ref()
    }

    /// The rows matching the filter: "No milestone", the one chosen, then the other open
    /// milestones (soonest due first, as GitHub lists them).
    fn rows(&self, cx: &App) -> Vec<Option<Milestone>> {
        let query = self.input.read(cx).text().trim().to_lowercase();
        let mut rows = Vec::new();
        if matches(NO_MILESTONE, &query) {
            rows.push(None);
        }
        if let Some(current) = &self.selected
            && matches(&current.title, &query)
        {
            rows.push(Some(current.clone()));
        }
        if let Loaded::Ready(milestones) = repo_meta::milestones(&self.repo, cx) {
            for milestone in milestones {
                let current = self
                    .selected
                    .as_ref()
                    .is_some_and(|m| m.number == milestone.number);
                if !current && matches(&milestone.title, &query) {
                    rows.push(Some(milestone));
                }
            }
        }
        rows
    }

    fn choose(&mut self, index: usize, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(choice) = self.rows(cx).into_iter().nth(index) else {
            return;
        };
        let same = choice.as_ref().map(|m| m.number) == self.selected.as_ref().map(|m| m.number);
        if !same {
            self.selected.clone_from(&choice);
            cx.emit(MilestonePickerEvent::Chose(choice));
        }
        cx.emit(MilestonePickerEvent::Dismissed);
        cx.notify();
    }
}

impl Focusable for MilestonePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for MilestonePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let count = rows.len();
        let current = self.selected.as_ref().map(|m| m.number);
        let loaded = repo_meta::milestones(&self.repo, cx);
        let empty = Some(status_text(&loaded, "No milestones match."));
        let choices: Vec<Choice> = rows
            .into_iter()
            .map(|row| match row {
                None => Choice {
                    id: "milestone-none".into(),
                    leading: None,
                    label: NO_MILESTONE.into(),
                    secondary: None,
                    checked: current.is_none(),
                },
                Some(milestone) => Choice {
                    id: format!("milestone-{}", milestone.number).into(),
                    leading: None,
                    checked: current == Some(milestone.number),
                    secondary: milestone
                        .due_on
                        .map(|due| format!("Due {}", due.format("%b %-d, %Y")).into()),
                    label: milestone.title.into(),
                },
            })
            .collect();
        self.highlight.follow(&choices);
        div()
            .on_action(
                cx.listener(|this: &mut Self, _: &text_actions::Confirm, window, cx| {
                    if let Some(index) = this.highlight.index() {
                        this.choose(index, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|_, _: &text_actions::Cancel, _, cx| {
                cx.emit(MilestonePickerEvent::Dismissed);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if move_highlight(event, &mut this.highlight, count) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(MilestonePickerEvent::Dismissed)))
            .child(frame(
                "milestone-picker",
                "Milestone",
                &self.input,
                choices,
                &self.highlight,
                empty,
                |this: &mut Self, index, window, cx| this.choose(index, window, cx),
                cx,
            ))
    }
}

/// What a [`BasePicker`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BasePickerEvent {
    /// A branch other than the current base was chosen.
    Chose(String),
    /// Esc, a click outside, or a choice made.
    Dismissed,
}

/// Picks the branch a pull request merges into. It offers `branches` (the
/// repository's branches as a local clone knows them, when there is one; the caller leaves
/// out the head) matching the filter, and, when the filter names a branch not in the list,
/// a first row that uses the typed name: GitHub has the final say and refuses a branch it
/// does not have, which the caller explains.
pub struct BasePicker {
    input: Entity<TextInput>,
    current: String,
    branches: Vec<String>,
    highlight: Highlight,
    _subscription: Subscription,
}

impl EventEmitter<BasePickerEvent> for BasePicker {}

impl std::fmt::Debug for BasePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BasePicker")
            .field("current", &self.current)
            .field("branches", &self.branches.len())
            .finish_non_exhaustive()
    }
}

/// One row of a [`BasePicker`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum BaseChoice {
    /// The name as typed, not among the known branches.
    Typed(String),
    /// A known branch.
    Known(String),
}

impl BasePicker {
    /// A picker over `branches` with `current` (the base now) checked and listed first.
    pub fn new(
        current: String,
        branches: Vec<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = filter_field("Find or type a branch", window, cx);
        let subscription = cx.subscribe_in(&input, window, |this: &mut Self, _, event, _, cx| {
            if *event == TextInputEvent::Changed {
                this.highlight.reset();
                cx.notify();
            }
        });
        Self {
            input,
            current,
            branches,
            highlight: Highlight::default(),
            _subscription: subscription,
        }
    }

    /// The rows for the filter: the typed name when no branch has exactly that name, then
    /// the current base, then the other branches containing the filter.
    fn rows(&self, cx: &App) -> Vec<BaseChoice> {
        let typed = self.input.read(cx).text().trim().to_owned();
        let query = typed.to_lowercase();
        let mut rows = Vec::new();
        let known = typed == self.current || self.branches.contains(&typed);
        if !typed.is_empty() && !known {
            rows.push(BaseChoice::Typed(typed));
        }
        if matches(&self.current, &query) {
            rows.push(BaseChoice::Known(self.current.clone()));
        }
        rows.extend(
            self.branches
                .iter()
                .filter(|branch| **branch != self.current && matches(branch, &query))
                .cloned()
                .map(BaseChoice::Known),
        );
        rows
    }

    fn choose(&mut self, index: usize, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(choice) = self.rows(cx).into_iter().nth(index) else {
            return;
        };
        let (BaseChoice::Typed(branch) | BaseChoice::Known(branch)) = choice;
        if branch != self.current {
            cx.emit(BasePickerEvent::Chose(branch));
        }
        cx.emit(BasePickerEvent::Dismissed);
    }
}

impl Focusable for BasePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for BasePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let count = rows.len();
        let choices: Vec<Choice> = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| match row {
                BaseChoice::Typed(name) => Choice {
                    id: "base-typed".into(),
                    leading: None,
                    label: format!("Use “{name}”").into(),
                    secondary: None,
                    checked: false,
                },
                BaseChoice::Known(name) => Choice {
                    id: format!("base-branch-{index}").into(),
                    leading: None,
                    checked: name == self.current,
                    label: name.into(),
                    secondary: None,
                },
            })
            .collect();
        self.highlight.follow(&choices);
        div()
            .debug_selector(|| "base-picker".into())
            .on_action(
                cx.listener(|this: &mut Self, _: &text_actions::Confirm, window, cx| {
                    if let Some(index) = this.highlight.index() {
                        this.choose(index, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|_, _: &text_actions::Cancel, _, cx| {
                cx.emit(BasePickerEvent::Dismissed);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if move_highlight(event, &mut this.highlight, count) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(BasePickerEvent::Dismissed)))
            .child(frame(
                "base-picker",
                "Base branch",
                &self.input,
                choices,
                &self.highlight,
                Some("Type the name of a branch on GitHub.".into()),
                |this: &mut Self, index, window, cx| this.choose(index, window, cx),
                cx,
            ))
    }
}
