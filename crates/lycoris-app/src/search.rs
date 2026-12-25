//! The Search screen: one field in GitHub's search syntax over every
//! repository the account can see, with issues and pull requests mixed in one list.
//!
//! - **Presets** above the results write a query into the field: "My issues" (assigned,
//!   created, mentioning) and "My pull requests". The field shows the query, so a preset is a
//!   starting point to edit, not a mode.
//! - **Completion** for the word being typed: qualifier names (`is:`, `author:`,
//!   `assignee:`, `involves:`, `label:`, `repo:`, `org:`), then their values from what the
//!   app holds in memory (`complete`). Up and Down move in the menu, Tab or Enter take one.
//! - **Results** open in the app: Down from the field moves into the rows, Enter opens the
//!   selected one in the Pull requests or the Issues screen; a click does the same.
//!
//! # Speed and requests
//!
//! The results live in [`ItemSearch`] (`lycoris_state`), one per app: a query seen before
//! shows its results in the frame it is typed, requests are debounced and paced, and a
//! hidden screen asks nothing. The screen itself only draws the rows in view
//! (`uniform_list`).

mod complete;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, Window, actions, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{RepoRef, SearchItem};
use lycoris_state::ItemSearch;
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::github::Person;
use lycoris_ui::{
    Button, ButtonSize, EmptyState, Icon, Placeholder, PopoverSurface, RowSelection,
    ScrollbarOverlay, StyledExt as _, Surface, TextInput, TextInputEvent, menu_actions,
};

use self::complete::{Completion, Preset, Values};
use crate::clock::Age;
use crate::commands::{Category, Command, CommandRegistry};
use crate::hovercards::item_state;
use crate::inline_text::TitleText;
use crate::item_row::{ItemRow, list_band, meta_color};
use crate::pull_requests::OpenPullRequest;
use crate::screens::issues::{IssuesScreen, OpenIssue};
use crate::shell::ScreenStatus;
use crate::{AppState, Screen};

actions!(
    search,
    [
        /// Shows the Search screen with its field focused (Ctrl+Shift+K).
        Show,
        /// Takes the highlighted completion, opens the selected result, or asks GitHub for
        /// the query now (Enter in the Search screen).
        Confirm,
        /// Takes the highlighted completion (Tab in the search field).
        AcceptCompletion,
    ]
);

/// The most completions offered at once.
const MAX_COMPLETIONS: usize = 8;

/// Rows from the end at which the next page of results is asked for.
const PAGE_AHEAD: usize = 10;

/// The app's search model, and the account whose view of GitHub its results are.
struct Model {
    search: Entity<ItemSearch>,
    /// The account that answers the searches (the first one); `None` while nobody is
    /// signed in, when nothing can have been found yet.
    account: Option<AccountKey>,
}

impl Global for Model {}

/// The account searches go through: the first one, whose host is searched.
fn searching_account(cx: &App) -> Option<AccountKey> {
    let session = AppState::global(cx).session.read(cx);
    session
        .accounts()
        .first()
        .map(|account| account.key.clone())
}

/// Keeps the search model to one account's results and returns it (`None` before `init`).
///
/// The model remembers results by host and query, so when another account starts to answer
/// for the host (the first one removed, or signed out and another signed in) a model that
/// remembers nothing takes its place, with the same query: what one account's token found,
/// private repositories included, never shows under another. Called whenever the session
/// changes, by `init`'s observer and by the screen, which then moves to the model returned.
fn follow_account(cx: &mut App) -> Option<Entity<ItemSearch>> {
    let account = searching_account(cx);
    let model = cx.try_global::<Model>()?;
    let current = model.search.clone();
    if model.account == account {
        return Some(current);
    }
    let search = if model.account.is_some() {
        let session = AppState::global(cx).session.clone();
        let query = current.read(cx).query().to_owned();
        current.update(cx, |search, cx| search.set_shown(false, cx));
        cx.new(|cx| {
            let mut search = ItemSearch::new(session);
            search.set_query(&query, cx);
            search
        })
    } else {
        current
    };
    cx.set_global(Model {
        search: search.clone(),
        account,
    });
    Some(search)
}

/// Creates the search model and registers what works from anywhere.
pub(crate) fn init(cx: &mut App) {
    let session = AppState::global(cx).session.clone();
    let search = cx.new(|_| ItemSearch::new(session.clone()));
    let account = searching_account(cx);
    cx.set_global(Model { search, account });
    cx.observe(&session, |_, cx| {
        follow_account(cx);
    })
    .detach();
    cx.on_action(|_: &Show, cx| {
        crate::navigation::in_main_window(cx, |window, cx| {
            let Some(shell) = AppState::global(cx).shell() else {
                return;
            };
            let view = shell.update(cx, |shell, cx| {
                shell.navigate(Screen::Search, window, cx);
                shell.screen_view(Screen::Search)
            });
            if let Some(screen) = view.and_then(|view| view.downcast::<SearchScreen>().ok()) {
                screen.update(cx, |screen, cx| screen.focus_field(window, cx));
            }
        });
    });
    CommandRegistry::register(
        Command::new(Show, "Search issues and pull requests", Category::View).synonyms(&[
            "my issues",
            "my pull requests",
            "find issue",
            "search github",
        ]),
        cx,
    );
}

/// The app's search results model, once `init` ran.
pub fn model(cx: &App) -> Option<Entity<ItemSearch>> {
    cx.try_global::<Model>().map(|model| model.search.clone())
}

/// The status bar of the Search screen: nothing of its own.
pub(crate) fn status() -> ScreenStatus {
    ScreenStatus::new()
}

/// The Search screen.
pub struct SearchScreen {
    model: Entity<ItemSearch>,
    focus: FocusHandle,
    field: Entity<TextInput>,
    completions: Vec<Completion>,
    /// The completion Up and Down moved to.
    highlighted: Option<usize>,
    /// The result Up and Down moved to.
    selected: Option<usize>,
    /// Which one that is, to find it again when the results are read anew.
    selected_item: Option<(RepoRef, u64)>,
    scroll: UniformListScrollHandle,
    /// Whether the shell shows this screen, and whether its window is the active one: the
    /// model asks GitHub only while both hold.
    on_screen: bool,
    window_active: bool,
    subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for SearchScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchScreen")
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl SearchScreen {
    /// The screen over the app's search model, with the query it last showed.
    ///
    /// # Panics
    ///
    /// When called before [`crate::init`].
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let session = state.session.clone();
        let shell = state.shell();
        let model = model(cx).unwrap_or_else(|| {
            // `init` made it; a screen built without it still works, on a model of its own.
            let session = session.clone();
            cx.new(|_| ItemSearch::new(session))
        });
        let query = model.read(cx).query().to_owned();
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Search issues and pull requests on GitHub")
                .search()
                .with_text(&query)
        });
        let mut subscriptions = vec![
            cx.subscribe_in(&field, window, Self::on_field_event),
            cx.observe(&model, |this, _, cx| this.results_changed(cx)),
            cx.observe(&session, |this, _, cx| this.sync_host(cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                this.window_active = window.is_window_active();
                this.sync_shown(cx);
            }),
        ];
        if let Some(shell) = shell {
            // Read from the observer, never here: the shell is building this screen.
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                this.on_screen = shell.read(cx).screen() == Screen::Search;
                this.sync_shown(cx);
            }));
        }
        let mut this = Self {
            model,
            focus: cx.focus_handle(),
            field,
            completions: Vec::new(),
            highlighted: None,
            selected: None,
            selected_item: None,
            scroll: UniformListScrollHandle::new(),
            // Built because it is about to show.
            on_screen: true,
            window_active: true,
            subscriptions,
        };
        this.sync_host(cx);
        this.sync_shown(cx);
        // The model is the app's and outlives the screen: a screen that goes away, for
        // example with its window, must not leave it refreshing unseen.
        cx.on_release(|this, cx| {
            this.model
                .update(cx, |model, cx| model.set_shown(false, cx));
        })
        .detach();
        this
    }

    /// Focuses the query field and selects its text, ready to type over.
    pub fn focus_field(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.field.update(cx, TextInput::select_all);
        window.focus(&self.field.focus_handle(cx), cx);
    }

    /// The query field.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// The index of the selected result, if Up or Down moved to one.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// What the field offers for the word being typed.
    pub fn completions(&self) -> Vec<String> {
        self.completions
            .iter()
            .map(|completion| completion.insert.clone())
            .collect()
    }

    /// Searches the host of the first account: the search is one account's view of GitHub.
    fn sync_host(&mut self, cx: &mut Context<'_, Self>) {
        self.adopt_model(cx);
        let host = AppState::global(cx)
            .session
            .read(cx)
            .accounts()
            .first()
            .map(|account| account.key.host.clone());
        self.model.update(cx, |model, cx| model.set_host(host, cx));
    }

    /// Moves to the app's search model when an account change replaced it
    /// ([`follow_account`]): the results of the account before are gone with the old one.
    fn adopt_model(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = follow_account(cx) else {
            return;
        };
        if model == self.model {
            return;
        }
        self.subscriptions
            .push(cx.observe(&model, |this, _, cx| this.results_changed(cx)));
        self.model = model;
        self.select(None, cx);
        self.sync_shown(cx);
        cx.notify();
    }

    fn sync_shown(&mut self, cx: &mut Context<'_, Self>) {
        let shown = self.on_screen && self.window_active;
        self.model
            .update(cx, |model, cx| model.set_shown(shown, cx));
    }

    fn on_field_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                let text = self.field.read(cx).text().to_owned();
                self.model
                    .update(cx, |model, cx| model.set_query(&text, cx));
                self.select(None, cx);
                self.update_completions(cx);
            }
            TextInputEvent::Cancelled | TextInputEvent::Blurred => {
                self.completions.clear();
                self.highlighted = None;
                cx.notify();
            }
            // Enter arrives as `Confirm`, bound in the `Search` context.
            TextInputEvent::Confirmed | TextInputEvent::Focused => {}
        }
    }

    /// The values the completions draw on: what the app holds in memory, nothing requested.
    fn values(&self, cx: &App) -> Values {
        let state = AppState::global(cx);
        let mut people: Vec<String> = Vec::new();
        let mut labels: Vec<String> = Vec::new();
        if let Some(results) = self.model.read(cx).results() {
            people.extend(
                results
                    .items
                    .iter()
                    .filter_map(|item| item.author.as_ref())
                    .map(|author| author.login.clone()),
            );
        }
        let issues = state
            .shell()
            .and_then(|shell| shell.read(cx).screen_view(Screen::Issues))
            .and_then(|view| view.downcast::<IssuesScreen>().ok());
        if let Some(list) = issues.and_then(|screen| screen.read(cx).list().cloned()) {
            for issue in list.read(cx).rows(cx) {
                people.extend(issue.author.iter().map(|author| author.login.clone()));
                people.extend(issue.assignees.iter().map(|person| person.login.clone()));
                labels.extend(issue.labels.iter().map(|label| label.name.clone()));
            }
        }
        let mut repositories: Vec<String> = state
            .workspace
            .read(cx)
            .repositories()
            .iter()
            .filter_map(|model| {
                let snapshot = model.read(cx).snapshot()?;
                let remote = lycoris_state::github_remote(&snapshot.remotes)?;
                Some(format!("{}/{}", remote.owner, remote.name))
            })
            .collect();
        for list in [&mut people, &mut labels, &mut repositories] {
            sort_values(list);
        }
        Values {
            people,
            labels,
            repositories,
        }
    }

    fn update_completions(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.field.read(cx).text().to_owned();
        let values = self.values(cx);
        self.completions = complete::complete(&text, &values, MAX_COMPLETIONS);
        self.highlighted = None;
        cx.notify();
    }

    fn take_completion(
        &mut self,
        completion: &Completion,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let text = complete::apply(self.field.read(cx).text(), completion);
        self.set_text(&text, window, cx);
    }

    /// Writes `text` into the field as if typed: searched for, and completed.
    fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.field.update(cx, |field, cx| field.set_text(text, cx));
        self.model.update(cx, |model, cx| model.set_query(text, cx));
        self.select(None, cx);
        self.update_completions(cx);
        window.focus(&self.field.focus_handle(cx), cx);
    }

    /// Selects result `index`, and remembers which one it is.
    fn select(&mut self, index: Option<usize>, cx: &App) {
        self.selected_item = index
            .and_then(|index| self.model.read(cx).results()?.items.get(index))
            .map(|item| (item.repo.clone(), item.number));
        self.selected = index;
    }

    /// The results were read again: the selection goes with its issue or pull request, which
    /// may be in another row now, and is dropped with it.
    fn results_changed(&mut self, cx: &mut Context<'_, Self>) {
        if let Some((repo, number)) = &self.selected_item {
            let row = self.model.read(cx).results().and_then(|results| {
                results
                    .items
                    .iter()
                    .position(|item| item.number == *number && item.repo == *repo)
            });
            self.select(row, cx);
        }
        cx.notify();
    }

    /// Up or Down: in the completion menu while it is open, else among the results.
    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let in_results = self.completions.is_empty();
        let (count, at) = if in_results {
            (self.result_count(cx), self.selected)
        } else {
            (self.completions.len(), self.highlighted)
        };
        if count == 0 {
            return;
        }
        let next = match at {
            None if forward => Some(0),
            None => None,
            Some(0) if !forward => None,
            Some(index) if forward => Some((index + 1).min(count - 1)),
            Some(index) => Some(index - 1),
        };
        if in_results {
            self.select(next, cx);
            if let Some(index) = next {
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            }
        } else {
            self.highlighted = next;
        }
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(completion) = self
            .highlighted
            .and_then(|index| self.completions.get(index))
            .cloned()
        {
            self.take_completion(&completion, window, cx);
        } else if let Some(index) = self.selected {
            self.open(index, window, cx);
        } else {
            self.completions.clear();
            self.model.update(cx, ItemSearch::submit);
            cx.notify();
        }
    }

    fn accept_completion(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let index = self.highlighted.unwrap_or(0);
        if let Some(completion) = self.completions.get(index).cloned() {
            self.take_completion(&completion, window, cx);
        }
    }

    fn result_count(&self, cx: &App) -> usize {
        self.model
            .read(cx)
            .results()
            .map_or(0, |results| results.items.len())
    }

    /// Opens result `index` in the screen of its kind.
    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let model = self.model.read(cx);
        let Some(host) = model.host().map(str::to_owned) else {
            return;
        };
        let Some(item) = model.results().and_then(|results| results.items.get(index)) else {
            return;
        };
        let repo = RemoteRepo {
            host,
            owner: item.repo.owner.clone(),
            name: item.repo.name.clone(),
        };
        let number = item.number;
        if item.kind.is_pull_request() {
            window.dispatch_action(Box::new(OpenPullRequest { repo, number }), cx);
        } else {
            window.dispatch_action(Box::new(OpenIssue { repo, number }), cx);
        }
    }

    fn render_presets(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let current = Preset::of(self.field.read(cx).text());
        let theme = cx.theme();
        let label = |text: &'static str| {
            div()
                .flex_none()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_tertiary)
                .child(text)
        };
        let button = |preset: Preset, cx: &mut Context<'_, Self>| {
            let index = Preset::ALL.iter().position(|other| *other == preset);
            let selector = format!("search-preset-{}", index.unwrap_or_default());
            div().debug_selector(move || selector).child(
                Button::new(("search-preset", index.unwrap_or_default()), preset.label())
                    .size(ButtonSize::Sm)
                    .when(current != Some(preset), Button::ghost)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_text(&preset.query(), window, cx);
                        this.completions.clear();
                        this.model.update(cx, ItemSearch::submit);
                    })),
            )
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(label("My issues"))
            .child(button(Preset::Assigned, cx))
            .child(button(Preset::Created, cx))
            .child(button(Preset::Mentioned, cx))
            .child(div().w_2())
            .child(button(Preset::MyPullRequests, cx))
            .into_any_element()
    }

    fn render_completions(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let row_height = cx.theme().list_row_height();
        let rows = self
            .completions
            .iter()
            .enumerate()
            .map(|(index, completion)| {
                let highlighted = self.highlighted == Some(index);
                let taken = completion.clone();
                div()
                    .id(("search-completion", index))
                    .debug_selector(move || format!("search-completion-{index}"))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(row_height)
                    .px_2()
                    .rounded(metrics::RADIUS_SM)
                    .when(highlighted, |row| row.bg(colors.accent_subtle_raised))
                    .when(!highlighted, |row| {
                        row.hover(move |style| style.bg(colors.hover_raised))
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        // Keep the field focused: the click takes the suggestion.
                        window.prevent_default();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.take_completion(&taken, window, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .font_family(typography.code_family.clone())
                            .type_style(typography.code_sm())
                            .text_color(colors.text_primary)
                            .child(completion.insert.trim_end().to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(completion.detail),
                    )
            })
            .collect::<Vec<_>>();
        div()
            .debug_selector(|| "search-completions".into())
            .absolute()
            .top_full()
            .left_0()
            .mt_1()
            .child(
                PopoverSurface::new()
                    .w(metrics::COMPLETION_MENU_WIDTH)
                    .children(rows),
            )
            .into_any_element()
    }

    /// The line between the presets and the rows: how many results, or why there are none.
    fn status_line(&self, cx: &App) -> SharedString {
        let model = self.model.read(cx);
        if model.host().is_none() {
            return "Sign in to GitHub to search.".into();
        }
        if let Some(error) = model.error() {
            return format!("GitHub could not run this search: {error}").into();
        }
        match model.results() {
            Some(results) if results.total == 1 => "1 result".into(),
            Some(results) => {
                let total = lycoris_ui::grouped(results.total);
                format!("{total} results").into()
            }
            None if model.is_loading() => "Searching…".into(),
            None => SharedString::default(),
        }
    }

    fn render_rows(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let count = self.result_count(cx);
        let view = cx.entity();
        let focused = self.focus.contains_focused(window, cx);
        let rows = uniform_list("search-rows", count, move |range, _, cx| {
            view.update(cx, |this, cx| {
                if range.end + PAGE_AHEAD >= count {
                    this.model.update(cx, ItemSearch::load_more);
                }
                let items: Vec<(usize, SearchItem)> = {
                    let model = this.model.read(cx);
                    let Some(results) = model.results() else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|index| Some((index, results.items.get(index)?.clone())))
                        .collect()
                };
                items
                    .into_iter()
                    .map(|(index, item)| {
                        let selection = match (this.selected == Some(index), focused) {
                            (false, _) => RowSelection::None,
                            (true, true) => RowSelection::Focused,
                            (true, false) => RowSelection::Unfocused,
                        };
                        let opener = cx.entity().downgrade();
                        div()
                            .debug_selector(move || format!("search-row-{index}"))
                            .child(result_row(index, &item, selection, cx).on_click(Some(
                                Box::new(move |_, window, cx| {
                                    opener
                                        .update(cx, |this, cx| this.open(index, window, cx))
                                        .ok();
                                }),
                            )))
                    })
                    .collect()
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        div()
            .relative()
            .size_full()
            .child(rows)
            .child(ScrollbarOverlay::new(
                "search-scrollbar",
                self.scroll.0.borrow().base_handle.clone(),
            ))
            .into_any_element()
    }

    fn render_empty(&self, cx: &App) -> Option<AnyElement> {
        let model = self.model.read(cx);
        let empty = if model.query().is_empty() {
            EmptyState::new("Search GitHub").description(
                "Type a query in GitHub's search syntax, or start from one of the presets above.",
            )
        } else if model
            .results()
            .is_some_and(|results| results.items.is_empty())
        {
            EmptyState::new("Nothing matches")
                .description("No issue or pull request matches this query.")
        } else {
            return None;
        };
        Some(Placeholder::new("search-empty", empty).into_any_element())
    }
}

/// One result: its title, then where it is, who opened it, when it changed and its comments.
fn result_row(index: usize, item: &SearchItem, selection: RowSelection, cx: &App) -> ItemRow {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let meta = meta_color(selection, Surface::Panel, &colors);
    let title_line = div()
        .flex()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .type_style(typography.md_medium())
        .child(TitleText::new(
            item.title.clone(),
            typography.md_medium(),
            colors.text_primary,
        ));
    let author = item.author.as_ref().map_or_else(
        || "a deleted user".to_owned(),
        |author| author.login.clone(),
    );
    let comments = (item.comments > 0).then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                Icon::new(IconName::MessageSquare)
                    .size(metrics::ICON_XS)
                    .color(meta),
            )
            .child(item.comments.to_string())
    });
    let meta_line = div()
        .flex()
        .items_center()
        .gap_4()
        .min_w_0()
        .type_style(typography.sm())
        .font_features(Typography::tabular_features())
        .text_color(meta)
        .whitespace_nowrap()
        .child(
            div()
                .flex_shrink(1.)
                .min_w_0()
                .truncate()
                .child(format!("{}#{} by {author}", item.repo, item.number)),
        )
        .child(div().flex_none().child(
            Age::short(("search-updated", index), item.updated_at.timestamp()).prefix("updated "),
        ))
        .children(comments);
    let people = item
        .author
        .iter()
        .map(|author| {
            let url = (!author.avatar_url.is_empty())
                .then(|| SharedString::from(author.avatar_url.clone()));
            Person::new(author.login.clone(), url)
        })
        .collect();
    ItemRow::new(
        ("search-row", index),
        item_state(item.kind),
        title_line,
        meta_line,
    )
    .people("Author", people)
    .selection(selection)
}

impl Focusable for SearchScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SearchScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let status_style = theme.typography.sm();
        let status = self.status_line(cx);
        let field = div()
            .id("search-field")
            .relative()
            .child(self.field.clone())
            .when(!self.completions.is_empty(), |field| {
                field.child(self.render_completions(cx))
            });
        let body = match self.render_empty(cx) {
            Some(empty) => empty,
            None => self.render_rows(window, cx),
        };
        div()
            .id("search")
            .key_context("Search")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.step(true, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step(false, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &AcceptCompletion, window, cx| {
                this.accept_completion(window, cx);
            }))
            .child(
                list_band()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .child(field)
                    .child(self.render_presets(cx))
                    .child(
                        div()
                            .debug_selector(|| "search-status".into())
                            .h(status_style.line_height)
                            .type_style(status_style)
                            .font_features(Typography::tabular_features())
                            .text_color(colors.text_secondary)
                            .truncate()
                            .child(status),
                    ),
            )
            .child(list_band().flex_1().min_h_0().child(body))
    }
}

/// Sorts `values` ignoring case and drops repeats. Comparing lowercased characters as they
/// go allocates nothing per comparison, and the case-sensitive tie-break keeps equal
/// values next to each other, so `dedup` drops every repeat.
fn sort_values(values: &mut Vec<String>) {
    fn lowercase(value: &str) -> impl Iterator<Item = char> + '_ {
        value.chars().flat_map(char::to_lowercase)
    }
    values.sort_unstable_by(|a, b| lowercase(a).cmp(lowercase(b)).then_with(|| a.cmp(b)));
    values.dedup();
}

#[cfg(test)]
mod tests {
    use super::sort_values;

    #[test]
    fn values_sort_ignoring_case_and_every_repeat_goes() {
        let mut values: Vec<String> = ["ada", "Bob", "Ada", "ada", "bob", "Ada"]
            .map(str::to_owned)
            .to_vec();
        sort_values(&mut values);
        assert_eq!(values, ["Ada", "ada", "Bob", "bob"]);
    }
}
