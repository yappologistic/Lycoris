//! Word-level ranges between a removed line and its added partner.

use lycoris_diff::intraline;

#[track_caller]
fn check(old: &str, new: &str, expected_old: &[&str], expected_new: &[&str]) {
    let (old_ranges, new_ranges) = intraline(old.as_bytes(), new.as_bytes());
    let pieces = |line: &str, ranges: &[std::ops::Range<usize>]| -> Vec<String> {
        ranges
            .iter()
            .map(|range| line[range.clone()].to_owned())
            .collect()
    };
    assert_eq!(
        (pieces(old, &old_ranges), pieces(new, &new_ranges)),
        (
            expected_old.iter().map(|s| (*s).to_owned()).collect(),
            expected_new.iter().map(|s| (*s).to_owned()).collect()
        ),
        "{old:?} → {new:?}"
    );
}

#[test]
fn changed_words() {
    check("let x = 1;", "let x = 2;", &["1"], &["2"]);
    check("foo(a)", "foo(a, b)", &[], &[", b"]);
    check("return value;", "return;", &[" value"], &[]);
    check(
        "call(first, second)",
        "call(second, first)",
        &["first", "second"],
        &["second", "first"],
    );
    check(
        "use std::io;",
        "use std::fmt::Write;",
        &["io"],
        &["fmt::Write"],
    );
}

#[test]
fn changes_separated_by_spaces_merge() {
    check("one two three", "one 2 3 three", &["two"], &["2 3"]);
}

#[test]
fn equal_and_rewritten_lines_have_no_ranges() {
    check("same", "same", &[], &[]);
    check("let x = foo(1);", "return bar;", &[], &[]);
    check("x", "y", &[], &[]);
}

#[test]
fn ranges_are_byte_ranges_on_character_boundaries() {
    check("naïve café", "naïve cafe", &["café"], &["cafe"]);
    // Invalid UTF-8 never panics and still yields ranges inside the line.
    let (old, new) = intraline(b"a \xff b", b"a \xfe b");
    assert!(old.iter().all(|range| range.end <= 5) && new.iter().all(|range| range.end <= 5));
}

#[test]
fn long_lines_stay_precise_for_one_edit_and_bounded_for_many() {
    let words: Vec<String> = (0..5_000).map(|i| format!("w{i}")).collect();
    let old = words.join(" ");

    let mut one = words.clone();
    one[2_500] = "changed".to_owned();
    check(&old, &one.join(" "), &["w2500"], &["changed"]);

    // Two edits far apart leave a middle too large to compare token by token: it is reported
    // as one range per side, from the first edit to the last.
    let mut two = words;
    two[100] = "first".to_owned();
    two[4_900] = "last".to_owned();
    let new = two.join(" ");
    let (old_ranges, new_ranges) = intraline(old.as_bytes(), new.as_bytes());
    assert_eq!(old_ranges.len(), 1);
    assert!(
        old[old_ranges[0].clone()].starts_with("w100 ")
            && old[old_ranges[0].clone()].ends_with(" w4900")
    );
    assert!(
        new[new_ranges[0].clone()].starts_with("first ")
            && new[new_ranges[0].clone()].ends_with(" last")
    );
}
