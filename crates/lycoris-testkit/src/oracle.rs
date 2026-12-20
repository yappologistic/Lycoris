//! Git oracles: what git itself reports, parsed, so tests compare against git rather than
//! against a copy of the logic under test.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Output, Stdio};

use bstr::{BString, ByteSlice as _};

use crate::env::{self, EPOCH, Home};

/// The kind of a `git status --porcelain=v2` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PorcelainKind {
    /// `1`: an ordinary change.
    Ordinary,
    /// `2`: a rename or copy (`orig_path` is set).
    Renamed,
    /// `u`: an unmerged (conflicted) path.
    Unmerged,
    /// `?`: an untracked file.
    Untracked,
    /// `!`: an ignored file.
    Ignored,
}

/// One record of `git status --porcelain=v2 -z`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PorcelainEntry {
    /// The record kind.
    pub kind: PorcelainKind,
    /// The two status letters, index then worktree (`"M."`, `"UU"`); `"??"` and `"!!"` for
    /// untracked and ignored files.
    pub xy: String,
    /// The submodule field: `"N..."` for a non-submodule, `"S<c><m><u>"` for a submodule.
    pub submodule: String,
    /// The path, relative to the repository root.
    pub path: BString,
    /// The source of a rename or copy.
    pub orig_path: Option<BString>,
}

/// Runs `git status --porcelain=v2 -z --untracked-files=all` in `repo` (hermetic, no global
/// config) and returns its records in git's order.
///
/// Panics if git fails or prints a record this parser does not know.
pub fn porcelain_status(repo: &Path) -> Vec<PorcelainEntry> {
    let output = run(
        repo,
        &["status", "--porcelain=v2", "-z", "--untracked-files=all"],
        None,
        None,
    );
    assert!(
        output.status.success(),
        "git status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    parse_porcelain_v2(&output.stdout)
}

/// Runs read-only `git <args>` in `dir` (any directory, such as a clone a test made outside
/// the fixtures), hermetic and without global config, and returns its standard output.
///
/// Panics if git fails.
pub fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = run(dir, args, None, Some(dir));
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Parses `git status --porcelain=v2 -z` output (header lines starting with `#` are skipped).
///
/// Panics on a malformed record.
pub fn parse_porcelain_v2(stdout: &[u8]) -> Vec<PorcelainEntry> {
    let mut entries = Vec::new();
    let mut fields = stdout
        .split(|&byte| byte == 0)
        .filter(|field| !field.is_empty());
    while let Some(record) = fields.next() {
        let malformed = || panic!("malformed porcelain record {:?}", record.as_bstr());
        let Some((&tag, _)) = record.split_first() else {
            malformed()
        };
        let entry = match tag {
            b'#' => continue,
            b'?' | b'!' => PorcelainEntry {
                kind: if tag == b'?' {
                    PorcelainKind::Untracked
                } else {
                    PorcelainKind::Ignored
                },
                xy: if tag == b'?' { "??" } else { "!!" }.to_owned(),
                submodule: "N...".to_owned(),
                path: record.get(2..).unwrap_or_else(|| malformed()).into(),
                orig_path: None,
            },
            b'1' | b'2' | b'u' => {
                // Fields before the path: `1 XY sub mH mI mW hH hI`, `2 … Xscore`,
                // `u XY sub m1 m2 m3 mW h1 h2 h3`. The path is the rest and may hold spaces.
                let before_path = match tag {
                    b'1' => 8,
                    b'2' => 9,
                    _ => 10,
                };
                let parts: Vec<&[u8]> = record.splitn(before_path + 1, |&b| b == b' ').collect();
                let [_, xy, submodule, ..] = parts.as_slice() else {
                    malformed()
                };
                let path = parts.get(before_path).unwrap_or_else(|| malformed());
                let orig_path = (tag == b'2')
                    .then(|| BString::from(fields.next().unwrap_or_else(|| malformed())));
                PorcelainEntry {
                    kind: match tag {
                        b'1' => PorcelainKind::Ordinary,
                        b'2' => PorcelainKind::Renamed,
                        _ => PorcelainKind::Unmerged,
                    },
                    xy: String::from_utf8_lossy(xy).into_owned(),
                    submodule: String::from_utf8_lossy(submodule).into_owned(),
                    path: BString::from(*path),
                    orig_path,
                }
            }
            _ => malformed(),
        };
        entries.push(entry);
    }
    entries
}

/// Checks whether `patch` applies to `repo`'s worktree, or to its index when `cached` is true,
/// with `git apply --check`. The error is git's message.
pub fn apply_check(repo: &Path, patch: &[u8], cached: bool) -> Result<(), String> {
    let mut args = vec!["apply", "--check"];
    if cached {
        args.push("--cached");
    }
    args.push("-");
    let output = run(repo, &args, Some(patch), None);
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// The patch `git diff --no-index` prints between a file holding `old` and one holding `new`.
///
/// Both sides are named `file` in the output (`a/file`, `b/file`), so the patch applies to a
/// file of that name, as [`apply_to`] does. Identical inputs give an empty patch.
pub fn diff_no_index(old: &[u8], new: &[u8]) -> Vec<u8> {
    let dir = scratch_dir();
    for (side, contents) in [("old", old), ("new", new)] {
        let side = dir.path().join(side);
        fs::create_dir(&side).unwrap_or_else(|error| panic!("cannot create a side dir: {error}"));
        fs::write(side.join("file"), contents)
            .unwrap_or_else(|error| panic!("cannot write a side file: {error}"));
    }
    let output = run(
        dir.path(),
        &[
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            "--",
            "old/file",
            "new/file",
        ],
        None,
        Some(dir.path()),
    );
    // `--no-index` exits 1 when the files differ and 0 when they are identical.
    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "git diff --no-index failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    rename_sides(&output.stdout)
}

/// Applies `patch` with `git apply` to a file named `file` holding `old` and returns the
/// result, or git's error message.
pub fn apply_to(old: &[u8], patch: &[u8]) -> Result<Vec<u8>, String> {
    let dir = scratch_dir();
    let file = dir.path().join("file");
    fs::write(&file, old).unwrap_or_else(|error| panic!("cannot write the target file: {error}"));
    let output = run(dir.path(), &["apply", "-"], Some(patch), Some(dir.path()));
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    // A patch that deletes the file leaves nothing behind; report that as empty content.
    Ok(fs::read(&file).unwrap_or_default())
}

/// Rewrites `old/file` and `new/file` in the file header lines (everything before the first
/// hunk) to plain `file`.
fn rename_sides(diff: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(diff.len());
    let mut in_header = true;
    for line in diff.lines_with_terminator() {
        if line.starts_with(b"@@") {
            in_header = false;
        }
        if in_header {
            out.extend_from_slice(
                &line
                    .replace("a/old/file", "a/file")
                    .replace("b/new/file", "b/file"),
            );
        } else {
            out.extend_from_slice(line);
        }
    }
    out
}

fn scratch_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("lycoris-oracle-")
        .tempdir()
        .unwrap_or_else(|error| panic!("cannot create a temporary directory: {error}"))
}

/// Runs git hermetically without global config; `ceiling` stops discovery above a scratch dir.
fn run(dir: &Path, args: &[&str], stdin: Option<&[u8]>, ceiling: Option<&Path>) -> Output {
    let ceiling = ceiling.and_then(Path::parent);
    let mut command = env::git(dir, Home::None, EPOCH, ceiling);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("cannot run git {}: {error}", args.join(" ")));
    let writer = stdin.zip(child.stdin.take()).map(|(input, mut pipe)| {
        let input = input.to_vec();
        std::thread::spawn(move || pipe.write_all(&input))
    });
    let output = child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("git {} failed to run: {error}", args.join(" ")));
    if let Some(writer) = writer {
        // A broken pipe only means git stopped reading early; its exit status tells the story.
        let _ = writer.join();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_record_kind() {
        let raw = b"# branch.oid 0000\0\
1 .M N... 100644 100644 100644 aaaa aaaa src/a b.rs\0\
2 R. N... 100644 100644 100644 aaaa aaaa R100 new.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 aaaa bbbb cccc both.txt\0\
? untracked file\0\
! ignored.log\0";
        let entries = parse_porcelain_v2(raw);
        let summary: Vec<(PorcelainKind, &str, String, Option<String>)> = entries
            .iter()
            .map(|e| {
                (
                    e.kind,
                    e.xy.as_str(),
                    e.path.to_string(),
                    e.orig_path.as_ref().map(ToString::to_string),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (PorcelainKind::Ordinary, ".M", "src/a b.rs".to_owned(), None),
                (
                    PorcelainKind::Renamed,
                    "R.",
                    "new.rs".to_owned(),
                    Some("old.rs".to_owned())
                ),
                (PorcelainKind::Unmerged, "UU", "both.txt".to_owned(), None),
                (
                    PorcelainKind::Untracked,
                    "??",
                    "untracked file".to_owned(),
                    None
                ),
                (PorcelainKind::Ignored, "!!", "ignored.log".to_owned(), None),
            ]
        );
    }
}
