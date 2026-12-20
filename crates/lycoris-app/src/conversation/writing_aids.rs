//! The Markdown writing aids of the comment composer: what Ctrl+B, Ctrl+I, Ctrl+K,
//! Ctrl+E, Enter and Tab do to the text.
//!
//! Every function is pure: the text and the selected byte range go in, one [`Aid`] comes
//! out, and the composer applies it with `TextArea::replace_range` as one undo step.
//!
//! ```text
//! key      selection        result (| caret, [..] selected)
//! Ctrl+B   word             **[word]**          again: back to [word]
//! Ctrl+I   word             _[word]_
//! Ctrl+K   word             [word]([url])
//! Ctrl+K   https://a.b      [|](https://a.b)
//! Ctrl+E   word             `[word]`
//! Ctrl+E   two lines        a fenced block around them
//! Enter    "- item|"        a new "- " item; "1. " counts on; "- [x] " becomes "- [ ] "
//! Enter    "- |"            the empty item goes: the list ends
//! Tab      "- item"         "  - item"          Shift+Tab: back
//! ```
//!
//! Speed: an aid reads the selection and the line the caret is on, never the rest of the
//! text, so a key costs the same in a long comment as in a short one. The list aids return
//! `None` when the caret is not in a list item; the key then does what it did before.

use std::ops::Range;

/// One edit: replace `range` of the text with `text`, then select `selection` (byte offsets
/// of the text after the edit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Aid {
    /// The bytes that are replaced.
    pub range: Range<usize>,
    /// What replaces them.
    pub text: String,
    /// The selection afterwards; empty for a caret.
    pub selection: Range<usize>,
}

/// The marker of bold text.
pub(super) const BOLD: &str = "**";
/// The marker of italic text. An underscore, so it is never mistaken for half a bold marker.
pub(super) const ITALIC: &str = "_";
/// The marker of inline code.
const CODE: &str = "`";
/// What stands where the address of a new link goes, selected so typing replaces it.
const URL_PLACEHOLDER: &str = "url";

/// Wraps the selection in `marker` and keeps it selected, or takes the markers away when
/// they are already there (just outside the selection or at its two ends). Spaces at the
/// ends of the selection stay outside the markers, where Markdown needs them. With nothing
/// selected the two markers are inserted with the caret between them.
pub(super) fn wrap(text: &str, selection: &Range<usize>, marker: &str) -> Aid {
    let selection = trimmed(text, selection);
    let selected = text.get(selection.clone()).unwrap_or_default();
    let width = marker.len();
    let before = text.get(..selection.start).unwrap_or_default();
    let after = text.get(selection.end..).unwrap_or_default();
    if before.ends_with(marker) && after.starts_with(marker) {
        let start = selection.start - width;
        return Aid {
            range: start..selection.end + width,
            text: selected.to_owned(),
            selection: start..start + selected.len(),
        };
    }
    let inner = selected
        .strip_prefix(marker)
        .and_then(|rest| rest.strip_suffix(marker));
    if let Some(inner) = inner {
        return Aid {
            range: selection.clone(),
            text: inner.to_owned(),
            selection: selection.start..selection.start + inner.len(),
        };
    }
    Aid {
        range: selection.clone(),
        text: format!("{marker}{selected}{marker}"),
        selection: selection.start + width..selection.end + width,
    }
}

/// Ctrl+K: turns the selection into the text of a link, `[text](url)` with `url` selected
/// for the address to be typed or pasted over. A selected web address becomes the address
/// instead, with the caret where the text goes; so does nothing selected.
pub(super) fn link(text: &str, selection: &Range<usize>) -> Aid {
    let selection = trimmed(text, selection);
    let selected = text.get(selection.clone()).unwrap_or_default();
    if selected.is_empty() || is_web_address(selected) {
        let address = if selected.is_empty() {
            URL_PLACEHOLDER
        } else {
            selected
        };
        let caret = selection.start + 1;
        return Aid {
            range: selection,
            text: format!("[]({address})"),
            selection: caret..caret,
        };
    }
    let address = selection.start + 1 + selected.len() + 2;
    Aid {
        range: selection,
        text: format!("[{selected}]({URL_PLACEHOLDER})"),
        selection: address..address + URL_PLACEHOLDER.len(),
    }
}

/// Ctrl+E: inline code for a selection inside one line (see [`wrap`]), a fenced block on
/// lines of its own for one that spans lines. A fenced selection loses its fences again.
pub(super) fn code(text: &str, selection: &Range<usize>) -> Aid {
    let selected = text.get(selection.clone()).unwrap_or_default();
    if !selected.contains('\n') {
        return wrap(text, selection, CODE);
    }
    // A longer fence when the selection has one of its own inside.
    let fence = if selected.contains("```") {
        "````"
    } else {
        "```"
    };
    let before = text.get(..selection.start).unwrap_or_default();
    let after = text.get(selection.end..).unwrap_or_default();
    let opening = format!("{fence}\n");
    let closing = format!("\n{fence}");
    if before.ends_with(&opening) && after.starts_with(&closing) {
        let start = selection.start - opening.len();
        return Aid {
            range: start..selection.end + closing.len(),
            text: selected.to_owned(),
            selection: start..start + selected.len(),
        };
    }
    let body = selected.strip_suffix('\n').unwrap_or(selected);
    let lead = if before.is_empty() || before.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let trail = if after.is_empty() || after.starts_with('\n') {
        ""
    } else {
        "\n"
    };
    let start = selection.start + lead.len() + opening.len();
    Aid {
        range: selection.clone(),
        text: format!("{lead}{opening}{body}{closing}{trail}"),
        selection: start..start + body.len(),
    }
}

/// Enter in a list item: starts the next item (same indentation and bullet, the next
/// number, an unticked box), or ends the list when the item is empty by taking its marker
/// away. `None` outside a list item, with the caret inside the marker, or when the
/// selection spans lines: Enter is then a plain line break.
pub(super) fn continue_list(text: &str, selection: &Range<usize>) -> Option<Aid> {
    if text.get(selection.clone())?.contains('\n') {
        return None;
    }
    let line = line_at(text, selection);
    let item = ListItem::parse(text.get(line.clone())?)?;
    if selection.start < line.start + item.content {
        return None;
    }
    if text
        .get(line.start + item.content..line.end)?
        .trim()
        .is_empty()
    {
        return Some(Aid {
            range: line.clone(),
            text: String::new(),
            selection: line.start..line.start,
        });
    }
    let insertion = format!("\n{}{}", item.indent, item.marker.next()?);
    let caret = selection.start + insertion.len();
    Some(Aid {
        range: selection.clone(),
        text: insertion,
        selection: caret..caret,
    })
}

/// Tab (`outdent` false) and Shift+Tab (true) in a list item: moves it one level in or out
/// by the width of its marker, which is what nests it under the item above. A selection
/// over several lines moves them all. `None` when the first line is not a list item; an
/// item with no indentation left to take away gets an edit that changes nothing.
pub(super) fn indent(text: &str, selection: &Range<usize>, outdent: bool) -> Option<Aid> {
    let lines = line_at(text, selection);
    let block = text.get(lines.clone())?;
    let item = ListItem::parse(block.lines().next().unwrap_or_default())?;
    let unit = item.marker.width();
    let mut moved = String::with_capacity(block.len() + unit);
    // How far the first line moved, and all of them together (negative when outdenting).
    let (mut first, mut total) = (0_isize, 0_isize);
    for (index, line) in block.split('\n').enumerate() {
        if index > 0 {
            moved.push('\n');
        }
        let delta = if outdent {
            let removed = removable_indent(line, unit);
            moved.push_str(line.get(removed..).unwrap_or_default());
            -isize::try_from(removed).ok()?
        } else if line.is_empty() {
            0
        } else {
            moved.extend(std::iter::repeat_n(' ', unit));
            moved.push_str(line);
            isize::try_from(unit).ok()?
        };
        if index == 0 {
            first = delta;
        }
        total += delta;
    }
    if total == 0 {
        // A list item that is already at the margin: the key is taken and changes nothing
        // (an empty edit is no undo step).
        return Some(Aid {
            range: selection.start..selection.start,
            text: String::new(),
            selection: selection.clone(),
        });
    }
    let start = selection
        .start
        .saturating_add_signed(first)
        .max(lines.start);
    let end = selection.end.saturating_add_signed(total).max(start);
    Some(Aid {
        range: lines,
        text: moved,
        selection: start..end,
    })
}

/// The start of a list item: its indentation, its marker and where its text begins.
#[derive(Debug, PartialEq, Eq)]
struct ListItem<'a> {
    indent: &'a str,
    marker: Marker,
    /// The byte offset in the line where the item's own text starts.
    content: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Marker {
    /// `- `, `* ` or `+ `.
    Bullet(char),
    /// A bullet with a box: `- [ ] ` or `- [x] `.
    Task(char),
    /// `1. ` or `1) `.
    Ordered { number: u64, delimiter: char },
}

impl Marker {
    /// The marker of the item after this one. `None` when the number cannot count on.
    fn next(&self) -> Option<String> {
        Some(match self {
            Self::Bullet(bullet) => format!("{bullet} "),
            Self::Task(bullet) => format!("{bullet} [ ] "),
            Self::Ordered { number, delimiter } => {
                format!("{}{delimiter} ", number.checked_add(1)?)
            }
        })
    }

    /// How many columns nest an item under one with this marker.
    fn width(&self) -> usize {
        match self {
            Self::Bullet(_) | Self::Task(_) => 2,
            Self::Ordered { number, .. } => number.to_string().len() + 2,
        }
    }
}

impl<'a> ListItem<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let rest = line.trim_start_matches([' ', '\t']);
        let indent = line.get(..line.len() - rest.len())?;
        let mut chars = rest.chars();
        let first = chars.next()?;
        if matches!(first, '-' | '*' | '+') {
            let text = chars.as_str().strip_prefix(' ')?;
            let boxed = ["[ ] ", "[x] ", "[X] "]
                .iter()
                .any(|checkbox| text.starts_with(checkbox));
            let (marker, width) = if boxed {
                (Marker::Task(first), 6)
            } else {
                (Marker::Bullet(first), 2)
            };
            return Some(Self {
                indent,
                marker,
                content: indent.len() + width,
            });
        }
        // Markdown allows at most nine digits.
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        let number = rest.get(..digits)?.parse().ok()?;
        let mut after = rest.get(digits..)?.chars();
        let delimiter = after.next().filter(|c| matches!(c, '.' | ')'))?;
        after.as_str().strip_prefix(' ')?;
        Some(Self {
            indent,
            marker: Marker::Ordered { number, delimiter },
            content: indent.len() + digits + 2,
        })
    }
}

/// The lines the selection touches, without the last line break. Looks no further than the
/// line breaks around the selection.
fn line_at(text: &str, selection: &Range<usize>) -> Range<usize> {
    let start = text
        .get(..selection.start)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |at| at + 1);
    let end = text
        .get(selection.end..)
        .and_then(|after| after.find('\n'))
        .map_or(text.len(), |at| selection.end + at);
    start..end
}

/// How many bytes of indentation Shift+Tab takes from `line`: one tab, or up to `unit`
/// spaces.
fn removable_indent(line: &str, unit: usize) -> usize {
    if line.starts_with('\t') {
        return 1;
    }
    line.bytes().take(unit).take_while(|&b| b == b' ').count()
}

/// The selection without the spaces at its ends; unchanged when it is only spaces, spans
/// lines or is empty.
fn trimmed(text: &str, selection: &Range<usize>) -> Range<usize> {
    let selected = text.get(selection.clone()).unwrap_or_default();
    let core = selected.trim_matches(' ');
    if core.is_empty() || selected.contains('\n') {
        return selection.clone();
    }
    let start = selection.start + (selected.len() - selected.trim_start_matches(' ').len());
    start..start + core.len()
}

fn is_web_address(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && !text.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applies `aid` and returns the text with the selection drawn in: `[..]`, or `|` for a
    /// caret.
    fn applied(text: &str, aid: &Aid) -> String {
        let mut out = text.to_owned();
        out.replace_range(aid.range.clone(), &aid.text);
        if aid.selection.is_empty() {
            out.insert(aid.selection.start, '|');
        } else {
            out.insert(aid.selection.end, ']');
            out.insert(aid.selection.start, '[');
        }
        out
    }

    /// Reads a text with the selection drawn in, the reverse of [`applied`].
    fn drawn(marked: &str) -> (String, Range<usize>) {
        if let Some(caret) = marked.find('|') {
            return (marked.replacen('|', "", 1), caret..caret);
        }
        let start = marked.find('<').unwrap();
        let end = marked.find('>').unwrap() - 1;
        (marked.replacen('<', "", 1).replacen('>', "", 1), start..end)
    }

    fn wrapped(marked: &str, marker: &str) -> String {
        let (text, selection) = drawn(marked);
        applied(&text, &wrap(&text, &selection, marker))
    }

    fn linked(marked: &str) -> String {
        let (text, selection) = drawn(marked);
        applied(&text, &link(&text, &selection))
    }

    fn coded(marked: &str) -> String {
        let (text, selection) = drawn(marked);
        applied(&text, &code(&text, &selection))
    }

    fn entered(marked: &str) -> Option<String> {
        let (text, selection) = drawn(marked);
        continue_list(&text, &selection).map(|aid| applied(&text, &aid))
    }

    fn tabbed(marked: &str, outdent: bool) -> Option<String> {
        let (text, selection) = drawn(marked);
        indent(&text, &selection, outdent).map(|aid| applied(&text, &aid))
    }

    #[test]
    fn bold_and_italic_wrap_the_selection_and_take_their_markers_away_again() {
        assert_eq!(wrapped("a <word> b", BOLD), "a **[word]** b");
        assert_eq!(wrapped("a **<word>** b", BOLD), "a [word] b");
        assert_eq!(wrapped("a <**word**> b", BOLD), "a [word] b");
        assert_eq!(wrapped("a <word> b", ITALIC), "a _[word]_ b");
        assert_eq!(wrapped("a _<word>_ b", ITALIC), "a [word] b");
        // Nothing selected: the caret goes between the markers, and a second press undoes it.
        assert_eq!(wrapped("a |", BOLD), "a **|**");
        assert_eq!(wrapped("a **|**", BOLD), "a |");
        // Spaces picked up by a double click stay outside, or Markdown would not see bold.
        assert_eq!(wrapped("a< word >b", BOLD), "a **[word]** b");
        // Characters wider than a byte.
        assert_eq!(wrapped("<naïve 日本>", ITALIC), "_[naïve 日本]_");
    }

    #[test]
    fn a_link_selects_the_address_to_type_and_a_selected_address_becomes_the_address() {
        assert_eq!(linked("see <the docs> now"), "see [the docs]([url]) now");
        assert_eq!(
            linked("see <https://example.com/a> now"),
            "see [|](https://example.com/a) now"
        );
        assert_eq!(linked("see |"), "see [|](url)");
        assert_eq!(linked("<日本>"), "[日本]([url])");
    }

    #[test]
    fn code_is_inline_within_a_line_and_a_fenced_block_across_lines() {
        assert_eq!(coded("run <cargo doc> now"), "run `[cargo doc]` now");
        assert_eq!(coded("run `<cargo doc>` now"), "run [cargo doc] now");
        // Whole lines: the fences take lines of their own.
        assert_eq!(coded("<a\nb>"), "```\n[a\nb]\n```");
        assert_eq!(
            coded("before\n<a\nb>\nafter"),
            "before\n```\n[a\nb]\n```\nafter"
        );
        // Parts of lines are moved onto lines of their own.
        assert_eq!(coded("x <a\nb> y"), "x \n```\n[a\nb]\n```\n y");
        // A second press takes the fences away.
        assert_eq!(coded("```\n<a\nb>\n```"), "[a\nb]");
        // A fence inside gets a longer one around it.
        assert_eq!(coded("<```\nb>"), "````\n[```\nb]\n````");
    }

    #[test]
    fn enter_continues_bullets_numbers_and_task_boxes() {
        assert_eq!(entered("- one|").as_deref(), Some("- one\n- |"));
        assert_eq!(entered("* one|").as_deref(), Some("* one\n* |"));
        assert_eq!(entered("  + one|").as_deref(), Some("  + one\n  + |"));
        assert_eq!(entered("1. one|").as_deref(), Some("1. one\n2. |"));
        assert_eq!(entered("9) one|").as_deref(), Some("9) one\n10) |"));
        assert_eq!(entered("- [ ] one|").as_deref(), Some("- [ ] one\n- [ ] |"));
        // A ticked item is followed by an unticked one.
        assert_eq!(entered("- [x] one|").as_deref(), Some("- [x] one\n- [ ] |"));
        // In the middle of an item the rest moves to the new one.
        assert_eq!(entered("- on|e").as_deref(), Some("- on\n- |e"));
        // Only the caret's line counts.
        assert_eq!(
            entered("intro\n- a\n- b|\noutro").as_deref(),
            Some("intro\n- a\n- b\n- |\noutro")
        );
        // A selection inside the item is replaced by the break.
        assert_eq!(entered("- a<bc>d").as_deref(), Some("- a\n- |d"));
    }

    #[test]
    fn enter_on_an_empty_item_ends_the_list() {
        assert_eq!(entered("- one\n- |").as_deref(), Some("- one\n|"));
        assert_eq!(entered("1. one\n2. |").as_deref(), Some("1. one\n|"));
        assert_eq!(entered("- [ ] |").as_deref(), Some("|"));
        assert_eq!(entered("  - |\nnext").as_deref(), Some("|\nnext"));
    }

    #[test]
    fn enter_is_a_plain_line_break_outside_a_list_item() {
        assert_eq!(entered("plain|"), None);
        assert_eq!(entered("-not a list|"), None);
        assert_eq!(entered("1.5 is a number|"), None);
        assert_eq!(entered("1234567890. too long|"), None);
        // The caret is inside the marker, not in the item's text.
        assert_eq!(entered("|- one"), None);
        assert_eq!(entered("-| one"), None);
        // A selection over two lines.
        assert_eq!(entered("- a<b\n- c>d"), None);
        // Nine digits, the most Markdown allows, still count on.
        assert_eq!(
            entered("999999999. one|").as_deref(),
            Some("999999999. one\n1000000000. |")
        );
    }

    #[test]
    fn tab_nests_a_list_item_by_its_marker_and_shift_tab_brings_it_back() {
        assert_eq!(tabbed("- one|", false).as_deref(), Some("  - one|"));
        assert_eq!(tabbed("  - one|", true).as_deref(), Some("- one|"));
        assert_eq!(tabbed("10. one|", false).as_deref(), Some("    10. one|"));
        assert_eq!(tabbed("- [ ] one|", false).as_deref(), Some("  - [ ] one|"));
        assert_eq!(tabbed("\t- one|", true).as_deref(), Some("- one|"));
        assert_eq!(tabbed(" - one|", true).as_deref(), Some("- one|"));
        // Every selected line moves; the selection keeps covering the same text.
        assert_eq!(
            tabbed("- a\n- <b\n- c>\n- d", false).as_deref(),
            Some("- a\n  - [b\n  - c]\n- d")
        );
        assert_eq!(
            tabbed("- a\n  - <b\n  - c>\n- d", true).as_deref(),
            Some("- a\n- [b\n- c]\n- d")
        );
        // Nothing to take away: the key is taken, the text stays.
        assert_eq!(tabbed("- one|", true).as_deref(), Some("- one|"));
        assert_eq!(tabbed("- <one>", true).as_deref(), Some("- [one]"));
        // Not a list item: the key is left alone.
        assert_eq!(tabbed("plain|", false), None);
        assert_eq!(tabbed("plain|", true), None);
    }

    #[test]
    fn an_aid_reads_and_replaces_only_the_line_of_the_caret() {
        // Speed guard: the same key in a one-line and in a 20 000-line comment gives the
        // same small edit, moved to the caret's line.
        let line = "- item";
        let long = format!(
            "{}{line}\n{}",
            "filler line\n".repeat(10_000),
            "more\n".repeat(10_000)
        );
        let at = "filler line\n".len() * 10_000;
        let caret = at + line.len();

        let short = continue_list(line, &(line.len()..line.len())).unwrap();
        let aid = continue_list(&long, &(caret..caret)).unwrap();
        assert_eq!(aid.text, short.text);
        assert_eq!(aid.range, caret..caret);

        let short = indent(line, &(line.len()..line.len()), false).unwrap();
        let aid = indent(&long, &(caret..caret), false).unwrap();
        assert_eq!(aid.text, short.text);
        assert_eq!(aid.range, at..caret);

        let short = wrap(line, &(2..6), BOLD);
        let aid = wrap(&long, &(at + 2..at + 6), BOLD);
        assert_eq!(aid.text, short.text);
        assert_eq!(aid.range, at + 2..at + 6);
    }
}
