//! The keyboard shortcut sheet (Ctrl+/): every binding of the active keymap,
//! grouped by the key context it works in, searchable.
//!
//! The rows come from GPUI's keymap as it stands (component defaults, the default keymap and
//! the user's `keymap.toml`, merged by [`keymap`]), so the sheet always shows what the keys
//! do right now. A row reads with its palette title when the action is a palette command,
//! otherwise with its action name in words. Bindings the user's file sets are marked
//! "Custom". Typing filters by title, action name, context or keys ("ctrl+k").
//!
//! A binding is listed under its context without the clauses that only keep the key out of
//! the way ("not while typing", "not in a menu"), so a list's J and K, the G sequences and a
//! screen's single letters sit with that screen's other keys instead of in groups of their own.
//!
//! Ctrl+Shift+U is also `IBus`'s Unicode entry key on many desktops; while something is bound
//! to it, the sheet says so and how to rebind it.

use gpui::{
    Action, App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyBindingContextPredicate as Predicate, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Dialog, DialogWidth, Keycaps, ListHeader, StyledExt as _, Surface, TextInput, TextInputEvent,
};

use crate::Shell;
use crate::commands::{Category, Command, CommandRegistry};
use crate::keymap;
use crate::navigation::in_main_window;
use crate::shell::close_dialog;

actions!(
    shortcuts,
    [
        /// Opens the keyboard shortcut sheet (Ctrl+/).
        Show,
    ]
);

/// The group of bindings that work everywhere (no key context).
const EVERYWHERE: &str = "Everywhere";

/// What the sheet says while Ctrl+Shift+U is bound.
pub const IBUS_NOTE: &str = "Ctrl+Shift+U is also the Unicode entry key of IBus. If it doesn't \
     reach Lycoris, bind its action to other keys in keymap.toml.";

/// Registers the palette command and the handler that opens the sheet.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| open(cx));
    CommandRegistry::register(
        Command::new(Show, "Show keyboard shortcuts", Category::Application).synonyms(&[
            "keymap",
            "keybindings",
            "hotkeys",
            "cheat sheet",
            "help",
        ]),
        cx,
    );
}

/// Opens the sheet in the main window.
pub(crate) fn open(cx: &mut App) {
    in_main_window(cx, |window, cx| {
        Shell::open_dialog(window, cx, ShortcutSheet::new);
    });
}

/// One action's bindings in one context.
#[derive(Clone, Debug, PartialEq)]
pub struct ShortcutRow {
    /// The palette title, or the action name in words.
    pub title: SharedString,
    /// The action's full name (`palette::Toggle`).
    pub action: SharedString,
    /// The keycap labels of each binding, in keymap order: one list per keystroke, so a
    /// sequence ("g p") is two lists and a chord ("ctrl-k") one.
    pub keys: Vec<Vec<Vec<SharedString>>>,
    /// The user's `keymap.toml` binds the action.
    pub custom: bool,
}

/// The rows of one key context.
#[derive(Clone, Debug, PartialEq)]
pub struct ShortcutGroup {
    /// The context the rows work in ([`group_name`] of the keymap's predicate), or
    /// "Everywhere".
    pub context: SharedString,
    /// Its rows, in keymap order.
    pub rows: Vec<ShortcutRow>,
}

/// The active keymap as the sheet lists it: the workspace first, then every other context
/// by name. Disabling entries (`action = "none"`) are left out.
pub fn sheet(cx: &App) -> Vec<ShortcutGroup> {
    let custom = keymap::user_bound_actions(cx);
    let registry = cx.try_global::<CommandRegistry>();
    let title_of = |action: &dyn Action| -> SharedString {
        registry
            .and_then(|registry| {
                registry
                    .commands()
                    .iter()
                    .find(|command| command.action.name() == action.name())
            })
            .map_or_else(
                || {
                    NAMED
                        .iter()
                        .find(|(name, _)| *name == action.name())
                        .map_or_else(|| words(action.name()).into(), |(_, title)| (*title).into())
                },
                |command| command.title.clone(),
            )
    };
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let mut groups: Vec<ShortcutGroup> = Vec::new();
    for binding in keymap.bindings() {
        let action = binding.action();
        if gpui::is_no_action(action) {
            continue;
        }
        let context: SharedString = binding
            .predicate()
            .map_or_else(|| EVERYWHERE.into(), |predicate| group_name(&predicate));
        let keys = keymap::keycap_chords(binding);
        let index = groups
            .iter()
            .position(|group| group.context == context)
            .unwrap_or_else(|| {
                groups.push(ShortcutGroup {
                    context,
                    rows: Vec::new(),
                });
                groups.len() - 1
            });
        let Some(group) = groups.get_mut(index) else {
            continue;
        };
        match group
            .rows
            .iter_mut()
            .find(|row| row.action.as_ref() == action.name())
        {
            Some(row) => {
                if !row.keys.contains(&keys) {
                    row.keys.push(keys);
                }
            }
            None => group.rows.push(ShortcutRow {
                title: title_of(action),
                action: action.name().into(),
                keys: vec![keys],
                custom: custom.iter().any(|name| name == action.name()),
            }),
        }
    }
    groups.sort_by_key(|group| {
        (
            group.context.as_ref() != "Workspace",
            group.context.as_ref() != EVERYWHERE,
            group.context.clone(),
        )
    });
    groups
}

/// The group a binding with the context `predicate` is listed under: the predicate without
/// its negated clauses (`InboxList && !TextInput && !(InboxList > Menu)` → `InboxList`), its
/// alternatives joined by commas (`InboxList, IssueList, RunList`). A predicate made only of
/// negations stays as written.
pub fn group_name(predicate: &Predicate) -> SharedString {
    let mut alternatives = Vec::new();
    collect_alternatives(predicate, &mut alternatives);
    let mut names: Vec<String> = Vec::new();
    for alternative in alternatives {
        let name = positive_part(alternative)
            .unwrap_or_else(|| alternative.clone())
            .to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ").into()
}

/// The alternatives of `predicate` (`a || b || c`), left to right.
fn collect_alternatives<'a>(predicate: &'a Predicate, out: &mut Vec<&'a Predicate>) {
    match predicate {
        Predicate::Or(left, right) => {
            collect_alternatives(left, out);
            collect_alternatives(right, out);
        }
        other => out.push(other),
    }
}

/// `predicate` without the negated operands of its `&&` chain; `None` when nothing else is left.
fn positive_part(predicate: &Predicate) -> Option<Predicate> {
    match predicate {
        Predicate::Not(_) => None,
        Predicate::And(left, right) => match (positive_part(left), positive_part(right)) {
            (Some(left), Some(right)) => Some(Predicate::And(Box::new(left), Box::new(right))),
            (one, other) => one.or(other),
        },
        other => Some(other.clone()),
    }
}

/// Whether anything is bound to Ctrl+Shift+U, which `IBus` may take first.
pub fn binds_ibus_key(groups: &[ShortcutGroup]) -> bool {
    let ibus: Vec<Vec<SharedString>> =
        vec![["Ctrl", "Shift", "U"].map(SharedString::from).to_vec()];
    groups
        .iter()
        .flat_map(|group| &group.rows)
        .flat_map(|row| &row.keys)
        .any(|keys| *keys == ibus)
}

/// The groups' rows that match every word of `query` in their title, action name, context
/// or keys; empty groups are left out.
pub fn filter(groups: &[ShortcutGroup], query: &str) -> Vec<ShortcutGroup> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return groups.to_vec();
    }
    groups
        .iter()
        .filter_map(|group| {
            let rows: Vec<ShortcutRow> = group
                .rows
                .iter()
                .filter(|row| {
                    let keys = row
                        .keys
                        .iter()
                        .flat_map(|keys| keys.iter().map(|chord| chord.join("+")))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let haystack = format!("{} {} {} {keys}", row.title, row.action, group.context)
                        .to_lowercase();
                    words.iter().all(|word| haystack.contains(word.as_str()))
                })
                .cloned()
                .collect();
            (!rows.is_empty()).then(|| ShortcutGroup {
                context: group.context.clone(),
                rows,
            })
        })
        .collect()
}

/// Titles of bound actions that are not palette commands and whose name alone says too
/// little.
const NAMED: &[(&str, &str)] = &[("palette::Toggle", "Show commands")];

/// An action name in words: `menu::SelectNext` → "Select next". A one-word name takes its
/// namespace too: `rebase_editor::Cancel` → "Cancel rebase editor".
fn words(name: &str) -> String {
    let (namespace, base) = name.rsplit_once("::").unwrap_or(("", name));
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in base.chars().enumerate() {
        if c.is_uppercase() && index > 0 {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    let one_word = !base.chars().skip(1).any(char::is_uppercase);
    if one_word && !namespace.is_empty() {
        out.push(' ');
        out.push_str(&namespace.replace('_', " "));
    }
    out
}

/// The sheet dialog.
pub struct ShortcutSheet {
    search: Entity<TextInput>,
    groups: Vec<ShortcutGroup>,
    ibus: bool,
    _subscription: Subscription,
}

impl std::fmt::Debug for ShortcutSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShortcutSheet")
            .field("groups", &self.groups.len())
            .finish_non_exhaustive()
    }
}

impl ShortcutSheet {
    /// The sheet over the keymap as it is now, with focus in its search field.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let search = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder("Search shortcuts")
        });
        let subscription =
            cx.subscribe_in(&search, window, |_, _, event, window, cx| match event {
                TextInputEvent::Changed => cx.notify(),
                TextInputEvent::Cancelled => close_dialog(window, cx),
                TextInputEvent::Confirmed | TextInputEvent::Focused | TextInputEvent::Blurred => {}
            });
        let groups = sheet(cx);
        let ibus = binds_ibus_key(&groups);
        ShortcutSheet {
            search,
            groups,
            ibus,
            _subscription: subscription,
        }
    }

    /// The groups listed for the current search.
    pub fn shown(&self, cx: &App) -> Vec<ShortcutGroup> {
        filter(&self.groups, self.search.read(cx).text())
    }

    /// The search field.
    pub fn search_input(&self) -> &Entity<TextInput> {
        &self.search
    }

    /// Whether the `IBus` note shows.
    pub fn shows_ibus_note(&self) -> bool {
        self.ibus
    }
}

impl Focusable for ShortcutSheet {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for ShortcutSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let mut rows = Vec::new();
        for group in &shown {
            rows.push(ListHeader::new(group.context.clone()).into_any_element());
            for row in &group.rows {
                rows.push(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_3()
                        .h(cx.theme().list_row_height())
                        .px_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .type_style(typography.md())
                                .text_color(colors.text_primary)
                                .child(row.title.clone()),
                        )
                        .children(row.custom.then(|| {
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child("Custom")
                        }))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .w(metrics::SHORTCUT_KEYS_WIDTH)
                                .children(
                                    row.keys.iter().map(|keys| Keycaps::sequence(keys.clone())),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        let empty = shown.is_empty().then(|| {
            div()
                .p_3()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child("No shortcut matches")
        });
        let note = self.ibus.then(|| {
            div()
                .debug_selector(|| "shortcuts-ibus-note".into())
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(IBUS_NOTE)
        });
        Dialog::new("shortcuts", "Keyboard shortcuts")
            .width(DialogWidth::Lg)
            .on_cancel(close_dialog)
            .child(self.search.clone())
            .children(note)
            .child(
                div()
                    .id("shortcuts-list")
                    .debug_selector(|| "shortcuts-list".into())
                    // Its full height when the window has room; in a short window it shrinks
                    // so the sheet fits, and scrolls (the dialog caps its height).
                    .h(metrics::SHORTCUT_LIST_HEIGHT)
                    .flex_shrink(1.)
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .children(empty),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, keys: &[&[&str]]) -> ShortcutRow {
        ShortcutRow {
            title: title.to_owned().into(),
            action: format!("test::{}", title.replace(' ', "")).into(),
            keys: keys
                .iter()
                .map(|keys| {
                    vec![
                        keys.iter()
                            .map(|key| SharedString::from(key.to_string()))
                            .collect(),
                    ]
                })
                .collect(),
            custom: false,
        }
    }

    #[test]
    fn action_names_read_as_words() {
        assert_eq!(words("menu::SelectNext"), "Select next");
        assert_eq!(words("palette::Toggle"), "Toggle palette");
        assert_eq!(words("rebase_editor::Cancel"), "Cancel rebase editor");
        assert_eq!(words("Quit"), "Quit");
    }

    #[test]
    fn the_filter_matches_every_word_across_title_context_and_keys() {
        let groups = vec![
            ShortcutGroup {
                context: "Workspace".into(),
                rows: vec![
                    row("Show commands", &[&["Ctrl", "K"]]),
                    row("Push", &[&["Ctrl", "Shift", "↑"]]),
                ],
            },
            ShortcutGroup {
                context: "Palette".into(),
                rows: vec![row("Secondary actions", &[&["Tab"]])],
            },
        ];
        let titles = |groups: Vec<ShortcutGroup>| -> Vec<String> {
            groups
                .iter()
                .flat_map(|group| group.rows.iter().map(|row| row.title.to_string()))
                .collect()
        };
        assert_eq!(titles(filter(&groups, "ctrl+k")), ["Show commands"]);
        assert_eq!(
            titles(filter(&groups, "palette tab")),
            ["Secondary actions"]
        );
        assert_eq!(titles(filter(&groups, "  ")).len(), 3);
        assert_eq!(filter(&groups, "nothing like it"), []);
        assert!(!binds_ibus_key(&groups));
        let mut with_u = groups;
        if let Some(group) = with_u.first_mut() {
            group.rows.push(row("Update", &[&["Ctrl", "Shift", "U"]]));
        }
        assert!(binds_ibus_key(&with_u));
    }
}
