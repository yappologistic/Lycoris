//! [`DiffReader`]: a diff parsed in pieces is the diff parsed whole, and the lines of a file
//! over the limit are counted instead of kept.

use bstr::ByteSlice as _;
use lycoris_diff::{Content, Diff, DiffReader, SizeClass, parse, size_class};
use proptest::prelude::*;

fn read(mut reader: DiffReader, input: &[u8], cuts: &[usize]) -> Diff {
    let mut rest = input;
    for cut in cuts
        .iter()
        .cycle()
        .take(input.len() * usize::from(!cuts.is_empty()))
    {
        let (piece, after) = rest.split_at((*cut).min(rest.len()));
        reader.push(piece);
        rest = after;
    }
    reader.push(rest);
    reader.finish()
}

fn corpus() -> Vec<(String, Vec<u8>)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "diff")
        })
        .map(|path| (path.display().to_string(), std::fs::read(&path).unwrap()))
        .collect();
    files.sort();
    files
}

#[test]
fn the_corpus_reads_the_same_in_pieces() {
    let corpus = corpus();
    assert!(corpus.len() > 20, "{} fixtures", corpus.len());
    let all: Vec<u8> = corpus.iter().flat_map(|(_, bytes)| bytes.clone()).collect();
    for (name, bytes) in corpus.iter().chain([&("all of them".to_owned(), all)]) {
        for cuts in [&[1][..], &[7], &[13, 2, 40], &[]] {
            assert_eq!(
                read(DiffReader::new(), bytes, cuts),
                parse(bytes),
                "{name} in pieces of {cuts:?}"
            );
        }
    }
}

#[test]
fn unmerged_notices_are_left_out() {
    let input = b"* Unmerged path a\ndiff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n\
        +* Unmerged path b\n* Unmerged path c\n";
    let expected =
        parse(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+* Unmerged path b\n");
    for cuts in [&[1][..], &[20], &[]] {
        assert_eq!(read(DiffReader::new(), input, cuts), expected, "{cuts:?}");
    }
}

/// Three million lines are not kept: their counts are, with the file's paths and modes, and
/// the files around it are whole.
#[test]
fn a_file_over_the_limit_keeps_its_counts_only() {
    let small = "diff --git a/s b/s\n--- a/s\n+++ b/s\n@@ -1 +1 @@\n-a\n+b\n";
    let mut input = small.as_bytes().to_vec();
    input.extend(b"diff --git a/big b/big\nnew file mode 100755\n--- /dev/null\n+++ b/big\n");
    input.extend(b"@@ -0,0 +1,3000000 @@\n");
    input.extend("+0123456789\n".repeat(3_000_000).bytes());
    input.extend(small.replace("/s", "/t").bytes());

    let diff = read(DiffReader::new(), &input, &[65_536]);

    let paths: Vec<_> = diff
        .files
        .iter()
        .map(|f| f.path().unwrap().to_str_lossy())
        .collect();
    assert_eq!(paths, ["s", "big", "t"]);
    let whole = parse(small.as_bytes());
    assert_eq!(diff.files[0], whole.files[0]);
    assert_eq!(diff.files[2].content, whole.files[0].content);
    let big = &diff.files[1];
    assert_eq!(
        big.content,
        Content::Omitted {
            added: 3_000_000,
            removed: 0,
            lines: 3_000_000,
            bytes: 33_000_000,
        }
    );
    assert_eq!(big.stats().added, 3_000_000);
    assert_eq!(size_class(big), SizeClass::Refuse);
    assert_eq!(
        big.new_mode.map(|mode| mode.to_string()),
        Some("100755".to_owned())
    );
}

/// A conflict's combined section after a file over the limit is a file of its own, as in
/// [`parse`], and its lines do not count for the file above it.
#[test]
fn a_combined_section_ends_the_file_above_it() {
    let git = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n one\n+two\n";
    for header in ["diff --cc g", "diff --combined g"] {
        let combined =
            format!("{header}\n--- a/g\n+++ b/g\n@@@ -1,1 -1,1 +1,2 @@@\n  a\n++b\n++c\n");
        let text = format!("{git}{combined}{git}");
        let whole = parse(text.as_bytes());
        assert_eq!(whole.files.len(), 3, "{header}");
        for (limit, omitted) in [(1, true), (2, false)] {
            for cuts in [&[1][..], &[20], &[]] {
                let read = read(DiffReader::with_limits(1000, limit), text.as_bytes(), cuts);
                assert_eq!(read.files.len(), 3, "{header}, {limit} lines, {cuts:?}");
                assert_eq!(read.files[1], whole.files[1], "{header}");
                for file in [&read.files[0], &read.files[2]] {
                    let kept = matches!(file.content, Content::Text { .. });
                    assert_eq!(
                        kept, !omitted,
                        "{header}, {limit} lines: {:?}",
                        file.content
                    );
                }
            }
        }
    }
}

#[test]
fn a_single_endless_line_is_not_kept() {
    let mut reader = DiffReader::with_limits(1000, 1000);
    reader.push(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n one\n+");
    for _ in 0..100 {
        reader.push(&[b'x'; 100]);
    }
    let diff = reader.finish();
    assert_eq!(
        diff.files[0].content,
        Content::Omitted {
            added: 1,
            removed: 0,
            lines: 2,
            bytes: 4 + 10_000,
        }
    );
}

/// The counts of `file`'s hunks as a view would take them from the lines.
fn counts(diff: &Diff) -> Vec<(usize, usize, u64, u64)> {
    diff.files
        .iter()
        .map(|file| {
            let lines = || file.hunks().iter().flat_map(|hunk| &hunk.lines);
            (
                file.stats().added,
                file.stats().removed,
                lines().count() as u64,
                lines().map(|line| line.text.len() as u64 + 1).sum(),
            )
        })
        .collect()
}

fn line() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[ab]{0,6}",
        1 => Just("diff --git a/x b/x".to_owned()),
        1 => Just("@@ -1 +1 @@".to_owned()),
        1 => Just("* Unmerged path x".to_owned()),
        1 => Just("-- a/f\r".to_owned()),
    ]
}

/// One file's section with one hunk of `lines` under any markers.
fn section(name: usize, lines: &[(u8, String)], blank_empty: bool) -> String {
    let on = |marker| {
        lines
            .iter()
            .filter(|(m, _)| [0, marker].contains(m))
            .count()
    };
    let mut out = format!(
        "diff --git a/f{name} b/f{name}\n--- a/f{name}\n+++ b/f{name}\n@@ -1,{} +1,{} @@\n",
        on(1),
        on(2)
    );
    for (marker, text) in lines {
        let marker = [" ", "-", "+"][usize::from(*marker)];
        if !(blank_empty && marker == " " && text.is_empty()) {
            out.push_str(marker);
        }
        out.push_str(text);
        out.push('\n');
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    /// Any bytes at all, cut anywhere: no panic, and the same diff (without notices).
    #[test]
    fn any_text_reads_the_same_in_pieces(
        lines in prop::collection::vec(
            prop::sample::select(vec![
                "diff --git a/f b/f", "diff --git ", "diff --cc f", "--- a/f", "+++ b/f",
                "@@ -1 +1 @@", "@@ -1,2 +1 @@", "@@@ -1 -1 +1 @@@", "-a", "+b", " c", "",
                "\\ No newline at end of file", "Binary files a/f and b/f differ", "index 1..2",
                "GIT binary patch\nliteral 3\nKcmZ\n", "new file mode 100644", "stray", "* Unmerge",
            ]),
            0..24,
        ),
        end in any::<bool>(),
        cuts in prop::collection::vec(1..40usize, 0..4),
    ) {
        let mut text = lines.join("\n");
        if end {
            text.push('\n');
        }
        prop_assert_eq!(read(DiffReader::new(), text.as_bytes(), &cuts), parse(text.as_bytes()));
    }

    /// The counts of an omitted file are those of its lines, and a file is omitted exactly
    /// when its lines are over the limit.
    #[test]
    fn omitted_counts_are_those_of_the_lines(
        files in prop::collection::vec(
            prop::collection::vec((0..3u8, line()), 1..12), 1..4,
        ),
        blank_empty in any::<bool>(),
        max_lines in 0..12u64,
        max_bytes in 0..60u64,
        cuts in prop::collection::vec(1..40usize, 0..4),
    ) {
        let text: String = files
            .iter()
            .enumerate()
            .map(|(name, lines)| section(name, lines, blank_empty))
            .collect();
        let whole = parse(text.as_bytes());
        prop_assert_eq!(whole.files.len(), files.len());
        let read = read(DiffReader::with_limits(max_bytes, max_lines), text.as_bytes(), &cuts);
        prop_assert_eq!(read.files.len(), files.len());
        for ((read, whole), counted) in read.files.iter().zip(&whole.files).zip(counts(&whole)) {
            let (added, removed, lines, bytes) = counted;
            let expected = if lines > max_lines || bytes > max_bytes {
                Content::Omitted { added, removed, lines, bytes }
            } else {
                whole.content.clone()
            };
            prop_assert_eq!(&read.content, &expected);
            prop_assert_eq!(read.path(), whole.path());
        }
    }
}
