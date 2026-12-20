//! A deeply nested issue form or front matter is a problem, not a crash, and ordinary
//! nesting still parses.

use lycoris_github::{IssueTemplates, MAX_TEMPLATE_BYTES, TemplateFile};

/// The stack of a GPUI background worker: `std::thread::Builder` without `stack_size`, which
/// is Rust's 2 MiB default. Issue templates are parsed there (`load_issue_templates` runs on
/// `cx.background_spawn` from the New issue sheet).
const WORKER_STACK: usize = 2 * 1024 * 1024;

/// Parses `files` on a thread with a worker's stack. A stack overflow aborts the whole test
/// process (as it aborts the app), so this returning at all is half the assertion.
fn parse_on_worker(files: Vec<TemplateFile>) -> IssueTemplates {
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(move || IssueTemplates::parse(files))
        .unwrap()
        .join()
        .unwrap()
}

fn form(text: String) -> TemplateFile {
    TemplateFile {
        filename: "bug.yml".to_owned(),
        text,
    }
}

/// `- - - … x` nests one sequence per two bytes, and `Parser::block` /
/// `Parser::sequence` recurse once per level with no depth limit.
#[test]
fn a_deeply_nested_issue_form_is_a_problem_not_a_crash() {
    let text = format!("{}x\n", "- ".repeat(20_000));
    assert!(
        text.len() as u64 <= MAX_TEMPLATE_BYTES,
        "under the size cap"
    );
    let parsed = parse_on_worker(vec![form(text)]);
    assert_eq!(parsed.templates.len(), 0);
    assert_eq!(parsed.problems.len(), 1, "{:?}", parsed.problems);
}

/// The same through Markdown front matter, the other YAML entry point.
#[test]
fn deeply_nested_front_matter_is_a_problem_not_a_crash() {
    let text = format!("---\nlabels:\n{}x\n---\nBody\n", "- ".repeat(20_000));
    assert!(
        text.len() as u64 <= MAX_TEMPLATE_BYTES,
        "under the size cap"
    );
    let parsed = parse_on_worker(vec![TemplateFile {
        filename: "bug.md".to_owned(),
        text,
    }]);
    assert_eq!(parsed.templates.len(), 0);
    assert_eq!(parsed.problems.len(), 1, "{:?}", parsed.problems);
}

/// Guard for the fix: the nesting real templates use (a few levels; here 7 in an extra front
/// matter key, which templates ignore) still reads.
#[test]
fn ordinary_nesting_still_parses() {
    let text = "---\nname: Bug\nabout: d\nextra:\n  - - - - - - x\n---\nBody\n".to_owned();
    let parsed = parse_on_worker(vec![TemplateFile {
        filename: "bug.md".to_owned(),
        text,
    }]);
    assert!(parsed.problems.is_empty(), "{:?}", parsed.problems);
    assert_eq!(parsed.templates.len(), 1);
}
