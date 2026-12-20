//! [`CodePicker`]: the Code screen's two one-field dialogs.
//!
//! - **Go to file** (`T`): narrows the shown commit's files as the user types. The files
//!   are listed once per commit in the background (`Repository::tree_files`) and shared by
//!   every opening of the dialog for that commit.
//! - **Switch revision**: `HEAD`, the branches and the tags, narrowed the same way. Text
//!   that names none of them is offered as it stands on a last row, so a commit id or any
//!   expression git resolves (`main~3`) can be typed.
//!
//! Every keystroke ranks the choices off the UI thread with the palette's fuzzy matcher,
//! latest query wins, and the dialog shows the [`SHOWN`] best. Up and Down move the
//! highlight, Enter picks, Esc closes. An Enter that comes before the latest text is ranked
//! waits for that ranking and picks from it; typing again drops the wait.

use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use futures::future::Shared;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Dialog, DialogWidth, StyledExt as _, Surface, TextInput, TextInputEvent};

use super::actions::{SelectNext, SelectPrevious};
use crate::fuzzy::{Pattern, Prepared};
use crate::shell::{close_dialog, dialog_handler};

/// The picker's key context.
const CONTEXT: &str = "CodePicker";

/// How many choices the dialog lists: the best matches.
pub const SHOWN: usize = 12;

/// What the dialog picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKind {
    /// A file of the shown commit.
    File,
    /// A revision to browse.
    Revision,
}

impl PickKind {
    fn title(self) -> &'static str {
        match self {
            PickKind::File => "Go to file",
            PickKind::Revision => "Switch revision",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            PickKind::File => "Type a file name",
            PickKind::Revision => "Branch, tag or commit",
        }
    }

    fn reading(self) -> &'static str {
        match self {
            PickKind::File => "Reading the files…",
            PickKind::Revision => "Reading the branches…",
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            PickKind::File => "No file matches",
            PickKind::Revision => "No branch or tag matches",
        }
    }
}

/// What was picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    /// One of the listed choices.
    Listed(BString),
    /// The typed text itself (a revision that is no listed branch or tag).
    Typed(String),
}

/// The choices of a picker, and the same prepared for matching.
#[derive(Debug)]
pub(crate) struct Choices {
    names: Vec<BString>,
    /// Each name as text (lossy), in `names`' order.
    texts: Vec<String>,
    prepared: Prepared,
}

impl Choices {
    /// The choices, in the order an empty query lists them.
    pub(crate) fn new(names: Vec<BString>) -> Self {
        let texts: Vec<String> = names
            .iter()
            .map(|name| name.to_str_lossy().into_owned())
            .collect();
        let prepared = Prepared::new(texts.iter().map(String::as_str));
        Choices {
            names,
            texts,
            prepared,
        }
    }

    /// How many choices there are.
    pub(crate) fn len(&self) -> usize {
        self.names.len()
    }
}

/// The choices of a picker once they are read, or why they could not be. Shared: every
/// dialog opened for the same commit waits for the same read.
pub(crate) type Listing = Shared<Task<Result<Arc<Choices>, SharedString>>>;

/// What runs when a choice is picked; the dialog closes first.
type OnPick = Box<dyn Fn(Picked, &mut Window, &mut App)>;

/// The dialog (module docs).
pub struct CodePicker {
    kind: PickKind,
    field: Entity<TextInput>,
    choices: Option<Arc<Choices>>,
    /// Indices into the choices, best match first.
    matches: Vec<usize>,
    /// The typed text, offered as a last row (revisions only, when it is no listed name).
    typed: Option<String>,
    highlighted: usize,
    /// Why there is nothing to pick from, when reading the choices failed.
    failed: Option<SharedString>,
    read: Option<Task<()>>,
    rank: Option<Task<()>>,
    /// Enter came while the choices were being read or the latest text ranked: the pick
    /// waits for that ranking instead of taking a row of the text before it.
    confirm_waiting: bool,
    on_pick: OnPick,
    _events: Subscription,
}

impl std::fmt::Debug for CodePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodePicker")
            .field("kind", &self.kind)
            .field("matches", &self.matches.len())
            .field("typed", &self.typed)
            .finish_non_exhaustive()
    }
}

impl CodePicker {
    /// A picker over `listing`; `on_pick` gets what is picked.
    pub(crate) fn new(
        kind: PickKind,
        listing: Listing,
        on_pick: impl Fn(Picked, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder(kind.placeholder())
                .search()
        });
        field.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe_in(&field, window, |this: &mut Self, _, event, window, cx| {
            if *event == TextInputEvent::Changed {
                // Typing after Enter means the text it waited on is no longer wanted.
                this.confirm_waiting = false;
                this.rank(window, cx);
            }
        });
        let read = cx.spawn_in(window, async move |this, cx| {
            let choices = listing.await;
            this.update_in(cx, |this, window, cx| {
                this.read = None;
                match choices {
                    Ok(choices) => {
                        this.choices = Some(choices);
                        this.rank(window, cx);
                    }
                    Err(reason) => {
                        this.failed = Some(reason);
                        this.confirm_waiting = false;
                    }
                }
                cx.notify();
            })
            .ok();
        });
        CodePicker {
            kind,
            field,
            choices: None,
            matches: Vec::new(),
            typed: None,
            highlighted: 0,
            failed: None,
            read: Some(read),
            rank: None,
            confirm_waiting: false,
            on_pick: Box::new(on_pick),
            _events: events,
        }
    }

    /// What the dialog picks.
    pub fn kind(&self) -> PickKind {
        self.kind
    }

    /// The field the name is typed in.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// The listed choices, best match first (without the typed-text row).
    pub fn listed(&self) -> Vec<BString> {
        let Some(choices) = &self.choices else {
            return Vec::new();
        };
        self.matches
            .iter()
            .filter_map(|&index| choices.names.get(index).cloned())
            .collect()
    }

    /// The typed text the last row offers as a revision, when it does.
    pub fn typed(&self) -> Option<&str> {
        self.typed.as_deref()
    }

    /// The highlighted row.
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// How many rows there are: the matches and the typed-text row.
    fn row_count(&self) -> usize {
        self.matches.len() + usize::from(self.typed.is_some())
    }

    /// Ranks the choices against the field's text in the background; the latest query wins.
    /// An Enter that waited for this ranking picks once it is in.
    fn rank(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(choices) = self.choices.clone() else {
            return;
        };
        let query = self.field.read(cx).text().trim().to_owned();
        let kind = self.kind;
        let ranking = cx.background_spawn(async move {
            let matches = best_matches(&choices, &query);
            let exact = choices.texts.contains(&query);
            let typed =
                (kind == PickKind::Revision && !query.is_empty() && !exact).then_some(query);
            (matches, typed)
        });
        self.rank = Some(cx.spawn_in(window, async move |this, cx| {
            let (matches, typed) = ranking.await;
            this.update_in(cx, |this, window, cx| {
                this.matches = matches;
                this.typed = typed;
                this.highlighted = 0;
                this.rank = None;
                if std::mem::take(&mut this.confirm_waiting) {
                    this.confirm(window, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        self.highlighted = if forward {
            (self.highlighted + 1) % count
        } else {
            (self.highlighted + count - 1) % count
        };
        cx.notify();
    }

    /// What the highlighted row stands for.
    fn picked(&self) -> Option<Picked> {
        match self.matches.get(self.highlighted) {
            Some(&index) => {
                let name = self.choices.as_ref()?.names.get(index)?.clone();
                Some(Picked::Listed(name))
            }
            None => self.typed.clone().map(Picked::Typed),
        }
    }

    /// Enter: picks the highlighted row. Typed text whose matches are still being ranked (or
    /// a list still being read) has no rows of its own yet; the pick waits for them, so a
    /// name typed or pasted and confirmed at once opens what it names, not the row the text
    /// before it had first.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.rank.is_some() || self.read.is_some() {
            self.confirm_waiting = true;
            return;
        }
        self.pick_highlighted(window, cx);
    }

    /// Picks the highlighted row: the dialog closes, then the pick is carried out.
    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(picked) = self.picked() else {
            return;
        };
        close_dialog(window, cx);
        (self.on_pick)(picked, window, cx);
    }

    /// A click on a drawn row picks that row.
    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.highlighted = row;
        self.confirm_waiting = false;
        self.pick_highlighted(window, cx);
    }
}

/// The [`SHOWN`] choices matching `query` best; ties keep the choices' own order.
fn best_matches(choices: &Choices, query: &str) -> Vec<usize> {
    let pattern = Pattern::new(query);
    if pattern.is_empty() {
        return (0..choices.len().min(SHOWN)).collect();
    }
    let mut scored: Vec<(u32, usize)> = choices
        .texts
        .iter()
        .enumerate()
        .filter_map(|(index, text)| {
            pattern
                .score_prepared(choices.prepared.get(index), text)
                .map(|score| (score, index))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.truncate(SHOWN);
    scored.into_iter().map(|(_, index)| index).collect()
}

impl Focusable for CodePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for CodePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let note: Option<SharedString> = match (&self.failed, &self.choices) {
            (Some(failed), _) => Some(failed.clone()),
            (None, None) => Some(self.kind.reading().into()),
            (None, Some(_)) if self.row_count() == 0 => Some(self.kind.nothing().into()),
            (None, Some(_)) => None,
        };
        let listed = self.matches.iter().filter_map(|&index| {
            let text = self.choices.as_ref()?.texts.get(index)?.clone();
            Some(SharedString::from(text))
        });
        let typed = self
            .typed
            .as_ref()
            .map(|typed| SharedString::from(format!("Browse “{typed}”")));
        let rows = listed.chain(typed).enumerate().map(|(row, text)| {
            let highlighted = row == self.highlighted;
            div()
                .id(("code-picker-row", row))
                .debug_selector(move || format!("code-picker-row-{row}"))
                .flex()
                .items_center()
                .h(theme.list_row_height())
                .px(theme.row_padding())
                .rounded(metrics::RADIUS_SM)
                .truncate()
                .type_style(typography.md())
                .text_color(colors.text_primary)
                .when(highlighted, |row| row.bg(colors.accent_subtle_raised))
                .when(!highlighted, |row| {
                    row.hover(|row| row.bg(colors.hover_raised))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.pick(row, window, cx)))
                .child(text)
        });
        let list = div()
            .flex()
            .flex_col()
            .children(rows)
            .children(note.map(|note| {
                div()
                    .debug_selector(|| "code-picker-note".into())
                    .py_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(note)
            }));
        Dialog::new("code-picker", self.kind.title())
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(close_dialog)
            .child(
                div()
                    .key_context(CONTEXT)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(list),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(names: &[&str]) -> Choices {
        Choices::new(names.iter().map(|&name| BString::from(name)).collect())
    }

    #[test]
    fn an_empty_query_lists_the_first_choices_in_order() {
        let names: Vec<String> = (0..40).map(|n| format!("src/file{n:02}.rs")).collect();
        let choices = choices(&names.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(best_matches(&choices, ""), (0..SHOWN).collect::<Vec<_>>());
    }

    #[test]
    fn the_best_match_comes_first_and_non_matches_are_left_out() {
        let choices = choices(&[
            "docs/readme.md",
            "src/tree.rs",
            "src/street/reel.rs",
            "Cargo.toml",
        ]);
        let matches = best_matches(&choices, "tree");
        assert_eq!(
            matches.first(),
            Some(&1),
            "the word start outranks the scattered match"
        );
        assert!(!matches.contains(&3));
    }

    /// Paths in the shape of a large monorepo's (apps, packages, deep source folders):
    /// typing parts of a deep path finds it, and a file name finds its file before the
    /// folders that merely contain the letters.
    #[test]
    fn a_deep_path_is_found_by_its_parts_among_a_monorepos_files() {
        let mut names = Vec::new();
        for app in ["web", "server", "desktop", "marketing"] {
            for area in ["components", "hooks", "routes", "lib", "state"] {
                for n in 0..40 {
                    names.push(format!("apps/{app}/src/{area}/item{n:02}.tsx"));
                }
            }
        }
        names.push("apps/web/src/components/ChatView.tsx".to_owned());
        names.push("apps/web/src/session-logic.ts".to_owned());
        names.push("packages/contracts/src/orchestration.ts".to_owned());
        names.sort();
        let choices = choices(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let first = |query: &str| {
            best_matches(&choices, query)
                .first()
                .map(|&index| names[index].as_str())
        };
        assert_eq!(
            first("apps/web/src/session"),
            Some("apps/web/src/session-logic.ts")
        );
        assert_eq!(
            first("ChatView"),
            Some("apps/web/src/components/ChatView.tsx")
        );
        assert_eq!(
            first("webchatview"),
            Some("apps/web/src/components/ChatView.tsx")
        );
        assert_eq!(
            first("orchestration"),
            Some("packages/contracts/src/orchestration.ts")
        );
        assert!(best_matches(&choices, "item").len() <= SHOWN);
        assert_eq!(
            best_matches(&choices, "nosuchfilename"),
            Vec::<usize>::new()
        );
    }
}
