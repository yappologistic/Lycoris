//! The unified diff parser.
//!
//! Accepted input, in any mix:
//!
//! - git's patch format (`git diff`, `git show --format=`, `git diff --no-index`, GitHub's
//!   `.diff` media type), with extended headers, renames, copies, modes, binary markers and
//!   `GIT binary patch` sections. Paths are expected with git's default `a/` and `b/`
//!   prefixes; one leading component is removed, as `git apply -p1` does, so callers run git
//!   with `--src-prefix=a/ --dst-prefix=b/` to override `diff.noprefix` and
//!   `diff.mnemonicPrefix`.
//! - Traditional unified diffs (`---`/`+++` pairs without a `diff --git` line).
//! - Bare hunks without any file header, which is what GitHub returns as a file's `patch`.
//! - Combined merge diffs (`diff --cc`), recognised by their header and kept verbatim, except
//!   a binary file's (`Binary files differ`), which is binary content like any other.
//!
//! Hunk bodies are read by the line counts in their `@@` header, as `git apply` does, so a
//! removed line that happens to read `--- x` is never mistaken for a file header. Anything
//! else becomes [`Content::Unparsed`]: text outside a file (a commit header, a signature
//! trailer) is its own entry without paths, and a file section with a malformed header or
//! hunk is kept whole. Blank lines between files are skipped.

use bstr::{BString, ByteSlice};

use crate::model::{Content, Diff, FileDiff, FileStatus, Hunk, Line, LineKind, LineRange, Mode};
use crate::path::{HeaderName, parse_git_header, parse_header_name, parse_plain_name};

/// Parses unified diff text into files, hunks and lines.
///
/// Never fails and never panics, whatever the bytes: input it does not understand is kept
/// verbatim as [`Content::Unparsed`]. Linear in the input size.
///
/// ```
/// let diff = lycoris_diff::parse(b"@@ -1 +1 @@\n-old\n+new\n");
/// assert_eq!(diff.files[0].stats().added, 1);
/// ```
pub fn parse(input: &[u8]) -> Diff {
    let mut cursor = Cursor { input, pos: 0 };
    let mut files = Vec::new();
    while let Some(line) = cursor.peek() {
        let file = match section_start(line, cursor.peek_second()) {
            Some(Start::Git) => parse_git_section(&mut cursor),
            Some(Start::Combined) => parse_combined_section(&mut cursor),
            Some(Start::Traditional) => parse_traditional_section(&mut cursor),
            Some(Start::BareHunk) => parse_bare_hunks(&mut cursor),
            None if content(line).trim_ascii().is_empty() => {
                cursor.advance();
                continue;
            }
            None => parse_stray_text(&mut cursor),
        };
        files.push(file);
    }
    Diff { files }
}

/// What kind of file section a line begins.
enum Start {
    Git,
    Combined,
    Traditional,
    BareHunk,
}

fn section_start(line: &[u8], next: Option<&[u8]>) -> Option<Start> {
    if line.starts_with(b"diff --git ") {
        Some(Start::Git)
    } else if line.starts_with(b"diff --cc ") || line.starts_with(b"diff --combined ") {
        Some(Start::Combined)
    } else if line.starts_with(b"--- ") && next.is_some_and(|next| next.starts_with(b"+++ ")) {
        Some(Start::Traditional)
    } else if parse_hunk_header(content(line)).is_some() {
        Some(Start::BareHunk)
    } else {
        None
    }
}

/// A position in the input, line by line. Lines include their `\n`.
struct Cursor<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a [u8] {
        self.input.get(self.pos..).unwrap_or_default()
    }

    fn peek(&self) -> Option<&'a [u8]> {
        let rest = self.rest();
        if rest.is_empty() {
            return None;
        }
        let end = rest
            .find_byte(b'\n')
            .map_or(rest.len(), |newline| newline + 1);
        rest.get(..end)
    }

    fn peek_second(&self) -> Option<&'a [u8]> {
        let first = self.peek()?;
        Cursor {
            input: self.input,
            pos: self.pos + first.len(),
        }
        .peek()
    }

    fn advance(&mut self) {
        if let Some(line) = self.peek() {
            self.pos += line.len();
        }
    }

    fn advance_by(&mut self, len: usize) {
        self.pos = self.pos.saturating_add(len).min(self.input.len());
    }

    fn since(&self, start: usize) -> BString {
        self.input.get(start..self.pos).unwrap_or_default().into()
    }
}

/// A line without its final `\n`.
fn content(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

/// Collects text that belongs to no file up to the next section start.
fn parse_stray_text(cursor: &mut Cursor<'_>) -> FileDiff {
    let start = cursor.pos;
    cursor.advance();
    while let Some(line) = cursor.peek() {
        if section_start(line, cursor.peek_second()).is_some() {
            break;
        }
        cursor.advance();
    }
    unparsed(None, None, cursor.since(start))
}

fn unparsed(old_path: Option<BString>, new_path: Option<BString>, raw: BString) -> FileDiff {
    FileDiff {
        old_path,
        new_path,
        status: FileStatus::Modified,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content: Content::Unparsed(raw),
    }
}

/// Skips to the next `diff` line and keeps the whole section from `start` verbatim. Used when
/// a git section turns out to be malformed.
fn give_up(cursor: &mut Cursor<'_>, start: usize, header: &Header) -> FileDiff {
    while let Some(line) = cursor.peek() {
        if line.starts_with(b"diff ") {
            break;
        }
        cursor.advance();
    }
    let (old_path, new_path) = header.git_paths.clone().unzip();
    unparsed(old_path, new_path, cursor.since(start))
}

/// What the header lines of one git file section said.
#[derive(Default)]
struct Header {
    git_paths: Option<(BString, BString)>,
    /// The name on the `---` line.
    minus: Option<HeaderName>,
    /// The name on the `+++` line.
    plus: Option<HeaderName>,
    rename_from: Option<BString>,
    rename_to: Option<BString>,
    copy_from: Option<BString>,
    copy_to: Option<BString>,
    new_file: bool,
    deleted_file: bool,
    old_mode: Option<Mode>,
    new_mode: Option<Mode>,
    similarity: Option<u8>,
}

/// The outcome of reading one extended header line.
enum HeaderLine {
    /// Understood; keep reading headers.
    Consumed,
    /// Not a header line: the headers are over.
    End,
    /// A header line with an invalid value: the section is malformed.
    Malformed,
}

fn parse_git_section(cursor: &mut Cursor<'_>) -> FileDiff {
    let start = cursor.pos;
    let mut header = Header::default();
    if let Some(first) = cursor.peek() {
        header.git_paths = content(first)
            .strip_prefix(b"diff --git ")
            .and_then(parse_git_header);
        cursor.advance();
    }

    let mut body = None;
    while let Some(line) = cursor.peek() {
        let text = content(line);
        if text == b"GIT binary patch" {
            cursor.advance();
            match parse_binary_patch(cursor) {
                Some(binary) => body = Some(binary),
                None => return give_up(cursor, start, &header),
            }
            break;
        }
        if text.starts_with(b"Binary files ") && text.ends_with(b" differ") {
            cursor.advance();
            body = Some(Content::Binary {
                old_size: None,
                new_size: None,
            });
            break;
        }
        if text.starts_with(b"--- ") {
            let Some(next) = cursor.peek_second() else {
                return give_up(cursor, start, &header);
            };
            let Some(plus) = content(next).strip_prefix(b"+++ ") else {
                return give_up(cursor, start, &header);
            };
            let (Some(minus), Some(plus)) = (
                text.get(4..).and_then(parse_header_name),
                parse_header_name(plus),
            ) else {
                return give_up(cursor, start, &header);
            };
            header.minus = Some(minus);
            header.plus = Some(plus);
            cursor.advance();
            cursor.advance();
            continue;
        }
        match parse_extended_header(text, &mut header) {
            HeaderLine::Consumed => cursor.advance(),
            HeaderLine::End => break,
            HeaderLine::Malformed => return give_up(cursor, start, &header),
        }
    }

    let content = match body {
        Some(content) => content,
        None => match parse_hunks(cursor) {
            Some(hunks) => Content::Text(hunks),
            None => return give_up(cursor, start, &header),
        },
    };
    finish_git_file(header, content)
}

fn parse_extended_header(text: &[u8], header: &mut Header) -> HeaderLine {
    fn mode(value: &[u8], slot: &mut Option<Mode>) -> HeaderLine {
        match Mode::parse(value) {
            Some(mode) => {
                *slot = Some(mode);
                HeaderLine::Consumed
            }
            None => HeaderLine::Malformed,
        }
    }
    fn name(value: &[u8], slot: &mut Option<BString>) -> HeaderLine {
        match parse_plain_name(value) {
            Some(name) => {
                *slot = Some(name);
                HeaderLine::Consumed
            }
            None => HeaderLine::Malformed,
        }
    }

    let keyword = [
        "old mode ",
        "new mode ",
        "deleted file mode ",
        "new file mode ",
        "rename from ",
        "rename to ",
        "rename old ",
        "rename new ",
        "copy from ",
        "copy to ",
        "similarity index ",
        "dissimilarity index ",
        "index ",
    ]
    .into_iter()
    .find(|keyword| text.starts_with(keyword.as_bytes()));
    let Some(keyword) = keyword else {
        return HeaderLine::End;
    };
    let value = text.get(keyword.len()..).unwrap_or_default();
    match keyword {
        "old mode " => mode(value, &mut header.old_mode),
        "new mode " => mode(value, &mut header.new_mode),
        "deleted file mode " => {
            header.deleted_file = true;
            mode(value, &mut header.old_mode)
        }
        "new file mode " => {
            header.new_file = true;
            mode(value, &mut header.new_mode)
        }
        "rename from " | "rename old " => name(value, &mut header.rename_from),
        "rename to " | "rename new " => name(value, &mut header.rename_to),
        "copy from " => name(value, &mut header.copy_from),
        "copy to " => name(value, &mut header.copy_to),
        "similarity index " => match parse_percent(value) {
            Some(percent) => {
                header.similarity = Some(percent);
                HeaderLine::Consumed
            }
            None => HeaderLine::Malformed,
        },
        // `index <old>..<new>[ <mode>]`: the mode, when present, is unchanged.
        "index " => {
            if let Some(mode) = value.split_str(" ").nth(1).and_then(Mode::parse) {
                header.old_mode.get_or_insert(mode);
                header.new_mode.get_or_insert(mode);
            }
            HeaderLine::Consumed
        }
        // Understood but not modelled: break/rewrite pairs (`-B`) are shown as plain changes.
        _ => HeaderLine::Consumed,
    }
}

fn parse_percent(value: &[u8]) -> Option<u8> {
    let digits = value.strip_suffix(b"%")?;
    let percent: u8 = digits.to_str().ok()?.parse().ok()?;
    (percent <= 100).then_some(percent)
}

fn finish_git_file(header: Header, content: Content) -> FileDiff {
    let (git_old, git_new) = header.git_paths.unzip();
    // `---`/`+++` names are unambiguous; the `diff --git` split is the fallback for files
    // without hunks.
    let mut old_path = header.minus.clone().map_or(git_old, HeaderName::into_path);
    let mut new_path = header.plus.clone().map_or(git_new, HeaderName::into_path);
    let status = if header.rename_from.is_some() || header.rename_to.is_some() {
        old_path = header.rename_from.or(old_path);
        new_path = header.rename_to.or(new_path);
        FileStatus::Renamed
    } else if header.copy_from.is_some() || header.copy_to.is_some() {
        old_path = header.copy_from.or(old_path);
        new_path = header.copy_to.or(new_path);
        FileStatus::Copied
    } else if header.new_file || header.minus == Some(HeaderName::DevNull) {
        old_path = None;
        FileStatus::Added
    } else if header.deleted_file || header.plus == Some(HeaderName::DevNull) {
        new_path = None;
        FileStatus::Deleted
    } else {
        FileStatus::Modified
    };
    // A side that does not exist has no mode and no size, whatever the patch encodes for it
    // (a binary patch of a new file carries a reverse `literal 0`).
    let content = match content {
        Content::Binary { old_size, new_size } => Content::Binary {
            old_size: old_size.filter(|_| status != FileStatus::Added),
            new_size: new_size.filter(|_| status != FileStatus::Deleted),
        },
        other => other,
    };
    FileDiff {
        old_path,
        new_path,
        status,
        old_mode: if status == FileStatus::Added {
            None
        } else {
            header.old_mode
        },
        new_mode: if status == FileStatus::Deleted {
            None
        } else {
            header.new_mode
        },
        similarity: header.similarity,
        content,
    }
}

/// Reads the `literal`/`delta` blocks after `GIT binary patch`: the forward block, then
/// optionally the reverse one, each ended by a blank line. A forward `literal <n>` is the new
/// file's size and a reverse one the old file's; `delta` sizes are not file sizes.
fn parse_binary_patch(cursor: &mut Cursor<'_>) -> Option<Content> {
    let new_size = parse_binary_block(cursor).ok()?;
    let old_size = match cursor.peek().map(content) {
        Some(text) if text.starts_with(b"literal ") || text.starts_with(b"delta ") => {
            parse_binary_block(cursor).ok()?
        }
        _ => None,
    };
    Some(Content::Binary { old_size, new_size })
}

/// Reads one block; returns its literal size (`Ok(None)` for a delta), or `Err` if the block
/// header is malformed.
fn parse_binary_block(cursor: &mut Cursor<'_>) -> Result<Option<u64>, MalformedBinary> {
    let text = content(cursor.peek().ok_or(MalformedBinary)?);
    let (literal, size) = if let Some(size) = text.strip_prefix(b"literal ") {
        (true, size)
    } else {
        (false, text.strip_prefix(b"delta ").ok_or(MalformedBinary)?)
    };
    let size: u64 = size
        .to_str()
        .ok()
        .and_then(|size| size.parse().ok())
        .ok_or(MalformedBinary)?;
    cursor.advance();
    while let Some(line) = cursor.peek() {
        cursor.advance();
        if content(line).is_empty() {
            break;
        }
    }
    Ok(literal.then_some(size))
}

/// A `GIT binary patch` block whose `literal`/`delta` line is missing or invalid.
struct MalformedBinary;

fn parse_combined_section(cursor: &mut Cursor<'_>) -> FileDiff {
    let start = cursor.pos;
    let path = cursor.peek().and_then(|line| {
        let text = content(line);
        let name = text
            .strip_prefix(b"diff --cc ")
            .or_else(|| text.strip_prefix(b"diff --combined "))?;
        parse_plain_name(name)
    });
    cursor.advance();
    let mut binary = false;
    while let Some(line) = cursor.peek() {
        if line.starts_with(b"diff ") {
            break;
        }
        // A hunk line starts with one marker column per parent, so only git's own line for
        // a binary file reads exactly this.
        binary |= content(line) == b"Binary files differ";
        cursor.advance();
    }
    if binary {
        return FileDiff {
            old_path: path.clone(),
            new_path: path,
            status: FileStatus::Modified,
            old_mode: None,
            new_mode: None,
            similarity: None,
            content: Content::Binary {
                old_size: None,
                new_size: None,
            },
        };
    }
    unparsed(path.clone(), path, cursor.since(start))
}

fn parse_traditional_section(cursor: &mut Cursor<'_>) -> FileDiff {
    let start = cursor.pos;
    let mut name = || {
        let name = cursor
            .peek()
            .and_then(|line| content(line).get(4..))
            .and_then(parse_header_name)
            .and_then(HeaderName::into_path);
        cursor.advance();
        name
    };
    let old_path = name();
    let new_path = name();
    let status = match (&old_path, &new_path) {
        (None, Some(_)) => FileStatus::Added,
        (Some(_), None) => FileStatus::Deleted,
        _ => FileStatus::Modified,
    };
    let Some(hunks) = parse_hunks(cursor) else {
        return give_up(cursor, start, &Header::default());
    };
    FileDiff {
        old_path,
        new_path,
        status,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content: Content::Text(hunks),
    }
}

fn parse_bare_hunks(cursor: &mut Cursor<'_>) -> FileDiff {
    let start = cursor.pos;
    let content = match parse_hunks(cursor) {
        Some(hunks) => Content::Text(hunks),
        None => return give_up(cursor, start, &Header::default()),
    };
    FileDiff {
        old_path: None,
        new_path: None,
        status: FileStatus::Modified,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content,
    }
}

/// Reads consecutive hunks. `None` if a line that starts like a hunk header is malformed.
fn parse_hunks(cursor: &mut Cursor<'_>) -> Option<Vec<Hunk>> {
    let mut hunks = Vec::new();
    while let Some(line) = cursor.peek() {
        if !line.starts_with(b"@@ ") {
            break;
        }
        let (old, new, section) = parse_hunk_header(content(line))?;
        cursor.advance();
        hunks.push(parse_hunk_body(cursor, old, new, section));
    }
    Some(hunks)
}

/// Parses `@@ -<start>[,<count>] +<start>[,<count>] @@[ <section>]`.
fn parse_hunk_header(text: &[u8]) -> Option<(LineRange, LineRange, BString)> {
    let rest = text.strip_prefix(b"@@ -")?;
    let (old, rest) = parse_range(rest)?;
    let rest = rest.strip_prefix(b" +")?;
    let (new, rest) = parse_range(rest)?;
    let rest = rest.strip_prefix(b" @@")?;
    let section = rest.strip_prefix(b" ").unwrap_or(rest);
    Some((old, new, section.into()))
}

fn parse_range(text: &[u8]) -> Option<(LineRange, &[u8])> {
    let (start, rest) = parse_number(text)?;
    let (count, rest) = match rest.strip_prefix(b",") {
        Some(rest) => parse_number(rest)?,
        None => (1, rest),
    };
    Some((LineRange { start, count }, rest))
}

fn parse_number(text: &[u8]) -> Option<(u32, &[u8])> {
    let digits = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let number = text.get(..digits)?.to_str().ok()?.parse().ok()?;
    Some((number, text.get(digits..)?))
}

/// Reads a hunk's lines, guided by the header's counts. A line that cannot belong to a hunk
/// ends it early (a truncated or miscounted hunk keeps the lines it has). An empty line
/// counts as an empty context line, because some tools strip the space from blank context.
fn parse_hunk_body(
    cursor: &mut Cursor<'_>,
    old: LineRange,
    new: LineRange,
    section: BString,
) -> Hunk {
    // The header's counts size the lines up front. They are untrusted (a patch from the
    // network may claim any count), so the reservation is capped here and given back below
    // when the hunk turns out to hold far fewer lines than it claimed.
    let hint = usize::try_from(old.count.max(new.count))
        .unwrap_or(65_536)
        .min(65_536);
    let mut lines: Vec<Line> = Vec::with_capacity(hint);
    let mut old_remaining = old.count;
    let mut new_remaining = new.count;
    let mut old_line = old.start.max(1);
    let mut new_line = new.start.max(1);
    while let Some(raw) = cursor.peek() {
        let raw_len = raw.len();
        let text = content(raw);
        // The marker belongs to the line before it and may follow the hunk's last line.
        if text.first() == Some(&b'\\') {
            if let Some(last) = lines.last_mut() {
                last.no_newline_at_eof = true;
            }
            cursor.advance_by(raw_len);
            continue;
        }
        if old_remaining == 0 && new_remaining == 0 {
            break;
        }
        let (kind, body) = match text.split_first() {
            None => (LineKind::Context, &[][..]),
            Some((b' ', body)) => (LineKind::Context, body),
            Some((b'+', body)) => (LineKind::Added, body),
            Some((b'-', body)) => (LineKind::Removed, body),
            Some(_) => break,
        };
        let (old_number, new_number) = match kind {
            LineKind::Context => (Some(old_line), Some(new_line)),
            LineKind::Added => (None, Some(new_line)),
            LineKind::Removed => (Some(old_line), None),
        };
        if old_number.is_some() {
            old_remaining = old_remaining.saturating_sub(1);
            old_line = old_line.saturating_add(1);
        }
        if new_number.is_some() {
            new_remaining = new_remaining.saturating_sub(1);
            new_line = new_line.saturating_add(1);
        }
        lines.push(Line {
            kind,
            text: body.into(),
            old_line: old_number,
            new_line: new_number,
            no_newline_at_eof: false,
        });
        cursor.advance_by(raw_len);
    }
    // A hunk that honours its header fills the reservation (it has at least as many lines as
    // either side counts), so only a miscounted or hostile one pays for this.
    if lines.capacity() > lines.len().saturating_mul(2) {
        lines.shrink_to_fit();
    }
    Hunk {
        old,
        new,
        section,
        lines,
    }
}
