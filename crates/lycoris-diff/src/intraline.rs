//! Intraline (word-level) highlighting: which parts of a removed line and its paired added
//! line actually changed.
//!
//! Lines are split into tokens: runs of word characters (letters, digits, `_`), runs of
//! whitespace, and single other characters. The common token prefix and suffix are matched
//! first, then the middle by a longest common subsequence whose table is capped, so the cost
//! is linear in the line length plus a constant. A middle too large for the cap is reported
//! as one changed range per side (prefix and suffix matching already make that precise for
//! the usual single edit in a long line). Changed tokens separated only by whitespace merge
//! into one range, which reads calmer.
//!
//! When a compared pair shares less than a third of its non-whitespace content it is treated as
//! rewritten and no ranges are returned: the whole-line colour already says it, and
//! highlighting nearly everything is noise.

use std::ops::Range;

use bstr::ByteSlice;

/// The largest middle (tokens × tokens) compared token by token.
const MAX_CELLS: usize = 16_384;

/// Returns the changed byte ranges of `old` and of `new`, each sorted and non-overlapping.
/// Both are empty when the lines are equal or were rewritten (see the module docs).
///
/// ```
/// let (old, new) = lycoris_diff::intraline(b"let x = 1;", b"let x = 2;");
/// assert_eq!((old, new), (vec![8..9], vec![8..9]));
/// ```
pub fn intraline(old: &[u8], new: &[u8]) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old == new {
        return (Vec::new(), Vec::new());
    }
    if old.is_ascii() && new.is_ascii() {
        return intraline_ascii(old, new);
    }
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    let same = |a: &Token, b: &Token| old.get(a.range.clone()) == new.get(b.range.clone());

    let prefix = old_tokens
        .iter()
        .zip(&new_tokens)
        .take_while(|(a, b)| same(a, b))
        .count();
    let suffix = old_tokens
        .iter()
        .skip(prefix)
        .rev()
        .zip(new_tokens.iter().skip(prefix).rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    let old_middle = old_tokens
        .get(prefix..old_tokens.len() - suffix)
        .unwrap_or_default();
    let new_middle = new_tokens
        .get(prefix..new_tokens.len() - suffix)
        .unwrap_or_default();

    let content = |tokens: &[Token]| -> usize {
        tokens
            .iter()
            .filter(|token| !token.space)
            .map(|token| token.range.len())
            .sum()
    };
    let ends_common = || -> usize {
        old_tokens
            .iter()
            .take(prefix)
            .chain(old_tokens.iter().skip(old_tokens.len() - suffix))
            .filter(|token| !token.space)
            .map(|token| token.range.len())
            .sum()
    };

    if old_middle.is_empty()
        || new_middle.is_empty()
        || (old_middle.len() == 1 && new_middle.len() == 1)
    {
        if ends_common() * 3 < content(&old_tokens).max(content(&new_tokens)) {
            return (Vec::new(), Vec::new());
        }
        return (span(old_middle), span(new_middle));
    }

    let Some((old_matched, new_matched)) = match_middle(old_middle, new_middle, same) else {
        return (span(old_middle), span(new_middle));
    };

    let middle_common: usize = old_middle
        .iter()
        .zip(&old_matched)
        .filter(|(_, matched)| **matched)
        .map(|(token, _)| token)
        .filter(|token| !token.space)
        .map(|token| token.range.len())
        .sum();
    if (ends_common() + middle_common) * 3 < content(&old_tokens).max(content(&new_tokens)) {
        return (Vec::new(), Vec::new());
    }

    (
        changed_ranges(old_middle, &old_matched),
        changed_ranges(new_middle, &new_matched),
    )
}

#[inline]
fn ascii_class(byte: u8) -> Class {
    if byte.is_ascii_alphanumeric() || byte == b'_' {
        Class::Word
    } else if byte == b' ' || matches!(byte, 0x09..=0x0d) {
        Class::Space
    } else {
        Class::Other
    }
}

#[inline]
fn is_ascii_space(byte: u8) -> bool {
    byte == b' ' || matches!(byte, 0x09..=0x0d)
}

fn non_space_bytes(slice: &[u8]) -> usize {
    slice.iter().filter(|&&b| !is_ascii_space(b)).count()
}

fn is_single_ascii_token(slice: &[u8]) -> bool {
    let Some((&first, rest)) = slice.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    match ascii_class(first) {
        Class::Word => rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_'),
        Class::Space => rest.iter().all(|&b| is_ascii_space(b)),
        Class::Other => false,
    }
}

/// ASCII fast path of [`intraline`]: strips exact common token prefix/suffix on raw bytes
/// before tokenizing, avoiding any `Vec<Token>` allocation on pure insertions, deletions, and
/// single-token edits.
fn intraline_ascii(old: &[u8], new: &[u8]) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if prefix > 0
        && let Some(&prev) = old.get(prefix - 1)
    {
        let prev_class = ascii_class(prev);
        if prev_class != Class::Other {
            let splits = old
                .get(prefix)
                .is_some_and(|&b| ascii_class(b) == prev_class)
                || new
                    .get(prefix)
                    .is_some_and(|&b| ascii_class(b) == prev_class);
            if splits {
                while prefix > 0
                    && old
                        .get(prefix - 1)
                        .is_some_and(|&b| ascii_class(b) == prev_class)
                {
                    prefix -= 1;
                }
            }
        }
    }

    let old_tail = old.get(prefix..).unwrap_or_default();
    let new_tail = new.get(prefix..).unwrap_or_default();
    let mut suffix = old_tail
        .iter()
        .rev()
        .zip(new_tail.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if suffix > 0 {
        let o_start = old_tail.len() - suffix;
        let n_start = new_tail.len() - suffix;
        if let Some(&first_suf) = old_tail.get(o_start) {
            let suf_class = ascii_class(first_suf);
            if suf_class != Class::Other {
                let splits = (o_start > 0
                    && old_tail
                        .get(o_start - 1)
                        .is_some_and(|&b| ascii_class(b) == suf_class))
                    || (n_start > 0
                        && new_tail
                            .get(n_start - 1)
                            .is_some_and(|&b| ascii_class(b) == suf_class));
                if splits {
                    while suffix > 0
                        && old_tail
                            .get(old_tail.len() - suffix)
                            .is_some_and(|&b| ascii_class(b) == suf_class)
                    {
                        suffix -= 1;
                    }
                }
            }
        }
    }

    let old_mid_end = old.len() - suffix;
    let new_mid_end = new.len() - suffix;
    let old_mid_bytes = old.get(prefix..old_mid_end).unwrap_or_default();
    let new_mid_bytes = new.get(prefix..new_mid_end).unwrap_or_default();

    let ends_common = non_space_bytes(old.get(..prefix).unwrap_or_default())
        + non_space_bytes(old.get(old_mid_end..).unwrap_or_default());

    if old_mid_bytes.is_empty()
        || new_mid_bytes.is_empty()
        || (is_single_ascii_token(old_mid_bytes) && is_single_ascii_token(new_mid_bytes))
    {
        let old_total = ends_common + non_space_bytes(old_mid_bytes);
        let new_total = ends_common + non_space_bytes(new_mid_bytes);
        if ends_common * 3 < old_total.max(new_total) {
            return (Vec::new(), Vec::new());
        }
        let mut old_out = Vec::new();
        if prefix < old_mid_end {
            old_out.push(prefix..old_mid_end);
        }
        let mut new_out = Vec::new();
        if prefix < new_mid_end {
            new_out.push(prefix..new_mid_end);
        }
        return (old_out, new_out);
    }

    let old_middle = tokenize_ascii_offset(old_mid_bytes, prefix);
    let new_middle = tokenize_ascii_offset(new_mid_bytes, prefix);
    let same = |a: &Token, b: &Token| old.get(a.range.clone()) == new.get(b.range.clone());

    let Some((old_matched, new_matched)) = match_middle(&old_middle, &new_middle, same) else {
        return (span(&old_middle), span(&new_middle));
    };

    let middle_common: usize = old_middle
        .iter()
        .zip(&old_matched)
        .filter(|(_, matched)| **matched)
        .map(|(token, _)| token)
        .filter(|token| !token.space)
        .map(|token| token.range.len())
        .sum();
    let old_total = ends_common + non_space_bytes(old_mid_bytes);
    let new_total = ends_common + non_space_bytes(new_mid_bytes);
    if (ends_common + middle_common) * 3 < old_total.max(new_total) {
        return (Vec::new(), Vec::new());
    }

    (
        changed_ranges(&old_middle, &old_matched),
        changed_ranges(&new_middle, &new_matched),
    )
}

/// A token: its byte range in the line and whether it is whitespace.
struct Token {
    range: Range<usize>,
    space: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Space,
    Other,
}

fn tokenize(line: &[u8]) -> Vec<Token> {
    if line.is_ascii() {
        return tokenize_ascii_offset(line, 0);
    }
    let mut tokens: Vec<Token> = Vec::with_capacity((line.len() / 4).max(8));
    let mut previous = None;
    for (start, end, ch) in line.char_indices() {
        let class = if ch.is_alphanumeric() || ch == '_' {
            Class::Word
        } else if ch.is_whitespace() {
            Class::Space
        } else {
            Class::Other
        };
        match tokens.last_mut() {
            Some(last) if previous == Some(class) && class != Class::Other => last.range.end = end,
            _ => tokens.push(Token {
                range: start..end,
                space: class == Class::Space,
            }),
        }
        previous = Some(class);
    }
    tokens
}

/// ASCII fast path of [`tokenize`], shifting every range by `offset`.
fn tokenize_ascii_offset(line: &[u8], offset: usize) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::with_capacity((line.len() / 4).max(8));
    let mut index = 0;
    while let Some(&byte) = line.get(index) {
        let start = index;
        if byte.is_ascii_alphanumeric() || byte == b'_' {
            index += 1;
            while let Some(&next) = line.get(index) {
                if next.is_ascii_alphanumeric() || next == b'_' {
                    index += 1;
                } else {
                    break;
                }
            }
            tokens.push(Token {
                range: (offset + start)..(offset + index),
                space: false,
            });
        } else if is_ascii_space(byte) {
            index += 1;
            while let Some(&next) = line.get(index) {
                if is_ascii_space(next) {
                    index += 1;
                } else {
                    break;
                }
            }
            tokens.push(Token {
                range: (offset + start)..(offset + index),
                space: true,
            });
        } else {
            index += 1;
            tokens.push(Token {
                range: (offset + start)..(offset + index),
                space: false,
            });
        }
    }
    tokens
}

/// Marks which middle tokens of each side belong to a longest common subsequence. `None`
/// when the middle exceeds [`MAX_CELLS`].
fn match_middle(
    old: &[Token],
    new: &[Token],
    same: impl Fn(&Token, &Token) -> bool,
) -> Option<(Vec<bool>, Vec<bool>)> {
    let (n, m) = (old.len(), new.len());
    if n.saturating_mul(m) > MAX_CELLS {
        return None;
    }
    let mut old_matched = vec![false; n];
    let mut new_matched = vec![false; m];
    if n == 0 || m == 0 {
        return Some((old_matched, new_matched));
    }
    if n == 1 {
        if let Some(a) = old.first()
            && let Some(j) = new.iter().position(|b| same(a, b))
            && let (Some(x), Some(y)) = (old_matched.get_mut(0), new_matched.get_mut(j))
        {
            (*x, *y) = (true, true);
        }
        return Some((old_matched, new_matched));
    }
    if m == 1 {
        if let Some(b) = new.first()
            && let Some(i) = old.iter().position(|a| same(a, b))
            && let (Some(x), Some(y)) = (old_matched.get_mut(i), new_matched.get_mut(0))
        {
            (*x, *y) = (true, true);
        }
        return Some((old_matched, new_matched));
    }
    let table = lcs_table(old, new, &same);
    let at = |i: usize, j: usize| table.get(i * (m + 1) + j).copied().unwrap_or(0);
    let (mut i, mut j) = (0, 0);
    while let (Some(a), Some(b)) = (old.get(i), new.get(j)) {
        if same(a, b) {
            if let (Some(x), Some(y)) = (old_matched.get_mut(i), new_matched.get_mut(j)) {
                (*x, *y) = (true, true);
            }
            (i, j) = (i + 1, j + 1);
        } else if at(i + 1, j) >= at(i, j + 1) {
            i += 1;
        } else {
            j += 1;
        }
    }
    Some((old_matched, new_matched))
}

/// One range covering all of `tokens`, or none when there are none.
fn span(tokens: &[Token]) -> Vec<Range<usize>> {
    tokens
        .first()
        .zip(tokens.last())
        .map(|(first, last)| first.range.start..last.range.end)
        .into_iter()
        .collect()
}

/// The suffix LCS lengths: entry `(i, j)` (row-major, `m + 1` wide) is the LCS length of
/// `old[i..]` and `new[j..]`.
#[expect(
    clippy::indexing_slicing,
    reason = "i < n and j < m by the loop ranges, and the table holds (n + 1) × (m + 1) entries"
)]
fn lcs_table(old: &[Token], new: &[Token], same: &impl Fn(&Token, &Token) -> bool) -> Vec<u32> {
    let (n, m) = (old.len(), new.len());
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if same(&old[i], &new[j]) {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    table
}

/// Turns unmatched tokens into byte ranges, merging ranges separated only by whitespace.
fn changed_ranges(tokens: &[Token], matched: &[bool]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    // Whether every token since the last range ended is whitespace.
    let mut only_space_since = true;
    for (token, &matched) in tokens.iter().zip(matched) {
        if matched {
            only_space_since &= token.space;
            continue;
        }
        match ranges.last_mut() {
            Some(last) if only_space_since => last.end = token.range.end,
            _ => ranges.push(token.range.clone()),
        }
        only_space_since = true;
    }
    ranges
}
