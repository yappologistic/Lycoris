//! GitHub references in plain text: `@user`, `@org/team`, `#123`, `owner/repo#123`,
//! `GH-123`, and commit hashes (`a1b2c3d`, `owner/repo@a1b2c3d`).
//!
//! The scanner runs over text that is outside code, links and raw HTML (the parser never
//! hands it those), and follows GitHub's rules closely enough that ordinary prose and
//! e-mail addresses are left alone:
//!
//! - A mention starts at `@` when the previous character is not part of a word, an address
//!   or a path (letters, digits, `_ - . / @ +`). A login is 1 to 39 ASCII letters, digits
//!   and hyphens, starting with a letter or digit; trailing hyphens are not part of it. An
//!   optional `/team` slug follows. A mention followed by `_` or `@` is not one.
//! - An issue reference is `#` and a number without a leading zero, not followed by a
//!   letter, digit or `_`. Either the `#` follows a character that is not part of a word
//!   (not `& #`; `#27/#29` is two references), or `owner/repo` sits directly before it and
//!   itself follows a boundary.
//! - `GH-` (or `gh-`) and a number is an issue reference too, as a word on its own.
//! - A commit is 7 to 40 lowercase hexadecimal digits as a word on its own (not after
//!   `/ . - # : = + & %`, not followed by a letter, digit, `_` or `-`, so `ed25519-dalek` is
//!   a word), optionally `owner/repo@` before it. Every such word is a candidate, `1234567`
//!   and `deadbeef` included, because GitHub links any of them that names an existing
//!   commit. Whether one does is decided after parsing: by a lookup in a local clone when
//!   the caller has one ([`Document::retain_commits`](crate::Document::retain_commits)), else
//!   by [`CommitReference::looks_like_hash`](crate::CommitReference::looks_like_hash).

use crate::document::{CommitReference, Inline, IssueReference, Mention, RepositoryName};

/// The longest GitHub login.
const MAX_LOGIN: usize = 39;

/// The shortest and longest commit hash recognized in text.
const SHA_LENGTH: std::ops::RangeInclusive<usize> = 7..=40;

/// A reference found in a text, as byte offsets into it.
struct Found {
    start: usize,
    end: usize,
    inline: Inline,
}

/// Appends `text` to `out`, split into plain text, [`Inline::Mention`] and
/// [`Inline::Issue`]. Plain text merges with a [`Inline::Text`] already at the end of `out`.
pub(crate) fn push_with_references(text: &str, out: &mut Vec<Inline>) {
    let mut emitted = 0;
    let mut cursor = 0;
    while let Some(offset) = text
        .get(cursor..)
        .and_then(|rest| rest.find(['@', '#', '-']))
    {
        let at = cursor + offset;
        let found = text.split_at_checked(at).and_then(|(before, rest)| {
            if rest.starts_with('@') {
                mention(before, rest)
            } else if rest.starts_with('#') {
                issue(before, rest, emitted)
            } else {
                gh_issue(before, rest)
            }
        });
        match found {
            Some(found) => {
                push_with_commits(text.get(emitted..found.start).unwrap_or_default(), out);
                out.push(found.inline);
                emitted = found.end;
                cursor = found.end;
            }
            None => cursor = at + 1,
        }
    }
    push_with_commits(text.get(emitted..).unwrap_or_default(), out);
}

/// Appends `text` to `out`, split into plain text and [`Inline::Commit`] candidates.
fn push_with_commits(text: &str, out: &mut Vec<Inline>) {
    let bytes = text.as_bytes();
    let mut emitted = 0;
    let mut at = 0;
    while at < bytes.len() {
        let length = bytes.get(at..).map_or(0, |rest| {
            rest.iter().take_while(|b| is_sha_byte(**b)).count()
        });
        if length == 0 {
            at += text
                .get(at..)
                .and_then(|r| r.chars().next())
                .map_or(1, char::len_utf8);
            continue;
        }
        let end = at + length;
        if let Some((start, commit)) = commit(text, at, end).filter(|&(s, _)| s >= emitted) {
            push_text(out, text.get(emitted..start).unwrap_or_default());
            out.push(Inline::Commit(commit));
            emitted = end;
        }
        at = end;
    }
    push_text(out, text.get(emitted..).unwrap_or_default());
}

/// Whether `byte` may be part of a commit hash as written in text.
fn is_sha_byte(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// The commit whose hash is `text[start..end]` (a maximal run of hash characters) and where
/// the reference starts (before `owner/repo@` when present), or `None` when it is not one.
fn commit(text: &str, start: usize, end: usize) -> Option<(usize, CommitReference)> {
    let sha = text.get(start..end)?;
    let next = text.get(end..)?.chars().next();
    if !SHA_LENGTH.contains(&sha.len()) || next.is_some_and(|c| is_word_char(c) || c == '-') {
        return None;
    }
    let before = text.get(..start)?;
    let reference = |repository| CommitReference {
        repository,
        sha: sha.to_owned(),
    };
    match before.chars().next_back() {
        Some('@') => {
            let (repo_start, repository) = repository_suffix(before.strip_suffix('@')?)?;
            Some((repo_start, reference(Some(repository))))
        }
        Some(c)
            if is_word_char(c)
                || matches!(c, '/' | '.' | '-' | '#' | ':' | '=' | '+' | '&' | '%') =>
        {
            None
        }
        _ => Some((start, reference(None))),
    }
}

/// Appends plain `text` to `out`, merging it into a trailing [`Inline::Text`].
pub(crate) fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text(last)) = out.last_mut() {
        last.push_str(text);
    } else {
        out.push(Inline::Text(text.to_owned()));
    }
}

/// A mention starting at the `@` that begins `rest`; `before` is the text in front of it.
fn mention(before: &str, rest: &str) -> Option<Found> {
    if before.chars().next_back().is_some_and(joins_mention) {
        return None;
    }
    let after_at = rest.get(1..)?;
    let login = word(after_at, |c| c.is_ascii_alphanumeric() || c == '-');
    let login = login.trim_end_matches('-');
    if !login.starts_with(|c: char| c.is_ascii_alphanumeric()) || login.len() > MAX_LOGIN {
        return None;
    }
    let mut end = 1 + login.len();
    let mut mention = Mention::User(login.to_owned());
    if let Some(slug_text) = after_at
        .get(login.len()..)
        .and_then(|r| r.strip_prefix('/'))
    {
        let slug = word(slug_text, |c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
        });
        let slug = slug.trim_end_matches(['-', '_']);
        if slug.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            end += 1 + slug.len();
            mention = Mention::Team {
                org: login.to_owned(),
                team: slug.to_owned(),
            };
        }
    }
    let next = rest.get(end..)?.chars().next();
    if next.is_some_and(|c| matches!(c, '_' | '@')) {
        return None;
    }
    Some(Found {
        start: before.len(),
        end: before.len() + end,
        inline: Inline::Mention(mention),
    })
}

/// An issue reference whose `#` begins `rest`; `before` is the text in front of it, of which
/// everything from `emitted` on is still plain text that a cross-repository prefix may take.
fn issue(before: &str, rest: &str, emitted: usize) -> Option<Found> {
    let digits = word(rest.get(1..)?, |c| c.is_ascii_digit());
    if digits.is_empty() || digits.starts_with('0') {
        return None;
    }
    let number = digits.parse::<u64>().ok()?;
    let end = before.len() + 1 + digits.len();
    let next = rest.get(1 + digits.len()..)?.chars().next();
    if next.is_some_and(is_word_char) {
        return None;
    }
    if let Some((start, repository)) = repository_suffix(before).filter(|&(s, _)| s >= emitted) {
        return Some(Found {
            start,
            end,
            inline: Inline::Issue(IssueReference {
                repository: Some(repository),
                number,
                prefix: None,
            }),
        });
    }
    let previous = before.chars().next_back();
    if previous.is_some_and(|c| is_word_char(c) || matches!(c, '&' | '#')) {
        return None;
    }
    Some(Found {
        start: before.len(),
        end,
        inline: Inline::Issue(IssueReference {
            repository: None,
            number,
            prefix: None,
        }),
    })
}

/// A `GH-123` reference whose `-` begins `rest`; `before` ends with the `GH`.
fn gh_issue(before: &str, rest: &str) -> Option<Found> {
    let prefix = before.get(before.len().checked_sub(2)?..)?;
    if !prefix.eq_ignore_ascii_case("gh") {
        return None;
    }
    let start = before.len() - 2;
    if before
        .get(..start)?
        .chars()
        .next_back()
        .is_some_and(is_word_char)
    {
        return None;
    }
    let digits = word(rest.get(1..)?, |c| c.is_ascii_digit());
    if digits.is_empty() || digits.starts_with('0') {
        return None;
    }
    let next = rest.get(1 + digits.len()..)?.chars().next();
    if next.is_some_and(is_word_char) {
        return None;
    }
    Some(Found {
        start,
        end: before.len() + 1 + digits.len(),
        inline: Inline::Issue(IssueReference {
            repository: None,
            number: digits.parse().ok()?,
            prefix: Some(format!("{prefix}-")),
        }),
    })
}

/// The `owner/repo` that `text` ends with, and the byte offset where it starts, when the
/// character before it is a boundary.
fn repository_suffix(text: &str) -> Option<(usize, RepositoryName)> {
    let name = word_back(text, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
    });
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let before_name = text.get(..text.len() - name.len())?.strip_suffix('/')?;
    let owner = word_back(before_name, |c| c.is_ascii_alphanumeric() || c == '-');
    if !owner.starts_with(|c: char| c.is_ascii_alphanumeric()) || owner.len() > MAX_LOGIN {
        return None;
    }
    let start = before_name.len() - owner.len();
    let previous = before_name.get(..start)?.chars().next_back();
    if previous.is_some_and(|c| is_word_char(c) || matches!(c, '-' | '.' | '/' | '@')) {
        return None;
    }
    Some((
        start,
        RepositoryName {
            owner: owner.to_owned(),
            name: name.to_owned(),
        },
    ))
}

/// Whether a character directly before `@` makes it part of a word, an address or a path.
fn joins_mention(c: char) -> bool {
    is_word_char(c) || matches!(c, '-' | '.' | '/' | '@' | '+')
}

/// Letters, digits and `_`, in any script.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The longest prefix of `text` whose characters all satisfy `keep`.
fn word(text: &str, keep: impl Fn(char) -> bool) -> &str {
    let end = text.find(|c: char| !keep(c)).unwrap_or(text.len());
    text.get(..end).unwrap_or_default()
}

/// The longest suffix of `text` whose characters all satisfy `keep`.
fn word_back(text: &str, keep: impl Fn(char) -> bool) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|&(_, c)| keep(c))
        .last()
        .map_or(text.len(), |(index, _)| index);
    text.get(start..).unwrap_or_default()
}
