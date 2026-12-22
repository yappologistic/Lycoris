//! The filter field's language on the pull request list: GitHub's search qualifiers the
//! field completes ([`QUALIFIERS`], [`completions`]), what a loaded row can say about a
//! filter ([`PullFacts`]), and the local order of a `sort:` ([`order`]).
//!
//! GitHub's search is the truth for anything a row cannot judge (it sees every page, bodies
//! and comments, and every qualifier GitHub knows). The list uses the rows it holds in two
//! ways (the parsing and the rules are [`SearchQuery`]'s):
//!
//! - **Preview** ([`SearchQuery::may_match`]): between a keystroke and GitHub's answer the
//!   rows shown lose only those the filter certainly excludes. A term a row cannot judge
//!   keeps the row.
//! - **Local answer** ([`answers_locally`]): when the tab's whole list is loaded and every
//!   term is one the rows judge exactly, the filter is applied in the same frame and GitHub
//!   is not asked at all.

use std::cmp::Ordering;

use lycoris_github::{
    Facts, PullRow, PullState, RepoFilterOptions, ReviewDecision, RollupState, RowReview,
    SearchQuery, Sort, SortChoice, Verdict, quote_value,
};

/// The qualifiers the field completes, with what each one filters by.
pub(crate) const QUALIFIERS: &[(&str, &str)] = &[
    ("author:", "Who opened it"),
    ("assignee:", "Who it is assigned to"),
    ("label:", "A label it has"),
    ("milestone:", "Its milestone"),
    ("review:", "none, required, approved, changes_requested"),
    ("review-requested:", "Whose review is asked for"),
    ("reviewed-by:", "Who reviewed it"),
    ("draft:", "true or false"),
    ("status:", "Checks: success, failure, pending"),
    ("is:", "open, closed, merged, draft"),
    ("no:", "label, assignee, milestone"),
    ("linked:", "issue"),
    ("sort:", "The order"),
];

/// How many completions the field offers at once.
const MAX_COMPLETIONS: usize = 8;

/// The values the field completes and the menus offer that come from the data: the loaded
/// rows, and the repository's own lists once they were read
/// ([`Vocabulary::with_options`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vocabulary {
    /// Logins (authors, assignees, people who can be assigned), sorted, without duplicates.
    pub(crate) authors: Vec<String>,
    /// Label names, sorted, without duplicates.
    pub(crate) labels: Vec<String>,
    /// Milestone titles, as GitHub orders them.
    pub(crate) milestones: Vec<String>,
}

impl Vocabulary {
    /// The authors and labels of `rows`.
    pub(crate) fn of<'a>(rows: impl IntoIterator<Item = &'a PullRow>) -> Vocabulary {
        let mut vocabulary = Vocabulary::default();
        for row in rows {
            vocabulary
                .authors
                .extend(row.author.as_ref().map(|author| author.login.clone()));
            vocabulary
                .labels
                .extend(row.labels.iter().map(|label| label.name.clone()));
        }
        vocabulary.tidy();
        vocabulary
    }

    /// Adds the repository's labels, milestones and people.
    pub(crate) fn with_options(mut self, options: &RepoFilterOptions) -> Vocabulary {
        self.authors
            .extend(options.people.iter().map(|user| user.login.clone()));
        self.labels
            .extend(options.labels.iter().map(|label| label.name.clone()));
        for milestone in &options.milestones {
            if !self.milestones.contains(&milestone.title) {
                self.milestones.push(milestone.title.clone());
            }
        }
        self.tidy();
        self
    }

    fn tidy(&mut self) {
        for list in [&mut self.authors, &mut self.labels] {
            list.sort_by_key(|value| value.to_lowercase());
            list.dedup();
        }
    }
}

/// One completion: what the menu shows and the whole filter text after accepting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Completion {
    /// The completed word (`author:`, `label:bug`).
    pub(crate) label: String,
    /// A hint beside qualifier names.
    pub(crate) detail: Option<&'static str>,
    /// The filter text with the last word replaced.
    pub(crate) text: String,
}

/// The completions for the last word of `text` (the caret sits at the end while typing): the
/// qualifier names it starts, or the values of the qualifier it names. Nothing once the text
/// ends in a space, and nothing for a word that is already complete.
pub(crate) fn completions(text: &str, vocabulary: &Vocabulary) -> Vec<Completion> {
    let start = text.rfind(char::is_whitespace).map_or(0, |index| {
        index + text[index..].chars().next().map_or(1, char::len_utf8)
    });
    let (head, word) = text.split_at(start);
    let (negation, bare) = match word.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", word),
    };
    if bare.is_empty() {
        return Vec::new();
    }
    let complete = |completed: String, detail| Completion {
        label: completed.clone(),
        detail,
        text: format!("{head}{negation}{completed}"),
    };
    let lower = bare.to_lowercase();
    let Some((key, prefix)) = lower.split_once(':') else {
        return QUALIFIERS
            .iter()
            .filter(|(name, _)| name.starts_with(&lower))
            .map(|(name, detail)| complete((*name).to_owned(), Some(*detail)))
            .take(MAX_COMPLETIONS)
            .collect();
    };
    let prefix = prefix.trim_start_matches('"');
    let fixed = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    let people = || {
        std::iter::once("@me".to_owned())
            .chain(vocabulary.authors.iter().cloned())
            .collect()
    };
    let values: Vec<String> = match key {
        "author" | "assignee" | "review-requested" | "reviewed-by" => people(),
        "label" => vocabulary.labels.clone(),
        "milestone" => vocabulary.milestones.clone(),
        "review" => fixed(&["none", "required", "approved", "changes_requested"]),
        "draft" => fixed(&["true", "false"]),
        "status" => fixed(&["success", "failure", "pending"]),
        "is" => fixed(&["open", "closed", "merged", "unmerged", "draft"]),
        "no" => fixed(&["label", "assignee", "milestone"]),
        "linked" => fixed(&["issue"]),
        "sort" => Sort::ALL
            .iter()
            .map(|sort| sort.word().to_owned())
            .collect(),
        _ => Vec::new(),
    };
    values
        .into_iter()
        .filter(|value| {
            let value = value.to_lowercase();
            value.starts_with(prefix) && value != prefix
        })
        .map(|value| complete(format!("{key}:{}", quote_value(&value)), None))
        .take(MAX_COMPLETIONS)
        .collect()
}

/// What a loaded pull request row says about a filter's terms.
///
/// A row carries its first ten labels and its reviewers, but not its assignees, milestone
/// or linked issues: terms about those are [`Verdict::Unknown`], left to GitHub.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PullFacts<'a> {
    /// The row.
    pub(crate) row: &'a PullRow,
    /// The signed-in login `@me` stands for, when known.
    pub(crate) viewer: Option<&'a str>,
}

impl PullFacts<'_> {
    /// The login `value` names: the viewer's for `@me`.
    fn login<'v>(&'v self, value: &'v str) -> Option<&'v str> {
        if value == "@me" {
            self.viewer
        } else {
            Some(value)
        }
    }

    /// Whether `value` names a reviewer whose review is (`asked`) or is no longer asked for.
    /// The row's reviewers leave teams' members out, so a miss is not a no.
    fn reviewer(&self, value: &str, asked: bool) -> Verdict {
        let Some(login) = self.login(value) else {
            return Verdict::Unknown;
        };
        let found = self.row.reviewers.iter().any(|reviewer| {
            reviewer.login.eq_ignore_ascii_case(login)
                && (reviewer.review == RowReview::Requested) == asked
        });
        if found {
            Verdict::Holds
        } else {
            Verdict::Unknown
        }
    }
}

impl Facts for PullFacts<'_> {
    fn qualifier(&self, key: &str, value: &str) -> Verdict {
        let row = self.row;
        match key {
            "author" => match self.login(value) {
                Some(login) => Verdict::of(
                    row.author
                        .as_ref()
                        .is_some_and(|author| author.login.eq_ignore_ascii_case(login)),
                ),
                None => Verdict::Unknown,
            },
            "label" => {
                let has = row
                    .labels
                    .iter()
                    .any(|label| label.name.eq_ignore_ascii_case(value));
                let partial =
                    usize::try_from(row.label_count).unwrap_or(usize::MAX) > row.labels.len();
                match (has, partial) {
                    (true, _) => Verdict::Holds,
                    (false, true) => Verdict::Unknown,
                    (false, false) => Verdict::Fails,
                }
            }
            "no" if value == "label" => Verdict::of(row.label_count == 0),
            "draft" => match value {
                "true" => Verdict::of(row.draft),
                "false" => Verdict::of(!row.draft),
                _ => Verdict::Unknown,
            },
            "is" | "state" | "type" => match value {
                "pr" => Verdict::Holds,
                "issue" => Verdict::Fails,
                "open" => Verdict::of(row.state == PullState::Open),
                "closed" => Verdict::of(row.state != PullState::Open),
                "merged" => Verdict::of(row.state == PullState::Merged),
                "unmerged" => Verdict::of(row.state != PullState::Merged),
                "draft" => Verdict::of(row.draft),
                _ => Verdict::Unknown,
            },
            "review" => match value {
                "none" => Verdict::of(row.review_decision.is_none()),
                "required" => {
                    Verdict::of(row.review_decision == Some(ReviewDecision::ReviewRequired))
                }
                "approved" => Verdict::of(row.review_decision == Some(ReviewDecision::Approved)),
                "changes_requested" => {
                    Verdict::of(row.review_decision == Some(ReviewDecision::ChangesRequested))
                }
                _ => Verdict::Unknown,
            },
            "status" => match (row.checks, value) {
                (Some(checks), "pending") => Verdict::of(checks.state == RollupState::Pending),
                (Some(checks), "success") => Verdict::of(checks.state == RollupState::Success),
                (Some(checks), "failure") => Verdict::of(checks.state == RollupState::Failure),
                _ => Verdict::Unknown,
            },
            "review-requested" | "user-review-requested" => self.reviewer(value, true),
            "reviewed-by" => self.reviewer(value, false),
            "base" => Verdict::of(row.base.eq_ignore_ascii_case(value)),
            "head" => Verdict::of(row.head.eq_ignore_ascii_case(value)),
            _ => Verdict::Unknown,
        }
    }

    fn shows(&self, word: &str) -> bool {
        let row = self.row;
        let number = word.strip_prefix('#').unwrap_or(word);
        row.number.to_string() == number
            || row.title.to_lowercase().contains(word)
            || row.head.to_lowercase().contains(word)
            || row
                .author
                .as_ref()
                .is_some_and(|author| author.login.to_lowercase().contains(word))
    }
}

/// How a `sort:` the rows can apply themselves orders two rows; `None` for an order only
/// GitHub knows (best match, reactions).
pub(crate) fn order(sort: Sort) -> Option<fn(&PullRow, &PullRow) -> Ordering> {
    Some(match sort {
        Sort::Newest => |a, b| b.created_at.cmp(&a.created_at),
        Sort::Oldest => |a, b| a.created_at.cmp(&b.created_at),
        Sort::MostCommented => |a, b| b.comments.cmp(&a.comments),
        Sort::LeastCommented => |a, b| a.comments.cmp(&b.comments),
        Sort::RecentlyUpdated => |a, b| b.updated_at.cmp(&a.updated_at),
        Sort::LeastRecentlyUpdated => |a, b| a.updated_at.cmp(&b.updated_at),
        Sort::BestMatch | Sort::MostReactions => return None,
    })
}

/// Whether the loaded `rows`, when they are the tab's whole list, answer `query` exactly: it
/// names no state of its own (the tab's rows hold one state only), every term is one each
/// row judges ([`SearchQuery::decides`]), and its order is one the rows can apply. An empty
/// query is not a filter and needs no answer.
pub(crate) fn answers_locally<'a>(
    query: &SearchQuery,
    rows: impl IntoIterator<Item = &'a PullRow>,
    viewer: Option<&str>,
) -> bool {
    if query.is_empty() || query.state().is_some() {
        return false;
    }
    let sortable = match query.sort() {
        SortChoice::Default => true,
        SortChoice::Menu(sort) => order(sort).is_some(),
        SortChoice::Other(_) => false,
    };
    sortable
        && rows
            .into_iter()
            .all(|row| query.decides(&PullFacts { row, viewer }).is_some())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};
    use lycoris_github::{Actor, Label, RepoRef};

    use super::*;

    fn row(number: u64, title: &str, author: &str, labels: &[&str]) -> PullRow {
        PullRow {
            id: format!("PR_{number}"),
            repo: RepoRef::new("octo-org", "hello"),
            number,
            title: title.to_owned(),
            state: PullState::Open,
            draft: false,
            url: String::new(),
            author: Some(Actor {
                login: author.to_owned(),
                avatar_url: String::new(),
                is_bot: false,
            }),
            base: "main".to_owned(),
            head: "topic".to_owned(),
            head_sha: "0".repeat(40),
            head_repo: Some(RepoRef::new("octo-org", "hello")),
            maintainer_can_modify: false,
            created_at: Utc.timestamp_opt(1_764_000_000, 0).unwrap(),
            updated_at: Utc.timestamp_opt(1_764_000_000, 0).unwrap(),
            review_decision: Some(ReviewDecision::ReviewRequired),
            comments: 0,
            labels: labels
                .iter()
                .map(|name| Label {
                    name: (*name).to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                })
                .collect(),
            label_count: labels.len() as u64,
            reviewers: Vec::new(),
            checks: None,
            diffstat: None,
            stack: None,
        }
    }

    fn vocabulary() -> Vocabulary {
        Vocabulary::of(&[
            row(1, "a", "mkovac", &["bug", "good first issue"]),
            row(2, "b", "Ines", &["bug"]),
        ])
    }

    fn labels(text: &str) -> Vec<String> {
        completions(text, &vocabulary())
            .into_iter()
            .map(|completion| completion.label)
            .collect()
    }

    fn matches(row: &PullRow, text: &str) -> bool {
        SearchQuery::parse(text).may_match(&PullFacts {
            row,
            viewer: Some("mkovac"),
        })
    }

    fn decides(row: &PullRow, text: &str) -> Option<bool> {
        SearchQuery::parse(text).decides(&PullFacts {
            row,
            viewer: Some("mkovac"),
        })
    }

    #[test]
    fn the_vocabulary_is_sorted_and_unique() {
        let vocabulary = vocabulary();
        assert_eq!(vocabulary.authors, ["Ines", "mkovac"]);
        assert_eq!(vocabulary.labels, ["bug", "good first issue"]);
    }

    #[test]
    fn a_partial_word_completes_to_qualifier_names() {
        assert_eq!(labels("fetch a"), ["author:", "assignee:"]);
        assert_eq!(labels("D"), ["draft:"]);
        assert_eq!(
            completions("fetch -la", &vocabulary())[0].text,
            "fetch -label:",
            "the negation and the words before stay"
        );
        assert_eq!(
            labels("fetch "),
            Vec::<String>::new(),
            "nothing after a space"
        );
        assert_eq!(labels(""), Vec::<String>::new());
        assert_eq!(labels("zz"), Vec::<String>::new());
    }

    #[test]
    fn a_qualifier_completes_to_its_values() {
        assert_eq!(
            labels("author:"),
            ["author:@me", "author:Ines", "author:mkovac"]
        );
        assert_eq!(labels("author:m"), ["author:mkovac"]);
        assert_eq!(labels("label:go"), ["label:\"good first issue\""]);
        assert_eq!(labels("review:c"), ["review:changes_requested"]);
        assert_eq!(
            labels("is:"),
            [
                "is:open",
                "is:closed",
                "is:merged",
                "is:unmerged",
                "is:draft"
            ]
        );
        assert_eq!(labels("status:f"), ["status:failure"]);
        assert_eq!(
            labels("sort:created"),
            ["sort:created-desc", "sort:created-asc"]
        );
        assert!(labels("draft:true").is_empty(), "already complete");
        assert!(labels("milestone:").is_empty(), "no milestone is known yet");
        assert!(labels("involves:").is_empty(), "not a completed qualifier");
    }

    #[test]
    fn the_repositorys_lists_join_the_vocabulary() {
        let options = RepoFilterOptions {
            labels: vec![Label {
                name: "docs".to_owned(),
                color: "0075ca".to_owned(),
                description: None,
            }],
            ..RepoFilterOptions::default()
        };
        let vocabulary = vocabulary().with_options(&options);
        assert_eq!(vocabulary.labels, ["bug", "docs", "good first issue"]);
    }

    #[test]
    fn loaded_rows_match_words_and_known_qualifiers() {
        let bug = row(
            418,
            "Back off fetches",
            "mkovac",
            &["bug", "good first issue"],
        );
        assert!(matches(&bug, ""));
        assert!(matches(&bug, "fetches #418"));
        assert!(matches(&bug, "FETCH author:MKOVAC"));
        assert!(matches(&bug, "author:@me"));
        assert!(matches(&bug, "label:\"good first issue\" is:open"));
        assert!(!matches(&bug, "label:docs"));
        assert!(!matches(&bug, "-label:bug"));
        assert!(!matches(&bug, "no:label"));
        assert!(!matches(&bug, "draft:true"));
        assert!(!matches(&bug, "review:approved"));
        assert!(matches(&bug, "review:required"));
        assert!(
            matches(&bug, "milestone:v2"),
            "what a row does not carry waits for the server"
        );
        assert!(!matches(&bug, "scheduler"));
    }

    #[test]
    fn a_row_decides_only_what_it_carries_in_full() {
        let mut bug = row(418, "Back off fetches", "mkovac", &["bug"]);
        assert_eq!(decides(&bug, "label:bug author:@me"), Some(true));
        assert_eq!(decides(&bug, "label:docs"), Some(false));
        assert_eq!(decides(&bug, "label:bug,docs"), Some(true), "either label");
        assert_eq!(decides(&bug, "assignee:mkovac"), None);
        assert_eq!(decides(&bug, "status:success"), None, "no checks to read");
        assert_eq!(decides(&bug, "fetches"), None, "GitHub searches bodies too");
        // More labels than the row carries: a label it does not show may still be there.
        bug.label_count = 12;
        assert_eq!(decides(&bug, "label:docs"), None);
        assert_eq!(decides(&bug, "label:bug"), Some(true));
    }

    #[test]
    fn a_whole_list_answers_a_filter_its_rows_decide() {
        let rows = [
            row(1, "a", "mkovac", &["bug"]),
            row(2, "b", "Ines", &["docs"]),
        ];
        let local = |text: &str| answers_locally(&SearchQuery::parse(text), &rows, None);
        assert!(local("label:bug"));
        assert!(local("-label:bug draft:false sort:created-asc"));
        assert!(!local(""), "nothing to answer");
        assert!(
            !local("label:bug is:closed"),
            "another state is another list"
        );
        assert!(!local("label:bug sort:reactions-desc"));
        assert!(!local("author:@me"), "the viewer is not known");
        assert!(!local("milestone:v2"));
        assert!(!local("label:bug fetch"));
    }

    #[test]
    fn rows_order_by_what_they_carry() {
        let mut old = row(1, "old", "mkovac", &[]);
        old.created_at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        old.comments = 9;
        let new = row(2, "new", "mkovac", &[]);
        let sorted = |sort: Sort| {
            let mut rows = [&new, &old];
            rows.sort_by(|a, b| order(sort).unwrap()(a, b));
            rows.map(|row| row.number)
        };
        assert_eq!(sorted(Sort::Newest), [2, 1]);
        assert_eq!(sorted(Sort::Oldest), [1, 2]);
        assert_eq!(sorted(Sort::MostCommented), [1, 2]);
        assert_eq!(sorted(Sort::LeastCommented), [2, 1]);
        assert!(order(Sort::BestMatch).is_none());
    }
}
