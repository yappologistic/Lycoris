//! Paths in diff headers: git's C-style quoting, the `a/` and `b/` prefixes, and the
//! ambiguous `diff --git a/<old> b/<new>` line.
//!
//! git quotes a path in headers when it contains a control character, `"`, `\` or a byte of
//! 0x80 and above (the default `core.quotePath`). Unquoted paths may contain spaces, which is
//! why the `diff --git` line cannot always be split; the parser then relies on the
//! `---`/`+++` or `rename from`/`rename to` lines instead, as `git apply` does.

use bstr::{BString, ByteSlice};

/// The name on a `---`/`+++` line.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum HeaderName {
    /// `/dev/null`: the file does not exist on that side.
    DevNull,
    /// A path, prefix removed.
    Path(BString),
}

impl HeaderName {
    pub(crate) fn into_path(self) -> Option<BString> {
        match self {
            HeaderName::DevNull => None,
            HeaderName::Path(path) => Some(path),
        }
    }
}

/// Parses the name part of a `---`/`+++` line. A quoted name is unquoted; an unquoted name
/// ends at the first tab (git appends a tab after names with spaces, and traditional diffs
/// append a tab and a timestamp). One leading path component (the `a/` or `b/` prefix) is
/// removed. `None` if the quoting is malformed.
pub(crate) fn parse_header_name(text: &[u8]) -> Option<HeaderName> {
    let name = if text.first() == Some(&b'"') {
        unquote(text)?.0
    } else {
        let end = text.find_byte(b'\t').unwrap_or(text.len());
        text.get(..end)?.to_vec()
    };
    if name == b"/dev/null" {
        return Some(HeaderName::DevNull);
    }
    Some(HeaderName::Path(strip_prefix(&name).into()))
}

/// Parses a path from an extended header line such as `rename from <path>`, which carries no
/// prefix but may be quoted.
pub(crate) fn parse_plain_name(text: &[u8]) -> Option<BString> {
    if text.first() == Some(&b'"') {
        let (name, rest) = unquote(text)?;
        rest.is_empty().then(|| name.into())
    } else if text.is_empty() {
        None
    } else {
        Some(text.into())
    }
}

/// Splits the rest of a `diff --git ` line into the old and new path, prefixes removed.
///
/// Mirrors `git apply`: quoted names are unambiguous; unquoted names are split where both
/// halves name the same path once their prefixes are removed, which is always the case unless
/// the file was renamed or copied. A line with one space splits there. Anything else is
/// ambiguous and yields `None`, leaving the paths to the other header lines.
pub(crate) fn parse_git_header(text: &[u8]) -> Option<(BString, BString)> {
    if text.first() == Some(&b'"') {
        let (old, rest) = unquote(text)?;
        let second = rest.strip_prefix(b" ")?;
        let new = parse_second_name(second)?;
        return Some((strip_prefix(&old).into(), strip_prefix(&new).into()));
    }
    // An unquoted first name followed by a quoted second one.
    if text.last() == Some(&b'"') {
        for index in text.find_iter(" \"") {
            let first = text.get(..index)?;
            let second = text.get(index + 1..)?;
            if let Some((new, rest)) = unquote(second)
                && rest.is_empty()
            {
                return Some((strip_prefix(first).into(), strip_prefix(&new).into()));
            }
        }
    }
    let spaces: Vec<usize> = text.find_iter(" ").collect();
    for &index in &spaces {
        let (first, second) = (text.get(..index)?, text.get(index + 1..)?);
        if strip_prefix(first) == strip_prefix(second) {
            return Some((strip_prefix(first).into(), strip_prefix(second).into()));
        }
    }
    match spaces.as_slice() {
        [index] => {
            let (first, second) = (text.get(..*index)?, text.get(index + 1..)?);
            Some((strip_prefix(first).into(), strip_prefix(second).into()))
        }
        _ => None,
    }
}

fn parse_second_name(text: &[u8]) -> Option<Vec<u8>> {
    if text.first() == Some(&b'"') {
        let (name, rest) = unquote(text)?;
        rest.is_empty().then_some(name)
    } else {
        Some(text.to_vec())
    }
}

/// Removes the first path component (`a/`, `b/`), as `git apply -p1` does. A name without a
/// slash is returned whole.
fn strip_prefix(name: &[u8]) -> &[u8] {
    match name.find_byte(b'/') {
        Some(slash) => name.get(slash + 1..).unwrap_or_default(),
        None => name,
    }
}

/// Decodes a C-style quoted string at the start of `text` (which starts with `"`) and returns
/// the bytes and what follows the closing quote. `None` if the quoting is malformed.
fn unquote(text: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut rest = text.strip_prefix(b"\"")?;
    let mut out = Vec::with_capacity(rest.len());
    loop {
        let (&byte, tail) = rest.split_first()?;
        rest = tail;
        match byte {
            b'"' => return Some((out, rest)),
            b'\\' => {
                let (&escape, tail) = rest.split_first()?;
                rest = tail;
                let decoded = match escape {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => escape,
                    b'0'..=b'3' => {
                        let (digits, tail) = (rest.get(..2)?, rest.get(2..)?);
                        rest = tail;
                        digits
                            .iter()
                            .try_fold(escape - b'0', |value, &digit| match digit {
                                b'0'..=b'7' => Some(value * 8 + (digit - b'0')),
                                _ => None,
                            })?
                    }
                    _ => return None,
                };
                out.push(decoded);
            }
            _ => out.push(byte),
        }
    }
}

/// Appends `prefix` + `name` to `out`, quoted the way git quotes header paths when the name
/// needs it.
pub(crate) fn push_quoted(out: &mut Vec<u8>, prefix: &[u8], name: &[u8]) {
    if !name.iter().any(|&byte| needs_quoting(byte)) {
        out.extend_from_slice(prefix);
        out.extend_from_slice(name);
        return;
    }
    out.push(b'"');
    out.extend_from_slice(prefix);
    for &byte in name {
        let escape = match byte {
            0x07 => Some(b'a'),
            0x08 => Some(b'b'),
            b'\t' => Some(b't'),
            b'\n' => Some(b'n'),
            0x0b => Some(b'v'),
            0x0c => Some(b'f'),
            b'\r' => Some(b'r'),
            b'"' | b'\\' => Some(byte),
            _ => None,
        };
        match escape {
            Some(escape) => out.extend_from_slice(&[b'\\', escape]),
            None if needs_quoting(byte) => {
                out.extend_from_slice(&[
                    b'\\',
                    b'0' + (byte >> 6),
                    b'0' + ((byte >> 3) & 7),
                    b'0' + (byte & 7),
                ]);
            }
            None => out.push(byte),
        }
    }
    out.push(b'"');
}

fn needs_quoting(byte: u8) -> bool {
    byte < 0x20 || byte == b'"' || byte == b'\\' || byte >= 0x7f
}
