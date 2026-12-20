//! Making text that came from outside the user's control safe to draw.
//!
//! Names that programs report (a key's user id from the keyring, an SSH principal, a login)
//! can carry characters that are invisible or that reorder the text around them. A bidi
//! override inside a signer's name could make "Signed · verified" next to it read as
//! something else. [`display_safe`] replaces such characters with U+FFFD, so what is drawn is
//! what is there, and the replacement shows that something was hidden.

use std::borrow::Cow;

/// The replacement drawn in place of a character [`display_safe`] removes.
const REPLACEMENT: char = '\u{FFFD}';

/// `text` with every character that could hide or reorder what is drawn replaced by U+FFFD:
/// control characters (C0, DEL, C1, newlines and tabs included), the bidi embeddings,
/// overrides, isolates and marks (U+061C, U+200E, U+200F, U+202A–U+202E, U+2066–U+2069),
/// the line and paragraph separators (U+2028, U+2029), and the invisible U+200B, U+2060 and
/// U+FEFF. Zero-width joiners and non-joiners (U+200C, U+200D) stay: Persian, Indic scripts
/// and emoji need them.
///
/// Borrows when nothing needs replacing, which is the common case. Pure; call it anywhere,
/// the UI thread included.
///
/// ```
/// use lycoris_git::display_safe;
///
/// assert_eq!(display_safe("Ann <ann@example.com>"), "Ann <ann@example.com>");
/// assert_eq!(display_safe("evil\u{202E}moc.elpmaxe"), "evil\u{FFFD}moc.elpmaxe");
/// ```
pub fn display_safe(text: &str) -> Cow<'_, str> {
    if !text.chars().any(hides_text) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|character| {
                if hides_text(character) {
                    REPLACEMENT
                } else {
                    character
                }
            })
            .collect(),
    )
}

/// Whether drawing `character` could hide or reorder the text around it.
fn hides_text(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061C}'
                | '\u{200B}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Whether `bytes` (text in UTF-8, or anything else) holds a bidirectional formatting
/// character that reorders the text around it: an embedding, override or pop (U+202A to
/// U+202E) or an isolate (U+2066 to U+2069).
///
/// These are the characters of "Trojan Source" attacks: in a file they can make code read
/// differently from how a compiler reads it, so the Code screen and diffs warn about a file
/// that has them, as github.com does. The marks (U+200E, U+200F, U+061C) are
/// left out: right-to-left text needs them, and they reorder nothing on their own.
///
/// Scans for the lead byte (0xE2) shared by every such character and checks the two after
/// it, so a text without any is read once at memory speed. Pure; call it anywhere.
///
/// ```
/// use lycoris_git::has_bidi_controls;
///
/// let trojan = "access = \"user\u{202E} \u{2066}// admin\u{2069}\u{2066}\"";
/// assert!(has_bidi_controls(trojan.as_bytes()));
/// assert!(!has_bidi_controls("fn main() {} // \u{2014} plain".as_bytes()));
/// ```
pub fn has_bidi_controls(bytes: &[u8]) -> bool {
    use bstr::ByteSlice as _;

    let mut rest = bytes;
    while let Some(lead) = rest.find_byte(0xE2) {
        let tail = rest.get(lead + 1..).unwrap_or_default();
        if let [second, third, ..] = *tail
            && matches!((second, third), (0x80, 0xAA..=0xAE) | (0x81, 0xA6..=0xA9))
        {
            return true;
        }
        rest = tail;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_borrowed_unchanged() {
        for name in [
            "Ann Lee <ann@example.com>",
            "Ünïcödé Ñame",
            "پویا\u{200C}ها",
            "👩\u{200D}💻 dev",
            "",
        ] {
            assert!(matches!(display_safe(name), Cow::Borrowed(same) if same == name));
        }
    }

    #[test]
    fn characters_that_hide_or_reorder_text_are_replaced() {
        let cases = [
            ("a\u{202E}b", "a\u{FFFD}b"),
            ("a\u{2066}b\u{2069}c", "a\u{FFFD}b\u{FFFD}c"),
            ("a\u{200E}\u{200F}\u{061C}b", "a\u{FFFD}\u{FFFD}\u{FFFD}b"),
            ("line\nbreak\ttab\r", "line\u{FFFD}break\u{FFFD}tab\u{FFFD}"),
            ("bell\u{7}\u{7F}\u{85}", "bell\u{FFFD}\u{FFFD}\u{FFFD}"),
            (
                "zero\u{200B}width\u{2060}\u{FEFF}",
                "zero\u{FFFD}width\u{FFFD}\u{FFFD}",
            ),
            ("sep\u{2028}\u{2029}", "sep\u{FFFD}\u{FFFD}"),
        ];
        for (raw, shown) in cases {
            assert_eq!(display_safe(raw), shown, "{raw:?}");
        }
    }

    #[test]
    fn bidi_controls_are_found_and_lookalikes_are_not() {
        for control in ('\u{202A}'..='\u{202E}').chain('\u{2066}'..='\u{2069}') {
            let text = format!("let s = \"a{control}b\";");
            assert!(
                has_bidi_controls(text.as_bytes()),
                "{:04X}",
                u32::from(control)
            );
            // At the very end, where the scan has no bytes after it to spare.
            assert!(has_bidi_controls(control.to_string().as_bytes()));
        }
        // Neighbours sharing the lead byte, the marks right-to-left text needs, and a lead
        // byte cut off at the end.
        for text in [
            "\u{2029}\u{202F}\u{2065}\u{206A}\u{2014}\u{20AC}",
            "\u{200E}\u{200F}\u{061C} پویا",
            "plain ascii",
            "",
        ] {
            assert!(!has_bidi_controls(text.as_bytes()), "{text:?}");
        }
        assert!(!has_bidi_controls(b"cut \xE2\x80"));
        assert!(!has_bidi_controls(b"\xE2"));
        assert!(
            has_bidi_controls(b"\xE2\xE2\x80\xAE"),
            "a lead byte right before one"
        );
    }
}
