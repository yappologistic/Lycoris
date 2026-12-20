//! What the search field offers while a query is typed: the preset queries, and completions
//! for the word being typed (qualifier names, then values for the qualifier).
//!
//! Pure functions over text: the screen supplies the values it knows ([`Values`]). The
//! query text itself is GitHub's search syntax, read and written through
//! `lycoris_github::SearchQuery`, never a syntax of its own.

use lycoris_github::{SearchQuery, quote_value};

/// A query offered as a button above the results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preset {
    /// Open issues assigned to the signed-in user.
    Assigned,
    /// Open issues the signed-in user opened.
    Created,
    /// Open issues that mention the signed-in user.
    Mentioned,
    /// Open pull requests the signed-in user opened.
    MyPullRequests,
}

impl Preset {
    /// Every preset, in the order shown: "My issues", then "My pull requests".
    pub(crate) const ALL: [Preset; 4] = [
        Preset::Assigned,
        Preset::Created,
        Preset::Mentioned,
        Preset::MyPullRequests,
    ];

    /// The button's label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Preset::Assigned => "Assigned to me",
            Preset::Created => "Created by me",
            Preset::Mentioned => "Mentioning me",
            Preset::MyPullRequests => "My pull requests",
        }
    }

    /// The query the preset writes into the field, most recently updated first.
    pub(crate) fn query(self) -> String {
        let (kind, who) = match self {
            Preset::Assigned => ("issue", "assignee"),
            Preset::Created => ("issue", "author"),
            Preset::Mentioned => ("issue", "mentions"),
            Preset::MyPullRequests => ("pr", "author"),
        };
        let mut query = SearchQuery::parse("");
        query.toggle("is", kind);
        query.toggle("is", "open");
        query.set(who, Some("@me"));
        query.set("archived", Some("false"));
        query.set("sort", Some("updated-desc"));
        query.to_string()
    }

    /// The preset `text` is, when it was not edited since (ignoring surrounding space).
    pub(crate) fn of(text: &str) -> Option<Preset> {
        let text = text.trim();
        Preset::ALL
            .into_iter()
            .find(|preset| preset.query() == text)
    }
}

/// A suggestion for the word being typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Completion {
    /// What replaces the word: a qualifier name ending in `:`, or a whole qualifier
    /// followed by a space.
    pub(crate) insert: String,
    /// What the row says beside it.
    pub(crate) detail: &'static str,
}

/// The values the screen knows for the qualifiers that take them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Values {
    /// Logins: the people of the lists and results in memory.
    pub(crate) people: Vec<String>,
    /// Label names of the repositories in memory.
    pub(crate) labels: Vec<String>,
    /// The added repositories on GitHub, as `owner/name`.
    pub(crate) repositories: Vec<String>,
}

/// The qualifiers the field completes, with what each means.
const QUALIFIERS: [(&str, &str); 7] = [
    ("is:", "Issue or pull request, and its state"),
    ("author:", "Opened by"),
    ("assignee:", "Assigned to"),
    ("involves:", "Author, assignee, mention or commenter"),
    ("label:", "Has the label"),
    ("repo:", "In one repository"),
    ("org:", "In an organization's or user's repositories"),
];

const KINDS: [(&str, &str); 6] = [
    ("issue", "Issues"),
    ("pr", "Pull requests"),
    ("open", "Open"),
    ("closed", "Closed"),
    ("merged", "Merged pull requests"),
    ("draft", "Draft pull requests"),
];

/// The word of `text` the cursor ends: empty after a space.
fn last_word(text: &str) -> &str {
    if text.ends_with(char::is_whitespace) {
        ""
    } else {
        text.split_whitespace().next_back().unwrap_or("")
    }
}

/// Suggestions for the last word of `text`: qualifier names while a bare word is typed
/// (none for an empty word: the field is not a menu), then the qualifier's values. Values
/// that start with what was typed come before those that only contain it. At most `limit`.
pub(crate) fn complete(text: &str, values: &Values, limit: usize) -> Vec<Completion> {
    let word = last_word(text);
    if word.is_empty() {
        return Vec::new();
    }
    let lower = word.to_lowercase();
    let Some((key, typed)) = lower.split_once(':') else {
        return QUALIFIERS
            .iter()
            .filter(|(name, _)| name.starts_with(&lower))
            .take(limit)
            .map(|(name, detail)| Completion {
                insert: (*name).to_owned(),
                detail,
            })
            .collect();
    };
    // `-label:bug` excludes; it completes like `label:`.
    let name = word.split_once(':').map_or(key, |(name, _)| name);
    let me = || std::iter::once(("@me".to_owned(), "You"));
    let candidates: Vec<(String, &'static str)> = match key.trim_start_matches('-') {
        "is" => KINDS
            .iter()
            .map(|(value, detail)| ((*value).to_owned(), *detail))
            .collect(),
        "author" | "assignee" | "involves" => me()
            .chain(values.people.iter().map(|login| (login.clone(), "Person")))
            .collect(),
        "label" => values
            .labels
            .iter()
            .map(|label| (label.clone(), "Label"))
            .collect(),
        "repo" => values
            .repositories
            .iter()
            .map(|repository| (repository.clone(), "Repository"))
            .collect(),
        "org" => {
            let mut owners: Vec<String> = values
                .repositories
                .iter()
                .filter_map(|repository| repository.split_once('/'))
                .map(|(owner, _)| owner.to_owned())
                .collect();
            owners.sort_unstable();
            owners.dedup();
            owners.into_iter().map(|owner| (owner, "Owner")).collect()
        }
        _ => Vec::new(),
    };
    let typed = typed.trim_matches('"');
    let rank = |value: &str| {
        let value = value.to_lowercase();
        if value.starts_with(typed) {
            Some(0)
        } else {
            value.contains(typed).then_some(1)
        }
    };
    let mut ranked: Vec<(u8, String, &'static str)> = candidates
        .into_iter()
        .filter_map(|(value, detail)| Some((rank(&value)?, value, detail)))
        .collect();
    // Stable: values keep the order the screen gave them within a rank.
    ranked.sort_by_key(|(rank, ..)| *rank);
    ranked
        .into_iter()
        // A value already typed in full is not a suggestion.
        .filter(|(_, value, _)| value.to_lowercase() != typed)
        .take(limit)
        .map(|(_, value, detail)| Completion {
            insert: format!("{name}:{} ", quote_value(&value)),
            detail,
        })
        .collect()
}

/// `text` with its last word replaced by `completion`.
pub(crate) fn apply(text: &str, completion: &Completion) -> String {
    let word = last_word(text);
    let kept = &text[..text.len() - word.len()];
    format!("{kept}{}", completion.insert)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> Values {
        Values {
            people: vec!["grace".to_owned(), "monalisa".to_owned()],
            labels: vec!["bug".to_owned(), "good first issue".to_owned()],
            repositories: vec!["ada/widgets".to_owned(), "octo-org/hello-world".to_owned()],
        }
    }

    fn inserts(text: &str) -> Vec<String> {
        complete(text, &values(), 8)
            .into_iter()
            .map(|completion| completion.insert)
            .collect()
    }

    #[test]
    fn presets_are_queries_in_githubs_syntax_and_are_recognized_until_edited() {
        assert_eq!(
            Preset::Assigned.query(),
            "is:issue is:open assignee:@me archived:false sort:updated-desc"
        );
        assert_eq!(
            Preset::MyPullRequests.query(),
            "is:pr is:open author:@me archived:false sort:updated-desc"
        );
        for preset in Preset::ALL {
            assert_eq!(Preset::of(&format!(" {} ", preset.query())), Some(preset));
            assert_eq!(Preset::of(&format!("{} crash", preset.query())), None);
        }
    }

    #[test]
    fn a_bare_word_completes_to_the_qualifiers_it_starts() {
        assert_eq!(inserts("a"), ["author:", "assignee:"]);
        assert_eq!(inserts("crash i"), ["is:", "involves:"]);
        assert_eq!(inserts("crash "), Vec::<String>::new(), "no word, no menu");
        assert_eq!(inserts(""), Vec::<String>::new());
        assert_eq!(inserts("zebra"), Vec::<String>::new());
    }

    #[test]
    fn each_qualifier_completes_its_values() {
        assert_eq!(inserts("is:p"), ["is:pr ", "is:open "], "starts-with first");
        assert_eq!(
            inserts("author:"),
            ["author:@me ", "author:grace ", "author:monalisa "]
        );
        assert_eq!(inserts("involves:mo"), ["involves:monalisa "]);
        assert_eq!(inserts("assignee:@"), ["assignee:@me "]);
        assert_eq!(
            inserts("label:"),
            ["label:bug ", "label:\"good first issue\" "],
            "a value with spaces is quoted"
        );
        assert_eq!(inserts("label:\"good"), ["label:\"good first issue\" "]);
        assert_eq!(inserts("repo:wid"), ["repo:ada/widgets "]);
        assert_eq!(inserts("org:"), ["org:ada ", "org:octo-org "]);
        assert_eq!(inserts("-label:b"), ["-label:bug "], "an exclusion too");
        assert_eq!(inserts("is:open"), Vec::<String>::new(), "already typed");
        assert_eq!(inserts("milestone:"), Vec::<String>::new(), "not completed");
    }

    #[test]
    fn a_completion_replaces_only_the_word_being_typed() {
        let completion = &complete("is:open auth", &values(), 8)[0];
        assert_eq!(apply("is:open auth", completion), "is:open author:");
        let completion = &complete("is:open author:gr", &values(), 8)[0];
        assert_eq!(
            apply("is:open author:gr", completion),
            "is:open author:grace "
        );
    }
}
