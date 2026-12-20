//! Emoji shortcodes (`:rocket:`) replaced by the emoji, as GitHub does in text outside code.
//!
//! The table is GitHub's own list (`GET /emojis`, read 2026-12-04): 1,913 names with a
//! Unicode emoji, one `name emoji` pair per line, sorted by name. GitHub's 23 custom image
//! emoji (`:octocat:`, `:shipit:`) have no Unicode form and stay as written, as do names
//! GitHub does not know. The table adds about 33 KB to the binary, against 0.84 MB for
//! comrak's `shortcodes` feature.

use std::borrow::Cow;
use std::sync::LazyLock;

/// `name emoji` lines sorted by name (byte order).
const TABLE: &str = include_str!("emoji.txt");

/// The table split once, for binary search.
static EMOJI: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    TABLE
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect()
});

/// The emoji GitHub shows for the shortcode `name` (without colons), if it has one.
pub(crate) fn lookup(name: &str) -> Option<&'static str> {
    let table = &*EMOJI;
    table
        .binary_search_by(|(entry, _)| (*entry).cmp(name))
        .ok()
        .and_then(|index| table.get(index))
        .map(|(_, emoji)| *emoji)
}

/// `text` with every known `:name:` replaced by its emoji. A name is ASCII letters, digits,
/// `_`, `+` and `-`; unknown names stay as written, and their closing colon may open the
/// next shortcode (`:x::rocket:`).
///
/// GitHub decides once per text (a run between tags or line breaks), by the first thing
/// shaped like a shortcode, known or not: when it starts the text or follows whitespace,
/// every known shortcode in the text becomes its emoji (`:tada: (:tada:)` is two emoji, and
/// `:tada:x` one); otherwise none does (`std::thread::spawn :tada:`, `x:tada:`,
/// `(:tada:) :rocket:` stay text).
pub(crate) fn replace_shortcodes(text: &str) -> Cow<'_, str> {
    let Some(first) = first_shortcode_shape(text) else {
        return Cow::Borrowed(text);
    };
    let at_word_start = text
        .get(..first)
        .and_then(|before| before.chars().next_back())
        .is_none_or(char::is_whitespace);
    if !at_word_start {
        return Cow::Borrowed(text);
    }
    let mut out = String::new();
    let mut emitted = 0;
    let mut cursor = 0;
    while let Some(offset) = text.get(cursor..).and_then(|rest| rest.find(':')) {
        let open = cursor + offset;
        let name_length = name_length(text.get(open + 1..).unwrap_or_default());
        let emoji = name_length
            .and_then(|length| text.get(open + 1..open + 1 + length))
            .and_then(lookup);
        match (emoji, name_length) {
            (Some(emoji), Some(length)) => {
                out.push_str(text.get(emitted..open).unwrap_or_default());
                out.push_str(emoji);
                emitted = open + length + 2;
                cursor = emitted;
            }
            _ => cursor = open + 1,
        }
    }
    if emitted == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(text.get(emitted..).unwrap_or_default());
    Cow::Owned(out)
}

/// The offset of the first `:name:` in `text`, whether or not GitHub knows the name.
fn first_shortcode_shape(text: &str) -> Option<usize> {
    let mut cursor = 0;
    while let Some(offset) = text.get(cursor..)?.find(':') {
        let open = cursor + offset;
        if name_length(text.get(open + 1..).unwrap_or_default()).is_some() {
            return Some(open);
        }
        cursor = open + 1;
    }
    None
}

/// The length of the name starting `rest` when a closing colon follows it.
fn name_length(rest: &str) -> Option<usize> {
    let length = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-')))
        .unwrap_or(rest.len());
    (length > 0 && rest.get(length..).is_some_and(|r| r.starts_with(':'))).then_some(length)
}
