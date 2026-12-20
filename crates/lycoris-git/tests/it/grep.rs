//! Searching a commit's files, with `git grep` as the oracle.

use std::fmt::Write as _;

use bstr::{BString, ByteSlice as _};
use lycoris_git::{
    GREP_MAX_LINE_BYTES, GitError, GrepMatch, GrepOutcome, GrepQuery, Interrupt, Oid, Repository,
    command_log,
};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).trim().parse().unwrap()
}

fn fixture() -> TestRepo {
    let repo = TestRepo::script(
        "write src/lib.rs pub fn render(frame: &Frame) {}
         write src/view.rs // Render the view
         write 'docs/my notes.md' how to render: a:b
         write other.txt nothing here
         commit first
         write src/lib.rs pub fn draw(frame: &Frame) {}
         write src/extra.rs fn render_all() { render(); render(); }
         commit second",
    );
    // A binary file that contains the word: `-I` leaves it out.
    repo.write("blob.bin", b"render\0\x01\x02render");
    repo.write("crlf.txt", b"render one\r\nrender two\r\n");
    repo.run("add blob.bin\nadd crlf.txt\ncommit third");
    repo
}

fn query(pattern: &str, regex: bool, case_sensitive: bool) -> GrepQuery {
    GrepQuery {
        pattern: pattern.to_owned(),
        regex,
        case_sensitive,
    }
}

fn search(
    engine: &Repository,
    commit: Oid,
    query: &GrepQuery,
    limit: usize,
) -> (Vec<GrepMatch>, GrepOutcome) {
    let mut found = Vec::new();
    let outcome = engine
        .grep(
            commit,
            query,
            limit,
            |one| found.push(one),
            &Interrupt::new(),
        )
        .unwrap();
    (found, outcome)
}

/// `git grep -n -I <flags> -e <pattern> <commit>` as `(path, line, text)`.
fn git_grep(
    repo: &TestRepo,
    commit: Oid,
    flags: &[&str],
    pattern: &str,
) -> Vec<(BString, u32, BString)> {
    let spec = commit.to_string();
    let mut args = vec!["grep", "-n", "-I", "-z"];
    args.extend_from_slice(flags);
    args.extend_from_slice(&["-e", pattern, &spec, "--"]);
    let output = repo.git_output(&args);
    output
        .stdout
        .split_str(b"\n")
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut fields = record.splitn_str(3, b"\0");
            let name = fields.next().unwrap();
            let line = fields.next().unwrap().to_str().unwrap().parse().unwrap();
            let text = fields.next().unwrap();
            let (_, path) = name.split_once_str(":").unwrap();
            let text = text.strip_suffix(b"\r").unwrap_or(text);
            (path.into(), line, text.into())
        })
        .collect()
}

fn as_git(found: &[GrepMatch]) -> Vec<(BString, u32, BString)> {
    found
        .iter()
        .map(|one| (one.path.clone(), one.line, one.text.clone()))
        .collect()
}

#[test]
fn results_equal_git_grep_at_the_commit_for_text_case_and_regex() {
    let repo = fixture();
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let first = oid(&repo, "HEAD~2");
    let cases: [(&str, bool, bool, &[&str]); 4] = [
        ("render", false, true, &["-F"]),
        ("render", false, false, &["-F", "-i"]),
        (r"fn [a-z_]+\(", true, true, &["-E"]),
        ("a:b", false, true, &["-F"]),
    ];
    for commit in [head, first] {
        for (pattern, regex, case_sensitive, flags) in cases {
            let (found, outcome) = search(
                &engine,
                commit,
                &query(pattern, regex, case_sensitive),
                10_000,
            );
            assert_eq!(outcome, GrepOutcome::Done);
            let expected = git_grep(&repo, commit, flags, pattern);
            assert!(
                !expected.is_empty(),
                "{pattern} matches something at {commit}"
            );
            assert_eq!(as_git(&found), expected, "{pattern} at {commit}");
        }
    }
    // The old commit is really searched, not the checkout.
    let (old, _) = search(&engine, first, &query("pub fn render", false, true), 100);
    assert_eq!(old.len(), 1);
    let (new, _) = search(&engine, head, &query("pub fn render", false, true), 100);
    assert_eq!(new, Vec::new());
}

#[test]
fn a_match_names_its_column_and_binary_files_are_skipped() {
    let repo = fixture();
    let engine = open(&repo);
    let (found, _) = search(
        &engine,
        oid(&repo, "HEAD"),
        &query("render", false, true),
        100,
    );
    assert!(found.iter().all(|one| one.path != "blob.bin"));
    let notes = found
        .iter()
        .find(|one| one.path == "docs/my notes.md")
        .unwrap();
    assert_eq!(
        (notes.line, notes.column),
        (1, 8),
        "the first match starts at byte 8"
    );
    assert!(!notes.truncated);
    let crlf: Vec<&GrepMatch> = found.iter().filter(|one| one.path == "crlf.txt").collect();
    assert_eq!(crlf.len(), 2);
    assert_eq!(
        crlf[1].text, "render two",
        "no carriage return in the preview"
    );
}

#[test]
fn the_limit_stops_git_and_says_so() {
    let repo = TestRepo::new();
    let mut text = String::new();
    for line in 0..5_000 {
        writeln!(text, "needle number {line}").unwrap();
    }
    repo.write("many.txt", &text);
    repo.run("add many.txt\ncommit many");
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let (found, outcome) = search(&engine, head, &query("needle", false, true), 120);
    assert_eq!(outcome, GrepOutcome::Capped);
    assert_eq!(found.len(), 120, "exactly the limit, never more");
    assert_eq!(found[119].line, 120);
    let (all, outcome) = search(&engine, head, &query("needle", false, true), 10_000);
    assert_eq!((all.len(), outcome), (5_000, GrepOutcome::Done));
}

#[test]
fn a_long_line_is_cut_and_marked() {
    let repo = TestRepo::new();
    repo.write(
        "min.js",
        format!("needle{}\n", "x".repeat(GREP_MAX_LINE_BYTES * 3)),
    );
    repo.run("add min.js\ncommit minified");
    let engine = open(&repo);
    let (found, _) = search(
        &engine,
        oid(&repo, "HEAD"),
        &query("needle", false, true),
        10,
    );
    assert_eq!(found.len(), 1);
    assert!(found[0].truncated);
    assert_eq!(found[0].text.len(), GREP_MAX_LINE_BYTES);
}

#[test]
fn a_bad_pattern_no_match_and_an_empty_pattern_are_outcomes() {
    let repo = fixture();
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let (found, outcome) = search(&engine, head, &query("(", true, true), 100);
    assert_eq!(found, Vec::new());
    assert!(
        matches!(&outcome, GrepOutcome::InvalidPattern(reason) if reason.contains("Unmatched")),
        "{outcome:?}"
    );
    // The same text is fine as a fixed string.
    let (_, outcome) = search(&engine, head, &query("(", false, true), 100);
    assert_eq!(outcome, GrepOutcome::Done);
    let (found, outcome) = search(
        &engine,
        head,
        &query("no such text anywhere", false, true),
        100,
    );
    assert_eq!((found.len(), outcome), (0, GrepOutcome::Done));
    let (found, outcome) = search(&engine, head, &query("", false, true), 100);
    assert_eq!((found.len(), outcome), (0, GrepOutcome::Done));
}

#[test]
fn an_interrupted_search_is_cancelled() {
    let repo = fixture();
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let result = engine.grep(
        oid(&repo, "HEAD"),
        &query("render", false, true),
        100,
        |_| panic!("nothing is delivered after the interrupt"),
        &interrupt,
    );
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
}

/// The speed guard of the code search: matches reach the sink while git is still
/// searching. A sink that stops the search at its first match must therefore see only a
/// small part of what a full search finds; an implementation that collected git's output
/// before handing anything over would deliver every match (or none) instead.
#[test]
fn matches_reach_the_sink_while_git_is_still_searching() {
    let repo = TestRepo::new();
    let mut body = String::new();
    for line in 0..4000 {
        body.push_str("needle on line ");
        body.push_str(&line.to_string());
        body.push('\n');
    }
    // Forty files of 4,000 matching lines: several megabytes of output, far more than a
    // pipe holds, so git cannot have finished when the first lines arrive.
    for file in 0..40 {
        repo.write(&format!("src/file{file:02}.txt"), &body);
    }
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "many matches"]);
    let repository = open(&repo);
    let commit = oid(&repo, "HEAD");
    let everything = 40 * 4000;

    let interrupt = Interrupt::new();
    let mut seen = 0usize;
    let outcome = repository.grep(
        commit,
        &query("needle", false, true),
        usize::MAX,
        |_| {
            seen += 1;
            interrupt.interrupt();
        },
        &interrupt,
    );
    assert!(
        matches!(outcome, Err(GitError::Cancelled { .. })),
        "{outcome:?}"
    );
    assert!(seen > 0, "the first match arrived");
    assert!(
        seen < everything / 4,
        "{seen} of {everything} matches arrived before git was stopped"
    );
}

/// Reaching the limit stops git there. Without that the result would be the
/// same, so the test above cannot tell; git would read the rest of the tree for output
/// nobody takes. git's log entry says how it ended: no exit code means it was stopped.
#[test]
fn reaching_the_limit_stops_git_instead_of_letting_it_finish() {
    let repo = TestRepo::new();
    let mut body = String::new();
    for line in 0..4000 {
        writeln!(body, "needle on line {line}").unwrap();
    }
    // Several megabytes of matches: far more than a pipe holds, so git cannot have ended
    // when the first one arrives.
    for file in 0..40 {
        repo.write(&format!("src/file{file:02}.txt"), &body);
    }
    repo.run("add src\ncommit many");
    let engine = open(&repo);
    let since = command_log().recorded();

    let (found, outcome) = search(
        &engine,
        oid(&repo, "HEAD"),
        &query("needle", false, true),
        1,
    );

    assert_eq!((found.len(), outcome), (1, GrepOutcome::Capped));
    let greps: Vec<_> = command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.contains(" grep "))
        .collect();
    assert_eq!(greps.len(), 1, "{greps:?}");
    assert_eq!(greps[0].exit_code, None, "git was stopped: {greps:?}");
}

/// A pattern that looks like an option is searched for, never read as one.
#[test]
fn a_pattern_starting_with_a_dash_is_text() {
    let repo = TestRepo::script(
        "write flags.txt --no-index and -e both
         commit first",
    );
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    for pattern in ["--no-index", "-e"] {
        let (found, outcome) = search(&engine, head, &query(pattern, false, true), 10);
        assert_eq!(outcome, GrepOutcome::Done, "{pattern}");
        assert_eq!(found.len(), 1, "{pattern}");
        assert_eq!(found[0].path, "flags.txt");
    }
}
