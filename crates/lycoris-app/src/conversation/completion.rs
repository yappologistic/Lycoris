//! The composer's `@` and `#` completion, without GPUI: finding the word being typed at the
//! caret, ranking the candidates, and the text after accepting one.
//!
//! A completion starts at an `@` or `#` that begins a word (at the start of the text or after
//! whitespace or an opening bracket) and runs to the caret through characters a login or a
//! number can hold. `@` completes people (login or name containing the typed text, logins
//! starting with it first); `#` completes issues and pull requests (number starting with the
//! typed digits, or title containing the typed words). Accepting replaces the word with
//! `@login ` or `#123 `.
//!
//! The commit message also completes `:` emoji shortcodes ([`message_query_at`],
//! [`emoji`]): a `:` that begins a word, then at least two of the characters a shortcode
//! holds. The names are GitHub's (the same table the Markdown renderer draws them from);
//! accepting inserts the shortcode or the character, as `[commit] emoji` says.

use std::ops::Range;

/// The most candidates the list shows.
pub(crate) const SHOWN: usize = 8;

/// What kind of word is being completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// `@login`.
    Person,
    /// `#123`.
    Reference,
    /// `:tada:` (the commit message only).
    Emoji,
}

/// The word being completed: its trigger, the typed text after the trigger, and the byte
/// range of the whole word (trigger included) in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) trigger: Trigger,
    pub(crate) typed: String,
    pub(crate) range: Range<usize>,
}

/// A person who can be mentioned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PersonCandidate {
    pub(crate) login: String,
    pub(crate) name: Option<String>,
    pub(crate) avatar_url: String,
}

/// An issue or pull request that can be referenced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReferenceCandidate {
    pub(crate) number: u64,
    pub(crate) title: String,
    pub(crate) is_pull: bool,
}

/// One entry of the completion list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Candidate {
    Person(PersonCandidate),
    Reference(ReferenceCandidate),
}

impl Candidate {
    /// What accepting it inserts, with the trailing space.
    pub(crate) fn insertion(&self) -> String {
        match self {
            Candidate::Person(person) => format!("@{} ", person.login),
            Candidate::Reference(reference) => format!("#{} ", reference.number),
        }
    }
}

/// The word being completed when the caret is at byte `caret` of `text`, if any.
pub(crate) fn query_at(text: &str, caret: usize) -> Option<Query> {
    let before = text.get(..caret)?;
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word_char(c))
        .last()
        .map_or(caret, |(index, _)| index);
    let trigger_at = start.checked_sub(1)?;
    let trigger = match before.as_bytes().get(trigger_at)? {
        b'@' => Trigger::Person,
        b'#' => Trigger::Reference,
        _ => return None,
    };
    let starts_word = before[..trigger_at]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{'));
    if !starts_word {
        return None;
    }
    let typed = &before[start..];
    if trigger == Trigger::Reference && !typed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(Query {
        trigger,
        typed: typed.to_owned(),
        range: trigger_at..caret,
    })
}

/// Characters a login (letters, digits, `-`) or a team (`org/team`) can hold.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/')
}

/// The people matching `typed`: logins starting with it first, then logins or names
/// containing it, each group in the given order, at most [`SHOWN`].
pub(crate) fn people(typed: &str, candidates: &[PersonCandidate]) -> Vec<Candidate> {
    let typed = typed.to_lowercase();
    let starts: Vec<&PersonCandidate> = candidates
        .iter()
        .filter(|person| person.login.to_lowercase().starts_with(&typed))
        .collect();
    let contains = candidates.iter().filter(|person| {
        !person.login.to_lowercase().starts_with(&typed)
            && (person.login.to_lowercase().contains(&typed)
                || person
                    .name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(&typed)))
    });
    starts
        .into_iter()
        .chain(contains)
        .take(SHOWN)
        .cloned()
        .map(Candidate::Person)
        .collect()
}

/// The issues and pull requests matching the typed digits (number starting with them), in
/// the given order (most recently updated first), at most [`SHOWN`].
pub(crate) fn references(typed: &str, candidates: &[ReferenceCandidate]) -> Vec<Candidate> {
    candidates
        .iter()
        .filter(|reference| reference.number.to_string().starts_with(typed))
        .take(SHOWN)
        .cloned()
        .map(Candidate::Reference)
        .collect()
}

/// GitHub's emoji shortcodes with their character, sorted by name: the Markdown renderer's
/// table (`lycoris-markdown/src/emoji.txt`, one `name emoji` pair per line).
const EMOJI_TABLE: &str = include_str!("../../../lycoris-markdown/src/emoji.txt");

/// How many characters of a shortcode must be typed before the list opens: a lone `:` is
/// punctuation far more often than an emoji.
const EMOJI_MIN_TYPED: usize = 2;

/// An emoji that can be inserted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmojiCandidate {
    /// The shortcode's name, without colons (`tada`).
    pub(crate) name: &'static str,
    /// The character (`🎉`).
    pub(crate) emoji: &'static str,
}

impl EmojiCandidate {
    /// What accepting it inserts, with the trailing space: `:tada: ` or `🎉 `.
    pub(crate) fn insertion(&self, unicode: bool) -> String {
        if unicode {
            format!("{} ", self.emoji)
        } else {
            format!(":{}: ", self.name)
        }
    }
}

/// Characters a shortcode's name holds (`+1`, `heavy_check_mark`, `t-rex`).
fn is_shortcode_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '+' | '-')
}

/// The word being completed in a commit message when the caret is at byte `caret` of
/// `text`: an `@` or `#` word as [`query_at`] finds it, or a `:` shortcode with at least
/// [`EMOJI_MIN_TYPED`] characters typed.
pub(crate) fn message_query_at(text: &str, caret: usize) -> Option<Query> {
    if let Some(query) = query_at(text, caret) {
        return Some(query);
    }
    let before = text.get(..caret)?;
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_shortcode_char(c))
        .last()
        .map_or(caret, |(index, _)| index);
    let colon = start.checked_sub(1)?;
    if before.as_bytes().get(colon) != Some(&b':') {
        return None;
    }
    let starts_word = before[..colon]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{'));
    let typed = &before[start..];
    if !starts_word || typed.len() < EMOJI_MIN_TYPED {
        return None;
    }
    Some(Query {
        trigger: Trigger::Emoji,
        typed: typed.to_owned(),
        range: colon..caret,
    })
}

/// The emoji whose name matches `typed`: names starting with it first, then names
/// containing it, each in name order, at most [`SHOWN`].
pub(crate) fn emoji(typed: &str) -> Vec<EmojiCandidate> {
    let entries = || {
        EMOJI_TABLE.lines().filter_map(|line| {
            let (name, emoji) = line.split_once(' ')?;
            Some(EmojiCandidate { name, emoji })
        })
    };
    let starts = entries().filter(|entry| entry.name.starts_with(typed));
    let contains =
        entries().filter(|entry| !entry.name.starts_with(typed) && entry.name.contains(typed));
    starts.chain(contains).take(SHOWN).collect()
}

/// The issues and pull requests of `repo` in the GitHub cache, most recently updated first,
/// for `#` completion. Reads the cache; blocks, so call it on a background thread.
pub(crate) fn cached_references(
    cache: &lycoris_store::CacheDb,
    repo: &lycoris_git::RemoteRepo,
) -> Vec<ReferenceCandidate> {
    let Ok(Some(id)) = cache.repo_id(&repo.host, &repo.owner, &repo.name) else {
        return Vec::new();
    };
    let mut found: Vec<(chrono::DateTime<chrono::Utc>, ReferenceCandidate)> = Vec::new();
    for pull in cache.pulls(id, None).unwrap_or_default() {
        found.push((
            pull.updated_at,
            ReferenceCandidate {
                number: u64::from(pull.number),
                title: pull.title,
                is_pull: true,
            },
        ));
    }
    for issue in cache.issues(id, None).unwrap_or_default() {
        found.push((
            issue.updated_at,
            ReferenceCandidate {
                number: u64::from(issue.number),
                title: issue.title,
                is_pull: false,
            },
        ));
    }
    found.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
    found.into_iter().map(|(_, reference)| reference).collect()
}

/// The byte range of `text` that inserting `insertion` for `query` replaces: the word, and
/// a space already after it so it is not doubled.
pub(crate) fn replaced_range(text: &str, query: &Query) -> Range<usize> {
    let end = if text[query.range.end..].starts_with(' ') {
        query.range.end + 1
    } else {
        query.range.end
    };
    query.range.start..end
}

/// The byte range of `text` accepting `candidate` replaces (the word, and a space already
/// after it so it is not doubled) and what goes there.
pub(crate) fn replacement(
    text: &str,
    query: &Query,
    candidate: &Candidate,
) -> (Range<usize>, String) {
    (replaced_range(text, query), candidate.insertion())
}

/// `text` after accepting `candidate`, and the caret after the insertion.
#[cfg(test)]
fn accept(text: &str, query: &Query, candidate: &Candidate) -> (String, usize) {
    let (range, insertion) = replacement(text, query, candidate);
    let mut out = text.to_owned();
    out.replace_range(range.clone(), &insertion);
    (out, range.start + insertion.len())
}

/// The UTF-16 range of a byte range of `text` (what GPUI's input handler takes).
pub(crate) fn utf16_range(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = text[..range.start].encode_utf16().count();
    start..start + text[range.clone()].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(login: &str, name: Option<&str>) -> PersonCandidate {
        PersonCandidate {
            login: login.to_owned(),
            name: name.map(str::to_owned),
            avatar_url: String::new(),
        }
    }

    #[test]
    fn a_trigger_must_begin_a_word() {
        let at = |text: &str| query_at(text, text.len());
        assert_eq!(
            at("thanks @mk"),
            Some(Query {
                trigger: Trigger::Person,
                typed: "mk".to_owned(),
                range: 7..10,
            })
        );
        assert_eq!(at("@").map(|q| q.typed), Some(String::new()));
        assert_eq!(
            at("(#12").map(|q| (q.trigger, q.typed)),
            Some((Trigger::Reference, "12".to_owned()))
        );
        assert_eq!(at("mail me@example"), None, "an address is not a mention");
        assert_eq!(at("issue#12"), None);
        assert_eq!(at("see #12a"), None, "references are digits");
        assert_eq!(at("done @mk "), None, "a space ends the word");
        assert_eq!(
            query_at("ü @a", 3),
            None,
            "a caret before the trigger completes nothing"
        );
        assert_eq!(
            query_at("ü", 1),
            None,
            "a caret inside a character completes nothing"
        );
    }

    #[test]
    fn logins_starting_with_the_text_come_first() {
        let candidates = [
            person("ana-mk", None),
            person("mkovac", Some("Marko Kovač")),
            person("octo", Some("Mk Tester")),
            person("zed", None),
        ];
        let logins: Vec<String> = people("Mk", &candidates)
            .iter()
            .map(|candidate| match candidate {
                Candidate::Person(person) => person.login.clone(),
                Candidate::Reference(_) => panic!("a person search found a reference"),
            })
            .collect();
        assert_eq!(logins, ["mkovac", "ana-mk", "octo"]);
        assert_eq!(people("", &candidates).len(), 4);
    }

    #[test]
    fn references_match_by_number_prefix() {
        let candidates: Vec<ReferenceCandidate> = [12, 120, 3, 1203]
            .iter()
            .map(|&number| ReferenceCandidate {
                number,
                title: format!("Item {number}"),
                is_pull: false,
            })
            .collect();
        let numbers: Vec<String> = references("12", &candidates)
            .iter()
            .map(Candidate::insertion)
            .collect();
        assert_eq!(numbers, ["#12 ", "#120 ", "#1203 "]);
    }

    #[test]
    fn accepting_replaces_the_word_and_keeps_the_rest() {
        let text = "cc @mk please";
        let query = query_at(text, 6).unwrap();
        let candidate = Candidate::Person(person("mkovac", None));
        let (out, caret) = accept(text, &query, &candidate);
        assert_eq!(out, "cc @mkovac please");
        assert_eq!(caret, "cc @mkovac ".len());
        let (end, _) = accept(
            "fixes #1",
            &query_at("fixes #1", 8).unwrap(),
            &Candidate::Reference(ReferenceCandidate {
                number: 12,
                title: String::new(),
                is_pull: true,
            }),
        );
        assert_eq!(end, "fixes #12 ");
        assert_eq!(utf16_range("ü @mk", &(3..6)), 2..5);
    }

    #[test]
    fn a_colon_word_completes_emoji_after_two_characters() {
        let at = |text: &str| message_query_at(text, text.len());
        assert_eq!(
            at("Ship it :tad"),
            Some(Query {
                trigger: Trigger::Emoji,
                typed: "tad".to_owned(),
                range: 8..12,
            })
        );
        assert_eq!(at("Ship it :t"), None, "one character is not enough");
        assert_eq!(at("at 12:30"), None, "a colon inside a word is punctuation");
        assert_eq!(at("Note:ab"), None);
        assert_eq!(
            at("fix @ali").map(|query| query.trigger),
            Some(Trigger::Person),
            "@ and # still complete in a commit message"
        );
    }

    #[test]
    fn emoji_names_starting_with_the_typed_text_come_first() {
        let found = emoji("tad");
        assert_eq!(
            found.first(),
            Some(&EmojiCandidate {
                name: "tada",
                emoji: "🎉"
            })
        );
        assert_eq!(found[0].insertion(false), ":tada: ");
        assert_eq!(found[0].insertion(true), "🎉 ");
        let rocket = emoji("ocket");
        assert!(rocket.iter().any(|entry| entry.name == "rocket"));
        assert_eq!(emoji("no_such_emoji_name"), []);
        assert!(emoji("a").len() <= SHOWN);
    }
}
