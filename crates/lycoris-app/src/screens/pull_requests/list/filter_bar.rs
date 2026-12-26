//! [`FilterBar`]: the row of filter menus over the pull request list and the issue list
//! (Author, Label, Milestone, Reviews, Assignee, Status, Sort, Views), github.com's list
//! header in Lycoris's own controls.
//!
//! # One source of truth
//!
//! The bar holds no filter of its own. The list's filter field is the filter: every menu
//! reads the field's text as a [`SearchQuery`] to draw its check marks and its button
//! ("bug", "2 labels"), and every choice is an edit of that text ([`Edit`], applied by
//! [`apply`]) written back to the field, followed by [`FilterBarEvent::Edited`] so the list
//! applies it. Typing `label:bug` checks "bug" in the Label menu; unchecking it removes the
//! term and leaves the rest of the text as it was typed.
//!
//! # Where the choices come from
//!
//! - **The rows on screen** ([`Seen`]): their authors, labels and milestones are offered at
//!   once, with no request.
//! - **The repository** ([`FilterOptionsScope`]): its labels, open milestones and assignable
//!   people, one request per repository. The cached copy fills the menus from disk; GitHub
//!   is asked the first time a run opens a menu that lists them, never on a timer, never
//!   merely because a list is shown ([`options_of`] shares one scope between both lists).
//! - **Typing**: every menu narrows as one types, and a name the lists do not hold can be
//!   used as typed ("Filter by …").
//!
//! # Menus
//!
//! ↑/↓ move the highlight, Enter or a click chooses, Esc closes and gives the focus back.
//! Author, Milestone, Assignee, Reviews, Sort and Views are single choices and close on a
//! choice (choosing the checked entry clears it); Label and Status take several and stay
//! open. Alt+click (or Alt+Enter) on a label excludes it (`-label:bug`).
//!
//! # Views
//!
//! The Views menu lists the filters saved for this list (`[[github.saved_views]]` in the
//! settings file): choosing one replaces the filter, typing a name offers to save the
//! current filter under it (an existing name is replaced), and each view has a remove
//! button.

use std::collections::HashMap;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseUpEvent,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{RepoFilterOptions, RepoRef, SearchQuery, Sort, SortChoice};
use lycoris_state::{FilterOptionsScope, ScopeSync};
use lycoris_store::SavedView;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::label_color;
use lycoris_ui::{
    HoverFill as _, Icon, LazyRow, PopoverAnchor, PopoverPlacement, PopoverSurface, StyledExt as _,
    TextInput, TextInputEvent, Tooltip, text_actions,
};

use crate::AppState;

/// Which list a bar filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKind {
    /// The pull request list.
    Pulls,
    /// The issue list.
    Issues,
}

impl ListKind {
    /// The prefix of the bar's test selectors (`pull-filter-label`).
    fn prefix(self) -> &'static str {
        match self {
            ListKind::Pulls => "pull",
            ListKind::Issues => "issue",
        }
    }

    /// The `list` of this list's saved views.
    fn saved(self) -> &'static str {
        match self {
            ListKind::Pulls => SavedView::PULLS,
            ListKind::Issues => SavedView::ISSUES,
        }
    }

    /// The menus that narrow the list, in github.com's order.
    fn menus(self) -> &'static [MenuId] {
        match self {
            ListKind::Pulls => &[
                MenuId::Author,
                MenuId::Label,
                MenuId::Milestone,
                MenuId::Reviews,
                MenuId::Assignee,
                MenuId::Status,
            ],
            ListKind::Issues => &[
                MenuId::Author,
                MenuId::Label,
                MenuId::Milestone,
                MenuId::Assignee,
                MenuId::Status,
            ],
        }
    }
}

/// One menu of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    /// Who opened it (`author:`).
    Author,
    /// Its labels (`label:`, `-label:`, `no:label`); several.
    Label,
    /// Its milestone (`milestone:`, `no:milestone`).
    Milestone,
    /// Where its review stands and who reviews (`review:`, `reviewed-by:`,
    /// `review-requested:`, `user-review-requested:`). Pull requests only.
    Reviews,
    /// Who it is assigned to (`assignee:`, `no:assignee`).
    Assignee,
    /// Draft or ready, the checks and the linked issue of a pull request (`draft:`,
    /// `status:`, `linked:issue`); the linked pull request of an issue (`linked:pr`).
    Status,
    /// The order (`sort:`).
    Sort,
    /// The saved views.
    Views,
}

impl MenuId {
    /// The button's word.
    fn label(self, kind: ListKind) -> &'static str {
        match (self, kind) {
            (MenuId::Author, _) => "Author",
            (MenuId::Label, _) => "Label",
            (MenuId::Milestone, _) => "Milestone",
            (MenuId::Reviews, _) => "Reviews",
            (MenuId::Assignee, _) => "Assignee",
            (MenuId::Status, ListKind::Pulls) => "Status",
            (MenuId::Status, ListKind::Issues) => "Linked",
            (MenuId::Sort, _) => "Sort",
            (MenuId::Views, _) => "Views",
        }
    }

    /// The menu's part of a test selector.
    fn slug(self) -> &'static str {
        match self {
            MenuId::Author => "author",
            MenuId::Label => "label",
            MenuId::Milestone => "milestone",
            MenuId::Reviews => "reviews",
            MenuId::Assignee => "assignee",
            MenuId::Status => "status",
            MenuId::Sort => "sort",
            MenuId::Views => "views",
        }
    }

    /// Whether the menu takes several choices and so stays open after one.
    fn stays_open(self) -> bool {
        matches!(self, MenuId::Label | MenuId::Status)
    }

    /// Whether the menu lists the repository's labels, milestones or people.
    fn lists_repository(self) -> bool {
        matches!(
            self,
            MenuId::Author | MenuId::Label | MenuId::Milestone | MenuId::Reviews | MenuId::Assignee
        )
    }

    /// The placeholder of the menu's field.
    fn placeholder(self) -> &'static str {
        match self {
            MenuId::Author | MenuId::Assignee | MenuId::Reviews => "Filter people",
            MenuId::Label => "Filter labels",
            MenuId::Milestone => "Filter milestones",
            MenuId::Status | MenuId::Sort => "Filter",
            MenuId::Views => "Find a view, or name a new one",
        }
    }
}

/// The qualifiers the Reviews menu sets; it holds one choice across all of them.
const REVIEW_KEYS: [&str; 4] = [
    "review",
    "reviewed-by",
    "review-requested",
    "user-review-requested",
];

/// What the rows on screen offer the menus, before and beside the repository's own lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// Logins of authors, assignees and reviewers.
    pub(crate) people: Vec<String>,
    /// Labels: the name and the colour as GitHub gives it (`d73a4a`).
    pub(crate) labels: Vec<(String, String)>,
    /// Milestone titles.
    pub(crate) milestones: Vec<String>,
}

/// A person a menu offers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PersonChoice {
    login: String,
    name: Option<String>,
}

/// A label a menu offers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LabelChoice {
    name: String,
    color: String,
    description: Option<String>,
}

/// Everything the menus can list for one repository: its own lists first, then what only
/// the rows showed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Choices {
    people: Vec<PersonChoice>,
    labels: Vec<LabelChoice>,
    milestones: Vec<String>,
}

impl Choices {
    /// The repository's lists (when read) joined with what the rows show; people and
    /// labels by name, milestones as GitHub orders them with the rows' own after.
    fn of(options: Option<&RepoFilterOptions>, seen: Seen) -> Choices {
        let mut choices = Choices::default();
        if let Some(options) = options {
            choices
                .people
                .extend(options.people.iter().map(|user| PersonChoice {
                    login: user.login.clone(),
                    name: user.name.clone(),
                }));
            choices
                .labels
                .extend(options.labels.iter().map(|label| LabelChoice {
                    name: label.name.clone(),
                    color: label.color.clone(),
                    description: label.description.clone().filter(|text| !text.is_empty()),
                }));
            choices.milestones.extend(
                options
                    .milestones
                    .iter()
                    .map(|milestone| milestone.title.clone()),
            );
        }
        for login in seen.people {
            if !choices
                .people
                .iter()
                .any(|person| person.login.eq_ignore_ascii_case(&login))
            {
                choices.people.push(PersonChoice { login, name: None });
            }
        }
        for (name, color) in seen.labels {
            if !choices
                .labels
                .iter()
                .any(|label| label.name.eq_ignore_ascii_case(&name))
            {
                choices.labels.push(LabelChoice {
                    name,
                    color,
                    description: None,
                });
            }
        }
        for title in seen.milestones {
            if !choices.milestones.contains(&title) {
                choices.milestones.push(title);
            }
        }
        choices
            .people
            .sort_by_key(|person| person.login.to_lowercase());
        choices
            .labels
            .sort_by_key(|label| label.name.to_lowercase());
        choices
    }
}

/// One change a menu entry makes to the filter text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    /// `key:value` as the only term for `key`; chosen again, `key` is cleared.
    Only { key: &'static str, value: String },
    /// `key:value` beside the other terms for `key`; chosen again, it is removed.
    Toggle { key: &'static str, value: String },
    /// `-key:value` as the only term for `key`; chosen again, `key` is cleared.
    Without { key: &'static str, value: String },
    /// `no:<key>` instead of every term for `key`; chosen again, it is removed.
    Missing(&'static str),
    /// One term of the Reviews menu instead of every other one of its terms.
    Review {
        key: &'static str,
        value: String,
        negated: bool,
    },
    /// `sort:` for this order; the list's own order has no term.
    Order(Sort),
    /// This whole filter text (a saved view).
    Replace(String),
    /// Saves the current filter as a view of this name.
    SaveView(String),
}

/// How an entry stands in the current filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// Not part of the filter.
    Off,
    /// Asked for.
    Checked,
    /// Excluded (`-label:bug`).
    Excluded,
}

/// One entry of an open menu.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    label: SharedString,
    /// Quieter words after the label: a person's name, a label's description, a view's
    /// filter.
    detail: Option<SharedString>,
    /// A label's colour as GitHub gives it.
    swatch: Option<String>,
    /// The section the entry belongs to; drawn above the section's first entry.
    heading: Option<&'static str>,
    mark: Mark,
    edit: Edit,
    /// The index of the saved view the entry stands for, for its remove button.
    view: Option<usize>,
}

impl Item {
    fn new(label: impl Into<SharedString>, mark: Mark, edit: Edit) -> Item {
        Item {
            label: label.into(),
            detail: None,
            swatch: None,
            heading: None,
            mark,
            edit,
            view: None,
        }
    }

    fn detail(mut self, detail: Option<impl Into<SharedString>>) -> Item {
        self.detail = detail.map(Into::into);
        self
    }

    fn heading(mut self, heading: &'static str) -> Item {
        self.heading = Some(heading);
        self
    }
}

/// The mark of `key:value` in `query`.
fn mark_of(query: &SearchQuery, key: &str, value: &str) -> Mark {
    if query.has(key, value) {
        Mark::Checked
    } else if query.excludes(key, value) {
        Mark::Excluded
    } else {
        Mark::Off
    }
}

/// The order a list is in when its filter names none.
const DEFAULT_SORT: Sort = Sort::RecentlyUpdated;

/// The entries of `menu` for the filter `query`, before the menu's field narrows them.
/// `views` are the saved views of every list with their index in the settings; `kind`'s
/// own are listed.
fn items(
    kind: ListKind,
    menu: MenuId,
    query: &SearchQuery,
    choices: &Choices,
    views: &[SavedView],
) -> Vec<Item> {
    let only = |key: &'static str, value: &str| Edit::Only {
        key,
        value: value.to_owned(),
    };
    let checked = |key: &str, value: &str| {
        if query.has(key, value) {
            Mark::Checked
        } else {
            Mark::Off
        }
    };
    let missing = |label: &'static str, key: &'static str| {
        Item::new(label, checked("no", key), Edit::Missing(key))
    };
    let people = |key: &'static str| {
        let me = Item::new("@me", mark_of(query, key, "@me"), only(key, "@me"))
            .detail(Some("The signed-in account"));
        std::iter::once(me).chain(choices.people.iter().map(move |person| {
            Item::new(
                person.login.clone(),
                mark_of(query, key, &person.login),
                only(key, &person.login),
            )
            .detail(person.name.clone())
        }))
    };
    match menu {
        MenuId::Author => people("author").collect(),
        MenuId::Assignee => std::iter::once(missing("Assigned to nobody", "assignee"))
            .chain(people("assignee"))
            .collect(),
        MenuId::Label => std::iter::once(missing("Unlabeled", "label"))
            .chain(choices.labels.iter().map(|label| {
                let mut item = Item::new(
                    label.name.clone(),
                    mark_of(query, "label", &label.name),
                    Edit::Toggle {
                        key: "label",
                        value: label.name.clone(),
                    },
                )
                .detail(label.description.clone());
                item.swatch = Some(label.color.clone());
                item
            }))
            .collect(),
        MenuId::Milestone => std::iter::once(missing("No milestone", "milestone"))
            .chain(choices.milestones.iter().map(|title| {
                Item::new(
                    title.clone(),
                    mark_of(query, "milestone", title),
                    only("milestone", title),
                )
            }))
            .collect(),
        MenuId::Reviews => {
            let review = |label: &'static str, key: &'static str, value: &str, negated: bool| {
                let on = if negated {
                    query.excludes(key, value)
                } else {
                    query.has(key, value)
                };
                Item::new(
                    label,
                    if on { Mark::Checked } else { Mark::Off },
                    Edit::Review {
                        key,
                        value: value.to_owned(),
                        negated,
                    },
                )
            };
            let mut items = vec![
                review("No reviews", "review", "none", false),
                review("Review required", "review", "required", false),
                review("Approved", "review", "approved", false),
                review("Changes requested", "review", "changes_requested", false),
                review("Reviewed by you", "reviewed-by", "@me", false),
                review("Not reviewed by you", "reviewed-by", "@me", true),
                review(
                    "Awaiting review from you",
                    "user-review-requested",
                    "@me",
                    false,
                ),
                review(
                    "Awaiting review from you or your team",
                    "review-requested",
                    "@me",
                    false,
                ),
            ];
            items.extend(choices.people.iter().map(|person| {
                let mut item = review("", "review-requested", &person.login, false)
                    .detail(person.name.clone())
                    .heading("Awaiting review from");
                item.label = person.login.clone().into();
                item
            }));
            items
        }
        MenuId::Status => {
            let choice = |label: &'static str, key: &'static str, value: &str| {
                Item::new(label, checked(key, value), only(key, value))
            };
            let without = |label: &'static str, key: &'static str, value: &str| {
                let mark = if query.excludes(key, value) {
                    Mark::Checked
                } else {
                    Mark::Off
                };
                Item::new(
                    label,
                    mark,
                    Edit::Without {
                        key,
                        value: value.to_owned(),
                    },
                )
            };
            match kind {
                ListKind::Pulls => vec![
                    choice("Draft", "draft", "true").heading("Draft"),
                    choice("Ready for review", "draft", "false").heading("Draft"),
                    choice("Passing", "status", "success").heading("Checks"),
                    choice("Failing", "status", "failure").heading("Checks"),
                    choice("Pending", "status", "pending").heading("Checks"),
                    choice("Closes an issue", "linked", "issue").heading("Linked issue"),
                    without("No linked issue", "linked", "issue").heading("Linked issue"),
                ],
                ListKind::Issues => vec![
                    choice("Has a linked pull request", "linked", "pr"),
                    without("No linked pull request", "linked", "pr"),
                ],
            }
        }
        MenuId::Sort => {
            let current = match query.sort() {
                SortChoice::Default => Some(DEFAULT_SORT),
                SortChoice::Menu(sort) => Some(sort),
                SortChoice::Other(_) => None,
            };
            Sort::ALL
                .iter()
                .map(|sort| {
                    let mark = if current == Some(*sort) {
                        Mark::Checked
                    } else {
                        Mark::Off
                    };
                    Item::new(sort.label(), mark, Edit::Order(*sort))
                })
                .collect()
        }
        MenuId::Views => {
            let current = query.to_string();
            views
                .iter()
                .enumerate()
                .filter(|(_, view)| view.list == kind.saved())
                .map(|(index, view)| {
                    let same = SearchQuery::parse(&view.query).to_string() == current;
                    let mut item = Item::new(
                        view.name.clone(),
                        if same { Mark::Checked } else { Mark::Off },
                        Edit::Replace(view.query.clone()),
                    )
                    .detail(Some(view.query.clone()));
                    item.view = Some(index);
                    item
                })
                .collect()
        }
    }
}

/// `all` narrowed by what the menu's field holds (`typed`, case-insensitive, in the label
/// or the detail), with the entry that uses the typed text itself when no entry is named
/// exactly so: a name the lists do not hold, or a view to save.
fn narrowed(menu: MenuId, all: Vec<Item>, typed: &str, query: &SearchQuery) -> Vec<Item> {
    let typed = typed.trim();
    if typed.is_empty() {
        return all;
    }
    let needle = typed.to_lowercase();
    let exact = all
        .iter()
        .any(|item| item.label.to_lowercase() == needle && !matches!(item.edit, Edit::Missing(_)));
    let mut shown: Vec<Item> = all
        .into_iter()
        .filter(|item| {
            item.label.to_lowercase().contains(&needle)
                || item
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.to_lowercase().contains(&needle))
        })
        .collect();
    let value = typed.to_owned();
    let own = match menu {
        MenuId::Author if !exact => Some(Edit::Only {
            key: "author",
            value,
        }),
        MenuId::Assignee if !exact => Some(Edit::Only {
            key: "assignee",
            value,
        }),
        MenuId::Milestone if !exact => Some(Edit::Only {
            key: "milestone",
            value,
        }),
        MenuId::Label if !exact => Some(Edit::Toggle {
            key: "label",
            value,
        }),
        MenuId::Reviews if !exact => Some(Edit::Review {
            key: "review-requested",
            value,
            negated: false,
        }),
        // A view can be saved again under its own name: that replaces it.
        MenuId::Views if !query.is_empty() => Some(Edit::SaveView(value)),
        _ => None,
    };
    if let Some(edit) = own {
        let label = match &edit {
            Edit::SaveView(name) => format!("Save this filter as “{name}”"),
            Edit::Review { .. } => format!("Awaiting review from “{typed}”"),
            _ => format!("Filter by “{typed}”"),
        };
        shown.push(Item::new(label, Mark::Off, edit));
    }
    shown
}

/// The entry an open menu highlights: the one the pointer or ↑/↓ `chose`, else the first
/// that is part of the filter (so Enter on a just-opened menu acts on what is set), else
/// the first.
fn highlight(chosen: Option<usize>, shown: &[Item]) -> usize {
    chosen
        .filter(|position| *position < shown.len())
        .or_else(|| shown.iter().position(|item| item.mark != Mark::Off))
        .unwrap_or(0)
}

/// Applies `edit` to `query`. Saving a view changes no text ([`FilterBar`] stores it).
fn apply(edit: &Edit, query: &mut SearchQuery) {
    // A value for `key` and "none at all" cannot both hold.
    let drop_missing = |query: &mut SearchQuery, key: &str| {
        if query.has("no", key) {
            query.toggle("no", key);
        }
    };
    match edit {
        Edit::Only { key, value } => {
            drop_missing(query, key);
            query.toggle_only(key, value);
        }
        Edit::Toggle { key, value } => {
            drop_missing(query, key);
            query.toggle(key, value);
        }
        Edit::Without { key, value } => {
            let was = query.excludes(key, value);
            query.set(key, None);
            if !was {
                query.toggle_excluded(key, value);
            }
        }
        Edit::Missing(key) => {
            query.set(key, None);
            query.toggle("no", key);
        }
        Edit::Review {
            key,
            value,
            negated,
        } => {
            let was = if *negated {
                query.excludes(key, value)
            } else {
                query.has(key, value)
            };
            for key in REVIEW_KEYS {
                query.set(key, None);
            }
            match (was, negated) {
                (true, _) => {}
                (false, true) => query.toggle_excluded(key, value),
                (false, false) => query.toggle(key, value),
            }
        }
        Edit::Order(sort) => {
            let named = matches!(query.sort(), SortChoice::Menu(current) if current == *sort);
            if named || *sort == DEFAULT_SORT {
                query.set_sort(None);
            } else {
                query.set_sort(Some(*sort));
            }
        }
        Edit::Replace(text) => *query = SearchQuery::parse(text),
        Edit::SaveView(_) => {}
    }
}

/// What `menu`'s button shows in place of its word while the filter holds one of its
/// terms: the value ("bug", "octocat"), or how many.
fn value_text(
    kind: ListKind,
    menu: MenuId,
    query: &SearchQuery,
    views: &[SavedView],
) -> Option<String> {
    let named = |key: &'static str, none: &'static str| {
        if query.has("no", key) {
            return Some(none.to_owned());
        }
        let mut values = query.values(key);
        match values.len() {
            0 => None,
            1 => values.pop(),
            count => Some(format!("{count} {key}s")),
        }
    };
    match menu {
        MenuId::Author => named("author", ""),
        MenuId::Assignee => named("assignee", "Unassigned"),
        MenuId::Milestone => named("milestone", "No milestone"),
        MenuId::Label => {
            if query.has("no", "label") {
                return Some("Unlabeled".to_owned());
            }
            let mut terms: Vec<String> = query
                .qualifiers()
                .filter(|qualifier| qualifier.is("label"))
                .flat_map(|qualifier| {
                    let prefix = if qualifier.is_negated() { "Not " } else { "" };
                    qualifier
                        .values()
                        .into_iter()
                        .map(move |value| format!("{prefix}{value}"))
                })
                .collect();
            match terms.len() {
                0 => None,
                1 => terms.pop(),
                count => Some(format!("{count} labels")),
            }
        }
        MenuId::Sort => match query.sort() {
            SortChoice::Default => None,
            SortChoice::Menu(sort) => (sort != DEFAULT_SORT).then(|| sort.label().to_owned()),
            SortChoice::Other(word) => Some(word),
        },
        MenuId::Reviews | MenuId::Status | MenuId::Views => {
            let mut on: Vec<Item> = items(kind, menu, query, &Choices::default(), views)
                .into_iter()
                .filter(|item| item.mark != Mark::Off)
                .collect();
            match on.len() {
                0 if menu == MenuId::Reviews => query
                    .first("review-requested")
                    .map(|login| format!("Awaiting {login}")),
                0 => None,
                1 => on.pop().map(|item| item.label.to_string()),
                count => Some(format!("{count} filters")),
            }
        }
    }
}

/// The filter choices of every repository a list showed, shared by the pull request list
/// and the issue list of the same repository.
#[derive(Default)]
struct OptionsHub(HashMap<FilterOptionsScope, Entity<ScopeSync<FilterOptionsScope>>>);

impl Global for OptionsHub {}

/// The scope of `repo`'s filter choices: the one both lists share. Making it reads the
/// cache and asks GitHub nothing; GitHub is asked once it is shown.
pub(crate) fn options_of(repo: &RemoteRepo, cx: &mut App) -> Entity<ScopeSync<FilterOptionsScope>> {
    let scope = FilterOptionsScope::new(
        repo.host.clone(),
        RepoRef::new(repo.owner.clone(), repo.name.clone()),
    );
    if let Some(sync) = cx.default_global::<OptionsHub>().0.get(&scope) {
        return sync.clone();
    }
    let context = AppState::global(cx).github.clone();
    let sync = cx.new(|cx| ScopeSync::new(scope.clone(), context, cx));
    cx.default_global::<OptionsHub>()
        .0
        .insert(scope, sync.clone());
    sync
}

/// What a [`FilterBar`] tells its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilterBarEvent {
    /// The bar rewrote the filter field's text: apply it now.
    Edited,
}

/// The row of filter menus. See the module docs.
pub(crate) struct FilterBar {
    kind: ListKind,
    /// The list's filter field, whose text is the filter.
    field: Entity<TextInput>,
    /// Reads what the rows on screen offer, when a menu opens.
    seen: Box<dyn Fn(&App) -> Seen>,
    /// The repository's own choices, once the list follows one.
    options: Option<(Entity<ScopeSync<FilterOptionsScope>>, Subscription)>,
    /// Whether this bar showed `options` (so F5 asks for them again).
    asked: bool,
    open: Option<MenuId>,
    /// The menu a press outside its popover just closed: a press on that menu's own button
    /// must not open it again. Forgotten at the next frame.
    just_closed: Option<MenuId>,
    /// The open menu's field.
    search: Entity<TextInput>,
    /// The highlighted entry of the open menu, once the pointer or ↑/↓ chose one; until
    /// then the first entry that is part of the filter, else the first ([`highlight`]).
    highlighted: Option<usize>,
    /// Keeps the highlighted entry of the open menu in view.
    scroll: ScrollHandle,
    /// What had focus before the menu opened.
    restore_focus: Option<FocusHandle>,
    buttons: Vec<(MenuId, FocusHandle)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilterBarEvent> for FilterBar {}

impl std::fmt::Debug for FilterBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterBar")
            .field("kind", &self.kind)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl FilterBar {
    /// The bar of `kind`'s list over its filter `field`. `seen` reads what the list's rows
    /// offer the menus.
    pub(crate) fn new(
        kind: ListKind,
        field: Entity<TextInput>,
        seen: impl Fn(&App) -> Seen + 'static,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> FilterBar {
        let search = cx.new(|cx| TextInput::new(window, cx).search());
        let subscriptions = vec![
            // The buttons show the filter's values: redraw when the text changes.
            cx.observe(&field, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |this, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    this.highlighted = None;
                    cx.notify();
                }
            }),
        ];
        let buttons = kind
            .menus()
            .iter()
            .chain(&[MenuId::Sort, MenuId::Views])
            .map(|menu| (*menu, cx.focus_handle()))
            .collect();
        FilterBar {
            kind,
            field,
            seen: Box::new(seen),
            options: None,
            asked: false,
            open: None,
            just_closed: None,
            search,
            highlighted: None,
            scroll: ScrollHandle::new(),
            restore_focus: None,
            buttons,
            _subscriptions: subscriptions,
        }
    }

    /// Follows `repo`'s filter choices (its cached copy is read; GitHub is not asked).
    pub(crate) fn set_repo(&mut self, repo: Option<&RemoteRepo>, cx: &mut Context<'_, Self>) {
        self.asked = false;
        self.options = repo.map(|repo| {
            let sync = options_of(repo, cx);
            let subscription = cx.observe(&sync, |_, _, cx| cx.notify());
            (sync, subscription)
        });
        cx.notify();
    }

    /// The repository's own choices, once the cache or GitHub gave them.
    pub(crate) fn options<'a>(&self, cx: &'a App) -> Option<&'a RepoFilterOptions> {
        let (sync, _) = self.options.as_ref()?;
        sync.read(cx).value().map(|value| &value.options)
    }

    /// F5: asks for the repository's choices again, when this bar has shown them.
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some((sync, _)) = self.options.as_ref().filter(|_| self.asked) {
            sync.update(cx, ScopeSync::refresh);
        }
    }

    /// The filter as the field holds it.
    fn query(&self, cx: &App) -> SearchQuery {
        SearchQuery::parse(self.field.read(cx).text())
    }

    /// The saved views of every list, as the settings hold them.
    fn views(cx: &App) -> Vec<SavedView> {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .github
            .saved_views
            .clone()
    }

    /// Opens `menu` with its field focused. The first menu that lists the repository's
    /// labels, milestones or people shows their scope, which asks GitHub once per run.
    pub(crate) fn open(&mut self, menu: MenuId, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open == Some(menu) {
            return;
        }
        if self.open.is_none() {
            self.restore_focus = window.focused(cx);
        }
        if menu.lists_repository()
            && let Some((sync, _)) = &self.options
        {
            self.asked = true;
            sync.update(cx, |sync, cx| sync.set_shown(true, cx));
        }
        self.search.update(cx, |search, cx| {
            search.set_text("", cx);
            search.set_placeholder(menu.placeholder(), cx);
        });
        self.open = Some(menu);
        self.highlighted = None;
        self.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the open menu and gives the focus back.
    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open.take().is_none() {
            return;
        }
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// The open menu's entries as its field narrows them.
    fn shown(&self, cx: &App) -> Vec<Item> {
        let Some(menu) = self.open else {
            return Vec::new();
        };
        let query = self.query(cx);
        let choices = Choices::of(self.options(cx), (self.seen)(cx));
        let all = items(self.kind, menu, &query, &choices, &Self::views(cx));
        narrowed(menu, all, self.search.read(cx).text(), &query)
    }

    /// Takes the entry at `position` of the open menu. `exclude` (Alt) turns a label into
    /// its exclusion.
    fn choose(
        &mut self,
        position: usize,
        exclude: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(menu) = self.open else {
            return;
        };
        let Some(item) = self.shown(cx).into_iter().nth(position) else {
            return;
        };
        if let Edit::SaveView(name) = &item.edit {
            self.save_view(name, cx);
            self.close(window, cx);
            return;
        }
        let mut query = self.query(cx);
        match &item.edit {
            Edit::Toggle { key, value } if exclude => query.toggle_excluded(key, value),
            edit => apply(edit, &mut query),
        }
        let text = query.to_string();
        self.field.update(cx, |field, cx| field.set_text(&text, cx));
        if menu.stays_open() {
            // The typed text found its entry: the next one starts from the whole list.
            self.search.update(cx, |search, cx| search.set_text("", cx));
            self.highlighted = Some(position);
        } else {
            self.close(window, cx);
        }
        cx.emit(FilterBarEvent::Edited);
        cx.notify();
    }

    /// Removes every term: the tab's own list again.
    fn clear(&mut self, cx: &mut Context<'_, Self>) {
        self.field.update(cx, |field, cx| field.set_text("", cx));
        cx.emit(FilterBarEvent::Edited);
        cx.notify();
    }

    /// Saves the current filter as a view named `name`, in place of one of that name.
    fn save_view(&mut self, name: &str, cx: &mut Context<'_, Self>) {
        let name: String = name
            .trim()
            .chars()
            .take(SavedView::MAX_NAME_CHARS)
            .collect();
        let query = self.query(cx).to_string();
        if name.is_empty() || query.is_empty() {
            return;
        }
        let list = self.kind.saved();
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, |model, cx| {
                model.update(
                    |settings| {
                        let views = &mut settings.github.saved_views;
                        match views
                            .iter_mut()
                            .find(|view| view.list == list && view.name == name)
                        {
                            Some(view) => view.query = query,
                            None => views.push(SavedView::new(list, name, query)),
                        }
                    },
                    cx,
                );
            });
        cx.notify();
    }

    /// Removes the saved view at `index` of the settings, when it is still `name`.
    fn remove_view(&mut self, index: usize, name: &str, cx: &mut Context<'_, Self>) {
        let name = name.to_owned();
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, |model, cx| {
                model.update(
                    |settings| {
                        let views = &mut settings.github.saved_views;
                        if views.get(index).is_some_and(|view| view.name == name) {
                            views.remove(index);
                        }
                    },
                    cx,
                );
            });
        self.highlighted = None;
        cx.notify();
    }

    fn on_confirm(
        &mut self,
        _: &text_actions::Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let position = highlight(self.highlighted, &self.shown(cx));
        self.choose(position, false, window, cx);
    }

    fn on_cancel(
        &mut self,
        _: &text_actions::Cancel,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.close(window, cx);
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        // Alt+Enter excludes the highlighted label, as Alt+click does.
        let shown = self.shown(cx);
        let current = highlight(self.highlighted, &shown);
        if key == "enter" && modifiers == Modifiers::alt() {
            cx.stop_propagation();
            self.choose(current, true, window, cx);
            return;
        }
        if modifiers.modified() {
            return;
        }
        let next = match key {
            "down" => (current + 1).min(shown.len().saturating_sub(1)),
            "up" => current.saturating_sub(1),
            _ => return,
        };
        cx.stop_propagation();
        self.highlighted = Some(next);
        // The headings are rows of the list too.
        let mut heading = None;
        let headings = shown
            .iter()
            .take(next + 1)
            .filter(|item| {
                item.heading.is_some()
                    && item.heading != std::mem::replace(&mut heading, item.heading)
            })
            .count();
        self.scroll.scroll_to_item(next + headings);
        cx.notify();
    }

    /// The test selector of `menu`'s button; its field is `<id>-field`, its entries
    /// `<id>-item-<position>` (once drawn also `<id>-row-<position>`, and with `-checked` or
    /// `-excluded` for the mark of one that is part of the filter) and a view's remove button
    /// `<id>-remove-<position>`.
    fn button_id(&self, menu: MenuId) -> String {
        format!("{}-filter-{}", self.kind.prefix(), menu.slug())
    }

    /// The row of `item`, at `position` in the open `menu`.
    fn item_row(
        menu: MenuId,
        id: &str,
        position: usize,
        item: Item,
        highlighted: bool,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let selector = format!("{id}-item-{position}");
        // Tests read an entry's mark as `<entry>-checked` or `<entry>-excluded`.
        let (mark, mark_selector) = match item.mark {
            Mark::Off => (None, None),
            Mark::Checked => (Some(IconName::Check), Some(format!("{selector}-checked"))),
            Mark::Excluded => (Some(IconName::Minus), Some(format!("{selector}-excluded"))),
        };
        // An entry without a colour among labels keeps the dot's room, so the names
        // line up.
        let swatch = (menu == MenuId::Label).then(|| {
            let dot = div().flex_none().size(metrics::LABEL_DOT).rounded_full();
            match item.swatch.as_deref() {
                Some(hex) => dot.bg(label_color(hex).unwrap_or(colors.icon_default)),
                None => dot,
            }
        });
        let remove = item.view.map(|index| {
            let name = item.label.to_string();
            let selector = format!("{id}-remove-{position}");
            div()
                .id(("remove-view", position))
                .debug_selector(move || selector)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics::CONTROL_HEIGHT_SM)
                .rounded(metrics::RADIUS_SM)
                .hover(move |style| style.bg(colors.hover_raised))
                .tooltip(Tooltip::builder("Remove this view", None))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.remove_view(index, &name, cx);
                    }),
                )
                .child(
                    Icon::new(IconName::X)
                        .size(metrics::ICON_XS)
                        .color(colors.icon_default),
                )
        });
        div()
            .id(position)
            .debug_selector(|| format!("{id}-row-{position}"))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(metrics::ROW_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_SM)
            .type_style(typography.md())
            .text_color(colors.text_primary)
            .when(highlighted, |row| row.bg(colors.accent_subtle_raised))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.highlighted != Some(position) {
                    this.highlighted = Some(position);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    this.choose(position, event.modifiers.alt, window, cx);
                }),
            )
            .child(
                div()
                    .flex_none()
                    .size(metrics::ICON_MD)
                    .when_some(mark_selector, |mark, selector| {
                        mark.debug_selector(move || selector)
                    })
                    .children(mark.map(|icon| Icon::new(icon).color(colors.icon_strong))),
            )
            .children(swatch)
            .child(div().flex_none().max_w_full().truncate().child(item.label))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .children(item.detail),
            )
            .children(remove)
    }

    fn render_popover(&self, menu: MenuId, cx: &mut Context<'_, Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let id = self.button_id(menu);
        let shown = self.shown(cx);
        let empty = shown.is_empty();
        let highlighted = highlight(self.highlighted, &shown);
        let mut heading = None;
        let mut rows = Vec::new();
        for (position, item) in shown.into_iter().enumerate() {
            if item.heading != heading {
                heading = item.heading;
                if let Some(heading) = heading {
                    rows.push(
                        div()
                            .flex_none()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(heading)
                            .into_any_element(),
                    );
                }
            }
            let selector = format!("{id}-item-{position}");
            let filter = cx.entity();
            let id = id.clone();
            let row = LazyRow::new(metrics::ROW_HEIGHT, move |_, cx| {
                Some(filter.update(cx, |_, cx| {
                    let highlighted = position == highlighted;
                    Self::item_row(menu, &id, position, item, highlighted, cx)
                }))
            });
            rows.push(
                div()
                    .debug_selector(move || selector)
                    .flex_none()
                    .child(row)
                    .into_any_element(),
            );
        }
        let hint = empty.then(|| {
            let words = match menu {
                MenuId::Views if self.query(cx).is_empty() => {
                    "Set a filter, then name it here to save it as a view."
                }
                MenuId::Views => "Type a name to save this filter as a view.",
                _ => "Nothing matches.",
            };
            div()
                .px_2()
                .py_1()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child(words)
        });
        let field_selector = format!("{id}-field");
        div()
            .key_context("FilterMenu")
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_cancel))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                if this.open == Some(menu) {
                    this.just_closed = Some(menu);
                    this.close(window, cx);
                }
            }))
            .child(
                PopoverSurface::new()
                    .w(metrics::FILTER_MENU_WIDTH)
                    .gap_1()
                    .child(
                        div()
                            .debug_selector(move || field_selector)
                            .child(self.search.clone()),
                    )
                    .children(hint)
                    .when(!empty, |surface| {
                        surface.child(
                            div()
                                .id("filter-bar-choices")
                                .debug_selector(|| "filter-bar-choices".into())
                                .flex()
                                .flex_col()
                                .max_h(metrics::FILTER_MENU_LIST_HEIGHT)
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .children(rows),
                        )
                    }),
            )
    }

    /// `menu`'s button, with its popover while it is open.
    fn render_button(
        &self,
        menu: MenuId,
        query: &SearchQuery,
        views: &[SavedView],
        cx: &mut Context<'_, Self>,
    ) -> PopoverAnchor {
        let open = self.open == Some(menu);
        let popover = open.then(|| self.render_popover(menu, cx));
        let theme = cx.theme();
        let colors = theme.colors;
        let label = menu.label(self.kind);
        let value = value_text(self.kind, menu, query, views).filter(|value| !value.is_empty());
        let tooltip = value
            .as_ref()
            .map(|value| SharedString::from(format!("{label}: {value}")));
        let id = self.button_id(menu);
        let focus = self
            .buttons
            .iter()
            .find(|(button, _)| *button == menu)
            .map(|(_, focus)| focus.clone());
        // In a full row only a button showing a value gives up width, as on the runs list.
        let shrink = if value.is_some() { 1. } else { 0. };
        let fill = if open {
            colors.pressed
        } else {
            colors.bg_field
        };
        let hover = colors.field_hover;
        let trigger = div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .when_some(focus, |trigger, focus| trigger.track_focus(&focus))
            .flex()
            .flex_shrink(shrink)
            .overflow_hidden()
            .items_center()
            .gap_1()
            .max_w(metrics::FILTER_MENU_WIDTH)
            .h(metrics::CONTROL_HEIGHT)
            .pl_2()
            .pr_1p5()
            .rounded(metrics::RADIUS_MD)
            .bg(fill)
            .hover_fill((!open).then_some(hover))
            .cursor_pointer()
            .type_style(theme.typography.md())
            .text_color(colors.text_secondary)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if this.open == Some(menu) {
                        this.close(window, cx);
                    } else if this.just_closed.take() != Some(menu) {
                        this.open(menu, window, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | "down")
                    && !event.keystroke.modifiers.modified()
                    && this.open.is_none()
                {
                    cx.stop_propagation();
                    this.open(menu, window, cx);
                }
            }))
            .map(|trigger| match value {
                Some(value) => trigger.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_primary)
                        .child(value),
                ),
                None => trigger.child(div().flex_none().child(label)),
            })
            .when_some(tooltip, |trigger, tooltip| {
                trigger.tooltip(Tooltip::builder(tooltip, None))
            })
            .child(
                div().flex_none().child(
                    Icon::new(IconName::ChevronDown)
                        .size(metrics::ICON_XS)
                        .color(colors.icon_default),
                ),
            );
        let placement = match menu {
            MenuId::Sort | MenuId::Views => PopoverPlacement::BelowEnd,
            _ => PopoverPlacement::BelowStart,
        };
        PopoverAnchor::new(trigger)
            .popover(popover)
            .placement(placement)
    }
}

impl Focusable for FilterBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // A press outside a popover was handled in the frame before this one.
        self.just_closed = None;
        let query = self.query(cx);
        let views = Self::views(cx);
        let colors = cx.theme().colors;
        let type_md = cx.theme().typography.md();
        let narrowing: Vec<PopoverAnchor> = self
            .kind
            .menus()
            .iter()
            .map(|menu| self.render_button(*menu, &query, &views, cx))
            .collect();
        let clear_id = format!("{}-filter-clear", self.kind.prefix());
        let clear = (!query.is_empty()).then(|| {
            div()
                .id("filter-bar-clear")
                .debug_selector(move || clear_id)
                .flex()
                .flex_none()
                .items_center()
                .h(metrics::CONTROL_HEIGHT)
                .px_2()
                .rounded(metrics::RADIUS_MD)
                .cursor_pointer()
                .type_style(type_md)
                .text_color(colors.text_secondary)
                .hover_fill(colors.hover_panel)
                .on_click(cx.listener(|this, _, _, cx| this.clear(cx)))
                .child("Clear")
        });
        let sort = self.render_button(MenuId::Sort, &query, &views, cx);
        let saved = self.render_button(MenuId::Views, &query, &views, cx);
        let bar_id = format!("{}-filter-bar", self.kind.prefix());
        div()
            .debug_selector(move || bar_id)
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap_1p5()
            .px_4()
            .py_1p5()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .children(narrowing)
            .children(clear)
            .child(div().flex_1())
            .child(sort)
            .child(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Choices {
        let options = RepoFilterOptions {
            labels: vec![lycoris_github::Label {
                name: "bug".to_owned(),
                color: "d73a4a".to_owned(),
                description: Some("Something is broken".to_owned()),
            }],
            ..RepoFilterOptions::default()
        };
        Choices::of(
            Some(&options),
            Seen {
                people: vec!["mkovac".to_owned(), "Ines".to_owned()],
                labels: vec![
                    ("Bug".to_owned(), "d73a4a".to_owned()),
                    ("good first issue".to_owned(), "7057ff".to_owned()),
                ],
                milestones: vec!["v2".to_owned()],
            },
        )
    }

    fn views() -> Vec<SavedView> {
        vec![
            SavedView::new(SavedView::ISSUES, "Mine", "assignee:@me"),
            SavedView::new(SavedView::PULLS, "Bugs", "label:bug  review:required"),
        ]
    }

    /// The labels of `menu`'s entries for `text`, each with `+` (checked) or `-` (excluded).
    fn listed(menu: MenuId, text: &str) -> Vec<String> {
        items(
            ListKind::Pulls,
            menu,
            &SearchQuery::parse(text),
            &choices(),
            &views(),
        )
        .into_iter()
        .map(|item| match item.mark {
            Mark::Off => item.label.to_string(),
            Mark::Checked => format!("+{}", item.label),
            Mark::Excluded => format!("-{}", item.label),
        })
        .collect()
    }

    /// `text` after choosing the entry labelled `label` of `menu`.
    fn chosen(menu: MenuId, text: &str, label: &str) -> String {
        let mut query = SearchQuery::parse(text);
        let item = items(ListKind::Pulls, menu, &query, &choices(), &views())
            .into_iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("no entry {label}"));
        apply(&item.edit, &mut query);
        query.to_string()
    }

    fn shown(menu: MenuId, text: &str) -> Option<String> {
        value_text(ListKind::Pulls, menu, &SearchQuery::parse(text), &views())
    }

    #[test]
    fn the_repositorys_lists_and_the_rows_are_offered_once_each() {
        let choices = choices();
        let labels: Vec<&str> = choices
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect();
        assert_eq!(labels, ["bug", "good first issue"], "Bug is bug");
        let people: Vec<&str> = choices
            .people
            .iter()
            .map(|person| person.login.as_str())
            .collect();
        assert_eq!(people, ["Ines", "mkovac"]);
    }

    #[test]
    fn the_menus_mark_what_the_text_holds() {
        assert_eq!(
            listed(MenuId::Label, "label:bug -label:\"good first issue\" fetch"),
            ["Unlabeled", "+bug", "-good first issue"]
        );
        assert_eq!(
            listed(MenuId::Label, "no:label"),
            ["+Unlabeled", "bug", "good first issue"]
        );
        assert_eq!(
            listed(MenuId::Author, "author:INES"),
            ["@me", "+Ines", "mkovac"]
        );
        assert_eq!(
            listed(MenuId::Milestone, "milestone:v2"),
            ["No milestone", "+v2"]
        );
        assert_eq!(
            listed(MenuId::Sort, "")[4],
            "+Recently updated",
            "the list's own order is checked while the text names none"
        );
        assert_eq!(listed(MenuId::Sort, "sort:created-asc")[1], "+Oldest");
        assert_eq!(
            listed(MenuId::Views, "review:required label:bug"),
            ["Bugs"],
            "a view is checked when the text is its filter, term for term"
        );
        assert_eq!(
            listed(MenuId::Views, "label:bug review:required"),
            ["+Bugs"]
        );
        assert_eq!(
            listed(MenuId::Reviews, "-reviewed-by:@me")[5],
            "+Not reviewed by you"
        );
        assert_eq!(
            listed(MenuId::Status, "-linked:issue")[6],
            "+No linked issue"
        );
    }

    #[test]
    fn a_choice_edits_its_term_and_leaves_the_rest() {
        assert_eq!(chosen(MenuId::Label, "fetch", "bug"), "fetch label:bug");
        assert_eq!(
            chosen(MenuId::Label, "label:bug fetch", "good first issue"),
            "label:bug fetch label:\"good first issue\"",
            "labels add up"
        );
        assert_eq!(chosen(MenuId::Label, "label:bug fetch", "bug"), "fetch");
        assert_eq!(
            chosen(MenuId::Label, "label:bug fetch", "Unlabeled"),
            "fetch no:label",
            "no label at all replaces the labels"
        );
        assert_eq!(chosen(MenuId::Label, "no:label", "bug"), "label:bug");
        assert_eq!(
            chosen(MenuId::Author, "author:Ines is:open", "mkovac"),
            "author:mkovac is:open",
            "one author, where the old one stood"
        );
        assert_eq!(chosen(MenuId::Author, "author:Ines", "Ines"), "");
        assert_eq!(
            chosen(MenuId::Assignee, "assignee:Ines", "Assigned to nobody"),
            "no:assignee"
        );
        assert_eq!(
            chosen(
                MenuId::Reviews,
                "review:approved label:bug",
                "Reviewed by you"
            ),
            "label:bug reviewed-by:@me",
            "one review filter at a time"
        );
        assert_eq!(
            chosen(MenuId::Reviews, "reviewed-by:@me", "Not reviewed by you"),
            "-reviewed-by:@me"
        );
        assert_eq!(chosen(MenuId::Reviews, "review:none", "No reviews"), "");
        assert_eq!(
            chosen(MenuId::Status, "draft:true", "Failing"),
            "draft:true status:failure"
        );
        assert_eq!(
            chosen(MenuId::Status, "draft:true", "Ready for review"),
            "draft:false"
        );
        assert_eq!(
            chosen(MenuId::Status, "linked:issue", "No linked issue"),
            "-linked:issue"
        );
        assert_eq!(
            chosen(MenuId::Status, "-linked:issue", "No linked issue"),
            ""
        );
        assert_eq!(
            chosen(MenuId::Sort, "label:bug", "Oldest"),
            "label:bug sort:created-asc"
        );
        assert_eq!(
            chosen(
                MenuId::Sort,
                "sort:created-asc label:bug",
                "Recently updated"
            ),
            "label:bug",
            "the list's own order needs no term"
        );
        assert_eq!(
            chosen(MenuId::Views, "anything", "Bugs"),
            "label:bug review:required"
        );
    }

    #[test]
    fn typing_narrows_a_menu_and_offers_the_typed_name() {
        let narrow = |menu: MenuId, typed: &str, text: &str| -> Vec<String> {
            let query = SearchQuery::parse(text);
            let all = items(ListKind::Pulls, menu, &query, &choices(), &views());
            narrowed(menu, all, typed, &query)
                .into_iter()
                .map(|item| item.label.to_string())
                .collect()
        };
        assert_eq!(
            narrow(MenuId::Label, "GOOD", ""),
            ["good first issue", "Filter by “GOOD”"]
        );
        assert_eq!(narrow(MenuId::Label, "bug", ""), ["bug"], "named exactly");
        assert_eq!(
            narrow(MenuId::Label, "broken", ""),
            ["bug", "Filter by “broken”"],
            "the description is searched too"
        );
        assert_eq!(
            narrow(MenuId::Sort, "comment", ""),
            ["Most commented", "Least commented"]
        );
        assert_eq!(narrow(MenuId::Sort, "zz", ""), Vec::<String>::new());
        assert_eq!(
            narrow(MenuId::Views, "Team", "label:bug"),
            ["Save this filter as “Team”"]
        );
        assert_eq!(
            narrow(MenuId::Views, "Team", ""),
            Vec::<String>::new(),
            "no filter, nothing to save"
        );
        assert_eq!(
            narrow(MenuId::Views, "bugs", "label:docs"),
            ["Bugs", "Save this filter as “bugs”"]
        );
    }

    #[test]
    fn a_button_shows_its_value() {
        assert_eq!(shown(MenuId::Label, "fetch"), None);
        assert_eq!(shown(MenuId::Label, "label:bug").as_deref(), Some("bug"));
        assert_eq!(
            shown(MenuId::Label, "-label:bug").as_deref(),
            Some("Not bug")
        );
        assert_eq!(
            shown(MenuId::Label, "label:bug label:docs").as_deref(),
            Some("2 labels")
        );
        assert_eq!(
            shown(MenuId::Label, "no:label").as_deref(),
            Some("Unlabeled")
        );
        assert_eq!(shown(MenuId::Author, "author:@me").as_deref(), Some("@me"));
        assert_eq!(
            shown(MenuId::Assignee, "no:assignee").as_deref(),
            Some("Unassigned")
        );
        assert_eq!(
            shown(MenuId::Reviews, "review:approved").as_deref(),
            Some("Approved")
        );
        assert_eq!(
            shown(MenuId::Reviews, "review-requested:ines").as_deref(),
            Some("Awaiting ines")
        );
        assert_eq!(
            shown(MenuId::Status, "draft:true status:failure").as_deref(),
            Some("2 filters")
        );
        assert_eq!(shown(MenuId::Sort, "sort:updated-desc"), None);
        assert_eq!(
            shown(MenuId::Sort, "sort:created").as_deref(),
            Some("Newest")
        );
        assert_eq!(
            shown(MenuId::Sort, "sort:reactions-+1").as_deref(),
            Some("reactions-+1")
        );
        assert_eq!(
            shown(MenuId::Views, "label:bug review:required").as_deref(),
            Some("Bugs")
        );
    }
}
