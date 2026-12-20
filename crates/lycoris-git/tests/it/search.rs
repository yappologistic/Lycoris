//! `Repository::search_commits` against `git log`: git is the oracle for what
//! every term matches and for the order of the matches.
//!
//! The fixture is one scripted history of 2,000 commits on `main` (three authors behind a
//! `.mailmap`, a second committer, subjects and bodies from a small vocabulary, files in
//! folders, a rename, a merged side branch every tenth commit, an hour between commits) plus
//! a `topic` branch, a remote-tracking ref and a tag.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use lycoris_git::{
    CommitQuery, CommitSummary, GitError, Interrupt, LogQuery, LogScope, Repository, SearchDates,
    SearchEnd, Verdict,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

const VERBS: [&str; 5] = ["Fix", "Add", "Refactor", "Document", "Test"];
const AREAS: [&str; 5] = ["parser", "lexer", "render", "cache", "network"];
const AUTHORS: [(&str, &str); 3] = [
    ("Ann Lee", "ann@example.com"),
    ("Bobby", "bob@example.org"),
    ("Cy Young", "cy@example.net"),
];
/// The first commit's time; each commit on `main` is an hour after the one before.
const START: i64 = 1_700_000_000;
const HOUR: i64 = 3_600;
const COMMITS: usize = 2_000;

/// The `git fast-import` stream of the fixture.
fn stream() -> String {
    let mut stream = String::new();
    let mut mark = 0usize;
    let mut commit = |stream: &mut String,
                      branch: &str,
                      parents: &[usize],
                      time: i64,
                      message: &str,
                      files: &[(String, String)],
                      renames: &[(&str, &str)]| {
        mark += 1;
        let (name, email) = AUTHORS[mark % AUTHORS.len()];
        let (committer, committer_email) = if mark.is_multiple_of(7) {
            ("Dee Committer", "dee@example.com")
        } else {
            (name, email)
        };
        writeln!(stream, "commit refs/heads/{branch}\nmark :{mark}").unwrap();
        writeln!(stream, "author {name} <{email}> {time} +0100").unwrap();
        writeln!(
            stream,
            "committer {committer} <{committer_email}> {time} +0100"
        )
        .unwrap();
        writeln!(stream, "data {}\n{message}", message.len()).unwrap();
        for (index, parent) in parents.iter().enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{parent}").unwrap();
        }
        for (from, to) in renames {
            writeln!(stream, "R {from} {to}").unwrap();
        }
        for (path, contents) in files {
            writeln!(
                stream,
                "M 100644 inline {path}\ndata {}\n{contents}",
                contents.len()
            )
            .unwrap();
        }
        writeln!(stream).unwrap();
        mark
    };
    let mut main: Vec<usize> = Vec::new();
    for index in 0..COMMITS {
        let time = START + HOUR * i64::try_from(index).unwrap();
        let parents: Vec<usize> = main.last().copied().into_iter().collect();
        if index == 0 {
            // `Bobby`'s commits read as Robert Stone's, for git and for the search alike.
            let mailmap = "Robert Stone <bob@example.org>\n".to_owned();
            let first = commit(
                &mut stream,
                "main",
                &[],
                time,
                "Start the project",
                &[(".mailmap".to_owned(), mailmap)],
                &[],
            );
            main.push(first);
            continue;
        }
        if index % 10 == 9 && main.len() > 5 {
            // A side branch forked five commits back, dated right after its fork point, so
            // commit dates never run backwards along a line of history.
            let fork = main.len() - 5;
            let fork_time = START + HOUR * i64::try_from(fork).unwrap();
            let mut side = main[fork];
            for step in 0..3i64 {
                let message = format!("Side work {index}.{step}\n\nSide notes mention zebra.");
                let file = (
                    format!("side/s{index}.txt"),
                    format!("side {index} {step}\n"),
                );
                side = commit(
                    &mut stream,
                    "side",
                    &[side],
                    fork_time + 60 * (step + 1),
                    &message,
                    &[file],
                    &[],
                );
            }
            let merged = commit(
                &mut stream,
                "main",
                &[parents[0], side],
                time,
                "Merge side",
                &[],
                &[],
            );
            main.push(merged);
            continue;
        }
        let verb = VERBS[index % VERBS.len()];
        let area = AREAS[(index / 3) % AREAS.len()];
        let mut message = format!("{verb} the {area} ({index})");
        if index % 4 == 0 {
            // A word that only bodies have, in a letter case of its own.
            write!(
                message,
                "\n\nThis touches the Zebra path.\nFix-up for change {}.",
                index - 1
            )
            .unwrap();
        }
        let file = (
            format!("src/{area}.rs"),
            format!(
                "// {area} at {index}\nconst NEEDLE: &str = \"needle_{}\";\n",
                index % 50
            ),
        );
        let mut files = vec![file];
        if index % 25 == 0 {
            files.push(("docs/guide.md".to_owned(), format!("# Guide {index}\n")));
        }
        // Half way, the lexer moves: its history under the new name starts there.
        let renames: &[(&str, &str)] = if index == COMMITS / 2 {
            &[("src/lexer.rs", "src/tokens.rs")]
        } else {
            &[]
        };
        let files: Vec<(String, String)> = files
            .into_iter()
            .map(|(path, contents)| {
                if index >= COMMITS / 2 && path == "src/lexer.rs" {
                    ("src/tokens.rs".to_owned(), contents)
                } else {
                    (path, contents)
                }
            })
            .collect();
        main.push(commit(
            &mut stream,
            "main",
            &parents,
            time,
            &message,
            &files,
            renames,
        ));
    }
    let topic_base = main[COMMITS / 2];
    let topic_time = START + HOUR * i64::try_from(COMMITS).unwrap();
    let topic = commit(
        &mut stream,
        "topic",
        &[topic_base],
        topic_time,
        "Topic: fix the parser on a branch",
        &[("src/parser.rs".to_owned(), "// topic\n".to_owned())],
        &[],
    );
    writeln!(
        stream,
        "reset refs/remotes/origin/main\nfrom :{}\n",
        main[COMMITS - 3]
    )
    .unwrap();
    writeln!(stream, "reset refs/tags/v1\nfrom :{}\n", main[10]).unwrap();
    let _ = topic;
    stream
}

/// The fixture, built once per test process, with a commit-graph.
fn fixture() -> &'static TestRepo {
    static FIXTURE: OnceLock<TestRepo> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let repo = TestRepo::new();
        repo.git_with_stdin(&["fast-import", "--quiet"], stream().as_bytes());
        repo.git(&["reset", "-q", "--hard", "main"]);
        repo.git(&["commit-graph", "write", "--reachable"]);
        repo
    })
}

/// The clock the tests search by: a day after the last commit, in UTC.
fn dates() -> SearchDates {
    SearchDates {
        now: START + HOUR * i64::try_from(COMMITS).unwrap() + 86_400,
        utc_offset_seconds: 0,
    }
}

/// `git log --topo-order --format=%H <args>`.
fn git_log(repo: &TestRepo, args: &[&str]) -> Vec<String> {
    let mut command = vec!["log", "--topo-order", "--format=%H"];
    command.extend_from_slice(args);
    repo.git(&command).lines().map(str::to_owned).collect()
}

/// Our matches for `query` in `scope`, with how the search ended.
fn search(repository: &Repository, query: &str, scope: &LogScope) -> (Vec<String>, SearchEnd) {
    let query = CommitQuery::parse(query).unwrap();
    let mut found = Vec::new();
    let refs = repository.log_refs().unwrap();
    let end = repository
        .search_commits_with(
            &query,
            scope,
            refs,
            dates(),
            |batch| {
                found.extend(batch.matches.iter().map(|commit| commit.oid.to_string()));
                ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
    (found, end)
}

/// The commits of `all` that are in every one of `with` and in none of `without`, in `all`'s
/// order: git's sets combined the way a query combines its terms.
fn combine(all: &[String], with: &[&[String]], without: &[&[String]]) -> Vec<String> {
    let with: Vec<HashSet<&String>> = with.iter().map(|set| set.iter().collect()).collect();
    let without: Vec<HashSet<&String>> = without.iter().map(|set| set.iter().collect()).collect();
    all.iter()
        .filter(|oid| with.iter().all(|set| set.contains(oid)))
        .filter(|oid| !without.iter().any(|set| set.contains(oid)))
        .cloned()
        .collect()
}

#[test]
fn every_term_finds_what_git_log_finds_in_the_same_order() {
    let repo = fixture();
    let opened = open(repo);
    let head = LogScope::Head;
    let all = git_log(repo, &["HEAD"]);
    assert_eq!(
        all.len(),
        COMMITS + 3 * (COMMITS / 10),
        "the fixture's size"
    );
    let grep = |words: &[&str]| {
        let mut args: Vec<String> = vec!["--all-match".into(), "-i".into(), "-F".into()];
        args.extend(words.iter().map(|word| format!("--grep={word}")));
        args.push("HEAD".into());
        git_log(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let some = all[777].clone();
    let after = START + HOUR * 600;
    let before = START + HOUR * 900;
    // 2023-12-25 00:00 UTC.
    let christmas = 1_703_462_400;
    let cases: Vec<(String, Vec<String>)> = vec![
        // Words: the message, any letter case, subject or body, all of them.
        ("fix".into(), grep(&["fix"])),
        ("FIX".into(), grep(&["fix"])),
        ("fix parser".into(), grep(&["fix", "parser"])),
        ("zebra".into(), grep(&["zebra"])),
        ("\"touches the zebra\"".into(), grep(&["touches the zebra"])),
        ("\"the parser\" fix".into(), grep(&["the parser", "fix"])),
        ("nothingmatchesthis".into(), Vec::new()),
        // People, after .mailmap, by name or address.
        (
            "author:ann".into(),
            git_log(repo, &["-i", "-F", "--author=ann", "HEAD"]),
        ),
        (
            "author:example.org".into(),
            git_log(repo, &["-i", "-F", "--author=example.org", "HEAD"]),
        ),
        (
            "author:robert".into(),
            git_log(repo, &["-i", "-F", "--author=robert", "HEAD"]),
        ),
        ("author:bobby".into(), Vec::new()),
        (
            "author:\"cy young\"".into(),
            git_log(repo, &["-i", "-F", "--author=cy young", "HEAD"]),
        ),
        (
            "committer:dee".into(),
            git_log(repo, &["-i", "-F", "--committer=dee", "HEAD"]),
        ),
        (
            "fix author:robert".into(),
            git_log(repo, &["-i", "-F", "--grep=fix", "--author=robert", "HEAD"]),
        ),
        (
            "refactor committer:dee author:ann".into(),
            git_log(
                repo,
                &[
                    "-i",
                    "-F",
                    "--grep=refactor",
                    "--committer=dee",
                    "--author=ann",
                    "HEAD",
                ],
            ),
        ),
        // Exclusion and alternatives: git's sets, combined.
        ("-fix".into(), combine(&all, &[], &[&grep(&["fix"])])),
        (
            "fix -parser".into(),
            combine(&all, &[&grep(&["fix"])], &[&grep(&["parser"])]),
        ),
        (
            "-author:ann -zebra".into(),
            combine(
                &all,
                &[],
                &[
                    &git_log(repo, &["-i", "-F", "--author=ann", "HEAD"]),
                    &grep(&["zebra"]),
                ],
            ),
        ),
        ("fix or document".into(), {
            let (fix, document) = (grep(&["fix"]), grep(&["document"]));
            let either: HashSet<&String> = fix.iter().chain(&document).collect();
            all.iter()
                .filter(|oid| either.contains(oid))
                .cloned()
                .collect()
        }),
        (
            "\"or\" -\"-\"".into(),
            combine(&all, &[&grep(&["or"])], &[&grep(&["-"])]),
        ),
        // Ids.
        (format!("sha:{}", &some[..9]), vec![some.clone()]),
        (
            format!("sha:{}", some[..12].to_uppercase()),
            vec![some.clone()],
        ),
        (some[..8].to_owned(), vec![some.clone()]),
        // Dates are the committer's; a bound is a moment, a commit is judged by its own date.
        (
            "after:2023-12-25".into(),
            git_log(repo, &[&format!("--max-age={christmas}"), "HEAD"]),
        ),
        (
            "before:2023-12-25".into(),
            git_log(repo, &[&format!("--min-age={}", christmas - 1), "HEAD"]),
        ),
        (
            "after:2023-12-01 before:2023-12-25 fix".into(),
            git_log(
                repo,
                &[
                    "--max-age=1701388800",
                    &format!("--min-age={}", christmas - 1),
                    "-i",
                    "-F",
                    "--grep=fix",
                    "HEAD",
                ],
            ),
        ),
        (
            // 60 days before the clock: the last 60 days and a day's margin of commits.
            "after:60d".into(),
            git_log(
                repo,
                &[&format!("--max-age={}", dates().now - 60 * 86_400), "HEAD"],
            ),
        ),
        (
            "before:8w".into(),
            git_log(
                repo,
                &[
                    &format!("--min-age={}", dates().now - 56 * 86_400 - 1),
                    "HEAD",
                ],
            ),
        ),
        // Paths and the pickaxe are git's own; the other terms narrow them.
        (
            "path:src/parser.rs".into(),
            git_log(repo, &["HEAD", "--", "src/parser.rs"]),
        ),
        ("path:src".into(), git_log(repo, &["HEAD", "--", "src"])),
        (
            "path:docs/guide.md".into(),
            git_log(repo, &["HEAD", "--", "docs/guide.md"]),
        ),
        (
            "path:src/tokens.rs".into(),
            git_log(repo, &["HEAD", "--", "src/tokens.rs"]),
        ),
        ("path:no/such/file".into(), Vec::new()),
        (
            "path:src/parser.rs fix".into(),
            git_log(
                repo,
                &["-i", "-F", "--grep=fix", "HEAD", "--", "src/parser.rs"],
            ),
        ),
        (
            "path:src/cache.rs -fix author:ann".into(),
            combine(
                &git_log(
                    repo,
                    &["-i", "-F", "--author=ann", "HEAD", "--", "src/cache.rs"],
                ),
                &[],
                &[&grep(&["fix"])],
            ),
        ),
        (
            "content:needle_7".into(),
            git_log(repo, &["-Sneedle_7", "HEAD"]),
        ),
        (
            "content:needle_7 path:src/render.rs".into(),
            git_log(repo, &["-Sneedle_7", "HEAD", "--", "src/render.rs"]),
        ),
        (
            "content:\"const NEEDLE\"".into(),
            git_log(repo, &["-Sconst NEEDLE", "HEAD"]),
        ),
        // Nothing asked: everything.
        (String::new(), all.clone()),
        ("author: -".into(), all.clone()),
    ];
    assert!(cases.len() >= 30);
    for (query, expected) in &cases {
        let (found, end) = search(&opened, query, &head);
        assert_eq!(&found, expected, "{query:?}");
        assert!(matches!(end, SearchEnd::Done { .. }), "{query:?}: {end:?}");
    }
    // The cases are not vacuous: the fixture has matches where they are expected.
    let sizes: Vec<usize> = cases.iter().map(|(_, expected)| expected.len()).collect();
    assert!(
        sizes[0] > 300 && sizes[3] > 200 && sizes[7] > 500 && sizes[9] > 500,
        "{sizes:?}"
    );
    assert!(after < before && git_log(repo, &["-Sneedle_7", "HEAD"]).len() > 20);
}

#[test]
fn a_search_covers_the_scopes_history_and_nothing_else() {
    let repo = fixture();
    let opened = open(repo);
    let topic: lycoris_git::Oid = repo.rev_parse("topic").parse().unwrap();
    for (scope, revs) in [
        (LogScope::Head, vec!["HEAD"]),
        (LogScope::LocalBranches, vec!["HEAD", "--branches"]),
        (
            LogScope::All,
            vec!["HEAD", "--branches", "--remotes", "--tags"],
        ),
        (LogScope::Tips(vec![topic]), vec!["topic"]),
    ] {
        let mut grep = vec!["-i", "-F", "--grep=parser"];
        grep.extend_from_slice(&revs);
        assert_eq!(
            search(&opened, "parser", &scope).0,
            git_log(repo, &grep),
            "{scope:?}"
        );
        let mut path = revs.clone();
        path.extend_from_slice(&["--", "src/parser.rs"]);
        assert_eq!(
            search(&opened, "path:src/parser.rs", &scope).0,
            git_log(repo, &path),
            "{scope:?}"
        );
    }
    // The topic branch's own commit is found only where the scope reaches it.
    let found = |scope: &LogScope| search(&opened, "\"on a branch\"", scope).0;
    assert_eq!(found(&LogScope::Head), Vec::<String>::new());
    assert_eq!(found(&LogScope::LocalBranches), vec![topic.to_string()]);
}

#[test]
fn a_search_without_a_commit_graph_finds_the_same_commits() {
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream().as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    let opened = open(&repo);
    for query in [
        "zebra author:robert",
        "-fix refactor",
        "path:src/cache.rs test",
    ] {
        assert_eq!(
            search(&opened, query, &LogScope::Head).0,
            search(&open(fixture()), query, &LogScope::Head).0,
            "{query}"
        );
    }
    let all = search(&opened, "", &LogScope::Head).0;
    assert_eq!(all, git_log(&repo, &["HEAD"]));
}

#[test]
fn the_first_matches_arrive_while_the_rest_of_the_history_is_still_unread() {
    let repo = fixture();
    let opened = open(repo);
    let query = CommitQuery::parse("the").unwrap();
    let mut batches: Vec<(usize, usize, Option<usize>)> = Vec::new();
    let end = opened
        .search_commits_with(
            &query,
            &LogScope::Head,
            opened.log_refs().unwrap(),
            dates(),
            |batch| {
                batches.push((batch.matches.len(), batch.scanned, batch.total));
                ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
    let total = git_log(repo, &["HEAD"]).len();
    assert_eq!(end, SearchEnd::Done { scanned: total });
    let (first_matches, first_scanned, _) = batches[0];
    assert!(
        first_matches > 0,
        "the first batch holds matches: {batches:?}"
    );
    assert!(
        first_scanned <= 64,
        "the first batch comes after a handful of commits, not after the walk: {batches:?}"
    );
    assert!(batches.len() >= 6, "{} batches", batches.len());
    // Progress only grows, and the walk's length is known by the end.
    assert!(
        batches.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "{batches:?}"
    );
    assert_eq!(batches.last().unwrap().1, total);
    assert_eq!(batches.last().unwrap().2, Some(total));
}

#[test]
fn a_sink_that_has_enough_stops_the_search() {
    let repo = fixture();
    let opened = open(repo);
    for query in ["the", "path:src"] {
        let parsed = CommitQuery::parse(query).unwrap();
        let mut calls = 0;
        let mut found = Vec::new();
        let end = opened
            .search_commits_with(
                &parsed,
                &LogScope::Head,
                opened.log_refs().unwrap(),
                dates(),
                |batch| {
                    calls += 1;
                    found.extend(batch.matches.iter().map(|commit| commit.oid.to_string()));
                    ControlFlow::Break(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        assert_eq!(end, SearchEnd::Stopped, "{query}");
        assert_eq!(calls, 1, "{query}: nothing reaches a sink that stopped");
        // What it got is the start of the full answer.
        let full = search(&opened, query, &LogScope::Head).0;
        assert!(!found.is_empty() && found.len() < full.len(), "{query}");
        assert_eq!(found[..], full[..found.len()], "{query}");
    }
}

/// The processes whose parent is this test process.
fn children() -> Vec<String> {
    let me = std::process::id();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // `pid (comm) state ppid ...`: the fields after the last `)`.
            let parent: u32 = stat
                .rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()?;
            (parent == me && pid != me).then(|| {
                stat.split_whitespace()
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
        .collect()
}

#[test]
fn an_interrupted_search_is_cancelled_and_leaves_no_git_running() {
    let repo = fixture();
    let opened = open(repo);
    for query in ["the", "content:needle", "path:src author:ann"] {
        let parsed = CommitQuery::parse(query).unwrap();
        let interrupt = Interrupt::new();
        let cancel = interrupt.clone();
        let error = opened
            .search_commits_with(
                &parsed,
                &LogScope::Head,
                opened.log_refs().unwrap(),
                dates(),
                |_| {
                    cancel.interrupt();
                    ControlFlow::Continue(())
                },
                &interrupt,
            )
            .unwrap_err();
        assert!(
            matches!(error, GitError::Cancelled { .. }),
            "{query}: {error:?}"
        );
        assert_eq!(
            children(),
            Vec::<String>::new(),
            "{query}: a process outlived the search"
        );
    }
    // An interrupt set beforehand never starts anything.
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let query = CommitQuery::parse("fix").unwrap();
    let before = opened.search_commits_with(
        &query,
        &LogScope::Head,
        opened.log_refs().unwrap(),
        dates(),
        |_| panic!("an interrupted search found something"),
        &interrupt,
    );
    assert!(matches!(before, Err(GitError::Cancelled { .. })));
}

/// Every commit of `HEAD` as its row holds it.
fn rows(repository: &Repository) -> Vec<CommitSummary> {
    repository
        .log(
            &LogQuery {
                scope: LogScope::Head,
                offset: 0,
                limit: usize::MAX,
            },
            &Interrupt::new(),
        )
        .unwrap()
        .commits
}

#[test]
fn a_row_is_judged_as_the_search_judges_its_commit() {
    let repo = fixture();
    let opened = open(repo);
    let rows = rows(&opened);
    let some = rows[321].oid.to_string();
    let mut decided = (0, 0, 0);
    for query in [
        "fix".to_owned(),
        "fix parser".to_owned(),
        "zebra".to_owned(),
        "-fix".to_owned(),
        "-zebra refactor".to_owned(),
        "author:robert".to_owned(),
        "-author:ann cache".to_owned(),
        "fix or author:cy".to_owned(),
        "\"the parser\"".to_owned(),
        "committer:dee".to_owned(),
        "after:2023-12-25 fix".to_owned(),
        "path:src/parser.rs fix".to_owned(),
        "path:src -author:ann".to_owned(),
        format!("sha:{}", &some[..10]),
        some[..7].to_owned(),
        String::new(),
    ] {
        let found: HashSet<String> = search(&opened, &query, &LogScope::Head)
            .0
            .into_iter()
            .collect();
        let parsed = CommitQuery::parse(&query).unwrap();
        for row in &rows {
            let matches = found.contains(&row.oid.to_string());
            match parsed.decide(row) {
                Verdict::Yes => {
                    assert!(
                        matches,
                        "{query:?} says yes to {} but the search does not find it",
                        row.oid
                    );
                    decided.0 += 1;
                }
                Verdict::No => {
                    assert!(
                        !matches,
                        "{query:?} says no to {} but the search finds it",
                        row.oid
                    );
                    decided.1 += 1;
                }
                Verdict::Unknown => decided.2 += 1,
            }
        }
    }
    // The judgement is worth having: most rows are decided either way from memory.
    assert!(decided.0 > 3_000 && decided.1 > 5_000, "{decided:?}");
}

/// One term of a generated query: a message word or an author, kept or excluded.
#[derive(Clone, Debug)]
struct Generated {
    negated: bool,
    author: bool,
    text: &'static str,
}

fn generated() -> impl Strategy<Value = Generated> {
    let words = prop::sample::select(vec![
        "fix", "add", "refactor", "document", "test", "parser", "lexer", "render", "cache",
        "network", "zebra", "merge", "side", "the", "change 1",
    ]);
    let authors = prop::sample::select(vec!["ann", "robert", "cy", "example.com", "young", "e"]);
    prop_oneof![
        (any::<bool>(), words).prop_map(|(negated, text)| Generated {
            negated,
            author: false,
            text
        }),
        (any::<bool>(), authors).prop_map(|(negated, text)| Generated {
            negated,
            author: true,
            text
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Any AND of kept and excluded message words and authors, and any OR of two such
    /// groups, finds the commits git's own per-term sets combine to, in git's order.
    #[test]
    fn random_combinations_find_what_gits_sets_combine_to(
        first in prop::collection::vec(generated(), 1..4),
        second in prop::collection::vec(generated(), 0..3),
    ) {
        let repo = fixture();
        let opened = open(repo);
        let all = git_log(repo, &["HEAD"]);
        let set = |term: &Generated| -> HashSet<String> {
            let flag = if term.author { "--author" } else { "--grep" };
            git_log(repo, &["-i", "-F", &format!("{flag}={}", term.text), "HEAD"]).into_iter().collect()
        };
        let group = |terms: &[Generated]| -> HashSet<String> {
            let sets: Vec<(bool, HashSet<String>)> = terms.iter().map(|term| (term.negated, set(term))).collect();
            all.iter()
                .filter(|oid| sets.iter().all(|(negated, set)| set.contains(*oid) != *negated))
                .cloned()
                .collect()
        };
        let written = |terms: &[Generated]| {
            terms
                .iter()
                .map(|term| {
                    let text = if term.text.contains(' ') { format!("\"{}\"", term.text) } else { term.text.to_owned() };
                    format!("{}{}{text}", if term.negated { "-" } else { "" }, if term.author { "author:" } else { "" })
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut matching = group(&first);
        let mut query = written(&first);
        if !second.is_empty() {
            matching.extend(group(&second));
            query = format!("{query} or {}", written(&second));
        }
        let expected: Vec<String> = all.iter().filter(|oid| matching.contains(*oid)).cloned().collect();
        prop_assert_eq!(search(&opened, &query, &LogScope::Head).0, expected, "{}", query);
    }
}

// ---------------------------------------------------------------------------------------
// PERF (d, e): prefilter soundness (Unicode, hex words, negation, OR), CDAT pre-1970
// timestamps, Bloom `path:` search (files & dirs, stale graph, zero spawns, decorations),
// and single-inflation graphless search.

#[test]
fn search_prefilter_metadata_bloom_path_and_graphless_match_git_on_tricky_unicode_and_dates() {
    let repo = TestRepo::new();
    let mut stream = String::new();
    let commits_spec: &[(&str, &str, i64, &str)] = &[
        // Pre-1970 negative timestamp (git wraps it into 2^33..2^34 in 34-bit commit-graph CDAT).
        ("Old Author", "old@e", -86_400 * 10, "Pre-epoch fix commit"),
        (
            "Ævar Arnfjörð",
            "aevar@e",
            1_700_000_000,
            "Ævar fixes Unicode casing",
        ),
        (
            "Jean-Noël",
            "jn@e",
            1_700_003_600,
            "jean-noël touches parser",
        ),
        // U+212A Kelvin sign lowers to ASCII 'k'; U+0130 dotted I lowers to "i\u{307}".
        (
            "Kelvin",
            "k@e",
            1_700_007_200,
            "Check \u{212A}elvin and \u{0130}stanbul",
        ),
        ("Plain", "p@e", 1_700_010_800, "Plain FIX in uppercase"),
        (
            "Plain",
            "p@e",
            1_700_014_400,
            "Another change without target",
        ),
    ];
    for (i, (author, email, time, msg)) in commits_spec.iter().enumerate() {
        let mark = i + 1;
        writeln!(stream, "commit refs/heads/main\nmark :{mark}").unwrap();
        writeln!(stream, "author {author} <{email}> {time} +0000").unwrap();
        writeln!(stream, "committer {author} <{email}> {time} +0000").unwrap();
        writeln!(stream, "data {}\n{msg}", msg.len()).unwrap();
        if i > 0 {
            writeln!(stream, "from :{i}").unwrap();
        }
        let path = if i % 2 == 0 {
            "src/a.rs"
        } else {
            "src/sub/b.rs"
        };
        let body = format!("v{i}\n");
        writeln!(
            stream,
            "M 100644 inline {path}\ndata {}\n{body}",
            body.len()
        )
        .unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo.git(&["tag", "v-test", "HEAD~2"]);

    let all = git_log(&repo, &["HEAD"]);
    let target_oid = all[2].clone();
    let odd_hex = target_oid[..7].to_owned();
    let even_hex = target_oid[..8].to_owned();
    let test_dates = SearchDates {
        now: 1_700_100_000,
        utc_offset_seconds: 0,
    };
    let queries = vec![
        "fix".to_owned(),
        "FIX".to_owned(),
        "ævar".to_owned(),
        "ÆVAR".to_owned(),
        "jean-noël".to_owned(),
        "kelvin".to_owned(),
        "istanbul".to_owned(),
        odd_hex.clone(),
        even_hex.clone(),
        format!("sha:{odd_hex}"),
        format!("sha:{even_hex}"),
        "-fix".to_owned(),
        "fix or ævar".to_owned(),
        "author:ævar".to_owned(),
        "before:1970-01-01".to_owned(),
        "after:1970-01-01".to_owned(),
        "after:2023-11-14 before:2023-11-15".to_owned(),
        "path:src/a.rs".to_owned(),
        "path:src/sub".to_owned(),
        "path:src".to_owned(),
        "path:src/a.rs fix".to_owned(),
    ];

    let run_all = |opened: &Repository| -> Vec<(String, Vec<CommitSummary>)> {
        queries
            .iter()
            .map(|q| {
                let parsed = CommitQuery::parse(q).unwrap();
                let mut rows = Vec::new();
                opened
                    .search_commits_with(
                        &parsed,
                        &LogScope::Head,
                        opened.log_refs().unwrap(),
                        test_dates,
                        |b| {
                            rows.extend_from_slice(b.matches);
                            ControlFlow::Continue(())
                        },
                        &Interrupt::new(),
                    )
                    .unwrap();
                (q.clone(), rows)
            })
            .collect()
    };

    // Baseline without commit-graph (single-inflation graphless walk + git path:).
    let graphless_res = run_all(&open(&repo));

    // With --changed-paths commit-graph (Bloom path: + CDAT timestamps + prefilter).
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    let with_bloom = open(&repo);
    let bloom_res = run_all(&with_bloom);
    assert_eq!(
        bloom_res, graphless_res,
        "graph/Bloom must equal graphless on every query"
    );

    // Verify specific non-vacuous expectations:
    let find_q = |name: &str| -> Vec<String> {
        bloom_res
            .iter()
            .find(|(q, _)| q == name)
            .unwrap()
            .1
            .iter()
            .map(|c| c.oid.to_string())
            .collect()
    };
    assert_eq!(find_q("ævar").len(), 1);
    assert_eq!(find_q("ÆVAR").len(), 1);
    assert_eq!(
        find_q("kelvin").len(),
        1,
        "U+212A Kelvin must match ASCII 'kelvin'"
    );
    assert_eq!(find_q(&odd_hex), vec![target_oid.clone()]);
    assert_eq!(find_q(&format!("sha:{odd_hex}")), vec![target_oid.clone()]);
    assert_eq!(find_q(&format!("sha:{even_hex}")), vec![target_oid]);
    assert_eq!(
        find_q("before:1970-01-01").len(),
        1,
        "pre-1970 commit found despite CDAT=0"
    );
    assert_eq!(find_q("after:1970-01-01").len(), 5);

    // Zero git spawns for Bloom `path:` search AND exact ref decorations on `search_commits`!
    let before = lycoris_git::command_log().recorded();
    let pq = CommitQuery::parse("path:src/sub/b.rs").unwrap();
    let mut head_fast_rows = Vec::new();
    with_bloom
        .search_commits(
            &pq,
            &LogScope::Head,
            |b| {
                head_fast_rows.extend_from_slice(b.matches);
                ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(
        lycoris_git::command_log().recorded() - before,
        0,
        "Bloom path: search must spawn zero git processes"
    );
    let with_refs_rows = bloom_res
        .iter()
        .find(|(q, _)| q == "path:src/sub")
        .unwrap()
        .1
        .clone();
    assert_eq!(
        head_fast_rows, with_refs_rows,
        "HEAD fast path keeps exact RefLabels"
    );
    assert!(
        head_fast_rows
            .iter()
            .any(|c| c.refs.iter().any(|r| r.name == "v-test")),
        "tag decoration preserved on search_commits fast path"
    );
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 12,
        ..ProptestConfig::default()
    })]

    /// Regression property test for the 34-bit CDAT pre-1970 wrapping bug and the raw-byte
    /// ASCII prefilter: across random histories with negative (pre-1970), epoch-0, and modern
    /// timestamps plus mixed ASCII/Unicode subjects and nested paths, graph + Bloom search
    /// must produce the exact same commit list as graphless search.
    #[test]
    fn proptest_cdat_date_and_prefilter_invariance(
        commits in prop::collection::vec(
            (
                // Cover pre-1970 negative timestamps (wrap into 2^33..2^34 in CDAT), epoch 0,
                // and modern timestamps.
                prop_oneof![
                    -31_536_000_i64..0_i64,
                    Just(0_i64),
                    1_577_836_800_i64..1_760_000_000_i64,
                ],
                prop::sample::select(vec![
                    "fix parser bug",
                    "Ævar refactor",
                    "Temperature 300\u{212A}elvin check",
                    "add café handler",
                    "chore cleanup",
                ]),
                prop::sample::select(vec!["src/a.rs", "src/sub/b.rs", "README.md"]),
            ),
            2..=6
        ),
        query_idx in 0_usize..10,
    ) {
        let repo = TestRepo::new();
        let mut stream = String::new();
        for (i, (ts, msg, file)) in commits.iter().enumerate() {
            let mark = i + 1;
            let body = format!("rev-{i}\n");
            writeln!(stream, "commit refs/heads/main\nmark :{mark}").unwrap();
            writeln!(stream, "author Test <t@e> {ts} +0000").unwrap();
            writeln!(stream, "committer Test <t@e> {ts} +0000").unwrap();
            writeln!(stream, "data {}\n{msg}", msg.len()).unwrap();
            if i > 0 {
                writeln!(stream, "from :{i}").unwrap();
            }
            writeln!(stream, "M 100644 inline {file}\ndata {}\n{body}", body.len()).unwrap();
        }
        repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
        repo.git(&["reset", "-q", "--hard", "main"]);

        let query_str = match query_idx {
            0 => "before:1970-01-01",
            1 => "after:1970-01-01",
            2 => "after:2022-01-01 before:2025-01-01",
            3 => "path:src/a.rs before:1970-01-01",
            4 => "path:src/sub after:1970-01-01",
            5 => "kelvin",
            6 => "ævar",
            7 => "fix or café",
            8 => "-fix before:2024-01-01",
            _ => "path:src fix",
        };
        let query = CommitQuery::parse(query_str).unwrap();
        let test_dates = SearchDates {
            now: 1_760_000_000,
            utc_offset_seconds: 0,
        };
        let run = |opened: &Repository| -> Vec<String> {
            let mut out = Vec::new();
            opened
                .search_commits_with(
                    &query,
                    &LogScope::Head,
                    opened.log_refs().unwrap(),
                    test_dates,
                    |b| {
                        out.extend(b.matches.iter().map(|c| c.oid.to_string()));
                        ControlFlow::Continue(())
                    },
                    &Interrupt::new(),
                )
                .unwrap();
            out
        };

        let without_graph = run(&open(&repo));
        repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
        let with_graph = run(&open(&repo));

        prop_assert_eq!(
            with_graph,
            without_graph,
            "query `{}` diverged between commit-graph and graphless",
            query_str
        );
    }
}

/// The search against `git log` on a big real history (`LYCORIS_BENCH_GITGIT` names a clone
/// of git's own repository; only read). Prints, per query, the time to the first matches, the
/// whole scan and git's own time for the same answer. Run on an optimised build:
/// `cargo nextest run -p lycoris-git --cargo-profile profiling --run-ignored only -E
/// 'test(perf_engine_search)' --no-capture`.
#[test]
#[ignore = "needs LYCORIS_BENCH_GITGIT; search measurement"]
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
fn perf_engine_search() {
    let Some(source) = std::env::var_os("LYCORIS_BENCH_GITGIT").map(std::path::PathBuf::from)
    else {
        eprintln!("LYCORIS_BENCH_GITGIT is not set");
        return;
    };
    let repository = Repository::discover(&source).unwrap();
    let cases: [(&str, &[&str]); 8] = [
        ("fix", &["--all-match", "-i", "-F", "--grep=fix"]),
        (
            "fix leak",
            &["--all-match", "-i", "-F", "--grep=fix", "--grep=leak"],
        ),
        ("author:junio", &["-i", "-F", "--author=junio"]),
        (
            "author:peff fix",
            &["-i", "-F", "--author=peff", "--grep=fix"],
        ),
        (
            "nosuchwordanywhere",
            &["-i", "-F", "--grep=nosuchwordanywhere"],
        ),
        (
            "after:2020-01-01 before:2021-01-01",
            &[
                "--since=2020-01-01T00:00:00Z",
                "--until=2020-12-31T23:59:59Z",
            ],
        ),
        ("path:sequencer.c", &["--", "sequencer.c"]),
        (
            "path:Documentation fix",
            &["-i", "-F", "--grep=fix", "--", "Documentation"],
        ),
    ];
    for (text, git_args) in cases {
        let query = CommitQuery::parse(text).unwrap();
        let mut ours = Vec::new();
        let mut found = 0;
        let mut first = None;
        let mut fifty = None;
        for _ in 0..3 {
            found = 0;
            first = None;
            fifty = None;
            let started = std::time::Instant::now();
            repository
                .search_commits(
                    &query,
                    &LogScope::Head,
                    |batch| {
                        found += batch.matches.len();
                        if found > 0 && first.is_none() {
                            first = Some(started.elapsed());
                        }
                        if found >= 50 && fifty.is_none() {
                            fifty = Some(started.elapsed());
                        }
                        ControlFlow::Continue(())
                    },
                    &Interrupt::new(),
                )
                .unwrap();
            ours.push(started.elapsed());
        }
        let mut gits = Vec::new();
        let mut git_found = 0;
        for _ in 0..3 {
            let mut args = vec!["log", "--topo-order", "--format=%H"];
            let (options, paths) = git_args.split_at(
                git_args
                    .iter()
                    .position(|arg| *arg == "--")
                    .unwrap_or(git_args.len()),
            );
            args.extend_from_slice(options);
            args.push("HEAD");
            args.extend_from_slice(paths);
            let started = std::time::Instant::now();
            git_found = lycoris_testkit::git_in(&source, &args).lines().count();
            gits.push(started.elapsed());
        }
        let best = |samples: &[std::time::Duration]| samples.iter().min().copied().unwrap();
        eprintln!(
            "{text:40} ours {:>9.1?} (first {:.1?}, 50th {:.1?}, {found} found)  git {:>9.1?} ({git_found} found)  ratio {:.2}",
            best(&ours),
            first.unwrap_or_default(),
            fifty.unwrap_or_default(),
            best(&gits),
            best(&ours).as_secs_f64() / best(&gits).as_secs_f64(),
        );
    }
}
