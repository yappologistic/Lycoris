//! What views ask a parsed file: counts, mode and line-ending changes, side-by-side rows and
//! size tiers.

use std::fmt::Write as _;

use bstr::BString;
use expect_test::expect;
use lycoris_diff::{
    Content, DiffStats, EolChange, FileDiff, FileStatus, Hunk, Line, LineKind, LineRange, Mode,
    SizeClass, parse, size_class,
};

fn files(diff: &[u8]) -> Vec<FileDiff> {
    parse(diff).files
}

#[test]
fn stats_count_changed_lines() {
    let stats: Vec<DiffStats> = files(include_bytes!("../fixtures/multi_hunk.diff"))
        .iter()
        .map(FileDiff::stats)
        .collect();
    assert_eq!(
        stats,
        [
            DiffStats {
                added: 2,
                removed: 2
            },
            DiffStats {
                added: 3,
                removed: 2
            }
        ]
    );
}

#[test]
fn display_path_falls_back_to_the_old_path() {
    let deleted = &files(include_bytes!("../fixtures/deleted_file.diff"))[0];
    assert_eq!(deleted.path(), Some("gone.txt".into()));
}

#[test]
fn mode_changes_and_kinds() {
    assert!(files(include_bytes!("../fixtures/mode_change.diff"))[0].mode_changed());
    assert!(!files(include_bytes!("../fixtures/multi_hunk.diff"))[0].mode_changed());
    // An added file has no old mode to compare.
    assert!(!files(include_bytes!("../fixtures/new_file.diff"))[0].mode_changed());

    assert!(Mode::EXECUTABLE.is_executable() && !Mode::REGULAR.is_executable());
    assert!(Mode::SYMLINK.is_symlink() && !Mode::SYMLINK.is_executable());
    assert!(Mode::SUBMODULE.is_submodule() && !Mode::SUBMODULE.is_symlink());
    assert_eq!(Mode::new(0o40_000).to_string(), "040000");
}

#[test]
fn line_ending_only_changes() {
    let eol = |diff: &[u8]| files(diff)[0].eol_change();
    assert_eq!(
        eol(include_bytes!("../fixtures/eol_crlf_to_lf.diff")),
        Some(EolChange::CrlfToLf)
    );
    assert_eq!(
        eol(b"@@ -1,2 +1,2 @@\n-a\n-b\n+a\r\n+b\r\n"),
        Some(EolChange::LfToCrlf)
    );
    // A content change among CRLF lines is not a line-ending change.
    assert_eq!(eol(include_bytes!("../fixtures/crlf.diff")), None);
    // Mixed directions, unpaired lines and mode-only changes are not either.
    assert_eq!(eol(b"@@ -1,2 +1,2 @@\n-a\r\n-b\n+a\n+b\r\n"), None);
    assert_eq!(eol(b"@@ -1,1 +1,2 @@\n-a\r\n+a\n+b\n"), None);
    assert_eq!(eol(include_bytes!("../fixtures/mode_change.diff")), None);
}

#[test]
fn split_rows_pair_changes_by_position() {
    let file = &files(include_bytes!("../fixtures/multi_hunk.diff"))[1];
    let hunk = &file.hunks()[1];
    let side = |index: Option<usize>| {
        index.map_or("·".to_owned(), |index| {
            String::from_utf8_lossy(&hunk.lines[index].text)
                .trim()
                .to_owned()
        })
    };
    let mut rows = String::new();
    for row in hunk.split_rows() {
        writeln!(rows, "{:<10} | {}", side(row.old), side(row.new)).unwrap();
    }
    expect![[r"
        b6         | b6
        b7         | b7
        b8         | b8
        b9         | b9 changed
        ·          | b9b
        b10        | b10
        b11        | b11
        b12        | b12
    "]]
    .assert_eq(&rows);
}

/// A file whose single hunk has `lines` added lines of `width` bytes each.
fn sized(lines: usize, width: usize) -> FileDiff {
    let line = |n: usize| Line {
        kind: LineKind::Added,
        text: BString::from(vec![b'x'; width]),
        old_line: None,
        new_line: Some(u32::try_from(n + 1).unwrap()),
        no_newline_at_eof: false,
    };
    FileDiff {
        old_path: None,
        new_path: Some("f".into()),
        status: FileStatus::Added,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content: Content::Text(vec![Hunk {
            old: LineRange::default(),
            new: LineRange {
                start: 1,
                count: u32::try_from(lines).unwrap(),
            },
            section: BString::default(),
            lines: (0..lines).map(line).collect(),
        }]),
    }
}

#[test]
fn size_tiers_follow_bytes_and_lines() {
    const MB: usize = 1 << 20;
    // Each line counts its bytes plus the newline.
    assert_eq!(size_class(&sized(1, MB - 1)), SizeClass::Normal);
    assert_eq!(size_class(&sized(1, MB)), SizeClass::Large);
    assert_eq!(size_class(&sized(1, 5 * MB)), SizeClass::Huge);
    assert_eq!(size_class(&sized(1, 20 * MB)), SizeClass::Refuse);
    assert_eq!(size_class(&sized(20_000, 1)), SizeClass::Normal);
    assert_eq!(size_class(&sized(20_001, 1)), SizeClass::Large);
    assert_eq!(size_class(&sized(100_001, 1)), SizeClass::Huge);
    // Binary content is summarised, never rendered, whatever its size.
    assert_eq!(
        size_class(&files(include_bytes!("../fixtures/binary.diff"))[0]),
        SizeClass::Normal
    );
}
