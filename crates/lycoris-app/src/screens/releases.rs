//! The Releases screen: the active repository's releases on GitHub,
//! newest first, as github.com lists them.
//!
//! Each release shows its title, the Latest, Pre-release and Draft marks, its tag, when it
//! was published and by whom, its notes (Markdown) and its assets: the uploaded files with
//! their size and download count, and the source archives of the tag. Choosing a file saves
//! it (`downloads`); a source archive opens in the browser.
//! "New release" (in the header, and the palette) opens the [`ReleaseEditor`]; a release's
//! "Edit" button, its menu and the palette (on the release under the cursor) edit it or delete
//! it after asking ([`editor`] has the form). A right click on a release's head opens its
//! menu: "Open on GitHub", "Copy link", "Copy tag name", "Edit release…" and "Delete
//! release…" (the last two once GitHub has given the release's id).
//!
//! # Layout
//!
//! The title, the releases, their skeleton and the messages share one reading column
//! (`release_column`, [`metrics::CONVERSATION_WIDTH`] wide), centred in the sheet, so a wide
//! window keeps them together in the middle instead of along its left edge.
//!
//! # Keyboard
//!
//! Down and Up (and `J`/`K`) move a cursor over the releases, scrolling each into view;
//! Enter opens the release under it on GitHub, and `Ctrl+Shift+G` does the same, or opens
//! the repository's releases page while there is no cursor. The cursor is drawn (a quiet
//! fill behind the release's head) only once a key has put it somewhere, so a mouse user
//! never sees it. It stays on its release when a refresh moves the rows (a release
//! published above it), like a release's menu, which acts on the release it was opened on.
//! `D` lists the files of the release under the cursor, to download one.
//!
//! # Speed and requests
//!
//! - The first page is a [`ScopeSync`] scope ([`ReleasesScope`]): drawn from the cache in
//!   the first frame, revalidated when the screen is shown, when the window regains focus
//!   and every ten minutes while shown. The revalidation is a conditional REST probe, so
//!   "nothing new" is a 304 that costs no rate limit and draws nothing. Hidden behind
//!   another screen the scope asks nothing.
//! - Notes are parsed in the background, once per release body; the titles, marks and
//!   assets never wait for them.
//! - A frame draws the releases in view and a screenful around them (`places`).
//! - Older pages are read only when asked for ("Show older releases"), one request each.
//!   They continue the first page from its last release: a refresh that ends the first
//!   page with another release drops them, so no release is left out or listed twice.
//! - A first visit with an empty cache shows skeleton rows once GitHub has taken longer
//!   than the shared loading delay; a warm cache never flashes them.

use std::collections::HashMap;

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _,
    Pixels, Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, WeakEntity, Window, canvas, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{ArchiveFormat, Release, ReleaseId, ReleasesPage, RepoRef};
use lycoris_state::{NewNotice, ReleasesScope, ScopeEvent, ScopeSync};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::menu_actions::{Confirm, SelectNext, SelectPrevious};
use lycoris_ui::{
    Button, ButtonSize, IconButton, IconButtonSize, Menu, MenuEntry, RefChip, RefKind,
    ScrollbarOverlay, StateChip, StateTone, StyledExt as _, Surface, popover_at,
};

use crate::clock::Age;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::github_status::{self, SkeletonDelay, open_web};
use crate::markdown::{self, LinkContext, MarkdownView, Rendered};
use crate::screens::active_github_repository;
use crate::shell::ScreenStatus;
use crate::{AppState, Refresh, Screen, Shell, notices};

mod downloads;
pub mod editor;
mod places;
mod uploads;

pub use downloads::DownloadFolder;
use downloads::{ReleaseFileRow, asset_line};
pub use editor::{NotesTab, ReleaseEditor, SaveKind};
pub use uploads::uploads;

gpui::actions!(
    releases,
    [
        /// Shows the Releases screen.
        Show,
        /// Opens the release under the cursor on GitHub, or the repository's releases page
        /// while no release is under it (`Ctrl+Shift+G` on the screen).
        OpenOnGitHub,
        /// Opens the new-release dialog for the active repository.
        NewRelease,
        /// Edits the release under the cursor.
        EditRelease,
        /// Deletes the release under the cursor, after asking.
        DeleteRelease,
        /// Opens a menu of the files of the release under the cursor, to download one.
        DownloadFile,
    ]
);

/// The palette's and menus' name for [`NewRelease`].
pub const NEW_RELEASE: &str = "New release…";
/// The palette's and menus' name for [`EditRelease`].
pub const EDIT_RELEASE: &str = "Edit release…";
/// The palette's and menus' name for [`DeleteRelease`].
pub const DELETE_RELEASE: &str = "Delete release…";

/// The palette's name for [`DownloadFile`].
pub const DOWNLOAD_FILE: &str = "Download release file…";

/// How many files the menu of [`DownloadFile`] lists before "More files…": they fit the
/// smallest window.
const FILES_IN_MENU: usize = 10;

/// The screen's key context.
const CONTEXT: &str = "Releases";

/// Registers the action that shows the screen and its palette command.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::Releases, cx);
    });
    let on_github = Availability::When(std::rc::Rc::new(|_, cx| {
        active_github_repository(cx).is_some()
    }));
    CommandRegistry::register(
        Command::new(Show, "Show releases", Category::View)
            .synonyms(&["release notes", "downloads", "changelog", "tags"])
            .available(on_github),
        cx,
    );
    CommandRegistry::register(
        Command::new(OpenOnGitHub, "Open releases on GitHub", Category::View)
            .synonyms(&["browser", "web", "release page"])
            .available(Availability::InFocus),
        cx,
    );
    // From anywhere a GitHub repository is active, like "New issue…".
    cx.on_action(|_: &NewRelease, cx| {
        let Some(repo) = active_github_repository(cx) else {
            return;
        };
        let sync_key = releases_of(&repo, cx).read(cx).sync_key().to_owned();
        crate::navigation::in_main_window(cx, move |window, cx| {
            open_editor(repo, None, Some(sync_key), window, cx);
        });
    });
    let on_github = Availability::When(std::rc::Rc::new(|_, cx| {
        active_github_repository(cx).is_some()
    }));
    CommandRegistry::register(
        Command::new(NewRelease, NEW_RELEASE, Category::Repository)
            .synonyms(&[
                "create release",
                "publish release",
                "tag release",
                "draft release",
            ])
            .available(on_github),
        cx,
    );
    CommandRegistry::register(
        Command::new(EditRelease, EDIT_RELEASE, Category::Repository)
            .synonyms(&["change release", "release notes", "publish draft"])
            .available(Availability::InFocus),
        cx,
    );
    CommandRegistry::register(
        Command::new(DeleteRelease, DELETE_RELEASE, Category::Repository)
            .synonyms(&["remove release"])
            .available(Availability::InFocus),
        cx,
    );
    CommandRegistry::register(
        Command::new(DownloadFile, DOWNLOAD_FILE, Category::Repository)
            .synonyms(&["save asset", "download asset", "release binary"])
            .available(Availability::InFocus),
        cx,
    );
}

/// Opens the [`ReleaseEditor`] for `repo`: a new release, or `release` to edit.
fn open_editor(
    repo: RemoteRepo,
    release: Option<Release>,
    sync_key: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    Shell::open_dialog(window, cx, move |window, cx| {
        ReleaseEditor::new(repo, release.as_ref(), sync_key, window, cx)
    });
}

/// The status bar while the screen is shown: no hints. The screen's keys are in the
/// shortcut sheet and the palette.
pub(crate) fn status() -> ScreenStatus {
    ScreenStatus::new()
}

/// `https://<host>/<owner>/<name>/releases`: the repository's releases page on GitHub.
fn releases_url(repo: &RemoteRepo) -> String {
    format!(
        "https://{}/{}/{}/releases",
        repo.host, repo.owner, repo.name
    )
}

/// The releases scopes, one per repository for the whole app.
#[derive(Default)]
struct ReleasesHub(HashMap<ReleasesScope, Entity<ScopeSync<ReleasesScope>>>);

impl Global for ReleasesHub {}

/// The scope of `repo`'s releases. Making it reads the cache and asks GitHub nothing;
/// GitHub is asked once it is shown.
fn releases_of(repo: &RemoteRepo, cx: &mut App) -> Entity<ScopeSync<ReleasesScope>> {
    let scope = ReleasesScope::new(
        repo.host.clone(),
        RepoRef::new(repo.owner.clone(), repo.name.clone()),
    );
    if let Some(sync) = cx.default_global::<ReleasesHub>().0.get(&scope) {
        return sync.clone();
    }
    let context = AppState::global(cx).github.clone();
    let sync = cx.new(|cx| ScopeSync::new(scope.clone(), context, cx));
    cx.default_global::<ReleasesHub>()
        .0
        .insert(scope, sync.clone());
    sync
}

/// Reads the releases of `repo` again if GitHub has a newer list: a release's files changed.
fn reread(repo: &RemoteRepo, cx: &mut App) {
    releases_of(repo, cx).update(cx, ScopeSync::refresh_after_write);
}

/// One release, recognised again after a refresh: by its id, or by its tag while a list
/// cached by an older build had no ids.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleaseKey {
    id: Option<ReleaseId>,
    tag: String,
}

impl ReleaseKey {
    fn of(release: &Release) -> Self {
        Self {
            id: release.id,
            tag: release.tag.clone(),
        }
    }

    /// Where this release is in `releases` now.
    fn position(&self, releases: &[Release]) -> Option<usize> {
        self.id
            .and_then(|id| releases.iter().position(|release| release.id == Some(id)))
            .or_else(|| releases.iter().position(|release| release.tag == self.tag))
    }
}

/// The older pages read on request, after the scope's first page.
#[derive(Default)]
struct Older {
    releases: Vec<Release>,
    /// The release that ended the first page when the first older page was asked for: the
    /// older pages continue the list from it.
    after: Option<ReleaseKey>,
    /// The cursor of the next older page; `None` once the scope's own cursor is the one to
    /// use, or when the last page was read.
    next: Option<String>,
    /// Whether any older page was read (so `next: None` means "no more").
    read: bool,
}

/// A release's notes, ready to draw.
struct Notes {
    /// The text they were rendered from.
    text: String,
    rendered: Rendered,
    /// Whether they stay drawn out of view: an opened `<details>` would close, and a picture
    /// still loading changes the height.
    stay: bool,
}

/// The screen (module docs).
pub struct ReleasesScreen {
    focus_handle: FocusHandle,
    repo: Option<RemoteRepo>,
    sync: Option<Entity<ScopeSync<ReleasesScope>>>,
    shown: bool,
    older: Older,
    loading_older: Option<Task<()>>,
    /// The notes of each release, rendered: by tag.
    notes: HashMap<String, Notes>,
    rendering: HashMap<String, Task<()>>,
    /// The keyboard's cursor: an index into [`releases`](Self::releases). `None` until a
    /// key puts it somewhere.
    cursor: Option<usize>,
    /// The release under the cursor, which the cursor follows when a refresh moves the rows
    /// (`keep_cursor`).
    cursor_release: Option<ReleaseKey>,
    /// Holds the skeleton back on a first visit until loading has taken a while.
    skeleton: SkeletonDelay,
    scroll: gpui::ScrollHandle,
    /// Which releases the next frame can leave out.
    places: places::Places,
    /// How many releases have been drawn so far.
    drawn: usize,
    /// A release's menu, open at a window position.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    _sync_events: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ReleasesScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleasesScreen")
            .field("repo", &self.repo)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

impl ReleasesScreen {
    /// The screen for the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let shell = state.shell();
        let mut subscriptions = vec![
            cx.observe_in(&workspace, window, |this, _, _, cx| {
                this.follow_repository(cx);
            }),
            cx.observe_in(&session, window, |this, _, _, cx| {
                this.follow_repository(cx);
            }),
        ];
        if let Some(shell) = shell {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::Releases;
                this.set_shown(shown, cx);
            }));
        }
        let downloads = crate::screens::actions::artifacts::downloads(cx);
        subscriptions.push(cx.observe(&downloads, |this, _, cx| {
            this.places.changed();
            if this.shown {
                cx.notify();
            }
        }));
        let mut screen = ReleasesScreen {
            focus_handle: cx.focus_handle(),
            repo: None,
            sync: None,
            shown: false,
            older: Older::default(),
            loading_older: None,
            notes: HashMap::new(),
            rendering: HashMap::new(),
            cursor: None,
            cursor_release: None,
            skeleton: SkeletonDelay::default(),
            scroll: gpui::ScrollHandle::new(),
            places: places::Places::default(),
            drawn: 0,
            row_menu: None,
            _sync_events: None,
            _subscriptions: subscriptions,
        };
        screen.follow_repository(cx);
        screen
    }

    /// The repository whose releases are shown.
    pub fn repository(&self) -> Option<&RemoteRepo> {
        self.repo.as_ref()
    }

    /// The releases listed, newest first: the first page and the older ones read so far.
    pub fn releases(&self, cx: &App) -> Vec<Release> {
        self.listed(cx)
    }

    /// How many releases have been drawn so far, summed over the frames.
    pub fn releases_drawn(&self) -> usize {
        self.drawn
    }

    /// The open release menu, if any.
    pub fn row_menu(&self) -> Option<&Entity<Menu>> {
        self.row_menu.as_ref().map(|(_, menu)| menu)
    }

    /// Opens the menu of release `index` at `position` (window coordinates).
    fn open_release_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(release) = self.listed(cx).into_iter().nth(index) else {
            return;
        };
        // Edit and Delete act on this release by its id, so a refresh that moves the rows
        // while the menu is open never redirects them to a neighbour.
        let id = release.id;
        let (open, link, tag) = (release.url.clone(), release.url, release.tag);
        let (edit, delete) = (cx.weak_entity(), cx.weak_entity());
        let menu = Menu::build(window, cx, move |menu| {
            let menu = menu
                .entry(MenuEntry::new("Open on GitHub", move |_, cx| {
                    open_web(&open, cx);
                }))
                .entry(MenuEntry::new("Copy link", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                }))
                .entry(MenuEntry::new(
                    crate::screens::branches::COPY_TAG_NAME,
                    move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(tag.clone()));
                    },
                ));
            let Some(id) = id else {
                return menu;
            };
            menu.separator()
                .entry(MenuEntry::new(EDIT_RELEASE, move |window, cx| {
                    edit.update(cx, |this, cx| this.edit_release(id, window, cx))
                        .ok();
                }))
                .entry(MenuEntry::new(DELETE_RELEASE, move |window, cx| {
                    delete
                        .update(cx, |this, cx| this.delete_release(id, window, cx))
                        .ok();
                }))
        });
        self.show_menu(position, menu, cx);
    }

    fn show_menu(
        &mut self,
        position: Point<Pixels>,
        menu: Entity<Menu>,
        cx: &mut Context<'_, Self>,
    ) {
        cx.subscribe(&menu, |this, closed, _: &gpui::DismissEvent, cx| {
            // A menu may have opened another one in its place.
            if this
                .row_menu
                .as_ref()
                .is_some_and(|(_, menu)| *menu == closed)
            {
                this.row_menu = None;
                cx.notify();
            }
        })
        .detach();
        self.row_menu = Some((position, menu));
        cx.notify();
    }

    /// Opens a menu of `entries` at `position` (window coordinates).
    fn open_menu(
        &mut self,
        position: Point<Pixels>,
        entries: Vec<MenuEntry>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let menu = Menu::build(window, cx, |menu| {
            entries.into_iter().fold(menu, Menu::entry)
        });
        self.show_menu(position, menu, cx);
    }

    /// Opens the menu of the files of the release under the cursor, from file `first` on.
    fn open_files_menu(&mut self, first: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(index), Some(repo)) = (self.cursor, self.repo.clone()) else {
            return;
        };
        let (Some(release), Some(bounds)) = (
            self.listed(cx).into_iter().nth(index),
            self.scroll.bounds_for_item(index),
        ) else {
            return;
        };
        let files = release.assets.iter().skip(first).take(FILES_IN_MENU);
        let mut entries: Vec<MenuEntry> = files
            .map(|asset| ReleaseFileRow::of(&repo, &release, asset).in_files_menu(cx))
            .collect();
        let next = first + FILES_IN_MENU;
        if release.assets.len() > next {
            let screen = cx.weak_entity();
            entries.push(MenuEntry::new("More files…", move |window, cx| {
                screen
                    .update(cx, |screen, cx| screen.open_files_menu(next, window, cx))
                    .ok();
            }));
        }
        // Below the release's title. The bounds are where the item is unscrolled.
        let title = Point::new(Pixels::ZERO, cx.theme().panel_header_height());
        let position = bounds.origin + self.scroll.offset() + title;
        self.open_menu(position, entries, window, cx);
    }

    /// The scope key the editor refreshes once a write is confirmed.
    fn sync_key(&self, cx: &App) -> Option<String> {
        self.sync
            .as_ref()
            .map(|sync| sync.read(cx).sync_key().to_owned())
    }

    /// The id of the release under the keyboard's cursor, once GitHub has given one.
    fn id_under_cursor(&self, cx: &App) -> Option<ReleaseId> {
        let index = self.cursor?;
        self.listed(cx).into_iter().nth(index)?.id
    }

    /// The listed release with id `id`, wherever a refresh has moved it.
    fn listed_by_id(&self, id: ReleaseId, cx: &App) -> Option<Release> {
        self.listed(cx)
            .into_iter()
            .find(|release| release.id == Some(id))
    }

    /// Opens the editor on the release with id `id`; nothing when it is no longer listed.
    fn edit_release(&mut self, id: ReleaseId, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(repo), Some(release)) = (self.repo.clone(), self.listed_by_id(id, cx)) else {
            return;
        };
        let sync_key = self.sync_key(cx);
        open_editor(repo, Some(release), sync_key, window, cx);
    }

    /// Opens the editor on a new release of the repository shown.
    fn new_release(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(repo) = self.repo.clone() {
            let sync_key = self.sync_key(cx);
            open_editor(repo, None, sync_key, window, cx);
        }
    }

    /// Asks before deleting the release with id `id`; nothing when it is no longer listed.
    fn delete_release(&mut self, id: ReleaseId, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(repo), Some(release)) = (self.repo.clone(), self.listed_by_id(id, cx)) else {
            return;
        };
        let sync_key = self.sync_key(cx);
        editor::confirm_delete(repo, id, release.tag, sync_key, window, cx);
    }

    /// Every release read so far, newest first.
    fn listed(&self, cx: &App) -> Vec<Release> {
        let mut releases = self.page(cx).map_or_default(|page| page.releases.clone());
        releases.extend(self.older.releases.iter().cloned());
        releases
    }

    /// Whether the notes of the release tagged `tag` have been rendered.
    pub fn has_notes(&self, tag: &str) -> bool {
        self.notes.contains_key(tag)
    }

    /// The keyboard's cursor: the index of the release under it, once a key has put it
    /// somewhere.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// Moves the cursor to the next release (`forward`) or the previous one, stopping at the
    /// ends, and scrolls it into view. The first key puts it on the first release.
    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let releases = self.releases(cx);
        let count = releases.len();
        if count == 0 {
            return;
        }
        let next = match (self.cursor, forward) {
            (None, _) => 0,
            (Some(cursor), true) => (cursor + 1).min(count - 1),
            (Some(cursor), false) => cursor.min(count - 1).saturating_sub(1),
        };
        self.cursor = Some(next);
        self.cursor_release = releases.get(next).map(ReleaseKey::of);
        // A release can be taller than the window: its head is what the cursor marks.
        self.scroll.scroll_to_top_of_item(next);
        self.places.scroll_to(next);
        cx.notify();
    }

    /// Puts the cursor back on its release after the list changed under it (a release
    /// published above it, one deleted), so Enter, `Ctrl+Shift+G` and the palette's edit and
    /// delete act on the release the user put it on, never on a neighbour that moved into its
    /// row. When that release is gone the cursor stays where it was, within the list.
    fn keep_cursor(&mut self, cx: &App) {
        let Some(index) = self.cursor else {
            return;
        };
        let releases = self.releases(cx);
        if releases.is_empty() {
            self.cursor = None;
            self.cursor_release = None;
            return;
        }
        let now = self
            .cursor_release
            .as_ref()
            .and_then(|release| release.position(&releases))
            .unwrap_or_else(|| index.min(releases.len() - 1));
        self.cursor = Some(now);
        self.cursor_release = releases.get(now).map(ReleaseKey::of);
    }

    /// Forgets the older pages once they no longer continue the first page. They were read
    /// after the release that ended it; a refresh that ends it with another release (one
    /// published on top pushes the last onto the next page, one deleted pulls the next page's
    /// first up) would leave a release out or show one twice. "Show older releases" reads
    /// them again.
    fn drop_stale_older(&mut self, cx: &App) {
        if !self.older.read && self.loading_older.is_none() {
            return;
        }
        let last = self
            .page(cx)
            .and_then(|page| page.releases.last().map(ReleaseKey::of));
        if last != self.older.after {
            self.older = Older::default();
            self.loading_older = None;
        }
    }

    /// The page [`OpenOnGitHub`] opens: the release under the cursor, else the repository's
    /// releases page.
    pub fn web_page(&self, cx: &App) -> Option<String> {
        let under_cursor = self.cursor.and_then(|cursor| {
            self.releases(cx)
                .get(cursor)
                .map(|release| release.url.clone())
        });
        under_cursor.or_else(|| self.repo.as_ref().map(releases_url))
    }

    fn open_on_github(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(url) = self.web_page(cx) {
            open_web(&url, cx);
        }
    }

    /// Enter: the release under the cursor, on GitHub. Without a cursor nothing happens.
    fn open_selected(&mut self, cx: &mut Context<'_, Self>) {
        if self.cursor.is_some() {
            self.open_on_github(cx);
        }
    }

    /// Whether older releases can be asked for.
    pub fn has_older(&self, cx: &App) -> bool {
        self.next_cursor(cx).is_some()
    }

    /// The scope's first page, when the cache or GitHub has answered.
    fn page<'a>(&self, cx: &'a App) -> Option<&'a ReleasesPage> {
        let sync = self.sync.as_ref()?;
        sync.read(cx).latest().map(|value| &value.page)
    }

    /// The cursor "Show older releases" continues from.
    fn next_cursor(&self, cx: &App) -> Option<String> {
        if self.older.read {
            self.older.next.clone()
        } else {
            self.page(cx).and_then(|page| page.next.clone())
        }
    }

    /// Follows the active repository's GitHub remote: another repository starts over.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscriptions are held, never read"
    )]
    fn follow_repository(&mut self, cx: &mut Context<'_, Self>) {
        let repo = active_github_repository(cx);
        if repo == self.repo {
            return;
        }
        if let Some(sync) = &self.sync {
            sync.update(cx, |sync, cx| sync.set_shown(false, cx));
        }
        self.repo = repo;
        self.cursor = None;
        self.cursor_release = None;
        self.older = Older::default();
        self.loading_older = None;
        self.notes.clear();
        self.rendering.clear();
        self.places.changed();
        self.sync = self.repo.clone().map(|repo| releases_of(&repo, cx));
        self._sync_events = self.sync.as_ref().map(|sync| {
            cx.subscribe(sync, |this, _, event, cx| {
                if matches!(event, ScopeEvent::Changed) {
                    this.places.changed();
                    this.drop_stale_older(cx);
                    this.keep_cursor(cx);
                    this.render_notes(cx);
                    cx.notify();
                }
            })
        });
        let shown = self.shown;
        if let Some(sync) = &self.sync {
            sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        }
        self.render_notes(cx);
        cx.notify();
    }

    /// The screen came on screen or left it: the scope asks GitHub only while shown.
    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if let Some(sync) = &self.sync {
            sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        }
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(sync) = &self.sync {
            sync.update(cx, ScopeSync::refresh);
        }
    }

    /// Parses, in the background, the notes that are new or changed since they were last
    /// rendered.
    fn render_notes(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        for release in self.releases(cx) {
            let Some(text) = release.notes.clone() else {
                continue;
            };
            let current = self
                .notes
                .get(&release.tag)
                .is_some_and(|notes| notes.text == text);
            if current || self.rendering.contains_key(&release.tag) {
                continue;
            }
            let rendering = markdown::render(text.clone(), LinkContext::from(&repo), cx);
            let tag = release.tag;
            let task = cx.spawn({
                let tag = tag.clone();
                async move |this, cx| {
                    let rendered = rendering.await;
                    this.update(cx, |this, cx| {
                        this.rendering.remove(&tag);
                        let stay = stays_drawn(&text);
                        let notes = Notes {
                            text,
                            rendered,
                            stay,
                        };
                        this.notes.insert(tag, notes);
                        this.places.changed();
                        cx.notify();
                    })
                    .ok();
                }
            });
            self.rendering.insert(tag, task);
        }
    }

    /// "Show older releases": reads the page after the last one shown.
    fn show_older(&mut self, cx: &mut Context<'_, Self>) {
        if self.loading_older.is_some() {
            return;
        }
        let (Some(repo), Some(cursor)) = (self.repo.clone(), self.next_cursor(cx)) else {
            return;
        };
        let Some(client) = AppState::global(cx).session.read(cx).client_for_repo(&repo) else {
            return;
        };
        if !self.older.read {
            self.older.after = self
                .page(cx)
                .and_then(|page| page.releases.last().map(ReleaseKey::of));
        }
        let reference = RepoRef::new(repo.owner.clone(), repo.name.clone());
        let reading =
            cx.background_spawn(async move { client.releases(&reference, Some(&cursor)).await });
        self.loading_older = Some(cx.spawn(async move |this, cx| {
            let page = reading.await;
            this.update(cx, |this, cx| {
                this.loading_older = None;
                // The repository changed while the page was on its way.
                if this.repo.as_ref() != Some(&repo) {
                    return;
                }
                match page {
                    Ok((page, _)) => {
                        this.older.read = true;
                        this.older.next = page.next;
                        this.older.releases.extend(page.releases);
                        this.places.changed();
                        this.render_notes(cx);
                    }
                    Err(error) => {
                        notices::post(
                            NewNotice::error("Couldn't read older releases")
                                .detail(github_status::failure_note("reading them", &error)),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// One release, drawn.
    fn release(
        &self,
        index: usize,
        release: &Release,
        repo: &RemoteRepo,
        screen: &WeakEntity<Self>,
        cx: &mut App,
    ) -> AnyElement {
        let screen = screen.clone();
        let theme = cx.theme().clone();
        let colors = theme.colors;
        let typography = &theme.typography;
        let mut marks: Vec<AnyElement> = Vec::new();
        if release.is_latest {
            marks.push(
                StateChip::new(IconName::Tag, "Latest", StateTone::Success).into_any_element(),
            );
        }
        if release.is_prerelease {
            marks.push(
                StateChip::new(IconName::Tag, "Pre-release", StateTone::Warning).into_any_element(),
            );
        }
        if release.is_draft {
            marks.push(
                StateChip::new(IconName::Pencil, "Draft", StateTone::Neutral).into_any_element(),
            );
        }
        let page = release.url.clone();
        let editor = screen.clone();
        let edit = release.id.map(|id| {
            div().ml_auto().flex_none().child(
                Button::new(SharedString::from(format!("release-edit-{index}")), "Edit")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(move |_, window, cx| {
                        editor
                            .update(cx, |this, cx| this.edit_release(id, window, cx))
                            .ok();
                    }),
            )
        });
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id(("release-title", index))
                    .min_w_0()
                    .truncate()
                    .type_style(typography.lg())
                    .text_color(colors.text_primary)
                    .hover(gpui::Styled::underline)
                    .on_click(move |_, _, cx| open_web(&page, cx))
                    .child(release.title().to_owned()),
            )
            .children(marks)
            .children(edit);
        // The keyboard's cursor: a fill behind the head, reaching a little past the text on
        // every side (in the margins), so the text does not move when it appears.
        let under_cursor = self.cursor == Some(index);
        let facts = div()
            .flex()
            .items_center()
            .gap_2()
            .type_style(typography.sm())
            .text_color(colors.text_secondary)
            .child(RefChip::new(release.tag.clone(), RefKind::Tag))
            .child(Age::sentence(("release-date", index), release.date()))
            .children(release.author.clone().map(|author| format!("by {author}")));
        let notes = match (&release.notes, self.notes.get(&release.tag)) {
            (Some(_), Some(notes)) => Some(
                MarkdownView::new(("release-notes", index), notes.rendered.clone())
                    .into_any_element(),
            ),
            // Being parsed: nothing yet; the head and the assets are already drawn.
            (Some(_), None) | (None, _) => None,
        };
        let reference = RepoRef::new(repo.owner.clone(), repo.name.clone());
        let mut assets: Vec<AnyElement> = release
            .assets
            .iter()
            .enumerate()
            .map(|(row, asset)| {
                ReleaseFileRow::of(repo, release, asset).render(
                    (index, row),
                    asset.downloads,
                    &screen,
                    cx,
                )
            })
            .collect();
        for (row, format) in [ArchiveFormat::Zip, ArchiveFormat::TarGz]
            .into_iter()
            .enumerate()
        {
            if let Some(url) = release.source_archive(&repo.host, &reference, format) {
                let row = asset_line(
                    (index, release.assets.len() + row),
                    IconName::Archive,
                    format!("Source code ({})", format.extension()),
                    String::new(),
                    None,
                    cx,
                );
                let id = SharedString::from(format!("release-archive-open-{index}-{format:?}"));
                let link = url.clone();
                let open = IconButton::new(id, IconName::ExternalLink)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Open in browser", None)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open_web(&link, cx);
                    });
                assets.push(
                    row.on_click(move |_, _, cx| open_web(&url, cx))
                        .child(open)
                        .into_any_element(),
                );
            }
        }
        let more = release.more_assets.then(|| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child("More assets are listed on the release's page on GitHub.")
        });
        release_column()
            .debug_selector(move || format!("release-{index}"))
            .flex()
            .flex_none()
            .flex_col()
            .gap_3()
            .py_4()
            .when(index > 0, |release| {
                release
                    .border_t(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
            })
            .child(
                div()
                    .debug_selector(move || format!("release-head-{index}"))
                    .on_mouse_down(
                        MouseButton::Right,
                        move |event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            screen
                                .update(cx, |this, cx| {
                                    this.open_release_menu(index, event.position, window, cx);
                                })
                                .ok();
                        },
                    )
                    .flex()
                    .flex_col()
                    .gap_1()
                    .mx_neg_2()
                    .px_2()
                    .my_neg_1()
                    .py_1()
                    .rounded(metrics::RADIUS_MD)
                    .when(under_cursor, |head| head.bg(colors.sel_panel))
                    .child(head)
                    .child(facts),
            )
            .children(notes)
            .when(!assets.is_empty(), |release| {
                release.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .pb_1()
                                .type_style(typography.sm_medium())
                                .text_color(colors.text_secondary)
                                .child("Assets"),
                        )
                        .children(assets)
                        .children(more),
                )
            })
            .into_any_element()
    }
}

/// Whether notes with this `text` stay drawn out of view: an opened section would close, and a
/// picture would load again. HTML tags count in any case.
fn stays_drawn(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["<details", "<img", "!["]
        .iter()
        .any(|kept| text.contains(kept))
}

/// The reading column every part of the screen sits in: as wide as the sheet up to
/// [`metrics::CONVERSATION_WIDTH`], centred beyond that.
fn release_column() -> Div {
    div().w_full().max_w(metrics::CONVERSATION_WIDTH).mx_auto()
}

impl Focusable for ReleasesScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ReleasesScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Drawn means shown (the observer of the shell tells when it is hidden again).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |screen, cx| screen.set_shown(true, cx)));
        }
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let screen = cx.weak_entity();
        let retry = move |_: &mut Window, cx: &mut App| {
            screen.update(cx, ReleasesScreen::refresh).ok();
        };
        // Shared, not copied: the notes of every release are in it.
        let first = self
            .sync
            .as_ref()
            .and_then(|sync| sync.read(cx).latest_arc());
        let loaded = first.is_some();
        let count =
            first.as_ref().map_or(0, |first| first.page.releases.len()) + self.older.releases.len();
        // Focus inside a release needs that release drawn. Tab moves nothing outside dialogs;
        // the arrow keys reach every release, drawn or not.
        let focus_within =
            self.focus_handle.contains_focused(window, cx) && !self.focus_handle.is_focused(window);
        if focus_within {
            self.places.changed();
        }
        let left_out = self.places.left_out(count, &self.scroll, window, cx);
        let problem = self
            .sync
            .as_ref()
            .and_then(|sync| sync.read(cx).problem().cloned());
        // A first visit with nothing cached: skeleton rows, but only once the answer has
        // taken a while (a warm cache answers within a frame or two and flashes nothing).
        let waiting = self.repo.is_some() && !loaded && problem.is_none();
        let skeleton = self.skeleton.visible(waiting, cx);
        let releases: Vec<&Release> = first
            .iter()
            .flat_map(|first| &first.page.releases)
            .chain(&self.older.releases)
            .collect();
        let editable = self
            .cursor
            .and_then(|cursor| releases.get(cursor))
            .is_some_and(|release| release.id.is_some());
        let has_files = self
            .cursor
            .and_then(|cursor| releases.get(cursor))
            .is_some_and(|release| !release.assets.is_empty());
        let mut drawn = 0;
        let body: AnyElement = match (&self.repo, problem) {
            (None, _) => github_status::empty(
                "releases-no-remote",
                "No releases to show",
                Some("This repository has no GitHub remote with an account.".to_owned()),
                None,
            ),
            (Some(_), Some(problem)) if !loaded => {
                github_status::problem_state("releases-problem", "releases-retry", &problem, retry)
            }
            // In the releases' own column, inside the same inset as the scrolled list.
            (Some(_), _) if !loaded && skeleton => div()
                .px_4()
                .child(release_column().child(github_status::skeleton(
                    "releases-skeleton",
                    github_status::SkeletonColumn::Parent,
                    cx,
                )))
                .into_any_element(),
            // The cache is being read (a frame or two): nothing to flash.
            (Some(_), _) if !loaded => div().into_any_element(),
            (Some(_), _) if releases.is_empty() => github_status::empty(
                "releases-empty",
                "No releases",
                Some("Releases published on GitHub show here.".to_owned()),
                None,
            ),
            (Some(repo), _) => {
                let weak = cx.weak_entity();
                let older = self.has_older(cx).then(|| {
                    release_column().flex().flex_none().py_3().child(
                        Button::new("releases-older", "Show older releases")
                            .size(ButtonSize::Sm)
                            .loading(self.loading_older.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.show_older(cx))),
                    )
                });
                let rows: Vec<AnyElement> = releases
                    .iter()
                    .zip(left_out)
                    .enumerate()
                    .map(|(index, (release, left_out))| {
                        let stays = self.notes.get(&release.tag).is_some_and(|it| it.stay);
                        if let Some(height) = left_out.filter(|_| !stays) {
                            return div().flex_none().h(height).into_any_element();
                        }
                        drawn += 1;
                        self.release(index, release, repo, &weak, cx)
                    })
                    .collect();
                let (size, view) = (self.scroll.bounds().size, cx.entity_id());
                div()
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .id("releases-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px_4()
                            // The releases are the scrolled element's own children, so the
                            // cursor can scroll one into view by its index.
                            .flex()
                            .flex_col()
                            .children(rows)
                            .children(older),
                    )
                    // Another width wraps the notes differently, and a taller list shows more
                    // of them: the next frame draws what this one left out.
                    .child(
                        canvas(
                            move |list, window, _| {
                                if list.size != size {
                                    window.on_next_frame(move |_, cx| cx.notify(view));
                                }
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(ScrollbarOverlay::new(
                        "releases-scrollbar",
                        self.scroll.clone(),
                    ))
                    .into_any_element()
            }
        };
        self.drawn += drawn;
        div()
            .id("releases")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.bg_panel)
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh(cx);
                cx.propagate();
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.open_selected(cx)))
            .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| this.open_on_github(cx)))
            .when(has_files, |screen| {
                screen.on_action(cx.listener(|this, _: &DownloadFile, window, cx| {
                    this.open_files_menu(0, window, cx);
                }))
            })
            // Offered only while the cursor is on a release GitHub gave an id for.
            .when(editable, |screen| {
                screen
                    .on_action(cx.listener(|this, _: &EditRelease, window, cx| {
                        if let Some(id) = this.id_under_cursor(cx) {
                            this.edit_release(id, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &DeleteRelease, window, cx| {
                        if let Some(id) = this.id_under_cursor(cx) {
                            this.delete_release(id, window, cx);
                        }
                    }))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(cx.theme().panel_header_height())
                    .px_4()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(
                        release_column()
                            .debug_selector(|| "releases-title".into())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child("Releases")
                            .when(self.repo.is_some(), |title| {
                                title.child(
                                    Button::new("releases-new", "New release")
                                        .size(ButtonSize::Sm)
                                        .icon(IconName::Plus)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.new_release(window, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .children(
                self.row_menu
                    .as_ref()
                    .map(|(position, menu)| popover_at(*position, menu.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_with_a_section_or_a_picture_stay_drawn() {
        assert!(stays_drawn("<DETAILS><SUMMARY>More</SUMMARY>x</DETAILS>"));
        assert!(stays_drawn("See ![the chart](https://example.com/a.png)"));
        assert!(!stays_drawn("Fixed the details of <b>images</b>!"));
    }
}
