//! Highlighting the lines of one side of a hunk.

use expect_test::expect;
use lycoris_syntax::{Highlight, Language, highlight_lines};

use crate::support::{assert_well_formed, render};

#[test]
fn constructs_spanning_lines_are_split_per_line() {
    let lines: [&[u8]; 4] = [
        b"let a = 1; /* starts",
        b"   still a comment",
        b"ends */ a",
        b"",
    ];
    let spans = highlight_lines(Language::Rust, &lines);
    assert_eq!(spans.len(), lines.len());
    let rendered: Vec<String> = lines
        .iter()
        .zip(&spans)
        .map(|(line, spans)| {
            let line = std::str::from_utf8(line).unwrap();
            assert_well_formed(line, spans);
            render(line, spans)
        })
        .collect();
    expect![[r#"
        [
            "Keyword \"let\"\nNumber \"1\"\nPunctuation \";\"\nComment \"/* starts\"\n",
            "Comment \"   still a comment\"\n",
            "Comment \"ends */\"\n",
            "",
        ]
    "#]]
    .assert_debug_eq(&rendered);
}

#[test]
fn every_line_gets_an_entry_and_ranges_are_line_relative() {
    let lines: [&[u8]; 3] = [b"fn a() {}", b"", b"fn b() {}"];
    let spans = highlight_lines(Language::Rust, &lines);
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[1], [] as [lycoris_syntax::Span; 0]);
    assert_eq!(spans[0], spans[2], "same text, same line-relative spans");
    assert_eq!(spans[0][0].class, Highlight::Keyword);
    assert_eq!(spans[0][0].range, 0..2);
}

#[test]
fn no_lines_give_no_entries() {
    assert_eq!(
        highlight_lines(Language::Rust, &[]),
        [] as [Vec<lycoris_syntax::Span>; 0]
    );
}
