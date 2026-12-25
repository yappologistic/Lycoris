//! Helpers shared by the test modules.

use std::fmt::Write as _;

use bstr::{BStr, BString, ByteSlice};
use lycoris_diff::{Content, Diff, FileDiff, LineKind, LineSelection};
use proptest::prelude::*;

/// Renders a parsed diff as compact text for expect tests: one header line per file, then
/// its modes, similarity and content. Line rows show the old and new line numbers, the kind
/// marker and the bytes (escaped), with `⏎̸` for "no newline at end of file".
pub(crate) fn render(diff: &Diff) -> String {
    let mut out = String::new();
    for file in &diff.files {
        let path = |path: &Option<BString>| match path {
            Some(path) => format!("{:?}", path.as_bstr()),
            None => "-".to_owned(),
        };
        let mode =
            |mode: Option<lycoris_diff::Mode>| mode.map_or("-".to_owned(), |mode| mode.to_string());
        let _ = writeln!(
            out,
            "{:?} {} -> {}",
            file.status,
            path(&file.old_path),
            path(&file.new_path)
        );
        if file.old_mode.is_some() || file.new_mode.is_some() {
            let _ = writeln!(
                out,
                "  mode {} -> {}",
                mode(file.old_mode),
                mode(file.new_mode)
            );
        }
        if let Some(similarity) = file.similarity {
            let _ = writeln!(out, "  similarity {similarity}%");
        }
        match &file.content {
            Content::Text(hunks) => {
                for hunk in hunks {
                    let _ = writeln!(
                        out,
                        "  @@ -{},{} +{},{} @@ {:?}",
                        hunk.old.start,
                        hunk.old.count,
                        hunk.new.start,
                        hunk.new.count,
                        hunk.section.as_bstr()
                    );
                    for line in &hunk.lines {
                        let number = |n: Option<u32>| n.map_or(String::new(), |n| n.to_string());
                        let marker = match line.kind {
                            LineKind::Context => ' ',
                            LineKind::Added => '+',
                            LineKind::Removed => '-',
                        };
                        let eof = if line.no_newline_at_eof { " ⏎̸" } else { "" };
                        let _ = writeln!(
                            out,
                            "    {:>3} {:>3} {marker}{:?}{eof}",
                            number(line.old_line),
                            number(line.new_line),
                            line.text.as_bstr()
                        );
                    }
                }
            }
            Content::Binary { old_size, new_size } => {
                let _ = writeln!(out, "  binary {old_size:?} -> {new_size:?}");
            }
            Content::Omitted {
                added,
                removed,
                lines,
                bytes,
            } => {
                let _ = writeln!(
                    out,
                    "  omitted +{added} -{removed}, {lines} lines, {bytes} bytes"
                );
            }
            Content::Unparsed(raw) => {
                let _ = writeln!(out, "  unparsed {:?}", raw.as_bstr());
            }
        }
    }
    out
}

/// Applies a unified patch to `text` strictly, as an oracle independent of the crate: hunk
/// headers must state exact starts and counts, context and removed lines must match the text
/// byte for byte (line endings and missing final newlines included), and nothing is fuzzed.
/// With `reverse`, the patch is applied from its new side to its old side.
pub(crate) fn apply(text: &[u8], patch: &[u8], reverse: bool) -> Result<Vec<u8>, String> {
    let source: Vec<&[u8]> = text.lines_with_terminator().collect();
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut patch_lines = patch.lines_with_terminator().peekable();
    let (mut from_absent, mut to_absent) = (false, false);
    while let Some(line) = patch_lines.next() {
        if line.starts_with(b"--- ") {
            from_absent = line.starts_with(b"--- /dev/null");
            continue;
        }
        if line.starts_with(b"+++ ") {
            to_absent = line.starts_with(b"+++ /dev/null");
            continue;
        }
        if !line.starts_with(b"@@ ") {
            continue;
        }
        let header = line.to_str().map_err(|_| "header is not UTF-8")?;
        let numbers: Vec<u64> = header
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .take(4)
            .map(|part| part.parse().unwrap())
            .collect();
        let [old_start, old_count, new_start, new_count] = numbers[..] else {
            return Err(format!("hunk header without explicit counts: {header}"));
        };
        let (mut old_side, mut new_side): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (Vec::new(), Vec::new());
        // Which sides the previous body line was on, for the no-newline marker.
        let mut last = (false, false);
        while let Some(body) =
            patch_lines.next_if(|body| matches!(body.first(), Some(b' ' | b'+' | b'-' | b'\\')))
        {
            let content = body[1..].to_vec();
            match body[0] {
                b' ' => {
                    old_side.push(content.clone());
                    new_side.push(content);
                    last = (true, true);
                }
                b'-' => {
                    old_side.push(content);
                    last = (true, false);
                }
                b'+' => {
                    new_side.push(content);
                    last = (false, true);
                }
                _ => {
                    for (on_side, side) in [(last.0, &mut old_side), (last.1, &mut new_side)] {
                        if on_side {
                            let line = side.last_mut().ok_or("marker without a line")?;
                            if line.pop() != Some(b'\n') {
                                return Err("marker after a line without newline".into());
                            }
                        }
                    }
                }
            }
        }
        if (old_side.len() as u64, new_side.len() as u64) != (old_count, new_count) {
            return Err(format!(
                "{header}: body has {} old and {} new lines",
                old_side.len(),
                new_side.len()
            ));
        }
        // git would accept a line without newline followed by more lines and silently glue
        // them together; for this oracle that is a corrupt patch.
        for side in [&old_side, &new_side] {
            if side.iter().rev().skip(1).any(|line| !line.ends_with(b"\n")) {
                return Err(format!("{header}: a line follows one without newline"));
            }
        }
        let (start, count, from, to) = if reverse {
            (new_start, new_count, new_side, old_side)
        } else {
            (old_start, old_count, old_side, new_side)
        };
        let before = usize::try_from(if count == 0 { start } else { start - 1 }).unwrap();
        if before < cursor || before > source.len() {
            return Err(format!("{header}: starts at {before}, cursor at {cursor}"));
        }
        out.extend(source[cursor..before].iter().flat_map(|line| line.iter()));
        let end = before + from.len();
        let actual = source
            .get(before..end)
            .ok_or_else(|| format!("{header}: past the end"))?;
        if actual.iter().map(|line| line.to_vec()).collect::<Vec<_>>() != from {
            return Err(format!(
                "{header}: context mismatch\nexpected {:?}\nfound    {:?}",
                from.iter().map(|l| l.as_bstr()).collect::<Vec<_>>(),
                actual.iter().map(|l| l.as_bstr()).collect::<Vec<_>>()
            ));
        }
        if to.last().is_some_and(|line| !line.ends_with(b"\n")) && end < source.len() {
            return Err(format!("{header}: text follows a line without newline"));
        }
        out.extend(to.iter().flatten());
        cursor = end;
    }
    out.extend(source[cursor..].iter().flat_map(|line| line.iter()));
    let (must_be_empty_before, must_be_empty_after) = if reverse {
        (to_absent, from_absent)
    } else {
        (from_absent, to_absent)
    };
    if must_be_empty_before && !text.is_empty() {
        return Err("creation patch applied to existing content".into());
    }
    if must_be_empty_after && !out.is_empty() {
        return Err("deletion patch left content behind".into());
    }
    Ok(out)
}

/// Shows bytes readably in assertion messages.
pub(crate) fn show(bytes: &[u8]) -> &BStr {
    bytes.as_bstr()
}

/// Short texts over a tiny alphabet, so they share lines, with CRLF lines mixed in and an
/// optional final newline.
pub(crate) fn text() -> impl Strategy<Value = Vec<u8>> {
    let line = prop::sample::select(vec!["a", "b", "c", "d", "e\r", "f\r"]);
    (prop::collection::vec(line, 0..14), any::<bool>()).prop_map(|(lines, final_newline)| {
        let mut text = lines.join("\n").into_bytes();
        if final_newline && !lines.is_empty() {
            text.push(b'\n');
        }
        text
    })
}

/// The changed lines of `file` whose position in `mask` is `true` (missing positions are
/// `false`).
pub(crate) fn pick(file: &FileDiff, mask: &[bool]) -> LineSelection {
    LineSelection::all(file)
        .iter()
        .zip(mask.iter().chain(std::iter::repeat(&false)))
        .filter(|(_, picked)| **picked)
        .map(|(id, _)| id)
        .collect()
}
