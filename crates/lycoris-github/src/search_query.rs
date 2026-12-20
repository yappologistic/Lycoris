//! [`SearchQuery`]: GitHub's issue and pull request search syntax as editable data, so a
//! filter field and a row of filter menus can show the same query: a menu reads which
//! qualifiers the text holds, and picking an entry edits the text.
//!
//! # Syntax (docs.github.com, "Searching issues and pull requests", read 2026-12-05)
//!
//! A query is terms separated by whitespace. A term is free text (`crash`, `"exact phrase"`)
//! or a qualifier `key:value`, negated with a leading `-` (`-label:bug`). A value with spaces
//! is quoted (`label:"good first issue"`); a comma between values means any of them
//! (`label:bug,"help wanted"`); repeating a qualifier means all of them. `@me` stands for the
//! signed-in user. `sort:` orders the results ([`Sort`]). The advanced syntax adds `AND`, `OR`
//! and parentheses ([`SearchQuery::is_advanced`]).
//!
//! # Lossless
//!
//! Parsing never fails and keeps every term as typed: [`SearchQuery::parse`] followed by
//! `to_string` gives the text back with single spaces between terms, and a qualifier this
//! module has no accessor for (`created:>2026-01-01`, `field.priority:high`) passes through
//! every edit untouched and in place. Property tests in this file hold both.
//!
//! # Matching rows already loaded
//!
//! [`SearchQuery::may_match`] and [`SearchQuery::decides`] evaluate a query against anything
//! that implements [`Facts`] (a list row), with three answers per term ([`Verdict`]): a list
//! narrows its loaded rows in the frame of the keystroke with the first, and knows from the
//! second when the loaded rows answer the query exactly, so GitHub need not be asked.
//!
//! Pure data; no I/O.

use std::fmt;

/// One term of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// `key:value`, possibly negated.
    Qualifier(Qualifier),
    /// Free text as typed: a word, or a quoted phrase with its quotes.
    Text(String),
}

impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Term::Qualifier(qualifier) => qualifier.fmt(f),
            Term::Text(text) => f.write_str(text),
        }
    }
}

/// A qualifier as typed: `label:"good first issue"`, `-author:octocat`, `sort:created-asc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qualifier {
    negated: bool,
    /// The key as typed (`Label` stays `Label`); compared without case.
    key: String,
    /// Everything after the colon as typed, quotes included.
    raw: String,
}

impl Qualifier {
    /// `key:value`, with `value` quoted when it needs to be ([`quote_value`]).
    pub fn new(key: &str, value: &str) -> Qualifier {
        Qualifier {
            negated: false,
            key: key.to_owned(),
            raw: quote_value(value),
        }
    }

    /// `-key:value`.
    pub fn excluding(key: &str, value: &str) -> Qualifier {
        Qualifier {
            negated: true,
            ..Qualifier::new(key, value)
        }
    }

    /// Whether the term starts with `-`.
    pub fn is_negated(&self) -> bool {
        self.negated
    }

    /// The key as typed.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Whether the key is `key`, without case.
    pub fn is(&self, key: &str) -> bool {
        self.key.eq_ignore_ascii_case(key)
    }

    /// The value without its quotes (`good first issue`); a comma list stays whole.
    pub fn value(&self) -> String {
        self.raw.replace('"', "")
    }

    /// The values a comma separates (any of them matches), each without its quotes. A comma
    /// inside quotes belongs to its value. Empty values are left out.
    pub fn values(&self) -> Vec<String> {
        let mut values = Vec::new();
        let mut value = String::new();
        let mut quoted = false;
        for ch in self.raw.chars() {
            match ch {
                '"' => quoted = !quoted,
                ',' if !quoted => values.push(std::mem::take(&mut value)),
                ch => value.push(ch),
            }
        }
        values.push(value);
        values.retain(|value| !value.is_empty());
        values
    }

    /// Whether the qualifier names exactly `value` (one value, compared without case).
    fn names(&self, value: &str) -> bool {
        let values = self.values();
        matches!(values.as_slice(), [only] if only.eq_ignore_ascii_case(value))
    }
}

impl fmt::Display for Qualifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negated {
            f.write_str("-")?;
        }
        write!(f, "{}:{}", self.key, self.raw)
    }
}

/// `value` as a qualifier value: quoted when it holds whitespace, a comma or a parenthesis
/// (GitHub's search groups with parentheses, so `label:area(ui)` would not name the label
/// `area(ui)`). Double quotes inside are dropped, since the syntax has no escape for them.
pub fn quote_value(value: &str) -> String {
    let clean = value.replace('"', "");
    if clean
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, ',' | '(' | ')'))
    {
        format!("\"{clean}\"")
    } else {
        clean
    }
}

/// Which items a query asks for by state (`is:open`, `state:closed`, `is:merged`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateFilter {
    /// Open items.
    Open,
    /// Closed items; for pull requests, merged ones too.
    Closed,
    /// Merged pull requests.
    Merged,
    /// Pull requests closed without merging, and open ones.
    Unmerged,
}

impl StateFilter {
    /// The value after `is:`.
    pub fn word(self) -> &'static str {
        match self {
            StateFilter::Open => "open",
            StateFilter::Closed => "closed",
            StateFilter::Merged => "merged",
            StateFilter::Unmerged => "unmerged",
        }
    }

    /// The state a term names: `is:` and `state:` with a state word, without case.
    fn of(qualifier: &Qualifier) -> Option<StateFilter> {
        if qualifier.negated || !(qualifier.is("is") || qualifier.is("state")) {
            return None;
        }
        let value = qualifier.value().to_ascii_lowercase();
        match value.as_str() {
            "open" => Some(StateFilter::Open),
            "closed" => Some(StateFilter::Closed),
            "merged" if qualifier.is("is") => Some(StateFilter::Merged),
            "unmerged" if qualifier.is("is") => Some(StateFilter::Unmerged),
            _ => None,
        }
    }
}

/// The orders github.com's Sort menu offers, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sort {
    /// Most recently created first (`sort:created-desc`), github.com's default.
    Newest,
    /// Oldest first (`sort:created-asc`).
    Oldest,
    /// Most comments first (`sort:comments-desc`).
    MostCommented,
    /// Fewest comments first (`sort:comments-asc`).
    LeastCommented,
    /// Most recently updated first (`sort:updated-desc`), the order Lycoris lists in.
    RecentlyUpdated,
    /// Least recently updated first (`sort:updated-asc`).
    LeastRecentlyUpdated,
    /// GitHub's relevance to the free text (`sort:relevance-desc`).
    BestMatch,
    /// Most reactions of any kind first (`sort:reactions-desc`).
    MostReactions,
}

impl Sort {
    /// Every order, as the menu lists them.
    pub const ALL: [Sort; 8] = [
        Sort::Newest,
        Sort::Oldest,
        Sort::MostCommented,
        Sort::LeastCommented,
        Sort::RecentlyUpdated,
        Sort::LeastRecentlyUpdated,
        Sort::BestMatch,
        Sort::MostReactions,
    ];

    /// The menu's words.
    pub fn label(self) -> &'static str {
        match self {
            Sort::Newest => "Newest",
            Sort::Oldest => "Oldest",
            Sort::MostCommented => "Most commented",
            Sort::LeastCommented => "Least commented",
            Sort::RecentlyUpdated => "Recently updated",
            Sort::LeastRecentlyUpdated => "Least recently updated",
            Sort::BestMatch => "Best match",
            Sort::MostReactions => "Most reactions",
        }
    }

    /// The value after `sort:`.
    pub fn word(self) -> &'static str {
        match self {
            Sort::Newest => "created-desc",
            Sort::Oldest => "created-asc",
            Sort::MostCommented => "comments-desc",
            Sort::LeastCommented => "comments-asc",
            Sort::RecentlyUpdated => "updated-desc",
            Sort::LeastRecentlyUpdated => "updated-asc",
            Sort::BestMatch => "relevance-desc",
            Sort::MostReactions => "reactions-desc",
        }
    }

    /// The order a `sort:` value names; the short forms (`created`, `updated`, `comments`,
    /// `relevance`, `reactions`) mean descending, as GitHub reads them. `None` for an order
    /// the menu does not offer (`reactions-+1`, `interactions`).
    pub fn from_word(word: &str) -> Option<Sort> {
        let word = word.to_ascii_lowercase();
        Some(match word.as_str() {
            "created" | "created-desc" => Sort::Newest,
            "created-asc" => Sort::Oldest,
            "comments" | "comments-desc" => Sort::MostCommented,
            "comments-asc" => Sort::LeastCommented,
            "updated" | "updated-desc" => Sort::RecentlyUpdated,
            "updated-asc" => Sort::LeastRecentlyUpdated,
            "relevance" | "relevance-desc" => Sort::BestMatch,
            "reactions" | "reactions-desc" => Sort::MostReactions,
            _ => return None,
        })
    }
}

/// What a query says about ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SortChoice {
    /// No `sort:` term: the caller's default order.
    Default,
    /// One of the menu's orders.
    Menu(Sort),
    /// A `sort:` value the menu does not offer; only GitHub can apply it.
    Other(String),
}

/// How one term of a query stands for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The row satisfies the term.
    Holds,
    /// The row cannot satisfy the term.
    Fails,
    /// The row does not carry what the term asks about; only GitHub can tell.
    Unknown,
}

impl Verdict {
    /// `Holds` when `holds`, else `Fails`.
    pub fn of(holds: bool) -> Verdict {
        if holds {
            Verdict::Holds
        } else {
            Verdict::Fails
        }
    }

    fn negate(self) -> Verdict {
        match self {
            Verdict::Holds => Verdict::Fails,
            Verdict::Fails => Verdict::Holds,
            Verdict::Unknown => Verdict::Unknown,
        }
    }
}

/// What a row can say about a query's terms.
pub trait Facts {
    /// Whether the row satisfies `key:value`. `key` and `value` arrive lowercased, `value`
    /// without quotes and never a comma list (each value is asked on its own).
    /// [`Verdict::Unknown`] for a key or value the row cannot judge.
    fn qualifier(&self, key: &str, value: &str) -> Verdict;

    /// Whether the row shows `word` (lowercased, without quotes) in the text a list has:
    /// title, number, author. GitHub also searches bodies and comments, so this only ever
    /// narrows a preview.
    fn shows(&self, word: &str) -> bool;
}

/// A query in GitHub's issue search syntax. See the module docs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    terms: Vec<Term>,
}

impl SearchQuery {
    /// The terms of `text`. Never fails: what is not a qualifier is free text.
    pub fn parse(text: &str) -> SearchQuery {
        SearchQuery {
            terms: tokens(text).into_iter().map(classify).collect(),
        }
    }

    /// The terms, in order.
    pub fn terms(&self) -> &[Term] {
        &self.terms
    }

    /// Whether the query has no terms.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// The qualifiers, in order.
    pub fn qualifiers(&self) -> impl Iterator<Item = &Qualifier> {
        self.terms.iter().filter_map(|term| match term {
            Term::Qualifier(qualifier) => Some(qualifier),
            Term::Text(_) => None,
        })
    }

    /// The free-text terms, in order, as typed.
    pub fn text(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|term| match term {
            Term::Text(text) => Some(text.as_str()),
            Term::Qualifier(_) => None,
        })
    }

    /// Whether the query uses the advanced syntax (`AND`, `OR`, `NOT` or parentheses), which
    /// this module passes through but does not evaluate or edit term by term.
    pub fn is_advanced(&self) -> bool {
        self.terms.iter().any(|term| match term {
            Term::Text(text) => {
                matches!(text.as_str(), "AND" | "OR" | "NOT")
                    || text.starts_with('(')
                    || text.ends_with(')')
            }
            Term::Qualifier(qualifier) => {
                !qualifier.raw.ends_with('"') && qualifier.raw.ends_with(')')
            }
        })
    }

    /// The values the query asks `key` to have (not the excluded ones), comma lists split.
    pub fn values(&self, key: &str) -> Vec<String> {
        self.qualifiers()
            .filter(|qualifier| !qualifier.negated && qualifier.is(key))
            .flat_map(Qualifier::values)
            .collect()
    }

    /// The first value the query asks `key` to have.
    pub fn first(&self, key: &str) -> Option<String> {
        self.values(key).into_iter().next()
    }

    /// Whether the query holds the term `key:value` (one value, not negated).
    pub fn has(&self, key: &str, value: &str) -> bool {
        self.position(key, value, false).is_some()
    }

    /// Whether the query holds the term `-key:value`.
    pub fn excludes(&self, key: &str, value: &str) -> bool {
        self.position(key, value, true).is_some()
    }

    fn position(&self, key: &str, value: &str, negated: bool) -> Option<usize> {
        self.terms.iter().position(|term| match term {
            Term::Qualifier(qualifier) => {
                qualifier.negated == negated && qualifier.is(key) && qualifier.names(value)
            }
            Term::Text(_) => false,
        })
    }

    /// Closes a quote the last term left open (`label:"good fir`, still being typed), so a
    /// term added after it is a term of its own rather than more of the quoted value. Every
    /// edit starts here.
    fn close_quote(&mut self) {
        let open = |text: &str| text.matches('"').count() % 2 == 1;
        match self.terms.last_mut() {
            Some(Term::Text(text)) if open(text) => text.push('"'),
            Some(Term::Qualifier(qualifier)) if open(&qualifier.raw) => qualifier.raw.push('"'),
            _ => {}
        }
    }

    /// Makes `key:value` the query's only term for `key` (`None` removes them all, negated
    /// ones too). The first existing term for `key` is replaced where it stands, so the
    /// query keeps its order; otherwise the term is added at the end.
    pub fn set(&mut self, key: &str, value: Option<&str>) {
        self.close_quote();
        let mut slot = None;
        let mut index = 0;
        self.terms.retain(|term| {
            let matches = matches!(term, Term::Qualifier(qualifier) if qualifier.is(key));
            if matches && slot.is_none() {
                slot = Some(index);
            }
            index += 1;
            !matches
        });
        let Some(value) = value else {
            return;
        };
        let term = Term::Qualifier(Qualifier::new(key, value));
        match slot {
            Some(slot) => self.terms.insert(slot.min(self.terms.len()), term),
            None => self.terms.push(term),
        }
    }

    /// Adds `key:value`, or removes it (every copy, for a query typed with duplicates) when
    /// the query already holds it; every `-key:value` gives way. Other terms for `key` stay
    /// (labels: all of them must match).
    pub fn toggle(&mut self, key: &str, value: &str) {
        self.close_quote();
        if self.remove_all(key, value, false) {
            return;
        }
        self.remove_all(key, value, true);
        self.terms.push(Term::Qualifier(Qualifier::new(key, value)));
    }

    /// Adds `-key:value`, or removes it (every copy) when the query already holds it; every
    /// `key:value` gives way.
    pub fn toggle_excluded(&mut self, key: &str, value: &str) {
        self.close_quote();
        if self.remove_all(key, value, true) {
            return;
        }
        self.remove_all(key, value, false);
        self.terms
            .push(Term::Qualifier(Qualifier::excluding(key, value)));
    }

    /// Removes every single-value `key:value` term (`-key:value` when `negated`); whether
    /// there was any.
    fn remove_all(&mut self, key: &str, value: &str, negated: bool) -> bool {
        let before = self.terms.len();
        self.terms.retain(|term| match term {
            Term::Qualifier(qualifier) => {
                !(qualifier.negated == negated && qualifier.is(key) && qualifier.names(value))
            }
            Term::Text(_) => true,
        });
        self.terms.len() != before
    }

    /// Makes `key:value` the only term for `key`, or removes every term for `key` when the
    /// query already holds exactly that (a single-choice menu: picking the checked entry
    /// clears it).
    pub fn toggle_only(&mut self, key: &str, value: &str) {
        // Exactly that: `key:ada key:bob` holds `key:ada` but more, so picking ada narrows
        // it to ada instead of clearing both.
        let only = self.has(key, value)
            && self
                .qualifiers()
                .filter(|qualifier| qualifier.is(key))
                .count()
                == 1;
        if only {
            self.set(key, None);
        } else {
            self.set(key, Some(value));
        }
    }

    /// The state the query names itself; `None` when it leaves it to its tab.
    pub fn state(&self) -> Option<StateFilter> {
        self.qualifiers().find_map(StateFilter::of)
    }

    /// Replaces every state term with `is:<state>` (`None` removes them).
    pub fn set_state(&mut self, state: Option<StateFilter>) {
        self.close_quote();
        let mut slot = None;
        let mut index = 0;
        self.terms.retain(|term| {
            let names = matches!(term, Term::Qualifier(q) if StateFilter::of(q).is_some());
            if names && slot.is_none() {
                slot = Some(index);
            }
            index += 1;
            !names
        });
        if let Some(state) = state {
            let term = Term::Qualifier(Qualifier::new("is", state.word()));
            match slot {
                Some(slot) => self.terms.insert(slot.min(self.terms.len()), term),
                None => self.terms.push(term),
            }
        }
    }

    /// The order the query asks for.
    pub fn sort(&self) -> SortChoice {
        match self.first("sort") {
            None => SortChoice::Default,
            Some(word) => Sort::from_word(&word).map_or(SortChoice::Other(word), SortChoice::Menu),
        }
    }

    /// Replaces the `sort:` term (`None` removes it).
    pub fn set_sort(&mut self, sort: Option<Sort>) {
        self.set("sort", sort.map(Sort::word));
    }

    /// Whether `facts` can match: no term fails. Terms the row cannot judge count as
    /// matching, so only GitHub's answer removes such rows. An advanced query matches
    /// everything.
    pub fn may_match(&self, facts: &impl Facts) -> bool {
        self.is_advanced()
            || self
                .terms
                .iter()
                .all(|term| judge(term, facts) != Verdict::Fails)
    }

    /// Whether `facts` matches, when the row alone can tell: every term is a qualifier the
    /// row judges. `None` with free text (GitHub searches bodies too), an advanced query, or
    /// any term the row cannot judge.
    pub fn decides(&self, facts: &impl Facts) -> Option<bool> {
        if self.is_advanced() {
            return None;
        }
        let mut matches = true;
        for term in &self.terms {
            if matches!(term, Term::Text(_)) {
                return None;
            }
            match judge(term, facts) {
                Verdict::Holds => {}
                Verdict::Fails => matches = false,
                Verdict::Unknown => return None,
            }
        }
        Some(matches)
    }
}

impl fmt::Display for SearchQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, term) in self.terms.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            term.fmt(f)?;
        }
        Ok(())
    }
}

/// How `term` stands for `facts`. `sort:` orders and never filters; a comma list holds when
/// any value holds; a negated term flips what is known.
fn judge(term: &Term, facts: &impl Facts) -> Verdict {
    match term {
        Term::Text(text) => {
            let word = text.replace('"', "").to_lowercase();
            Verdict::of(word.is_empty() || facts.shows(&word))
        }
        Term::Qualifier(qualifier) => {
            let key = qualifier.key.to_ascii_lowercase();
            if key == "sort" {
                return Verdict::Holds;
            }
            let values = qualifier.values();
            if values.is_empty() {
                // Still being typed (`author:`): nothing to hold a row to yet.
                return Verdict::Unknown;
            }
            let mut verdict = Verdict::Fails;
            for value in values {
                match facts.qualifier(&key, &value.to_lowercase()) {
                    Verdict::Holds => {
                        verdict = Verdict::Holds;
                        break;
                    }
                    Verdict::Unknown => verdict = Verdict::Unknown,
                    Verdict::Fails => {}
                }
            }
            if qualifier.negated {
                verdict.negate()
            } else {
                verdict
            }
        }
    }
}

/// The whitespace-separated tokens of `text`, a double-quoted stretch staying in its token.
fn tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    for ch in text.chars() {
        if ch.is_whitespace() && !quoted {
            if !token.is_empty() {
                tokens.push(std::mem::take(&mut token));
            }
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
        }
        token.push(ch);
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

/// A token as a term: `[-]key:value` with a key of letters, digits, `-`, `_` and `.` that
/// starts with a letter is a qualifier; anything else is free text.
fn classify(token: String) -> Term {
    let (negated, body) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token.as_str()),
    };
    if let Some((key, raw)) = body.split_once(':')
        && key.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Term::Qualifier(Qualifier {
            negated,
            key: key.to_owned(),
            raw: raw.to_owned(),
        });
    }
    Term::Text(token)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn parsed(text: &str) -> SearchQuery {
        SearchQuery::parse(text)
    }

    fn edited(text: &str, edit: impl FnOnce(&mut SearchQuery)) -> String {
        let mut query = parsed(text);
        edit(&mut query);
        query.to_string()
    }

    #[test]
    fn terms_are_qualifiers_or_free_text() {
        let query = parsed(r#"is:open  -label:"good first issue" crash "exact phrase" #12"#);
        let kinds: Vec<String> = query
            .terms()
            .iter()
            .map(|term| match term {
                Term::Qualifier(q) => format!(
                    "{}{}={}",
                    if q.is_negated() { "-" } else { "" },
                    q.key(),
                    q.value()
                ),
                Term::Text(text) => format!("text {text}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "is=open",
                "-label=good first issue",
                "text crash",
                "text \"exact phrase\"",
                "text #12"
            ]
        );
        assert_eq!(
            query.to_string(),
            r#"is:open -label:"good first issue" crash "exact phrase" #12"#,
            "printed with single spaces, everything else as typed"
        );
    }

    #[test]
    fn what_looks_like_a_qualifier_but_is_not_stays_text() {
        for text in [
            ":bug",
            "-",
            "--label:x",
            "1st:place",
            "\"label:bug\"",
            "a b:",
        ] {
            let query = parsed(text);
            let qualifiers: Vec<&str> = query.qualifiers().map(Qualifier::key).collect();
            let expected: &[&str] = if text == "a b:" { &["b"] } else { &[] };
            assert_eq!(qualifiers, expected, "{text}");
            assert_eq!(query.to_string(), text);
        }
    }

    #[test]
    fn values_split_on_commas_outside_quotes() {
        let query = parsed(r#"label:bug,"help, wanted",docs Label:x author:"#);
        assert_eq!(query.values("label"), ["bug", "help, wanted", "docs", "x"]);
        assert_eq!(query.values("author"), Vec::<String>::new());
        assert_eq!(query.first("LABEL").as_deref(), Some("bug"));
        assert!(!query.has("label", "bug"), "a comma list is not one value");
        assert!(query.has("label", "X"), "compared without case");
    }

    #[test]
    fn an_unclosed_quote_runs_to_the_end_and_still_round_trips() {
        let query = parsed(r#"label:"good first is:open"#);
        assert_eq!(query.terms().len(), 1);
        assert_eq!(query.values("label"), ["good first is:open"]);
        assert_eq!(query.to_string(), r#"label:"good first is:open"#);
    }

    #[test]
    fn an_edit_closes_a_quote_left_open() {
        assert_eq!(
            edited(r#"crash label:"good fir"#, |q| q.toggle("label", "bug")),
            r#"crash label:"good fir" label:bug"#
        );
        assert_eq!(
            edited(r#"author:ada "half a phrase"#, |q| q
                .set("author", Some("bob"))),
            r#"author:bob "half a phrase""#
        );
    }

    #[test]
    fn set_replaces_in_place_and_removes() {
        assert_eq!(
            edited("crash author:ada label:bug author:bob", |q| q
                .set("author", Some("grace"))),
            "crash author:grace label:bug"
        );
        assert_eq!(
            edited("crash -author:ada x", |q| q.set("AUTHOR", None)),
            "crash x"
        );
        assert_eq!(
            edited("crash", |q| q.set("milestone", Some("v2 beta"))),
            r#"crash milestone:"v2 beta""#
        );
    }

    #[test]
    fn toggle_adds_removes_and_swaps_with_exclusion() {
        assert_eq!(
            edited("label:bug", |q| q.toggle("label", "docs")),
            "label:bug label:docs"
        );
        assert_eq!(
            edited("label:bug label:docs", |q| q.toggle("label", "BUG")),
            "label:docs"
        );
        assert_eq!(
            edited("-label:bug x", |q| q.toggle("label", "bug")),
            "x label:bug"
        );
        assert_eq!(
            edited("label:bug", |q| q.toggle_excluded("label", "bug")),
            "-label:bug"
        );
        assert_eq!(
            edited("-label:bug", |q| q.toggle_excluded("label", "bug")),
            ""
        );
        assert_eq!(edited("author:ada", |q| q.toggle_only("author", "ada")), "");
        assert_eq!(
            edited("author:ada", |q| q.toggle_only("author", "bob")),
            "author:bob"
        );
        assert_eq!(
            edited("", |q| q.toggle("label", "say \"hi\", twice")),
            r#"label:"say hi, twice""#,
            "quotes inside a value are dropped: the syntax cannot escape them"
        );
    }

    #[test]
    fn the_state_is_read_from_is_and_state_and_set_as_is() {
        assert_eq!(
            parsed("label:x state:Closed").state(),
            Some(StateFilter::Closed)
        );
        assert_eq!(parsed("is:pr is:merged").state(), Some(StateFilter::Merged));
        assert_eq!(parsed("-is:open is:draft state:merged").state(), None);
        assert_eq!(
            edited("a state:open is:closed b", |q| q
                .set_state(Some(StateFilter::Merged))),
            "a is:merged b"
        );
        assert_eq!(
            edited("a is:open is:draft", |q| q.set_state(None)),
            "a is:draft"
        );
    }

    #[test]
    fn sort_reads_the_menu_orders_short_forms_and_others() {
        assert_eq!(parsed("x").sort(), SortChoice::Default);
        assert_eq!(
            parsed("sort:updated").sort(),
            SortChoice::Menu(Sort::RecentlyUpdated)
        );
        assert_eq!(
            parsed("Sort:Created-Asc").sort(),
            SortChoice::Menu(Sort::Oldest)
        );
        assert_eq!(
            parsed("sort:reactions-+1-desc").sort(),
            SortChoice::Other("reactions-+1-desc".to_owned())
        );
        for sort in Sort::ALL {
            assert_eq!(Sort::from_word(sort.word()), Some(sort), "{sort:?}");
        }
        assert_eq!(
            edited("sort:created-asc bug", |q| q
                .set_sort(Some(Sort::MostCommented))),
            "sort:comments-desc bug"
        );
        assert_eq!(edited("sort:created-asc bug", |q| q.set_sort(None)), "bug");
    }

    #[test]
    fn the_advanced_syntax_is_recognized() {
        for text in [
            "label:a OR label:b",
            "(label:a AND author:x)",
            "label:a NOT crash",
            "(type:Bug OR type:Task) is:open",
        ] {
            assert!(parsed(text).is_advanced(), "{text}");
            assert_eq!(parsed(text).to_string(), text);
        }
        for text in ["or and not", r#"label:"a (b)""#, "fix (maybe", "crash"] {
            assert_eq!(parsed(text).is_advanced(), text == "fix (maybe", "{text}");
        }
    }

    /// A row with one author, some labels and a title.
    struct Row {
        author: &'static str,
        labels: &'static [&'static str],
        title: &'static str,
    }

    impl Facts for Row {
        fn qualifier(&self, key: &str, value: &str) -> Verdict {
            match key {
                "author" => Verdict::of(self.author == value),
                "label" => Verdict::of(self.labels.contains(&value)),
                _ => Verdict::Unknown,
            }
        }

        fn shows(&self, word: &str) -> bool {
            self.title.contains(word)
        }
    }

    const ROW: Row = Row {
        author: "ada",
        labels: &["bug", "good first issue"],
        title: "back off fetches",
    };

    #[test]
    fn a_row_may_match_unless_a_term_fails() {
        for (text, may) in [
            ("", true),
            ("author:ADA label:\"Good first issue\" FETCH", true),
            ("label:docs,bug", true),
            ("label:docs", false),
            ("-label:bug", false),
            ("-label:docs", true),
            ("milestone:v2 -assignee:x", true),
            ("author:", true),
            ("scheduler", false),
            ("label:docs OR author:ada", true),
            ("sort:created-asc", true),
        ] {
            assert_eq!(parsed(text).may_match(&ROW), may, "{text}");
        }
    }

    #[test]
    fn a_row_decides_only_what_it_can_judge() {
        for (text, decided) in [
            ("", Some(true)),
            ("author:ada label:bug sort:created-asc", Some(true)),
            ("author:ada label:docs", Some(false)),
            ("-label:docs", Some(true)),
            ("label:docs,bug", Some(true)),
            ("author:ada fetch", None),
            ("author:ada milestone:v2", None),
            ("label:docs milestone:v2", None),
            ("author:", None),
            ("label:bug OR label:docs", None),
        ] {
            assert_eq!(parsed(text).decides(&ROW), decided, "{text}");
        }
    }

    /// A value as users type them: words, quoted phrases, comma lists, punctuation.
    fn raw_value() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-zA-Z0-9@/_.+<>=*#-]{0,8}",
            "\"[a-zA-Z0-9 ,:()-]{0,10}\"",
            "[a-z]{1,4},\"[a-z ]{1,6}\",[a-z]{1,4}",
            "[a-z]{1,5}:[A-Z]{1,3}",
        ]
    }

    /// A key this module has accessors for, or one it has never heard of.
    fn key() -> impl Strategy<Value = String> {
        prop_oneof![
            Just("label".to_owned()),
            Just("author".to_owned()),
            Just("is".to_owned()),
            Just("sort".to_owned()),
            Just("state".to_owned()),
            "[a-zA-Z][a-zA-Z0-9_.-]{0,9}",
        ]
    }

    /// One term as text: a qualifier, a word, a phrase, or an operator.
    fn term() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => (any::<bool>(), key(), raw_value())
                .prop_map(|(negated, key, value)| format!("{}{key}:{value}", if negated { "-" } else { "" })),
            2 => "[a-zA-Z0-9#()_-]{1,8}",
            1 => "\"[a-zA-Z0-9 :-]{0,10}\"",
            1 => prop_oneof![Just("OR".to_owned()), Just("AND".to_owned()), Just("(".to_owned())],
        ]
    }

    /// The keys the edits below touch; qualifiers with any other key must survive them.
    const EDITED: [&str; 5] = ["label", "author", "is", "state", "sort"];

    #[derive(Debug, Clone)]
    enum Edit {
        Set(&'static str, Option<String>),
        Toggle(String),
        ToggleExcluded(String),
        ToggleOnly(String),
        State(Option<StateFilter>),
        Sort(Option<Sort>),
    }

    fn edit() -> impl Strategy<Value = Edit> {
        let value = || "[a-zA-Z0-9 ,\"-]{0,10}";
        prop_oneof![
            (
                prop_oneof![Just("label"), Just("author")],
                proptest::option::of(value())
            )
                .prop_map(|(key, value)| Edit::Set(key, value)),
            value().prop_map(Edit::Toggle),
            value().prop_map(Edit::ToggleExcluded),
            value().prop_map(Edit::ToggleOnly),
            proptest::option::of(prop_oneof![
                Just(StateFilter::Open),
                Just(StateFilter::Closed),
                Just(StateFilter::Merged),
                Just(StateFilter::Unmerged)
            ])
            .prop_map(Edit::State),
            proptest::option::of(proptest::sample::select(Sort::ALL.to_vec())).prop_map(Edit::Sort),
        ]
    }

    fn apply(query: &mut SearchQuery, edit: &Edit) {
        match edit {
            Edit::Set(key, value) => query.set(key, value.as_deref()),
            Edit::Toggle(value) => query.toggle("label", value),
            Edit::ToggleExcluded(value) => query.toggle_excluded("label", value),
            Edit::ToggleOnly(value) => query.toggle_only("author", value),
            Edit::State(state) => query.set_state(*state),
            Edit::Sort(sort) => query.set_sort(*sort),
        }
    }

    /// The terms no edit of [`EDITED`] keys may touch, as printed.
    fn bystanders(query: &SearchQuery) -> Vec<String> {
        query
            .terms()
            .iter()
            .filter(|term| match term {
                Term::Qualifier(qualifier) => !EDITED.iter().any(|key| qualifier.is(key)),
                Term::Text(_) => true,
            })
            .map(ToString::to_string)
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// print ∘ parse is the identity on text with single spaces, whatever the terms.
        #[test]
        fn printing_a_parsed_query_gives_the_text_back(terms in proptest::collection::vec(term(), 0..8)) {
            let text = terms.join(" ");
            let query = SearchQuery::parse(&text);
            prop_assert_eq!(query.to_string(), text);
            prop_assert_eq!(SearchQuery::parse(&query.to_string()), query);
        }

        /// Any text at all parses, and parse ∘ print ∘ parse = parse (only spacing is lost).
        #[test]
        fn any_text_round_trips_through_its_terms(text in "[ -~\t\n]{0,60}") {
            let query = SearchQuery::parse(&text);
            let printed = query.to_string();
            prop_assert_eq!(SearchQuery::parse(&printed), query);
            prop_assert_eq!(SearchQuery::parse(&printed).to_string(), printed);
        }

        /// Whatever the menus do to the keys they own, the result parses back to itself, and
        /// every other term (unknown qualifiers, free text, operators) stays as typed and in
        /// order.
        #[test]
        fn edits_round_trip_and_leave_other_terms_untouched(
            terms in proptest::collection::vec(term(), 0..8),
            edits in proptest::collection::vec(edit(), 1..6),
        ) {
            let mut query = SearchQuery::parse(&terms.join(" "));
            let before = bystanders(&query);
            for edit in &edits {
                apply(&mut query, edit);
                prop_assert_eq!(&SearchQuery::parse(&query.to_string()), &query, "after {:?}", edit);
            }
            prop_assert_eq!(bystanders(&query), before);
        }

        /// A value written by an edit reads back as the same value (without its quotes).
        #[test]
        fn a_set_value_reads_back(value in "[a-zA-Z0-9 ,:@/-]{1,12}") {
            let mut query = SearchQuery::default();
            query.set("milestone", Some(&value));
            prop_assert_eq!(query.first("milestone"), Some(value));
        }
    }
}
