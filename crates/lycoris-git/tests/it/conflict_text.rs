//! `ConflictText` against `git merge-file`, the oracle for the conflict editor's result:
//! over a corpus of conflict shapes, in every conflict style git writes, parsing
//! git's conflicted output and resolving every block one way must give byte for byte what
//! `git merge-file` gives for that resolution (`--ours`, `--theirs`, `--union`), and leaving
//! every block unresolved must give the conflicted file back. The parse is settled with the
//! three versions (`ConflictText::with_sides`), as `read_conflict` does with the index
//! stages, so a side holding a line like a marker (a setext heading's `=======`) still
//! resolves as git does.

use bstr::{BString, ByteSlice as _};
use lycoris_git::{BlockChoice, BlockSide, ConflictText};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

/// The conflict styles git writes (`merge.conflictStyle`).
const STYLES: [Option<&str>; 3] = [None, Some("--diff3"), Some("--zdiff3")];

/// `(name, base, ours, theirs)`: the corpus.
const CORPUS: &[(&str, &str, &str, &str)] = &[
    (
        "one block in the middle",
        "a\nb\nc\n",
        "a\nours\nc\n",
        "a\ntheirs\nc\n",
    ),
    (
        "two blocks with a clean change between them",
        "a\nb\nc\nd\ne\nf\ng\n",
        "a\nB1\nc\nd\ne\nF1\ng\n",
        "a\nB2\nc\nD\ne\nF2\ng\n",
    ),
    (
        "a block at the start",
        "a\nb\nc\n",
        "A1\nb\nc\n",
        "A2\nb\nc\n",
    ),
    (
        "a block at the end",
        "a\nb\nc\n",
        "a\nb\nC1\n",
        "a\nb\nC2\n",
    ),
    (
        "both sides end without a newline",
        "a\nb\nc",
        "a\nb\nC1",
        "a\nb\nC2",
    ),
    (
        "only ours ends without a newline",
        "a\nb\nc\n",
        "a\nb\nC1",
        "a\nb\nC2\n",
    ),
    (
        "only theirs ends without a newline",
        "a\nb\nc\n",
        "a\nb\nC1\n",
        "a\nb\nC2",
    ),
    (
        "ours deletes what theirs changes",
        "a\nb\nc\nd\n",
        "a\nd\n",
        "a\nB\nC\nd\n",
    ),
    (
        "theirs deletes the end ours changes",
        "a\nb\nc\n",
        "a\nB\nC\n",
        "a\n",
    ),
    ("both add to an empty file", "", "one\ntwo\n", "uno\ndos\n"),
    (
        "CR LF line endings",
        "a\r\nb\r\nc\r\n",
        "a\r\nours\r\nc\r\n",
        "a\r\ntheirs\r\nc\r\n",
    ),
    (
        "CR LF without a final newline",
        "a\r\nb\r\nc",
        "a\r\nb\r\nC1",
        "a\r\nb\r\nC2",
    ),
    (
        "common lines inside the conflict (zdiff3 moves them out)",
        "a\nb\nz\n",
        "a\nsame\nX1\nsame2\nz\n",
        "a\nsame\nX2\nsame2\nz\n",
    ),
    (
        "a setext heading outside the conflict",
        "Title\n=====\n\nbody\n",
        "Title\n=======\n\nours\n",
        "Title\n=======\n\ntheirs\n",
    ),
    (
        "non-ASCII text",
        "café\nnaïve\n",
        "café\nnaïve ünïcödé\n",
        "café\nnaïve 日本語\n",
    ),
    (
        "adjacent changes on alternating lines",
        "1\n2\n3\n4\n5\n6\n",
        "1\nA\n3\nB\n5\nC\n",
        "1\nX\n3\nY\n5\nZ\n",
    ),
    (
        "a setext heading (a separator line) inside ours",
        "intro\n",
        "intro\n\nChanges\n=======\n\nours text\n",
        "intro\n\nNotes\n-----\n\ntheirs text\n",
    ),
    (
        "a separator line inside theirs",
        "intro\n",
        "intro\nours text\n",
        "intro\nRelease\n=======\ntheirs text\n",
    ),
    (
        "a base marker line inside ours",
        "a\nb\n",
        "a\n|||||||\nours\n",
        "a\ntheirs\n",
    ),
];

/// Runs `git merge-file -p` over the three versions in `repo`'s directory with the labels
/// git's merge would show, returning its output and exit code (the number of conflicts).
fn merge_file(repo: &TestRepo, flags: &[&str], marker_size: usize) -> (BString, i32) {
    let size = format!("--marker-size={marker_size}");
    let mut args = vec![
        "merge-file",
        "-p",
        &size,
        "-L",
        "HEAD",
        "-L",
        "base",
        "-L",
        "topic",
    ];
    args.extend_from_slice(flags);
    args.extend_from_slice(&["ours.txt", "base.txt", "theirs.txt"]);
    let output = repo.git_output(&args);
    let code = output.status.code().unwrap();
    assert!(code >= 0, "merge-file failed: {}", output.stderr.as_bstr());
    (output.stdout.into(), code)
}

/// Checks every resolution of `(base, ours, theirs)` against `git merge-file` in every style.
/// A block the versions cannot settle (several `=======` lines that each split it into whole
/// lines of the versions) is flagged ambiguous, and the conflict editor then refuses to take
/// a side; such a file is checked only unresolved, and only when `may_stay_ambiguous`.
fn check_against_git(
    repo: &TestRepo,
    name: &str,
    [base, ours, theirs]: [&[u8]; 3],
    may_stay_ambiguous: bool,
) {
    repo.write("base.txt", base);
    repo.write("ours.txt", ours);
    repo.write("theirs.txt", theirs);
    let missing = |side: &[u8]| side.last().is_some_and(|&byte| byte != b'\n');
    for marker_size in [7, 10] {
        for style in STYLES {
            let flags: Vec<&str> = style.into_iter().collect();
            let context = format!("{name} ({style:?}, markers of {marker_size})");
            let (conflicted, conflicts) = merge_file(repo, &flags, marker_size);
            let text = ConflictText::parse(conflicted.clone(), marker_size)
                .with_missing_final_newline(missing(ours), missing(theirs))
                .with_sides(Some(base), Some(ours), Some(theirs));
            let settled = text.blocks().iter().all(|block| !block.ambiguous);
            assert!(
                settled || may_stay_ambiguous,
                "{context}: the versions settle every block"
            );
            assert_eq!(
                text.blocks().len(),
                usize::try_from(conflicts).unwrap(),
                "{context}: one block per conflict git counted"
            );
            let all = |choice: BlockChoice| vec![choice; text.blocks().len()];
            assert_eq!(
                text.render(&all(BlockChoice::Unresolved)),
                conflicted,
                "{context}: unresolved"
            );
            if !settled {
                continue;
            }
            for (choice, favor) in [
                (BlockChoice::Ours, "--ours"),
                (BlockChoice::Theirs, "--theirs"),
                (BlockChoice::OursThenTheirs, "--union"),
            ] {
                let mut favored = flags.clone();
                favored.push(favor);
                let (expected, _) = merge_file(repo, &favored, marker_size);
                assert_eq!(
                    text.render(&all(choice)).as_bstr(),
                    expected.as_bstr(),
                    "{context}: {favor}"
                );
            }
            assert_eq!(
                text.side_text(BlockSide::Ours),
                text.render(&all(BlockChoice::Ours)),
                "{context}: the ours side is the file with every block taken from ours"
            );
            assert_eq!(
                text.side_text(BlockSide::Theirs),
                text.render(&all(BlockChoice::Theirs)),
                "{context}: the theirs side"
            );
            assert_eq!(
                text.has_base(),
                style.is_some() && conflicts > 0,
                "{context}: the base is written by diff3 and zdiff3 only"
            );
        }
    }
}

#[test]
fn every_resolution_of_the_corpus_matches_git_merge_file() {
    let repo = TestRepo::new();
    for (name, base, ours, theirs) in CORPUS {
        check_against_git(
            &repo,
            name,
            [base.as_bytes(), ours.as_bytes(), theirs.as_bytes()],
            false,
        );
    }
}

#[test]
fn a_mixed_resolution_takes_each_block_from_its_choice() {
    let repo = TestRepo::new();
    repo.write("base.txt", "a\nb\nc\nd\ne\nf\ng\nh\ni\n");
    repo.write("ours.txt", "a\nB1\nc\nd\nE1\nf\ng\nH1\ni\n");
    repo.write("theirs.txt", "a\nB2\nc\nd\nE2\nf\ng\nH2\ni\n");
    let (conflicted, conflicts) = merge_file(&repo, &["--diff3"], 7);
    assert_eq!(conflicts, 3);
    let text = ConflictText::parse(conflicted, 7);
    let choices = [
        BlockChoice::Theirs,
        BlockChoice::TheirsThenOurs,
        BlockChoice::Custom("hand\n".into()),
    ];
    assert_eq!(
        text.render(&choices),
        "a\nB2\nc\nd\nE2\nE1\nf\ng\nhand\ni\n"
    );
    assert_eq!(
        text.choice_text(1, &BlockChoice::TheirsThenOurs),
        "E2\nE1\n"
    );
    // A choice list shorter than the blocks leaves the rest unresolved.
    let partial = text.render(&choices[..1]);
    assert!(partial.starts_with(b"a\nB2\nc\nd\n<<<<<<< HEAD\nE1\n"));
}

/// Lines drawn from a small alphabet, so that random versions overlap and conflict often.
fn version() -> impl Strategy<Value = Vec<u8>> {
    (
        proptest::collection::vec(
            prop_oneof!["a", "b", "c", "d", "e", "x y", "", "=======", "|||||||"],
            0..12,
        ),
        any::<bool>(),
    )
        .prop_map(|(lines, final_newline)| {
            let mut text = lines.join("\n");
            if final_newline && !text.is_empty() {
                text.push('\n');
            }
            text.into_bytes()
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn random_versions_match_git_merge_file(
        base in version(),
        ours in version(),
        theirs in version(),
    ) {
        let repo = TestRepo::new();
        check_against_git(&repo, "random", [&base, &ours, &theirs], true);
    }
}
