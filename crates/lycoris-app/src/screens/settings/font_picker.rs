//! The font picker: a select-shaped trigger that opens a searchable list of
//! "Desktop font" (with the family it resolves to), the bundled family ("Bundled"), then
//! every installed family. The code-font list puts monospaced families first, then "Other
//! fonts". The current choice carries a check.
//!
//! Choosing applies at once: the setting is saved and every window redraws in the new font.
//!
//! The list is built once per search (and again when a background lookup arrives), not on
//! every frame: an installed-font list runs to thousands of families.
//!
//! # Every family in its own face, without stalling the list
//!
//! Each row draws its family's name in that family, so the list shows what is being chosen.
//! Drawing a name in a face the text system has not loaded would read and parse the
//! family's files on the UI thread: a few milliseconds for most families, tens for the
//! large ones, longer from a cold disk, and a screenful of them in one frame. So a row is
//! drawn in its own face only once that costs nothing ([`font_faces`](super::font_faces)):
//!
//! - The list opens and scrolls with every name not yet loaded in the interface font. No
//!   frame waits for a font.
//! - Once the rows on screen have rested for [`FontPicker::FACE_REST`], their families are
//!   loaded on the background executor, one at a time, then those of [`FACE_MARGIN`] rows
//!   below and above them. Each row is redrawn in its face as its family arrives.
//! - Scrolling, arrowing or typing a search draws other rows, which starts the rest over:
//!   moving through hundreds of families loads none of them.
//! - Loaded families are remembered for the session, so a list opened again shows them in
//!   their faces from its first frame. The bundled families and the two the app is drawn
//!   with are loaded from the start.
//! - A family that fails to load, or has no glyphs for its own name (symbol and emoji
//!   fonts), keeps its name in the interface font.
//!
//! The list is a `uniform_list`: only the rows on screen are built, whatever the number of
//! installed families.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle,
    Window, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_store::FontChoice;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Icon, PopoverAnchor, PopoverPadding, PopoverSurface, StyledExt as _, TextInput, TextInputEvent,
    menu_actions,
};

use super::font_faces::{self, Face, FontFaces, face_font};
use super::fonts::{self, FontRole};
use crate::AppState;

/// How many rows below and above the ones on screen have their families loaded as well,
/// after those on screen: a short scroll then lands on names already in their faces.
pub(crate) const FACE_MARGIN: usize = 8;

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// The desktop's font, with the family it resolves to once read.
    Desktop(Option<SharedString>),
    /// The bundled family.
    Bundled,
    /// A group heading inside the list ("Other fonts").
    Heading(&'static str),
    /// An installed family.
    Family(SharedString),
}

impl Entry {
    /// The installed family this line names, whose face its name is drawn in: the family
    /// itself, or the one the desktop font resolves to. The bundled family needs none (it
    /// is loaded from the start).
    fn family(&self) -> Option<&SharedString> {
        match self {
            Entry::Desktop(family) => family.as_ref(),
            Entry::Family(family) => Some(family),
            Entry::Bundled | Entry::Heading(_) => None,
        }
    }

    fn choice(&self) -> Option<FontChoice> {
        match self {
            Entry::Desktop(_) => Some(FontChoice::Desktop),
            Entry::Bundled => Some(FontChoice::Bundled),
            Entry::Heading(_) => None,
            Entry::Family(family) => Some(FontChoice::Family(family.to_string())),
        }
    }
}

/// What the list was built from: the search, and what the background lookups knew.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EntriesKey {
    query: String,
    desktop: Option<SharedString>,
    monospace_known: bool,
    installed_known: bool,
}

/// The font picker for one font setting.
pub struct FontPicker {
    role: FontRole,
    query: Entity<TextInput>,
    open: bool,
    highlighted: usize,
    scroll: UniformListScrollHandle,
    /// The list for the current search, until the search or the lookups change.
    entries: Option<(EntriesKey, Rc<[Entry]>)>,
    /// The rows the list drew this frame, for the face loads scheduled once it is drawn.
    drawn: DrawnRows,
    /// The list and the rows `face_task` was started for: a frame that draws the same rows
    /// again (a face arrived, the highlight moved) leaves the loads running.
    faces_for: Option<(Rc<[Entry]>, Range<usize>)>,
    /// The rest timer and the loads for the rows on screen. Replaced whenever other rows
    /// are drawn, so at most one family is loading and none loads during a scroll.
    face_task: Option<Task<()>>,
    _query_events: Subscription,
}

impl std::fmt::Debug for FontPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontPicker")
            .field("role", &self.role)
            .field("open", &self.open)
            .field("highlighted", &self.highlighted)
            .finish_non_exhaustive()
    }
}

impl FontPicker {
    /// How long the rows on screen rest before their families are loaded. Longer than the
    /// gap between two wheel notches or arrow-key repeats, so moving through the list loads
    /// nothing; far shorter than a pause to read a name.
    pub const FACE_REST: Duration = Duration::from_millis(80);

    /// A closed picker for the `role` font.
    pub fn new(role: FontRole, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let query = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Search installed fonts")
                .search()
                .borderless()
        });
        let query_events =
            cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
                TextInputEvent::Changed => {
                    this.highlighted = this.first_choice(cx);
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
                TextInputEvent::Confirmed => this.choose_highlighted(window, cx),
                TextInputEvent::Cancelled => this.close(window, cx),
                TextInputEvent::Focused | TextInputEvent::Blurred => {}
            });
        Self {
            role,
            query,
            open: false,
            highlighted: 0,
            scroll: UniformListScrollHandle::new(),
            entries: None,
            drawn: DrawnRows::default(),
            faces_for: None,
            face_task: None,
            _query_events: query_events,
        }
    }

    /// Whether the list is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the list with the current choice highlighted and the search field focused.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open {
            return;
        }
        self.open = true;
        self.entries = None;
        // The desktop family and the monospaced families arrive in the background.
        fonts::desktop_fonts(cx);
        if self.role == FontRole::Code {
            fonts::monospace_families(cx);
        }
        self.query.update(cx, |query, cx| query.set_text("", cx));
        let current = self.current(cx);
        let entries = self.entries(cx);
        self.highlighted = entries
            .iter()
            .position(|entry| entry.choice().as_ref() == Some(&current))
            .unwrap_or(0);
        self.scroll
            .scroll_to_item(self.highlighted, ScrollStrategy::Center);
        self.query.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the list. Families not loaded yet stay unloaded; the loaded ones are kept.
    pub fn close(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open {
            self.open = false;
            self.faces_for = None;
            self.face_task = None;
            cx.notify();
        }
    }

    /// Notes the rows one `uniform_list` call drew and, once per frame, schedules the face
    /// loads for the rows the frame ended up drawing. The list renders its first row alone
    /// to measure the row height before the rows on screen, so the frame's last call names
    /// the visible ones, and nothing is started from inside the render.
    fn note_drawn(&mut self, rows: &Range<usize>, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.drawn.note(rows) {
            cx.defer_in(window, |this, _, cx| {
                let rows = this.drawn.take();
                this.load_faces(rows, cx);
            });
        }
    }

    /// Loads the families of `rows`, the rows on screen, and of the margin around them, off
    /// the UI thread: after [`Self::FACE_REST`], one family at a time, each row redrawn as
    /// its family arrives. Rows already being loaded for are left alone; other rows replace
    /// the loads still waiting, so only the list that has come to rest loads anything.
    fn load_faces(&mut self, rows: Range<usize>, cx: &mut Context<'_, Self>) {
        if !self.open {
            return;
        }
        let entries = self.entries(cx);
        if self
            .faces_for
            .as_ref()
            .is_some_and(|(list, drawn)| Rc::ptr_eq(list, &entries) && *drawn == rows)
        {
            return;
        }
        let typography = cx.theme().typography.clone();
        let faces = cx.try_global::<FontFaces>();
        let wanted = wanted_faces(&entries, &rows, |family| {
            face_of(family, &typography, faces).is_some()
        });
        self.faces_for = Some((entries, rows));
        if wanted.is_empty() {
            self.face_task = None;
            return;
        }
        let text_system = Arc::clone(cx.text_system());
        let rest = cx.background_executor().timer(Self::FACE_REST);
        self.face_task = Some(cx.spawn(async move |this, cx| {
            rest.await;
            for family in wanted {
                let face = cx
                    .background_spawn({
                        let text_system = Arc::clone(&text_system);
                        let family = family.clone();
                        // Reads and parses the family's files: never on the UI thread.
                        async move { font_faces::load(&text_system, &family) }
                    })
                    .await;
                let shown = this.update(cx, |_, cx| {
                    FontFaces::record(cx, family, face);
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        }));
    }

    /// The lines the list shows for the current search.
    pub(crate) fn entries(&mut self, cx: &mut App) -> Rc<[Entry]> {
        let query = self.query.read(cx).text().trim().to_lowercase();
        let desktop = fonts::desktop_fonts(cx).and_then(|fonts| {
            fonts
                .family(self.role)
                .map(|family| SharedString::from(family.to_owned()))
        });
        let monospace = match self.role {
            FontRole::Code => fonts::monospace_families(cx),
            FontRole::Interface => None,
        };
        // Read once per session, in the background; the list fills in when they arrive.
        let installed = fonts::installed_families(cx);
        let key = EntriesKey {
            query,
            desktop,
            monospace_known: monospace.is_some(),
            installed_known: installed.is_some(),
        };
        if let Some((built, entries)) = &self.entries
            && *built == key
        {
            return entries.clone();
        }
        let installed = installed.as_deref().map_or(&[][..], Vec::as_slice);
        let entries: Rc<[Entry]> =
            build_entries(self.role, &key, monospace.as_deref(), installed).into();
        self.entries = Some((key, entries.clone()));
        entries
    }

    /// The setting's current value.
    fn current(&self, cx: &App) -> FontChoice {
        let appearance = &AppState::global(cx).settings.read(cx).settings().appearance;
        match self.role {
            FontRole::Interface => appearance.ui_font.clone(),
            FontRole::Code => appearance.code_font.clone(),
        }
    }

    fn first_choice(&mut self, cx: &mut App) -> usize {
        self.entries(cx)
            .iter()
            .position(|entry| entry.choice().is_some())
            .unwrap_or(0)
    }

    /// Saves `choice` and closes the list.
    pub fn choose(&mut self, choice: FontChoice, window: &mut Window, cx: &mut Context<'_, Self>) {
        let role = self.role;
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| match role {
                    FontRole::Interface => settings.appearance.ui_font = choice,
                    FontRole::Code => settings.appearance.code_font = choice,
                },
                cx,
            );
        });
        self.close(window, cx);
    }

    fn choose_highlighted(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let entries = self.entries(cx);
        if let Some(choice) = entries.get(self.highlighted).and_then(Entry::choice) {
            self.choose(choice, window, cx);
        }
    }

    /// Moves the highlight by `step`, skipping headings.
    fn move_highlight(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let entries = self.entries(cx);
        let mut index = self.highlighted;
        loop {
            let Some(next) = index
                .checked_add_signed(step)
                .filter(|next| *next < entries.len())
            else {
                return;
            };
            index = next;
            if entries.get(index).and_then(Entry::choice).is_some() {
                break;
            }
        }
        self.highlighted = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn render_entries(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        self.note_drawn(&range, window, cx);
        let entries = self.entries(cx);
        let current = self.current(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let bundled = bundled_family(self.role);
        // The face of each row drawn, decided before the rows are built: the rows borrow
        // the context for their handlers.
        let faces = cx.try_global::<FontFaces>();
        let own_face = |entry: &Entry| {
            let family = entry.family()?;
            (face_of(family, &typography, faces) == Some(Face::Ready)).then(|| family.clone())
        };
        let rows: Vec<(usize, Entry, Option<SharedString>)> = range
            .filter_map(|index| {
                let entry = entries.get(index)?.clone();
                let face = own_face(&entry);
                Some((index, entry, face))
            })
            .collect();
        rows.into_iter()
            .map(|(index, entry, own_face)| {
                if let Entry::Heading(title) = entry {
                    return div()
                        .flex()
                        .items_end()
                        .h(cx.theme().list_row_height())
                        .px_2()
                        .pb_1()
                        .type_style(typography.sm_medium())
                        .text_color(colors.text_tertiary)
                        .child(title)
                        .into_any_element();
                }
                let checked = entry.choice().as_ref() == Some(&current);
                // The label, the secondary text, and which of the two is a family's name:
                // that one is drawn in the family's face.
                let (label, label_face, secondary, secondary_face): (
                    SharedString,
                    Option<SharedString>,
                    Option<SharedString>,
                    Option<SharedString>,
                ) = match &entry {
                    Entry::Desktop(family) => {
                        ("Desktop font".into(), None, family.clone(), own_face)
                    }
                    Entry::Bundled => (
                        bundled.into(),
                        Some(bundled.into()),
                        Some("Bundled".into()),
                        None,
                    ),
                    Entry::Family(family) => (family.clone(), own_face, None, None),
                    Entry::Heading(_) => (SharedString::default(), None, None, None),
                };
                let choice = entry.choice();
                div()
                    .id(("font-entry", index))
                    .debug_selector({
                        let label = label.clone();
                        move || format!("font-entry-{label}")
                    })
                    .flex()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .h(cx.theme().list_row_height())
                    .px_2()
                    .rounded(metrics::RADIUS_MD)
                    .cursor_pointer()
                    .when(index == self.highlighted, |row| {
                        row.bg(colors.accent_subtle_raised)
                    })
                    .hover(move |style| style.bg(colors.hover_raised))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(choice) = choice.clone() {
                            this.choose(choice, window, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .w(metrics::ICON_MD)
                            .when(checked, |slot| {
                                slot.child(Icon::new(IconName::Check).size(metrics::ICON_MD))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md())
                            .when_some(label_face, |label, family| label.font(face_font(family)))
                            .text_color(colors.text_primary)
                            .child(label),
                    )
                    .when_some(secondary, |row, secondary| {
                        row.child(
                            div()
                                .flex_none()
                                .type_style(typography.sm())
                                .when_some(secondary_face, |text, family| {
                                    text.font(face_font(family))
                                })
                                .text_color(colors.text_secondary)
                                .child(secondary),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }
}

/// What is known about drawing `family`'s name in its own face: ready from the start for
/// the bundled families and the two the app is drawn with (they are loaded), else what
/// `faces` remembers, and `None` for a family not loaded yet. Only a [`Face::Ready`] family
/// is drawn in its face: any other would be loaded right in its row, on the UI thread.
fn face_of(
    family: &SharedString,
    typography: &Typography,
    faces: Option<&FontFaces>,
) -> Option<Face> {
    let loaded = [
        lycoris_assets::UI_FONT_FAMILY,
        lycoris_assets::CODE_FONT_FAMILY,
        typography.ui_family.as_ref(),
        typography.code_family.as_ref(),
    ];
    if loaded.contains(&family.as_ref()) {
        return Some(Face::Ready);
    }
    faces?.get(family)
}

/// The families to load for a frame that drew `rows` of `entries`, in the order they are
/// loaded: those of the rows on screen from the top, then those of [`FACE_MARGIN`] rows
/// below them, then of as many above. Families `known` already (loaded, or found unable to
/// show their name) are left out, and each family is listed once.
fn wanted_faces(
    entries: &[Entry],
    rows: &Range<usize>,
    known: impl Fn(&SharedString) -> bool,
) -> Vec<SharedString> {
    let end = rows.end.min(entries.len());
    let start = rows.start.min(end);
    let below = end..end.saturating_add(FACE_MARGIN).min(entries.len());
    let above = start.saturating_sub(FACE_MARGIN)..start;
    let mut wanted: Vec<SharedString> = Vec::new();
    for index in (start..end).chain(below).chain(above.rev()) {
        let Some(family) = entries.get(index).and_then(Entry::family) else {
            continue;
        };
        if !known(family) && !wanted.contains(family) {
            wanted.push(family.clone());
        }
    }
    wanted
}

/// The rows a frame draws, for the work done once it is drawn: `uniform_list` renders its
/// first row alone to measure the row height before it renders the rows on screen, so the
/// rows of the frame's last call are the visible ones.
#[derive(Debug, Default)]
struct DrawnRows {
    /// The rows of the frame's latest call.
    last: Range<usize>,
    /// Whether this frame's work is scheduled.
    scheduled: bool,
}

impl DrawnRows {
    /// Notes the rows of one call; true for the frame's first call, which schedules the
    /// work.
    fn note(&mut self, rows: &Range<usize>) -> bool {
        self.last = rows.clone();
        !std::mem::replace(&mut self.scheduled, true)
    }

    /// The rows the frame drew last, ending the frame: the next call schedules again.
    fn take(&mut self) -> Range<usize> {
        self.scheduled = false;
        self.last.clone()
    }
}

/// The list for `key`'s search: "Desktop font", the bundled family, then the `installed`
/// families by name (for code, the `monospace` ones first, then "Other fonts").
fn build_entries(
    role: FontRole,
    key: &EntriesKey,
    monospace: Option<&HashSet<SharedString>>,
    installed: &[String],
) -> Vec<Entry> {
    let query = key.query.as_str();
    let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(query);
    let bundled = bundled_family(role);
    let mut entries = Vec::new();
    if matches("desktop font") || key.desktop.as_deref().is_some_and(matches) {
        entries.push(Entry::Desktop(key.desktop.clone()));
    }
    if matches(bundled) || matches("bundled") {
        entries.push(Entry::Bundled);
    }
    let mut families: Vec<SharedString> = installed
        .iter()
        .filter(|family| *family != bundled && !family.starts_with('.') && matches(family))
        .map(SharedString::from)
        .collect();
    families.sort_by_cached_key(|family| family.to_lowercase());
    families.dedup();
    match monospace {
        Some(monospace) if !monospace.is_empty() => {
            let (fixed, other): (Vec<_>, Vec<_>) = families
                .into_iter()
                .partition(|family| monospace.contains(family));
            entries.extend(fixed.into_iter().map(Entry::Family));
            if !other.is_empty() {
                entries.push(Entry::Heading("Other fonts"));
                entries.extend(other.into_iter().map(Entry::Family));
            }
        }
        _ => entries.extend(families.into_iter().map(Entry::Family)),
    }
    entries
}

/// The bundled family for `role`.
fn bundled_family(role: FontRole) -> &'static str {
    match role {
        FontRole::Interface => lycoris_assets::UI_FONT_FAMILY,
        FontRole::Code => lycoris_assets::CODE_FONT_FAMILY,
    }
}

/// What the trigger shows for `choice`.
fn choice_label(choice: &FontChoice, role: FontRole) -> SharedString {
    match choice {
        FontChoice::Bundled => bundled_family(role).into(),
        FontChoice::Desktop => "Desktop font".into(),
        FontChoice::Family(family) => family.clone().into(),
    }
}

impl Render for FontPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let current = self.current(cx);
        let id = match self.role {
            FontRole::Interface => "ui-font-picker",
            FontRole::Code => "code-font-picker",
        };
        let trigger = div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .items_center()
            .gap_2()
            .w(metrics::SETTINGS_CONTROL_WIDTH)
            .h(metrics::CONTROL_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .bg(if self.open {
                colors.pressed
            } else {
                colors.bg_field
            })
            .when(!self.open, |trigger| {
                trigger.hover(move |style| style.bg(colors.field_hover))
            })
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.open {
                        this.close(window, cx);
                    } else {
                        this.open(window, cx);
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.md())
                    .text_color(colors.text_primary)
                    .child(choice_label(&current, self.role)),
            )
            .child(Icon::new(IconName::ChevronsUpDown).size(metrics::ICON_SM));
        let popover = self.open.then(|| {
            let count = self.entries(cx).len();
            // As tall as the entries, up to the list's height; longer lists scroll.
            #[expect(
                clippy::cast_precision_loss,
                reason = "a font list is far shorter than 2^23 entries"
            )]
            let rows = cx.theme().list_row_height() * count as f32;
            let list_height = if rows < metrics::FONT_PICKER_LIST_HEIGHT {
                rows
            } else {
                metrics::FONT_PICKER_LIST_HEIGHT
            };
            PopoverSurface::new()
                .padding(PopoverPadding::List)
                .w(metrics::FONT_PICKER_WIDTH)
                .child(
                    div()
                        .id("font-picker")
                        .key_context("Menu")
                        .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                            this.move_highlight(1, cx);
                        }))
                        .on_action(
                            cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                                this.move_highlight(-1, cx);
                            }),
                        )
                        .on_mouse_down_out(cx.listener(|_, _, window, cx| {
                            // Deferred, so a click on the trigger toggles it closed first
                            // instead of closing here and reopening there.
                            cx.defer_in(window, Self::close);
                        }))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .px_2()
                                .h(metrics::CONTROL_HEIGHT)
                                .flex()
                                .items_center()
                                .border_b(metrics::HAIRLINE)
                                .border_color(colors.border_subtle)
                                .child(self.query.clone()),
                        )
                        .child(
                            uniform_list(
                                "font-entries",
                                count,
                                cx.processor(|this, range, window, cx| {
                                    this.render_entries(range, window, cx)
                                }),
                            )
                            .track_scroll(&self.scroll)
                            .mt_1()
                            .h(list_height),
                        ),
                )
        });
        PopoverAnchor::new(trigger).popover(popover)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_is_drawn_in_its_face_only_once_that_face_is_loaded() {
        let typography = Typography {
            ui_family: "Cantarell".into(),
            ..Typography::default()
        };
        // The bundled families and the families in use are loaded: ready from the start.
        for loaded in [
            lycoris_assets::UI_FONT_FAMILY,
            lycoris_assets::CODE_FONT_FAMILY,
            "Cantarell",
        ] {
            assert_eq!(
                face_of(&loaded.into(), &typography, None),
                Some(Face::Ready)
            );
        }
        // Any other family is unknown until it was loaded, then is what the load found.
        let mut faces = FontFaces::default();
        assert_eq!(face_of(&"Noto Serif".into(), &typography, None), None);
        assert_eq!(
            face_of(&"Noto Serif".into(), &typography, Some(&faces)),
            None
        );
        faces.insert("Noto Serif".into(), Face::Ready);
        faces.insert("Noto Emoji".into(), Face::Unavailable);
        let face = |family: &'static str| face_of(&family.into(), &typography, Some(&faces));
        assert_eq!(face("Noto Serif"), Some(Face::Ready));
        assert_eq!(face("Noto Emoji"), Some(Face::Unavailable));
        assert_eq!(face("Noto Sans"), None);
    }

    #[test]
    fn faces_are_wanted_for_the_rows_on_screen_first_then_the_margin() {
        let family = |n: usize| SharedString::from(format!("Family {n:02}"));
        let mut entries = vec![
            Entry::Desktop(Some("Cantarell".into())),
            Entry::Bundled,
            Entry::Heading("Other fonts"),
        ];
        entries.extend((0..40).map(|n| Entry::Family(family(n))));
        let names = |wanted: Vec<SharedString>| -> Vec<String> {
            wanted.iter().map(ToString::to_string).collect()
        };

        // From the top: the desktop family, then the families on screen, then the margin
        // below. The bundled row and the heading name no family to load.
        let wanted = names(wanted_faces(&entries, &(0..6), |_| false));
        let mut expected = vec!["Cantarell".to_owned()];
        expected.extend((0..3 + FACE_MARGIN).map(|n| family(n).to_string()));
        assert_eq!(wanted, expected);

        // In the middle: the rows on screen, the margin below, then the margin above from
        // the nearest row outwards. Known families are left out.
        let known = family(21);
        let wanted = names(wanted_faces(&entries, &(23..26), |candidate| {
            *candidate == known
        }));
        let on_screen = [20, 22];
        let below = 23..23 + FACE_MARGIN;
        let above = (20 - FACE_MARGIN..20).rev();
        let expected: Vec<String> = on_screen
            .into_iter()
            .chain(below)
            .chain(above)
            .map(|n| family(n).to_string())
            .collect();
        assert_eq!(wanted, expected);

        // Rows past the end of the list (the list shrank under a search) are not there to
        // want: what is left is the margin above them, or the rows the list still has.
        for rows in [10..20, 0..20] {
            assert_eq!(
                names(wanted_faces(&entries[..3], &rows, |_| false)),
                ["Cantarell"],
                "{rows:?}"
            );
        }
    }
}
