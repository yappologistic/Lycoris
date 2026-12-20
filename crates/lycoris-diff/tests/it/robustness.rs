//! Untrusted input: pull request patches come from the network, so nothing may panic, and
//! text the parser does not understand must come back verbatim.

use bstr::ByteSlice;
use lycoris_diff::{
    Content, LineSelection, PatchMode, intraline, parse, selection_patch, size_class,
};
use proptest::prelude::*;

/// Lines that look like parts of diffs, to steer random input into the parser's branches.
const FRAGMENTS: &[&str] = &[
    "diff --git a/f b/f\n",
    "diff --git \"a/q\\303\" b/q\n",
    "diff --cc m\n",
    "--- a/f\n",
    "--- /dev/null\n",
    "+++ b/f\n",
    "+++ /dev/null\n",
    "@@ -1,2 +1,2 @@ section\n",
    "@@ -0,0 +1 @@\n",
    "@@ -3 +3,0 @@\n",
    "@@ -1,x +1 @@\n",
    " context\n",
    "-removed\n",
    "+added\n",
    "\\ No newline at end of file\n",
    "\n",
    "new file mode 100644\n",
    "deleted file mode 100755\n",
    "old mode 100644\n",
    "new mode 9\n",
    "rename from \"bad\n",
    "rename to b\n",
    "similarity index 101%\n",
    "index 0000000..1111111 100644\n",
    "Binary files a/f and b/f differ\n",
    "GIT binary patch\n",
    "literal 12\n",
    "delta x\n",
    "zcmV?d00001\n",
    "commit 0123456789\n",
    "-- \n",
    "\r\n",
    "x",
];

fn diffish() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop::sample::select(FRAGMENTS), 0..40)
        .prop_map(|parts| parts.concat().into_bytes())
}

/// Exercises every public function on whatever the parser produced.
fn use_everything(input: &[u8]) {
    for file in parse(input).files {
        let all = LineSelection::all(&file);
        for mode in [PatchMode::Stage, PatchMode::Unstage, PatchMode::Discard] {
            if let Some(patch) = selection_patch(&file, &all, mode) {
                // A generated patch is always well-formed enough to parse back as text.
                let reparsed = parse(&patch);
                assert!(
                    reparsed
                        .files
                        .iter()
                        .all(|file| matches!(file.content, Content::Text(_))),
                    "patch does not parse back: {:?}",
                    patch.as_bstr()
                );
            }
        }
        let _ = (size_class(&file), file.stats(), file.eol_change());
        for hunk in file.hunks() {
            for row in hunk.split_rows() {
                if let (Some(old), Some(new)) = (row.old, row.new) {
                    let _ = intraline(&hunk.lines[old].text, &hunk.lines[new].text);
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn arbitrary_bytes_never_panic(input in prop::collection::vec(any::<u8>(), 0..512)) {
        use_everything(&input);
    }

    #[test]
    fn diff_shaped_noise_never_panics(input in diffish()) {
        use_everything(&input);
    }

    #[test]
    fn text_that_is_not_a_diff_comes_back_verbatim(
        lines in prop::collection::vec("[a-zA-Z0-9 :#.,]{0,20}", 1..20)
    ) {
        // No line starts like a file or hunk header, so the whole input is one raw entry,
        // minus the blank lines before its first text.
        let input: String = lines.iter().flat_map(|line| [line.as_str(), "\n"]).collect();
        let first_text = lines.iter().position(|line| !line.trim().is_empty());
        let files = parse(input.as_bytes()).files;
        match first_text {
            None => prop_assert!(files.is_empty()),
            Some(first) => {
                let expected: String = lines[first..].iter().flat_map(|line| [line.as_str(), "\n"]).collect();
                prop_assert_eq!(files.len(), 1);
                prop_assert_eq!(&files[0].content, &Content::Unparsed(expected.into_bytes().into()));
            }
        }
    }
}
