//! GitHub references found in plain text, and the look-alikes that must stay text.

use crate::support::{inlines, parsed};

/// The inlines of a one-paragraph document.
fn paragraph(markdown: &str) -> String {
    let shown = parsed(markdown);
    shown
        .strip_prefix("p: ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("not one paragraph: {shown}"))
        .to_owned()
}

#[test]
fn references_and_look_alikes() {
    let cases = [
        // Mentions.
        ("@octocat", r"@octocat"),
        ("hi @octocat!", r#""hi " @octocat "!""#),
        ("(@a-b-c)", r#""(" @a-b-c ")""#),
        ("@org/team-name", r"@org/team-name"),
        ("@org/", r#"@org "/""#),
        ("@trailing-", r#"@trailing "-""#),
        ("someone@localhost", r#""someone@localhost""#),
        ("a.@b", r#""a.@b""#),
        ("x/@y", r#""x/@y""#),
        ("@snake_case", r#""@snake_case""#),
        ("@-dash", r#""@-dash""#),
        ("@", r#""@""#),
        (
            &format!("@{}", "a".repeat(39)),
            &format!("@{}", "a".repeat(39)),
        ),
        (
            &format!("@{}", "a".repeat(40)),
            &format!("{:?}", format!("@{}", "a".repeat(40))),
        ),
        // Issue references.
        ("#1", r"#1"),
        ("fixes #123.", r#""fixes " #123 ".""#),
        ("(#5)", r#""(" #5 ")""#),
        ("owner/repo#7", r"owner/repo#7"),
        ("see owner/re.po_x-y#7,", r#""see " owner/re.po_x-y#7 ",""#),
        ("#0", r##""#0""##),
        ("#012", r##""#012""##),
        ("#12abc", r##""#12abc""##),
        ("#12_", r##""#12_""##),
        ("a#1", r#""a#1""#),
        ("&#1", r#""&#1""#),
        ("##1", "\"##1\""),
        // After a slash too, as in `#27/#29` (checked against GitHub on 2026-12-04).
        ("x/#1", r#""x/" #1"#),
        ("#27/#29", r#"#27 "/" #29"#),
        ("GH-9083", "GH-9083"),
        ("see gh-12.", r#""see " gh-12 ".""#),
        ("xGH-1", r#""xGH-1""#),
        ("GH-1x", r#""GH-1x""#),
        ("GH-01", r#""GH-01""#),
        ("a.b/c#1", r#""a.b/c#1""#),
        // Not a repository name, so only the plain reference after it counts.
        ("owner/..#1", r#""owner/.." #1"#),
        ("é#1", r#""é#1""#),
        ("#99999999999999999999", r##""#99999999999999999999""##),
        // Several in a row.
        ("@a #1 @b/c o/r#2", r#"@a " " #1 " " @b/c " " o/r#2"#),
    ];
    for (markdown, expected) in cases {
        assert_eq!(paragraph(markdown), expected, "{markdown:?}");
    }
}

#[test]
fn references_inside_emphasis_are_recognized() {
    let document = lycoris_markdown::parse("**@a fixed #2**");
    let lycoris_markdown::Block::Paragraph(content) = &document.blocks[0] else {
        panic!("{document:?}");
    };
    assert_eq!(inlines(content), r#"strong[@a " fixed " #2]"#);
}

#[test]
fn every_hash_shaped_word_is_a_candidate_until_a_lookup_decides() {
    use lycoris_markdown::{CommitReference, parse, parse_unverified};

    let markdown = "1234567, deadbeef, a1b2c3d and o/r@7654321\n\n\
                    | 1234567 |\n|---|\n| **abc1234** |\n\n> [see](https://x.test) 9999999";
    let unverified = parse_unverified(markdown);
    let candidates: Vec<String> = unverified
        .commits()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        candidates,
        [
            "1234567",
            "deadbeef",
            "a1b2c3d",
            "o/r@7654321",
            "1234567",
            "abc1234",
            "9999999"
        ]
    );

    // Without a lookup, `parse` keeps the hashes that mix letters and digits, and the text
    // of the rest merges back with its neighbours.
    let mut heuristic = unverified;
    heuristic.retain_commits(CommitReference::looks_like_hash);
    assert_eq!(heuristic, parse(markdown));
    assert_eq!(
        paragraph("1234567, deadbeef, a1b2c3d and o/r@7654321"),
        r#""1234567, deadbeef, " commit(a1b2c3d) " and o/r@7654321""#
    );

    // A lookup keeps exactly what exists, whatever its shape, and a refused cross-repository
    // reference shows as typed.
    let mut looked_up = parse_unverified("1234567, o/r@7654321 and a1b2c3d.");
    looked_up.retain_commits(|commit| commit.sha == "1234567");
    assert_eq!(
        crate::support::show(&looked_up),
        "p: commit(1234567) \", o/r@7654321 and a1b2c3d.\"\n"
    );
}

#[test]
fn commit_messages_keep_the_hashes_that_look_like_one() {
    let message = lycoris_markdown::parse_commit_message("revert 1234567 and a1b2c3d");
    assert_eq!(
        inlines(&message),
        r#""revert 1234567 and " commit(a1b2c3d)"#
    );
}
