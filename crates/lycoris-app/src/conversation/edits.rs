//! A comment's edit history: the "edited" marker on a card is a button whose popover
//! lists each version, newest first, with its editor, when, and what changed against the
//! version before it as a word diff (`lycoris_diff::intraline`): added words on the added-word
//! fill, removed ones on the removed-word fill and struck through.
//!
//! The history is read lazily: nothing until the marker is clicked, then one `CommentEdits`
//! query (the newest 20 edits). The answer is kept for the run under the host, the comment's
//! node id and its current body, so opening it again costs nothing, while a comment edited
//! since reads afresh. Windows redraw when an answer lands; a failure shows in the popover and
//! the next click tries again.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Global, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, StrikethroughStyle,
    Styled as _, StyledText, Task, div,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, CommentEdit, CommentEdits};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::{Avatar, AvatarSize, PopoverPadding, PopoverSurface, StyledExt as _};

use crate::AppState;
use crate::clock::Age;

/// Who wrote a version when GitHub no longer knows the account.
const GHOST: &str = "ghost";

/// A comment's edit history with each version's word diff already computed off the UI thread.
#[derive(Clone, Debug)]
pub(crate) struct PreparedEdits {
    /// GitHub's answer.
    pub(crate) edits: CommentEdits,
    /// Precomputed word-diff pieces for each entry in `edits.edits`, in the same order;
    /// `None` when that version's text was deleted.
    pub(crate) versions: Vec<Option<Vec<Piece>>>,
}

/// Computes the word diffs for every version in `edits`. Runs off the UI thread when an edit
/// history lands, so rendering the popover never runs [`lycoris_diff::intraline`].
pub(crate) fn prepare_edits(edits: CommentEdits) -> PreparedEdits {
    let versions = edits
        .edits
        .iter()
        .enumerate()
        .map(|(index, edit)| {
            let previous = edits.edits.get(index + 1);
            let created = previous.is_none() && edits.ends_with_creation();
            match (
                &edit.text,
                previous.and_then(|previous| previous.text.as_ref()),
            ) {
                (None, _) => None,
                (Some(text), Some(previous)) if !created => Some(word_diff(previous, text)),
                (Some(text), _) => Some(vec![Piece::Same(text.clone())]),
            }
        })
        .collect();
    PreparedEdits { edits, versions }
}

/// One comment's history as it stands.
#[derive(Clone, Debug)]
pub(crate) enum History {
    /// Not asked for in this run.
    Unread,
    /// The query is on its way.
    Reading,
    /// GitHub's answer, with word diffs precomputed off the UI thread.
    Read(Arc<PreparedEdits>),
    /// Why it couldn't be read; the next open tries again.
    Failed(SharedString),
}

/// Which comment, as which body: a comment edited since keys a new entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    host: String,
    id: String,
    body: u64,
}

impl Key {
    fn new(repo: &RemoteRepo, id: &str, body: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        body.hash(&mut hasher);
        Self {
            host: repo.host.clone(),
            id: id.to_owned(),
            body: hasher.finish(),
        }
    }
}

/// Every history read in this run, and the reads under way.
#[derive(Default)]
struct EditHistories {
    entries: HashMap<Key, History>,
    reads: HashMap<Key, Task<()>>,
}

impl Global for EditHistories {}

/// The history of comment `id` (a GraphQL node id) whose body is now `body`.
pub(crate) fn history(repo: &RemoteRepo, id: &str, body: &str, cx: &App) -> History {
    cx.try_global::<EditHistories>()
        .and_then(|histories| histories.entries.get(&Key::new(repo, id, body)))
        .cloned()
        .unwrap_or(History::Unread)
}

/// Reads the history of comment `id` unless it is read or being read. Signed out, it fails at
/// once with a sign-in hint.
pub(crate) fn load(repo: &RemoteRepo, id: &str, body: &str, cx: &mut App) {
    if matches!(
        history(repo, id, body, cx),
        History::Reading | History::Read(_)
    ) {
        return;
    }
    let key = Key::new(repo, id, body);
    let client = cx
        .try_global::<AppState>()
        .and_then(|state| state.session.read(cx).client_for_repo(repo));
    let Some(client) = client else {
        let failed = History::Failed(format!("Sign in to {} to see the edits.", repo.host).into());
        cx.default_global::<EditHistories>()
            .entries
            .insert(key, failed);
        return;
    };
    let node = id.to_owned();
    let fetch =
        cx.background_spawn(async move { client.comment_edits(&node).await.map(prepare_edits) });
    let landed = key.clone();
    let task = cx.spawn(async move |cx| {
        let answer = fetch.await;
        cx.update(|cx| {
            let histories = cx.default_global::<EditHistories>();
            histories.reads.remove(&landed);
            let history = match answer {
                Ok(edits) => History::Read(Arc::new(edits)),
                Err(error) => History::Failed(format!("Couldn't load the edits: {error}").into()),
            };
            histories.entries.insert(landed, history);
            cx.refresh_windows();
        });
    });
    let histories = cx.default_global::<EditHistories>();
    histories.entries.insert(key.clone(), History::Reading);
    histories.reads.insert(key, task);
}

/// A piece of a version as the word diff shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Text both versions have.
    Same(String),
    /// Text this version added.
    Added(String),
    /// Text this version removed.
    Removed(String),
}

/// `new` against `old`, word by word: every byte of `new` in order, with the removed parts of
/// `old` where they were. A rewrite (too little in common for `intraline` to pair) is the old
/// text removed and the new one added.
pub(crate) fn word_diff(old: &str, new: &str) -> Vec<Piece> {
    if old == new {
        return vec![Piece::Same(new.to_owned())];
    }
    let (removed, added) = lycoris_diff::intraline(old.as_bytes(), new.as_bytes());
    if removed.is_empty() && added.is_empty() {
        return [
            (!old.is_empty()).then(|| Piece::Removed(old.to_owned())),
            (!new.is_empty()).then(|| Piece::Added(new.to_owned())),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    let slice = |text: &str, range: Range<usize>| text.get(range).unwrap_or_default().to_owned();
    let mut pieces = Vec::new();
    let (mut at_old, mut at_new) = (0, 0);
    let (mut removed, mut added) = (removed.into_iter().peekable(), added.into_iter().peekable());
    loop {
        let next_old = removed.peek().map_or(old.len(), |range| range.start);
        let next_new = added.peek().map_or(new.len(), |range| range.start);
        // Common text up to whichever change comes first, taken from the new version so it
        // is always rendered faithfully.
        let common = next_old
            .saturating_sub(at_old)
            .min(next_new.saturating_sub(at_new));
        if common > 0 {
            pieces.push(Piece::Same(slice(new, at_new..at_new + common)));
            at_old += common;
            at_new += common;
            continue;
        }
        let mut moved = false;
        if at_old >= next_old
            && let Some(range) = removed.next()
        {
            pieces.push(Piece::Removed(slice(old, range.clone())));
            at_old = range.end;
            moved = true;
        }
        if at_new >= next_new
            && let Some(range) = added.next()
        {
            pieces.push(Piece::Added(slice(new, range.clone())));
            at_new = range.end;
            moved = true;
        }
        if !moved {
            // Both changes are used up: what is left of the new version is common.
            if at_new < new.len() {
                pieces.push(Piece::Same(slice(new, at_new..new.len())));
            }
            return pieces;
        }
    }
}

/// The popover: one block per version, newest first.
pub(crate) fn popover(id: &str, history: &History, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let note = |text: SharedString| {
        div()
            .type_style(typography.sm())
            .text_color(colors.text_tertiary)
            .child(text)
            .into_any_element()
    };
    let body: Vec<AnyElement> = match history {
        History::Unread | History::Reading => vec![note("Loading edits…".into())],
        History::Failed(error) => vec![note(error.clone())],
        History::Read(prepared) => {
            let edits = &prepared.edits;
            let mut blocks: Vec<AnyElement> = edits
                .edits
                .iter()
                .enumerate()
                .map(|(index, edit)| {
                    let created = index + 1 >= edits.edits.len() && edits.ends_with_creation();
                    let pieces = prepared.versions.get(index).and_then(Option::as_deref);
                    version(id, index, edit, pieces, created, &colors, cx)
                })
                .collect();
            let shown = u64::try_from(edits.edits.len()).unwrap_or(u64::MAX);
            if edits.total > shown {
                let more = edits.total - shown;
                let older = match more {
                    1 => "1 older edit on GitHub".to_owned(),
                    more => format!("{} older edits on GitHub", lycoris_ui::count(more, cx)),
                };
                blocks.push(note(older.into()));
            }
            if blocks.is_empty() {
                // Edited before GitHub kept histories, or every version is gone: say so
                // rather than open an empty popover.
                blocks.push(
                    div()
                        .debug_selector(|| "edit-history-empty".into())
                        .child(note("GitHub has no edit history for this.".into()))
                        .into_any_element(),
                );
            }
            blocks
        }
    };
    PopoverSurface::new()
        .padding(PopoverPadding::Form)
        .child(
            div()
                .id(SharedString::from(format!("edit-history-{id}")))
                .debug_selector(|| "edit-history".into())
                .w(metrics::DIALOG_WIDTH_SM)
                .max_h(metrics::PALETTE_MAX_LIST_HEIGHT)
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_4()
                .children(body),
        )
        .into_any_element()
}

/// One version: who and when, then its precomputed diff pieces.
fn version(
    id: &str,
    index: usize,
    edit: &CommentEdit,
    pieces: Option<&[Piece]>,
    created: bool,
    colors: &Colors,
    cx: &App,
) -> AnyElement {
    let typography = cx.theme().typography.clone();
    let what = if created { "created" } else { "edited" };
    let header = div()
        .flex()
        .items_center()
        .gap_2()
        .type_style(typography.sm())
        .text_color(colors.text_secondary)
        .child(avatar(edit.editor.as_ref()))
        .child(
            edit.editor
                .as_ref()
                .map_or_else(|| GHOST.to_owned(), |editor| editor.login.clone()),
        )
        .child(div().text_color(colors.text_tertiary).child(what))
        .child(div().text_color(colors.text_tertiary).child(Age::sentence(
            SharedString::from(format!("edit-{id}-{index}")),
            edit.at,
        )));
    let text: AnyElement = match pieces {
        None => div()
            .type_style(typography.sm())
            .text_color(colors.text_tertiary)
            .child("This version was deleted.")
            .into_any_element(),
        Some(pieces) => diff_text(pieces, colors),
    };
    div()
        .debug_selector(move || format!("edit-version-{index}"))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(header)
        .child(
            div()
                .type_style(typography.sm())
                .text_color(colors.text_primary)
                .whitespace_normal()
                .child(text),
        )
        .into_any_element()
}

/// The pieces as one run of text with the changes filled.
fn diff_text(pieces: &[Piece], colors: &Colors) -> AnyElement {
    let mut text = String::new();
    let mut highlights = Vec::new();
    for piece in pieces {
        let (part, style) = match piece {
            Piece::Same(part) => (part, None),
            Piece::Added(part) => (
                part,
                Some(HighlightStyle {
                    background_color: Some(colors.diff_add_word),
                    ..HighlightStyle::default()
                }),
            ),
            Piece::Removed(part) => (
                part,
                Some(HighlightStyle {
                    background_color: Some(colors.diff_del_word),
                    strikethrough: Some(StrikethroughStyle {
                        thickness: metrics::HAIRLINE,
                        color: None,
                    }),
                    ..HighlightStyle::default()
                }),
            ),
        };
        let start = text.len();
        text.push_str(part);
        if let Some(style) = style {
            highlights.push((start..text.len(), style));
        }
    }
    StyledText::new(text)
        .with_highlights(highlights)
        .into_any_element()
}

fn avatar(actor: Option<&Actor>) -> AnyElement {
    match actor {
        Some(actor) if !actor.avatar_url.is_empty() => Avatar::new(actor.login.clone())
            .image(SharedString::from(actor.avatar_url.clone()))
            .size(AvatarSize::Xs)
            .into_any_element(),
        Some(actor) => Avatar::new(actor.login.clone())
            .size(AvatarSize::Xs)
            .into_any_element(),
        None => Avatar::new(GHOST).size(AvatarSize::Xs).into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Piece, word_diff};

    fn shown(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Same(text) => text.clone(),
                Piece::Added(text) => format!("[+{text}]"),
                Piece::Removed(text) => format!("[-{text}]"),
            })
            .collect()
    }

    #[test]
    fn a_version_reads_as_its_text_with_the_changed_words_marked() {
        assert_eq!(
            shown(&word_diff(
                "The fetch stalls on start",
                "The fetch stalls after sleep"
            )),
            "The fetch stalls [-on start][+after sleep]"
        );
        assert_eq!(shown(&word_diff("Fix it", "Fix it now")), "Fix it[+ now]");
        assert_eq!(shown(&word_diff("same", "same")), "same");
        // Nothing in common: the old text goes, the new one comes.
        assert_eq!(shown(&word_diff("alpha", "omega")), "[-alpha][+omega]");
    }

    #[test]
    fn every_byte_of_the_new_version_is_shown_in_order() {
        let cases = [
            ("a b c d e", "a x c y e"),
            ("one\ntwo\nthree", "one\n2\nthree\nfour"),
            ("", "added from nothing"),
            ("removed to nothing", ""),
        ];
        for (old, new) in cases {
            let rebuilt: String = word_diff(old, new)
                .into_iter()
                .filter_map(|piece| match piece {
                    Piece::Same(text) | Piece::Added(text) => Some(text),
                    Piece::Removed(_) => None,
                })
                .collect();
            assert_eq!(rebuilt, new, "{old:?} → {new:?}");
        }
    }

    #[test]
    fn prepared_edits_match_word_diff_for_every_version_state() {
        use chrono::{TimeZone as _, Utc};
        use lycoris_github::{CommentEdit, CommentEdits};

        let at = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
        let edit = |text: Option<&str>| CommentEdit {
            editor: None,
            at,
            text: text.map(str::to_owned),
        };
        let edits = CommentEdits {
            total: 4,
            includes_created: true,
            edits: vec![
                edit(Some("latest version here")),
                edit(Some("middle version here")),
                edit(None),
                edit(Some("original version")),
            ],
        };
        let prepared = super::prepare_edits(edits);
        assert_eq!(prepared.versions.len(), 4);
        assert_eq!(
            prepared.versions[0].as_deref(),
            Some(word_diff("middle version here", "latest version here").as_slice())
        );
        // Previous edit was deleted (None), so this edit renders as plain Same text.
        assert_eq!(
            prepared.versions[1].as_deref(),
            Some([Piece::Same("middle version here".to_owned())].as_slice())
        );
        // Deleted version has None pieces.
        assert_eq!(prepared.versions[2], None);
        // Creation version renders as plain Same text.
        assert_eq!(
            prepared.versions[3].as_deref(),
            Some([Piece::Same("original version".to_owned())].as_slice())
        );
    }
}
