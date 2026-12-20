//! A small, tolerant HTML tokenizer: the raw HTML in Markdown bodies, and GitHub's own
//! rendered HTML in the app's oracle tests.
//!
//! It splits text into [`Token`]s (text, start tags with their attributes, end tags) and
//! never fails: anything that is not a well-formed tag is text, as a browser would show it.
//! Comments, doctypes and processing instructions are dropped. Tag and attribute names are
//! lowercased; attribute values and text have their character references decoded
//! ([`decode_entities`]).
//!
//! It does not build a tree or know which elements are void; [`crate::parse`] interprets the
//! tags GitHub allows and drops the rest.
//!
//! # Time
//!
//! Linear in the input, hostile input included (a 64 KB comment of `<a ` repeated tokenizes
//! in milliseconds). A `<` that does not start a tag is text, and the tokenizer moves on to
//! the next `<`, so each attempt must give up without reading far past it: an unquoted `<`
//! inside a start tag ends the attempt (`<a <a <a` is text, where a browser would read the
//! second `<a` as an attribute name and scan on), and markup that needs a closing `>` is not
//! attempted at all after the last `>` of the input.

use std::borrow::Cow;

/// One piece of HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// Text between tags, with character references decoded.
    Text(Cow<'a, str>),
    /// A start tag such as `<img src="a.png" width=100>` or `<br/>`.
    Start(Tag<'a>),
    /// An end tag such as `</details>`: its lowercased name.
    End(String),
}

/// A start tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag<'a> {
    /// The lowercased element name.
    pub name: String,
    /// The attributes in source order: lowercased names, decoded values (`""` for an
    /// attribute without a value).
    pub attributes: Vec<(String, String)>,
    /// Whether the tag ends with `/>`.
    pub self_closing: bool,
    /// The tag exactly as written, for showing it as text.
    pub source: &'a str,
}

impl Tag<'_> {
    /// The value of the attribute `name` (lowercase), if present.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Splits `html` into tokens. Text runs are merged; comments are dropped, and so is an
/// unterminated comment with everything after it, as browsers do.
pub fn tokenize(html: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut text_start = 0;
    let mut cursor = 0;
    // Past the last `>`, no tag or declaration can end: only a comment is markup there.
    let last_close = html.rfind('>');
    while let Some(offset) = html.get(cursor..).and_then(|rest| rest.find('<')) {
        let at = cursor + offset;
        let rest = html.get(at..).unwrap_or_default();
        let closes = last_close.is_some_and(|close| close > at);
        let Some((token, length)) = markup(rest, closes) else {
            cursor = at + 1;
            continue;
        };
        push_text(&mut tokens, html.get(text_start..at).unwrap_or_default());
        if let Some(token) = token {
            tokens.push(token);
        }
        cursor = at + length;
        text_start = cursor;
    }
    push_text(&mut tokens, html.get(text_start..).unwrap_or_default());
    tokens
}

/// Appends decoded text, merging it with a text token already at the end.
fn push_text<'a>(tokens: &mut Vec<Token<'a>>, raw: &'a str) {
    if raw.is_empty() {
        return;
    }
    let decoded = decode_entities(raw);
    if let Some(Token::Text(last)) = tokens.last_mut() {
        last.to_mut().push_str(&decoded);
    } else {
        tokens.push(Token::Text(decoded));
    }
}

/// The markup that starts `rest` (which starts with `<`) and its length in bytes: a token,
/// or `None` for markup that shows nothing (a comment or a declaration). `None` overall when
/// `rest` does not start with markup, so the `<` is text. `closes` says whether a `>` follows
/// somewhere in `rest`; without one only a comment can start here.
fn markup(rest: &str, closes: bool) -> Option<(Option<Token<'_>>, usize)> {
    if let Some(comment) = rest.strip_prefix("<!--") {
        let length = comment.find("-->").map_or(rest.len(), |end| 4 + end + 3);
        return Some((None, length));
    }
    if !closes {
        return None;
    }
    if rest.starts_with("<!") || rest.starts_with("<?") {
        let end = rest.find('>')?;
        return Some((None, end + 1));
    }
    if let Some(after) = rest.strip_prefix("</") {
        let name = tag_name(after)?;
        let end = after.find('>')?;
        return Some((Some(Token::End(name.to_ascii_lowercase())), 2 + end + 1));
    }
    let (tag, length) = start_tag(rest)?;
    Some((Some(Token::Start(tag)), length))
}

/// The element name at the start of `text`: an ASCII letter, then letters, digits and `-`.
fn tag_name(text: &str) -> Option<&str> {
    if !text.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(text.len());
    text.get(..end)
}

/// A start tag at the start of `rest` and its length.
fn start_tag(rest: &str) -> Option<(Tag<'_>, usize)> {
    let name = tag_name(rest.get(1..)?)?;
    let mut at = 1 + name.len();
    let mut attributes = Vec::new();
    loop {
        let after = rest.get(at..)?;
        let trimmed = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
        at += after.len() - trimmed.len();
        if trimmed.starts_with('>') {
            return Some((tag(rest, name, attributes, false, at + 1), at + 1));
        }
        if trimmed.starts_with("/>") {
            return Some((tag(rest, name, attributes, true, at + 2), at + 2));
        }
        if trimmed.starts_with('/') {
            at += 1;
            continue;
        }
        let (attribute, length) = attribute(trimmed)?;
        attributes.push(attribute);
        at += length;
    }
}

fn tag<'a>(
    rest: &'a str,
    name: &str,
    attributes: Vec<(String, String)>,
    self_closing: bool,
    length: usize,
) -> Tag<'a> {
    Tag {
        name: name.to_ascii_lowercase(),
        attributes,
        self_closing,
        source: rest.get(..length).unwrap_or(rest),
    }
}

/// One attribute at the start of `text` (which starts with its name) and its length; `None`
/// when `text` starts with no name, or with `<` (the module docs' time bound).
fn attribute(text: &str) -> Option<((String, String), usize)> {
    let name_end = text
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/' | '"' | '\'' | '<'))
        .unwrap_or(text.len());
    if name_end == 0 {
        return None;
    }
    let name = text.get(..name_end)?.to_ascii_lowercase();
    let after_name = text.get(name_end..)?;
    let spaced = after_name.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let Some(value_text) = spaced.strip_prefix('=') else {
        return Some(((name, String::new()), name_end));
    };
    let value_text = value_text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let value_start = text.len() - value_text.len();
    let (raw, length) = if let Some(quote @ ('"' | '\'')) = value_text.chars().next() {
        let inner = value_text.get(1..)?;
        let end = inner.find(quote)?;
        (inner.get(..end)?, end + 2)
    } else {
        // A `<` ends an unquoted value, and the attempt with it (the next attribute starts
        // with `<`).
        let end = value_text
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '<'))
            .unwrap_or(value_text.len());
        (value_text.get(..end)?, end)
    };
    Some((
        (name, decode_entities(raw).into_owned()),
        value_start + length,
    ))
}

/// `text` with its character references decoded: decimal and hexadecimal ones (`&#169;`,
/// `&#xA9;`) and the named references people write in comments (`&amp;`, `&nbsp;`, `&copy;`,
/// arrows, dashes, quotes). Anything else stays as written.
pub fn decode_entities(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        let (before, reference) = rest.split_at(start);
        out.push_str(before);
        if let Some((decoded, length)) = character_reference(reference) {
            out.push(decoded);
            rest = reference.get(length..).unwrap_or_default();
        } else {
            out.push('&');
            rest = reference.get(1..).unwrap_or_default();
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// The character a reference at the start of `text` (which starts with `&`) stands for, and
/// the reference's length including its `;`.
fn character_reference(text: &str) -> Option<(char, usize)> {
    // The longest name is far shorter; a byte search, since a fixed-length window can end
    // inside a multibyte character.
    let end = text.bytes().take(34).position(|byte| byte == b';')?;
    let body = text.get(1..end)?;
    let decoded = if let Some(number) = body.strip_prefix('#') {
        let value = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse::<u32>().ok()?,
        };
        // The NUL and invalid code points become the replacement character, as in HTML.
        char::from_u32(value)
            .filter(|&c| c != '\0')
            .unwrap_or('\u{FFFD}')
    } else {
        named_reference(body)?
    };
    Some((decoded, end + 1))
}

/// The named references this tokenizer knows.
fn named_reference(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{A0}',
        "ensp" => '\u{2002}',
        "emsp" => '\u{2003}',
        "thinsp" => '\u{2009}',
        "zwnj" => '\u{200C}',
        "zwj" => '\u{200D}',
        "shy" => '\u{AD}',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "bull" => '•',
        "middot" => '·',
        "times" => '×',
        "divide" => '÷',
        "deg" => '°',
        "plusmn" => '±',
        "micro" => 'µ',
        "para" => '¶',
        "sect" => '§',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "harr" => '↔',
        "check" => '✓',
        "le" => '≤',
        "ge" => '≥',
        "ne" => '≠',
        _ => return None,
    })
}
