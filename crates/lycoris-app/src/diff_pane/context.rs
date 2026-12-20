//! The pure parts of loading a file into the pane: picking the shown file out of a diff, and
//! the lines of its new side that context expansion reveals.
//!
//! A diff shows a few lines around each change. The expand buttons ask for the hidden lines
//! by number; the pane answers from the file's new side, which it reads once per shown file
//! (through `Repository::read_file`, off the UI thread) and splits here.

use std::ops::Range;

use bstr::{BStr, ByteSlice as _};
use gpui::SharedString;
use lycoris_diff::{Diff, FileDiff};

/// Files larger than this are not read for context expansion: the size tier above which a
/// diff renders without highlighting. The diff itself still shows.
pub(super) const MAX_CONTEXT_FILE_BYTES: usize = 20 * 1024 * 1024;

/// The file of `diff` that shows `path`: the entry whose new path is `path`, else the one
/// whose old path is `path` (a deleted file). A rename's old path finds nothing: the file
/// shows under its new path.
pub(super) fn pick<'a>(diff: &'a Diff, path: &BStr) -> Option<&'a FileDiff> {
    let by_new = diff.files.iter().find(|file| {
        file.new_path
            .as_ref()
            .is_some_and(|new| new.as_bstr() == path)
    });
    let by_old = || {
        diff.files.iter().find(|file| {
            file.new_path.is_none()
                && file
                    .old_path
                    .as_ref()
                    .is_some_and(|old| old.as_bstr() == path)
        })
    };
    by_new.or_else(by_old)
}

/// `bytes` split into display lines as git numbers them: on `\n`, without the newline, with
/// a final line that lacks one kept. Invalid UTF-8 shows as replacement characters.
pub(super) fn split_lines(bytes: &[u8]) -> Vec<SharedString> {
    let mut lines: Vec<SharedString> = bytes
        .split_str("\n")
        .map(|line| SharedString::from(line.to_str_lossy().into_owned()))
        .collect();
    // `a\nb\n` splits into `a`, `b` and an empty remainder that is not a line.
    if bytes.ends_with(b"\n") || bytes.is_empty() {
        lines.pop();
    }
    lines
}

/// The lines numbered `range` (1-based, end exclusive) of `lines`; fewer when the file ends
/// first, none for a range that starts past its end.
pub(super) fn slice(lines: &[SharedString], range: &Range<u32>) -> Vec<SharedString> {
    let index = |number: u32| usize::try_from(number.saturating_sub(1)).unwrap_or(usize::MAX);
    let start = index(range.start).min(lines.len());
    let end = index(range.end).clamp(start, lines.len());
    lines
        .get(start..end)
        .map_or_else(Vec::new, <[SharedString]>::to_vec)
}

/// The line count of a file split by [`split_lines`], as the diff view's bound on expansion.
pub(super) fn line_count(lines: &[SharedString]) -> u32 {
    u32::try_from(lines.len()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use bstr::BString;
    use lycoris_diff::parse;

    use super::*;

    fn texts(lines: &[SharedString]) -> Vec<&str> {
        lines.iter().map(SharedString::as_ref).collect()
    }

    #[test]
    fn lines_split_like_git_numbers_them() {
        assert_eq!(texts(&split_lines(b"a\nb\n")), ["a", "b"]);
        assert_eq!(texts(&split_lines(b"a\nb")), ["a", "b"], "no final newline");
        assert_eq!(
            texts(&split_lines(b"a\n\n")),
            ["a", ""],
            "a blank last line"
        );
        assert_eq!(split_lines(b""), Vec::<SharedString>::new());
        assert_eq!(texts(&split_lines(b"\xff\n")), ["\u{fffd}"]);
    }

    #[test]
    fn slices_clamp_at_the_end_of_the_file() {
        let lines = split_lines(b"1\n2\n3\n4\n");
        assert_eq!(texts(&slice(&lines, &(2..4))), ["2", "3"]);
        assert_eq!(texts(&slice(&lines, &(3..10))), ["3", "4"]);
        assert_eq!(slice(&lines, &(9..12)), Vec::<SharedString>::new());
        assert_eq!(slice(&lines, &(3..3)), Vec::<SharedString>::new());
    }

    #[test]
    fn the_shown_file_is_found_by_new_then_old_path() {
        let diff = parse(
            b"diff --git a/old.rs b/new.rs\n\
              similarity index 90%\n\
              rename from old.rs\n\
              rename to new.rs\n\
              diff --git a/gone.rs b/gone.rs\n\
              deleted file mode 100644\n\
              index 1111111..0000000\n\
              --- a/gone.rs\n\
              +++ /dev/null\n\
              @@ -1 +0,0 @@\n\
              -x\n",
        );
        let path = |file: &FileDiff| file.path().map(BString::from);
        assert_eq!(
            pick(&diff, b"new.rs".as_bstr()).and_then(path),
            Some(BString::from("new.rs"))
        );
        assert_eq!(
            pick(&diff, b"gone.rs".as_bstr()).and_then(path),
            Some(BString::from("gone.rs"))
        );
        assert!(
            pick(&diff, b"old.rs".as_bstr()).is_none(),
            "a rename shows under its new path"
        );
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 64,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn split_lines_and_slice_clamp_and_match_git_line_numbering(
                bytes in prop::collection::vec(any::<u8>(), 0..=256),
                start in 0u32..=300,
                end in 0u32..=300,
            ) {
                let lines = split_lines(&bytes);
                let expected_count = if bytes.is_empty() {
                    0
                } else {
                    let newlines = bytes.split(|&b| b == b'\n').count() - 1;
                    if bytes.ends_with(b"\n") {
                        newlines
                    } else {
                        newlines + 1
                    }
                };
                prop_assert_eq!(lines.len(), expected_count);
                prop_assert_eq!(line_count(&lines), u32::try_from(expected_count).unwrap());

                let range = start..end;
                let sliced = slice(&lines, &range);
                prop_assert!(sliced.len() <= lines.len());
                if start >= end || start == 0 && end == 0 {
                    // When start >= end, clamp guarantees empty output.
                    if start >= end {
                        prop_assert!(sliced.is_empty());
                    }
                }
                for line in &sliced {
                    prop_assert!(!line.contains('\n'));
                }
            }
        }
    }
}
