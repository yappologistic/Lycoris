//! Co-authors: reading what the user types, refusing what could forge a message,
//! and suggesting people from the repository's history.
//!
//! A co-author becomes a `Co-authored-by: Name <email>` trailer, written by `git commit
//! --trailer`. A line break inside the name or the email would end that trailer early and
//! let the rest become another trailer or a line of the message (`Signed-off-by: someone
//! else`), so any line break or other control character is refused before the co-author is
//! added and again right before committing, whether it was typed, pasted or suggested.

use std::collections::HashSet;

use lycoris_git::{CoAuthor, LogPage};

/// Why a co-author cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoAuthorError {
    /// The name or the email contains a line break or another control character.
    LineBreak,
    /// The text is not `Name <email>`.
    Format,
    /// The name or the email is empty.
    Empty,
}

impl CoAuthorError {
    /// The inline message under the field.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::LineBreak => "A co-author can't contain line breaks",
            Self::Format => "Write a co-author as Name <email>",
            Self::Empty => "A co-author needs a name and an email",
        }
    }
}

/// Reads `Name <email>` as typed or pasted into the co-author field.
pub(crate) fn parse(text: &str) -> Result<CoAuthor, CoAuthorError> {
    // Checked on the raw text first: trimming would hide a trailing line break.
    if has_control(text) {
        return Err(CoAuthorError::LineBreak);
    }
    let text = text.trim();
    let open = text.rfind('<').ok_or(CoAuthorError::Format)?;
    let email = text[open + 1..]
        .strip_suffix('>')
        .ok_or(CoAuthorError::Format)?;
    let co_author = CoAuthor {
        name: text[..open].trim().to_owned(),
        email: email.trim().to_owned(),
    };
    validate(&co_author)?;
    Ok(co_author)
}

/// Checks a co-author before it goes into a trailer.
pub(crate) fn validate(co_author: &CoAuthor) -> Result<(), CoAuthorError> {
    if has_control(&co_author.name) || has_control(&co_author.email) {
        return Err(CoAuthorError::LineBreak);
    }
    if co_author.name.trim().is_empty() || co_author.email.trim().is_empty() {
        return Err(CoAuthorError::Empty);
    }
    if co_author.email.contains(['<', '>']) || co_author.name.contains(['<', '>']) {
        return Err(CoAuthorError::Format);
    }
    Ok(())
}

/// Whether `text` holds a line break or another control character. Unicode's line and
/// paragraph separators count: some tools treat them as line ends.
fn has_control(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

/// The people to suggest: the authors of `page` (newest first, each email once), without the
/// committer (`own_email`) and without anyone whose name or email could not be a trailer.
pub(crate) fn suggestions(page: &LogPage, own_email: Option<&str>) -> Vec<CoAuthor> {
    let mut seen = HashSet::new();
    page.commits
        .iter()
        .map(|commit| CoAuthor {
            name: String::from_utf8_lossy(&commit.author.name).into_owned(),
            email: String::from_utf8_lossy(&commit.author.email).into_owned(),
        })
        .filter(|author| own_email.is_none_or(|own| !author.email.eq_ignore_ascii_case(own)))
        .filter(|author| validate(author).is_ok())
        .filter(|author| seen.insert(author.email.to_ascii_lowercase()))
        .collect()
}

/// The suggestions offered: the history's authors first, newest first, then the GitHub
/// repository's collaborators (`pull_requests::collaborators`) the history does not already
/// name. A collaborator counts as already named when an author has their email or their
/// name (ignoring case), since a collaborator's email is GitHub's noreply address and the
/// same person commits with another. The committer (`own_name`, `own_email`) and anyone who
/// could not be a trailer are left out.
pub(crate) fn merge(
    history: &[CoAuthor],
    collaborators: &[CoAuthor],
    own_name: Option<&str>,
    own_email: Option<&str>,
) -> Vec<CoAuthor> {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    let mut merged = history.to_vec();
    for collaborator in collaborators {
        let named = merged.iter().any(|known| {
            same(&known.email, &collaborator.email) || same(&known.name, &collaborator.name)
        });
        let own = own_email.is_some_and(|own| same(own, &collaborator.email))
            || own_name.is_some_and(|own| same(own, &collaborator.name));
        if !named && !own && validate(collaborator).is_ok() {
            merged.push(collaborator.clone());
        }
    }
    merged
}

/// `co_author` as the field and the chips show it.
pub(crate) fn display(co_author: &CoAuthor) -> String {
    format!("{} <{}>", co_author.name, co_author.email)
}

#[cfg(test)]
mod tests {
    use lycoris_git::{CommitSummary, Oid, Signature};

    use super::*;

    fn co(name: &str, email: &str) -> CoAuthor {
        CoAuthor {
            name: name.to_owned(),
            email: email.to_owned(),
        }
    }

    #[test]
    fn collaborators_follow_the_history_authors_once_and_never_the_committer() {
        let history = [co("Ada Lovelace", "ada@example.com")];
        let collaborators = [
            co("Ada Lovelace", "1+ada@users.noreply.github.com"),
            co("Grace Hopper", "2+grace@users.noreply.github.com"),
            co("Me Myself", "3+me@users.noreply.github.com"),
            co("Mallory\nSigned-off-by: x", "4+m@users.noreply.github.com"),
        ];
        let merged = merge(
            &history,
            &collaborators,
            Some("me myself"),
            Some("me@example.com"),
        );
        assert_eq!(
            merged,
            [
                co("Ada Lovelace", "ada@example.com"),
                co("Grace Hopper", "2+grace@users.noreply.github.com"),
            ],
            "Ada once, with the email she commits with; not the committer; no forged trailer"
        );
    }

    #[test]
    fn parses_name_and_email() {
        assert_eq!(
            parse("  Ada Lovelace <ada@example.com> "),
            Ok(co("Ada Lovelace", "ada@example.com"))
        );
        assert_eq!(parse("Ada"), Err(CoAuthorError::Format));
        assert_eq!(parse("Ada <ada@example.com"), Err(CoAuthorError::Format));
        assert_eq!(parse(" <ada@example.com>"), Err(CoAuthorError::Empty));
        assert_eq!(parse("Ada <>"), Err(CoAuthorError::Empty));
    }

    #[test]
    fn line_breaks_are_refused_wherever_they_are() {
        for text in [
            "Ada\nSigned-off-by: Mallory <m@example.com> <ada@example.com>",
            "Ada <ada@example.com>\n",
            "Ada <ada@example.com\r\nCo-authored-by: Eve <eve@example.com>>",
            "Ada\u{2028} <ada@example.com>",
            "Ada\u{0}<ada@example.com>",
        ] {
            assert_eq!(parse(text), Err(CoAuthorError::LineBreak), "{text:?}");
        }
        assert_eq!(
            validate(&co("Ada", "ada@example.com\nSigned-off-by: x")),
            Err(CoAuthorError::LineBreak)
        );
        assert_eq!(validate(&co("Ada\r", "a@b")), Err(CoAuthorError::LineBreak));
    }

    #[test]
    fn suggestions_are_unique_and_skip_the_committer_and_unsafe_names() {
        let author = |name: &str, email: &str| CommitSummary {
            oid: "1111111111111111111111111111111111111111"
                .parse::<Oid>()
                .unwrap(),
            parents: Vec::new(),
            summary: "x".into(),
            author: Signature {
                name: name.into(),
                email: email.into(),
                time: 0,
                offset_seconds: 0,
            },
            refs: Vec::new(),
        };
        let page = LogPage {
            commits: vec![
                author("Me", "me@example.com"),
                author("Ada", "ada@example.com"),
                author("Ada L.", "ADA@example.com"),
                author("Bad\nName", "bad@example.com"),
                author("Grace", "grace@example.com"),
            ],
            has_more: false,
        };
        assert_eq!(
            suggestions(&page, Some("me@example.com")),
            [
                co("Ada", "ada@example.com"),
                co("Grace", "grace@example.com")
            ]
        );
    }
}
