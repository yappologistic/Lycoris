//! The Settings screen: a page list on the left and the page on the right, every
//! change applied at once and saved through the settings model (which keeps the comments a
//! user wrote in `settings.toml`).
//!
//! | Page | What it edits |
//! |---|---|
//! | General | branch switching with changes, background fetch, staging mode, the clone folder |
//! | Appearance | theme, accent colour, interface and code fonts and sizes, ligatures, how diffs look |
//! | Git | identity (global, or per repository), commit signing, default branch, pulling: git's own configuration |
//! | Accounts | GitHub accounts: sign in, sign out |
//! | Editor and terminal | the programs files and folders open in |
//! | Advanced | clear undo history, clear the GitHub cache, the logs folder, the keymap file |
//!
//! `Ctrl+F` searches every page: matching rows show under their page and section.
//!
//! Fonts apply app-wide as soon as they are picked: [`fonts`] reads the desktop's fonts for
//! the "Desktop font" choice and the monospaced families for the code-font list.

mod accent;
mod accounts_page;
mod actions;
mod advanced;
mod font_faces;
mod font_picker;
pub mod fonts;
mod git_page;
mod integrations_page;
mod notifications_page;
mod pages;
mod rows;
mod theme_picker;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_state::{NewNotice, RefreshScope};
use lycoris_store::{AccountKey, Settings};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::menu_actions::{SelectFirst, SelectLast, SelectNext, SelectPrevious};
use lycoris_ui::{
    ListRow, RowSelection, ScrollbarOverlay, StyledExt as _, TextInput, TextInputEvent,
};

pub use actions::{Search, Show};
pub use font_picker::FontPicker;
pub use fonts::{DesktopFonts, FontQueries, FontRole};
pub use git_page::{GitConfig, GitPage, GitPageChanged, Pull, Signing};
pub use pages::Page;

use super::Screen;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::panes::{self, Pane};
use crate::shell::ScreenStatus;
use crate::{ActiveRepository, AppState};
use rows::Item;

/// What the status bar shows while Settings is current: that there is nothing to
/// save, and the search key.
pub(super) fn status(cx: &mut App) -> ScreenStatus {
    ScreenStatus::new()
        .summary(cx.new(|_| AppliesImmediately))
        .hint(Search, "Search")
}

/// The Settings summary. Every change applies and saves at once, so there is no Apply
/// button, and the status bar says so.
#[derive(Debug)]
struct AppliesImmediately;

impl Render for AppliesImmediately {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "settings-summary".into())
            .child("Changes apply immediately")
    }
}

/// Registers the settings actions and palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::Settings, cx);
    });
    CommandRegistry::register(
        Command::new(Show, "Open settings", Category::Settings).synonyms(&[
            "preferences",
            "options",
            "theme",
            "font",
            "configure",
        ]),
        cx,
    );
    CommandRegistry::register(
        Command::new(Search, "Search settings", Category::Settings)
            .synonyms(&["find setting"])
            .available(Availability::InFocus),
        cx,
    );
}

/// The Settings screen's view.
pub struct SettingsScreen {
    focus_handle: FocusHandle,
    /// The page list, a pane of its own: ↑/↓ move between pages.
    nav_focus: FocusHandle,
    /// The page's rows, the other pane.
    content_focus: FocusHandle,
    page: Page,
    search: Entity<TextInput>,
    searching: bool,
    ui_font: Entity<FontPicker>,
    code_font: Entity<FontPicker>,
    git: Entity<GitPage>,
    clone_folder: Entity<TextInput>,
    editor: Entity<TextInput>,
    terminal: Entity<TextInput>,
    /// The editors and terminals found, for the pickers on Editor and terminal.
    programs: integrations_page::Programs,
    /// Finds the installed editors and terminals once, when the screen opens.
    _detecting: Task<()>,
    scroll: ScrollHandle,
    active: ActiveRepository,
    /// The latest maintenance task (sign out, clearing, opening a file); each waits for the
    /// one before it.
    task: Option<Task<()>>,
    /// The GitHub cache's size, for Advanced.
    cache_size: advanced::CacheSize,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for SettingsScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsScreen")
            .field("page", &self.page)
            .field("searching", &self.searching)
            .finish_non_exhaustive()
    }
}

impl SettingsScreen {
    /// The screen, on its General page.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let settings_model = state.settings.clone();
        let session = state.session.clone();
        let writes = state.github.writes.clone();
        let search = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Search settings")
                .search()
        });
        let ui_font = cx.new(|cx| FontPicker::new(FontRole::Interface, window, cx));
        let code_font = cx.new(|cx| FontPicker::new(FontRole::Code, window, cx));
        let git = cx.new(|cx| GitPage::new(window, cx));
        let settings = settings_model.read(cx).settings().clone();
        let text_field = |text: &str,
                          placeholder: &'static str,
                          window: &mut Window,
                          cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .placeholder(placeholder)
                    .with_text(text)
            })
        };
        let clone_folder = text_field(&settings.git.clone_folder, "~/Desktop", window, cx);
        let editor = text_field(
            &settings.integrations.editor,
            "my-editor --goto {path}:{line}",
            window,
            cx,
        );
        let terminal = text_field(
            &settings.integrations.terminal,
            "my-terminal --working-directory {dir}",
            window,
            cx,
        );
        let mut subscriptions = vec![
            cx.observe_in(&settings_model, window, |this, _, window, cx| {
                this.sync_fields(window, cx);
                cx.notify();
            }),
            cx.observe(&session, |_, _, cx| cx.notify()),
            // Advanced lists the GitHub changes not sent.
            cx.observe(&writes, |_, _, cx| cx.notify()),
            cx.subscribe(&git, |_, _, _: &GitPageChanged, cx| cx.notify()),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                TextInputEvent::Changed => {
                    this.scroll.set_offset(gpui::Point::default());
                    cx.notify();
                }
                TextInputEvent::Cancelled => this.end_search(window, cx),
                _ => {}
            }),
        ];
        for (input, save) in [
            (
                &clone_folder,
                save_clone_folder as fn(&mut Settings, String),
            ),
            (&editor, save_editor),
            (&terminal, save_terminal),
        ] {
            subscriptions.push(cx.subscribe(input, move |_, input, event, cx| {
                if matches!(event, TextInputEvent::Blurred | TextInputEvent::Confirmed) {
                    let text = input.read(cx).text().trim().to_owned();
                    pages::update(cx, |settings| save(settings, text));
                }
            }));
        }
        let editors = crate::integrations::editors(cx);
        let terminals = crate::integrations::terminals(cx);
        let detecting = cx.spawn(async move |this, cx| {
            let (editors, terminals) = (editors.await, terminals.await);
            this.update(cx, |this, cx| {
                this.programs.editors = editors;
                this.programs.terminals = terminals;
                cx.notify();
            })
            .ok();
        });
        panes::register(cx, |screen: &Self, _| {
            vec![
                Pane::new("Pages", screen.nav_focus.clone()),
                Pane::new("Settings", screen.content_focus.clone()),
            ]
        });
        let active = ActiveRepository::new(RefreshScope::CONFIG, window, cx, |this, _, cx| {
            this.git.update(cx, GitPage::load);
            cx.notify();
        });
        let mut screen = Self {
            focus_handle: cx.focus_handle(),
            nav_focus: cx.focus_handle(),
            content_focus: cx.focus_handle(),
            page: Page::General,
            search,
            searching: false,
            ui_font,
            code_font,
            git,
            clone_folder,
            editor,
            terminal,
            programs: integrations_page::Programs::default(),
            _detecting: detecting,
            scroll: ScrollHandle::new(),
            active,
            task: None,
            cache_size: advanced::CacheSize::default(),
            _subscriptions: subscriptions,
        };
        screen.measure_cache(cx);
        screen
    }

    /// The page shown.
    pub fn page(&self) -> Page {
        self.page
    }

    /// Shows `page`, ending a search.
    pub fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.searching {
            self.end_search(window, cx);
        }
        self.page = page;
        if page == Page::Git {
            self.git.update(cx, GitPage::load);
        }
        if page == Page::Advanced {
            self.measure_cache(cx);
        }
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    /// Scrolls the page to its end on the next layout: the last section of a long page,
    /// such as Notifications → Background, for the screenshot surveys at small windows.
    pub fn scroll_to_end(&mut self, cx: &mut Context<'_, Self>) {
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// The font picker for `role`.
    pub fn font_picker(&self, role: FontRole) -> &Entity<FontPicker> {
        match role {
            FontRole::Interface => &self.ui_font,
            FontRole::Code => &self.code_font,
        }
    }

    /// The Git page's state.
    pub fn git_page(&self) -> &Entity<GitPage> {
        &self.git
    }

    /// The search field.
    pub fn search_field(&self) -> &Entity<TextInput> {
        &self.search
    }

    /// Shows and focuses the search field.
    pub fn start_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.searching = true;
        self.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Clears and hides the search field, back to the page.
    fn end_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.searching = false;
        self.search.update(cx, |search, cx| search.set_text("", cx));
        // The page list: ↑/↓ work at once (the outer handle's context binds only Ctrl+F).
        self.nav_focus.focus(window, cx);
        cx.notify();
    }

    /// The ids of the rows shown, in order: the current page, or every match of a search.
    pub fn visible_rows(&self, cx: &mut Context<'_, Self>) -> Vec<&'static str> {
        self.shown(cx)
            .into_iter()
            .flat_map(|(_, items)| items)
            .filter_map(|item| match item {
                Item::Row(row) => Some(row.id),
                Item::Section(_) | Item::Block { .. } => None,
            })
            .collect()
    }

    /// The query of a search in progress.
    fn query(&self, cx: &App) -> Option<String> {
        let query = self.search.read(cx).text().trim().to_owned();
        (self.searching && !query.is_empty()).then_some(query)
    }

    /// What the content column shows: one page, or every page with matches.
    fn shown(&self, cx: &mut Context<'_, Self>) -> Vec<(Page, Vec<Item>)> {
        match self.query(cx) {
            None => vec![(self.page, self.items(self.page, cx))],
            Some(query) => Page::ALL
                .into_iter()
                .map(|page| (page, rows::filter(self.items(page, cx), &query)))
                .filter(|(_, items)| !items.is_empty())
                .collect(),
        }
    }

    fn items(&self, page: Page, cx: &mut Context<'_, Self>) -> Vec<Item> {
        let screen = cx.entity();
        match page {
            Page::General => pages::general(&self.clone_folder, cx),
            Page::Appearance => pages::appearance(&self.ui_font, &self.code_font, cx),
            Page::Git => GitPage::items(&self.git, cx),
            Page::Accounts => {
                let session = AppState::global(cx).session.clone();
                accounts_page::items(&screen, &session, cx)
            }
            Page::Integrations => integrations_page::items(self, &screen, cx),
            Page::Notifications => notifications_page::items(cx),
            Page::Advanced => advanced::items(self, &screen, cx),
        }
    }

    /// Puts values changed elsewhere (a hand edit of `settings.toml`) into the text fields
    /// that are not being edited.
    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let settings = AppState::global(cx).settings.read(cx).settings().clone();
        for (input, value) in [
            (&self.clone_folder, settings.git.clone_folder),
            (&self.editor, settings.integrations.editor),
            (&self.terminal, settings.integrations.terminal),
        ] {
            let editing = input.focus_handle(cx).contains_focused(window, cx);
            if !editing && input.read(cx).text() != value {
                input.update(cx, |input, cx| input.set_text(&value, cx));
            }
        }
    }

    /// Runs `task` after the maintenance task before it.
    fn queue(&mut self, task: Task<()>, cx: &mut Context<'_, Self>) {
        let previous = self.task.take();
        self.task = Some(cx.spawn(async move |_, _| {
            if let Some(previous) = previous {
                previous.await;
            }
            task.await;
        }));
    }

    /// Signs `key` out and deletes what the GitHub cache holds for its host.
    pub fn sign_out(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx);
        let (session, cache) = (state.session.clone(), state.cache.clone());
        let task = session.update(cx, |session, cx| session.sign_out(key, Some(cache), cx));
        self.queue(task, cx);
    }

    /// Clears the active repository's undo history.
    pub fn clear_undo_history(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.active.model(cx).cloned() else {
            return;
        };
        let repo = model.read(cx).id;
        let cleared = model.update(cx, lycoris_state::RepositoryModel::clear_undo_history);
        let notices = AppState::global(cx).notices.clone();
        let task = cx.spawn(async move |_, cx| {
            // Failures are posted by the write queue.
            if cleared.await.is_ok() {
                notices.update(cx, |notices, cx| {
                    notices.post(
                        NewNotice::success("Cleared the undo history").scope(repo),
                        cx,
                    );
                });
            }
        });
        self.queue(task, cx);
    }

    /// Deletes everything the GitHub cache holds.
    pub fn clear_cache(&mut self, cx: &mut Context<'_, Self>) {
        let task = advanced::clear_cache(cx);
        self.queue(task, cx);
    }

    /// Opens the keymap file, creating it first when missing.
    pub fn open_keymap_file(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(task) = advanced::open_keymap_file(cx) {
            self.queue(task, cx);
        }
    }

    /// Shows the page `step` places after (or before) the current one, from the page list.
    fn step_page(&mut self, step: isize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let index = Page::ALL
            .iter()
            .position(|&page| page == self.page)
            .unwrap_or(0);
        let last = Page::ALL.len() - 1;
        let next = index.saturating_add_signed(step).min(last);
        if let Some(&page) = Page::ALL.get(next) {
            self.show_page(page, window, cx);
            self.nav_focus.focus(window, cx);
        }
    }

    fn render_nav(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let searching = self.query(cx).is_some();
        let last = Page::ALL.len().cast_signed();
        div()
            .id("settings-nav")
            .key_context("Menu")
            .track_focus(&self.nav_focus)
            .on_action(
                cx.listener(|this, _: &SelectNext, window, cx| this.step_page(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectPrevious, window, cx| this.step_page(-1, window, cx)),
            )
            .on_action(cx.listener(move |this, _: &SelectFirst, window, cx| {
                this.step_page(-last, window, cx);
            }))
            .on_action(cx.listener(move |this, _: &SelectLast, window, cx| {
                this.step_page(last, window, cx);
            }))
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics::SETTINGS_NAV_WIDTH)
            .h_full()
            .p_2()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .when(self.searching, |nav| {
                nav.child(div().pb_2().child(self.search.clone()))
            })
            .children(Page::ALL.into_iter().map(|page| {
                let row = ListRow::new(SharedString::from(format!("settings-nav-{}", page.id())))
                    .label(page.title())
                    .selection(if page == self.page && !searching {
                        RowSelection::Focused
                    } else {
                        RowSelection::None
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_page(page, window, cx);
                        this.nav_focus.focus(window, cx);
                    }));
                div()
                    .debug_selector(move || format!("settings-nav-{}", page.id()))
                    .child(row)
            }))
    }

    fn render_content(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let query = self.query(cx);
        let shown = self.shown(cx);
        let mut column: Vec<AnyElement> = Vec::new();
        match &query {
            None => column.push(
                div()
                    .debug_selector(|| "settings-title".into())
                    .type_style(typography.xxl())
                    .text_color(colors.text_primary)
                    .child(self.page.title())
                    .into_any_element(),
            ),
            Some(query) if shown.is_empty() => column.push(
                div()
                    .type_style(typography.md())
                    .text_color(colors.text_tertiary)
                    .child(format!("No settings match “{query}”."))
                    .into_any_element(),
            ),
            Some(_) => {}
        }
        for (page, items) in shown {
            if query.is_some() {
                column.push(
                    div()
                        .pt_6()
                        .type_style(typography.xl())
                        .text_color(colors.text_primary)
                        .child(page.title())
                        .into_any_element(),
                );
            }
            column.extend(rows::render_items(items, cx));
        }
        let content = div()
            .id("settings-content")
            .track_focus(&self.content_focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div().px_10().pt_8().pb_10().child(
                    div()
                        .flex()
                        .flex_col()
                        .max_w(metrics::SETTINGS_CONTENT_MAX_WIDTH)
                        .children(column),
                ),
            );
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(content)
            .child(ScrollbarOverlay::new("settings-scrollbar", self.scroll.clone()).persistent())
    }
}

fn save_clone_folder(settings: &mut Settings, folder: String) {
    if !folder.is_empty() {
        settings.git.clone_folder = folder;
    }
}

fn save_editor(settings: &mut Settings, editor: String) {
    settings.integrations.editor = editor;
}

fn save_terminal(settings: &mut Settings, terminal: String) {
    settings.integrations.terminal = terminal;
}

impl Focusable for SettingsScreen {
    /// The page list, so ↑/↓ choose a page as soon as the screen has the focus; it sits inside
    /// the "Settings" context, so Ctrl+F still searches.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.nav_focus.clone()
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("settings")
            .key_context("Settings")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Search, window, cx| this.start_search(window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_nav(cx))
                    .child(self.render_content(cx)),
            )
    }
}
