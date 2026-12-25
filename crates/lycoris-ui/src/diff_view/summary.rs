//! What the diff view says instead of, or above, the lines: placeholders for content that is
//! not shown as lines (binary files, LFS pointers, submodules, diffs too large to draw) and
//! one-line notices for facts the lines do not show (mode, rename, line endings).
//!
//! Pure data and text, no GPUI; the view draws them.

use bstr::ByteSlice as _;
use lycoris_diff::{Content, EolChange, FileDiff, FileStatus, LineKind, SizeClass, size_class};

/// Content shown as a short summary instead of lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Placeholder {
    /// A binary file; sizes when the diff states them.
    Binary {
        status: FileStatus,
        old_size: Option<u64>,
        new_size: Option<u64>,
    },
    /// A Git LFS pointer file: the object before and after.
    Lfs {
        old: Option<LfsPointer>,
        new: Option<LfsPointer>,
    },
    /// A submodule's recorded commit changed.
    Submodule {
        old: Option<String>,
        new: Option<String>,
        dirty: bool,
    },
    /// Too large to draw until the user asks (`Large` and `Huge` tiers).
    Collapsed {
        class: SizeClass,
        lines: u64,
        bytes: u64,
    },
    /// Too large to draw at all.
    Refused { lines: u64, bytes: u64 },
    /// No content change and nothing else to say (an empty file added or deleted).
    Empty { status: FileStatus },
}

/// A parsed Git LFS pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LfsPointer {
    /// The object id without its `sha256:` prefix.
    pub(crate) oid: String,
    /// The object's size in bytes.
    pub(crate) size: u64,
}

/// The words of a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaceholderText {
    /// The headline (`type.md.medium`).
    pub(crate) title: String,
    /// A line of detail (`text.secondary`).
    pub(crate) detail: Option<String>,
    /// The label of the button that loads the diff anyway, if there is one.
    pub(crate) action: Option<String>,
}

/// The placeholder for `file`, if its content is not drawn as lines. `loaded` is set once
/// the user chose to load a collapsed diff. `notices` says whether notice rows will explain a
/// change without content lines (a mode change or a pure rename needs no placeholder).
pub(crate) fn placeholder(file: &FileDiff, loaded: bool, notices: bool) -> Option<Placeholder> {
    match &file.content {
        Content::Binary { old_size, new_size } => {
            return Some(Placeholder::Binary {
                status: file.status,
                old_size: *old_size,
                new_size: *new_size,
            });
        }
        Content::Unparsed(_) => return None,
        Content::Text(hunks) if hunks.is_empty() => {
            return (!notices).then_some(Placeholder::Empty {
                status: file.status,
            });
        }
        Content::Omitted { lines, bytes, .. } => {
            return Some(Placeholder::Refused {
                lines: *lines,
                bytes: *bytes,
            });
        }
        Content::Text(_) => {}
    }
    if file.old_mode.is_some_and(lycoris_diff::Mode::is_submodule)
        || file.new_mode.is_some_and(lycoris_diff::Mode::is_submodule)
    {
        return Some(submodule(file));
    }
    if let Some(lfs) = lfs(file) {
        return Some(lfs);
    }
    let class = size_class(file);
    let (lines, bytes) = size(file);
    match class {
        SizeClass::Normal => None,
        SizeClass::Large | SizeClass::Huge if loaded => None,
        SizeClass::Large | SizeClass::Huge => Some(Placeholder::Collapsed {
            class,
            lines,
            bytes,
        }),
        SizeClass::Refuse => Some(Placeholder::Refused { lines, bytes }),
    }
}

impl Placeholder {
    /// The placeholder's words (microcopy per 04 D.3: plain, no exclamation marks).
    pub(crate) fn text(&self) -> PlaceholderText {
        match self {
            Placeholder::Binary {
                status,
                old_size,
                new_size,
            } => PlaceholderText {
                title: match status {
                    FileStatus::Added => "Binary file added",
                    FileStatus::Deleted => "Binary file deleted",
                    _ => "Binary file changed",
                }
                .to_owned(),
                detail: match (old_size, new_size) {
                    (Some(old), Some(new)) => {
                        Some(format!("{} → {}", format_size(*old), format_size(*new)))
                    }
                    (Some(size), None) | (None, Some(size)) => Some(format_size(*size)),
                    (None, None) => None,
                },
                action: None,
            },
            Placeholder::Lfs { old, new } => PlaceholderText {
                title: "Stored with Git LFS".to_owned(),
                detail: Some(match (old, new) {
                    (Some(old), Some(new)) => format!("{} → {}", lfs_label(old), lfs_label(new)),
                    (Some(pointer), None) | (None, Some(pointer)) => lfs_label(pointer),
                    (None, None) => String::new(),
                })
                .filter(|detail| !detail.is_empty()),
                action: None,
            },
            Placeholder::Submodule { old, new, dirty } => PlaceholderText {
                title: match (old, new) {
                    (None, Some(_)) => "Submodule added",
                    (Some(_), None) => "Submodule removed",
                    _ => "Submodule updated",
                }
                .to_owned(),
                detail: {
                    let commits = match (old, new) {
                        (Some(old), Some(new)) if old != new => {
                            Some(format!("{} → {}", short(old), short(new)))
                        }
                        (Some(commit), _) | (None, Some(commit)) => Some(short(commit).to_owned()),
                        (None, None) => None,
                    };
                    match (commits, dirty) {
                        (Some(commits), true) => {
                            Some(format!("{commits}, contains modified content"))
                        }
                        (None, true) => Some("Contains modified content".to_owned()),
                        (commits, false) => commits,
                    }
                },
                action: None,
            },
            Placeholder::Collapsed {
                class,
                lines,
                bytes,
            } => PlaceholderText {
                title: "Large diff not shown".to_owned(),
                detail: Some(match class {
                    SizeClass::Huge => format!(
                        "{} lines, {}. Loading it may take a moment.",
                        crate::numbers::grouped(*lines),
                        format_size(*bytes)
                    ),
                    _ => format!(
                        "{} lines, {}. It loads without syntax highlighting.",
                        crate::numbers::grouped(*lines),
                        format_size(*bytes)
                    ),
                }),
                action: Some(format!(
                    "Load diff ({} lines)",
                    crate::numbers::grouped(*lines)
                )),
            },
            Placeholder::Refused { lines, bytes } => PlaceholderText {
                title: "This diff is too large to show".to_owned(),
                detail: Some(format!(
                    "{} lines, {}. Open the file in your editor to read it.",
                    crate::numbers::grouped(*lines),
                    format_size(*bytes)
                )),
                action: None,
            },
            Placeholder::Empty { status } => PlaceholderText {
                title: match status {
                    FileStatus::Added => "Empty file added",
                    FileStatus::Deleted => "Empty file deleted",
                    _ => "No changes to the content",
                }
                .to_owned(),
                detail: None,
                action: None,
            },
        }
    }
}

/// Whether `file`'s `+N −N` line counts say something about its change. They do not when
/// the view shows a summary instead of lines that are the change itself: a binary file, an
/// LFS pointer, a submodule's commit line, or no lines at all (an empty file, a mode change).
pub(crate) fn has_line_counts(file: &FileDiff) -> bool {
    !matches!(
        placeholder(file, true, false),
        Some(
            Placeholder::Binary { .. }
                | Placeholder::Lfs { .. }
                | Placeholder::Submodule { .. }
                | Placeholder::Empty { .. }
        )
    )
}

/// The notice rows above the first hunk, in display order. `large` adds the note that
/// highlighting is off for a diff loaded from a collapsed tier.
pub(crate) fn notices(file: &FileDiff, large: bool) -> Vec<String> {
    let mut notices = Vec::new();
    let from = file
        .old_path
        .as_ref()
        .map(|path| path.to_str_lossy().into_owned());
    match (file.status, from) {
        (FileStatus::Renamed, Some(from)) => {
            notices.push(with_similarity("Renamed from", &from, file));
        }
        (FileStatus::Copied, Some(from)) => {
            notices.push(with_similarity("Copied from", &from, file));
        }
        _ => {}
    }
    if let (true, Some(old), Some(new)) = (file.mode_changed(), file.old_mode, file.new_mode) {
        notices.push(format!("File mode changed {old} → {new}"));
    }
    if file
        .new_mode
        .or(file.old_mode)
        .is_some_and(lycoris_diff::Mode::is_symlink)
    {
        notices.push("Symbolic link: the lines are its target".to_owned());
    }
    match file.eol_change() {
        Some(EolChange::CrlfToLf) => notices.push("Line endings changed (CRLF → LF)".to_owned()),
        Some(EolChange::LfToCrlf) => notices.push("Line endings changed (LF → CRLF)".to_owned()),
        None => {}
    }
    if large {
        notices.push("Large diff: syntax and word highlighting are off".to_owned());
    }
    notices
}

fn with_similarity(verb: &str, from: &str, file: &FileDiff) -> String {
    match file.similarity {
        Some(similarity) if similarity < 100 => format!("{verb} {from} ({similarity}% similar)"),
        _ => format!("{verb} {from}"),
    }
}

/// Lines and bytes of the diff text, measured like [`size_class`].
fn size(file: &FileDiff) -> (u64, u64) {
    file.hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .fold((0, 0), |(lines, bytes), line| {
            (lines + 1, bytes + line.text.len() as u64 + 1)
        })
}

fn submodule(file: &FileDiff) -> Placeholder {
    let mut old = None;
    let mut new = None;
    let mut dirty = false;
    for line in file.hunks().iter().flat_map(|hunk| &hunk.lines) {
        let Some(commit) = line.text.strip_prefix(b"Subproject commit ") else {
            continue;
        };
        let commit = commit.to_str_lossy();
        let (commit, is_dirty) = match commit.strip_suffix("-dirty") {
            Some(clean) => (clean.to_owned(), true),
            None => (commit.into_owned(), false),
        };
        match line.kind {
            LineKind::Removed => old = Some(commit),
            LineKind::Added => {
                dirty |= is_dirty;
                new = Some(commit);
            }
            LineKind::Context => {
                dirty |= is_dirty;
                old = Some(commit.clone());
                new = Some(commit);
            }
        }
    }
    Placeholder::Submodule { old, new, dirty }
}

/// An LFS placeholder when every line on each side that has lines is a pointer file.
///
/// Streams each side without allocating, rejecting non-LFS diffs on their first line.
fn lfs(file: &FileDiff) -> Option<Placeholder> {
    let mut old_lines = file
        .hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == LineKind::Removed || line.kind == LineKind::Context)
        .map(|line| line.text.as_slice());
    let (old_present, old) = parse_pointer(&mut old_lines);
    if old_present && old.is_none() {
        return None;
    }
    let mut new_lines = file
        .hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == LineKind::Added || line.kind == LineKind::Context)
        .map(|line| line.text.as_slice());
    let (new_present, new) = parse_pointer(&mut new_lines);
    if new_present && new.is_none() {
        return None;
    }
    (old.is_some() || new.is_some()).then_some(Placeholder::Lfs { old, new })
}

/// Parses a Git LFS pointer file (git-lfs spec v1: a `version` line first, then sorted
/// `key value` lines including `oid sha256:<hex>` and `size <bytes>`).
/// Returns `(had_any_line, parsed_pointer)`.
fn parse_pointer<'a>(lines: &mut impl Iterator<Item = &'a [u8]>) -> (bool, Option<LfsPointer>) {
    let Some(first) = lines.next() else {
        return (false, None);
    };
    if !first.starts_with(b"version https://git-lfs.github.com/spec/") {
        return (true, None);
    }
    let mut oid = None;
    let mut size = None;
    for line in lines {
        let Ok(line) = line.to_str() else {
            return (true, None);
        };
        let Some((key, value)) = line.split_once(' ') else {
            return (true, None);
        };
        match key {
            "oid" => oid = value.strip_prefix("sha256:").map(str::to_owned),
            "size" => size = value.parse().ok(),
            _ => {}
        }
    }
    (
        true,
        oid.zip(size).map(|(oid, size)| LfsPointer { oid, size }),
    )
}

fn lfs_label(pointer: &LfsPointer) -> String {
    format!("{} ({})", short(&pointer.oid), format_size(pointer.size))
}

/// The first seven characters of an object id.
fn short(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

/// A byte count for people: `512 B`, `12.4 KB`, `6.2 MB` (powers of 1,024, one decimal).
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "one decimal of a size is all that is shown"
    )]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS.get(unit).copied().unwrap_or("TB"))
}

#[cfg(test)]
mod tests {
    use lycoris_diff::parse;

    use super::*;

    fn file(diff: &str) -> FileDiff {
        parse(diff.as_bytes()).files.remove(0)
    }

    #[test]
    fn sizes_and_counts_read_well() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(12_700), "12.4 KB");
        assert_eq!(format_size(6_500_000), "6.2 MB");
    }

    #[test]
    fn lfs_pointers_become_a_placeholder() {
        let file = file(
            "diff --git a/big.bin b/big.bin\n--- a/big.bin\n+++ b/big.bin\n@@ -1,3 +1,3 @@\n \
             version https://git-lfs.github.com/spec/v1\n\
             -oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
             -size 12345\n\
             +oid sha256:9f3c2e1614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
             +size 13000\n",
        );
        let placeholder = placeholder(&file, false, false).unwrap();
        let text = placeholder.text();
        assert_eq!(text.title, "Stored with Git LFS");
        assert_eq!(
            text.detail.unwrap(),
            "4d7a214 (12.1 KB) → 9f3c2e1 (12.7 KB)"
        );
    }

    #[test]
    fn ordinary_text_is_not_an_lfs_pointer() {
        let file = file("--- a/f\n+++ b/f\n@@ -1 +1 @@\n-version 1\n+version 2\n");
        assert_eq!(placeholder(&file, false, false), None);
    }

    #[test]
    fn submodule_commits_are_summarised() {
        let file = file(
            "diff --git a/vendor/lib b/vendor/lib\nindex 1111111..2222222 160000\n--- a/vendor/lib\n+++ b/vendor/lib\n@@ -1 +1 @@\n\
             -Subproject commit a1b2c3d4e5f60718293a4b5c6d7e8f9012345678\n\
             +Subproject commit e4f5a6b7c8d90718293a4b5c6d7e8f9012345678-dirty\n",
        );
        let text = placeholder(&file, false, false).unwrap().text();
        assert_eq!(text.title, "Submodule updated");
        assert_eq!(
            text.detail.unwrap(),
            "a1b2c3d → e4f5a6b, contains modified content"
        );
    }

    #[test]
    fn binary_and_empty_files() {
        let binary = file(
            "diff --git a/i.png b/i.png\nnew file mode 100644\nBinary files /dev/null and b/i.png differ\n",
        );
        let text = placeholder(&binary, false, false).unwrap().text();
        assert_eq!(text.title, "Binary file added");
        assert_eq!(text.detail, None);

        let empty = file("diff --git a/e b/e\nnew file mode 100644\nindex 0000000..e69de29\n");
        assert_eq!(
            placeholder(&empty, false, false).unwrap().text().title,
            "Empty file added"
        );
        assert_eq!(placeholder(&empty, false, true), None, "notices explain it");
    }

    #[test]
    fn size_tiers_collapse_until_loaded_and_refuse_beyond() {
        let mut diff = String::from("--- a/f\n+++ b/f\n@@ -1,30000 +1,30000 @@\n");
        for _ in 0..30_000 {
            diff.push_str("-x\n");
        }
        let large = file(&diff);
        let collapsed = placeholder(&large, false, false).unwrap();
        assert!(matches!(
            collapsed,
            Placeholder::Collapsed {
                class: SizeClass::Large,
                lines: 30_000,
                ..
            }
        ));
        assert_eq!(collapsed.text().action.unwrap(), "Load diff (30,000 lines)");
        assert_eq!(placeholder(&large, true, false), None);
    }

    #[test]
    fn refused_diffs_say_why_and_summaries_have_no_line_counts() {
        let mut diff = String::from("--- a/f\n+++ b/f\n@@ -0,0 +1,500001 @@\n");
        for _ in 0..500_001 {
            diff.push_str("+x\n");
        }
        let refused = file(&diff);
        let text = placeholder(&refused, true, false).unwrap().text();
        assert_eq!(text.title, "This diff is too large to show");
        assert_eq!(
            text.detail.unwrap(),
            "500,001 lines, 976.6 KB. Open the file in your editor to read it."
        );
        assert!(has_line_counts(&refused));

        let mode_only = file("diff --git a/s b/s\nold mode 100644\nnew mode 100755\n");
        let submodule = file(
            "diff --git a/v b/v\nindex 1111111..2222222 160000\n--- a/v\n+++ b/v\n@@ -1 +1 @@\n\
             -Subproject commit a1b2c3d4e5f60718293a4b5c6d7e8f9012345678\n\
             +Subproject commit e4f5a6b7c8d90718293a4b5c6d7e8f9012345678\n",
        );
        assert!(!has_line_counts(&mode_only));
        assert!(!has_line_counts(&submodule));
        assert!(has_line_counts(&file(
            "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n"
        )));
    }

    #[test]
    fn notices_cover_renames_modes_and_line_endings() {
        let renamed = file(
            "diff --git a/old.sh b/new.sh\nold mode 100644\nnew mode 100755\nsimilarity index 93%\nrename from old.sh\nrename to new.sh\n",
        );
        assert_eq!(
            notices(&renamed, false),
            [
                "Renamed from old.sh (93% similar)",
                "File mode changed 100644 → 100755"
            ]
        );
        let eol = file("--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\r\n+a\n");
        assert_eq!(
            notices(&eol, true),
            [
                "Line endings changed (CRLF → LF)",
                "Large diff: syntax and word highlighting are off"
            ]
        );
    }
}
