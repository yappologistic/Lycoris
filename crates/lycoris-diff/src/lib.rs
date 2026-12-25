//! The diff model shared by local changes and pull request reviews.
//!
//! A unified diff from `git diff` and the `patch` text GitHub returns for a pull request are
//! the same data. This crate owns everything that is pure about them:
//!
//! - [`parse`] turns unified diff bytes into a [`Diff`]: [`FileDiff`]s with paths, status,
//!   modes, rename similarity and [`Content`] (text [`Hunk`]s of [`Line`]s, binary, or kept
//!   raw). It also reads bare hunk lists and combined merge diffs. [`DiffReader`] parses git's
//!   output as it arrives and does not keep the lines of a file too large to show.
//! - [`selection_patch`] builds the patch that stages, unstages or discards a
//!   [`LineSelection`]; this is what hunk and line staging pipe to `git apply`.
//! - [`intraline`] finds the changed words between a removed line and its added partner;
//!   [`Hunk::split_rows`] pairs those lines and lays a hunk out side by side.
//! - [`size_class`] sorts a file's diff into the rendering tiers for huge diffs.
//! - [`FileDiff`] answers the questions views ask: [`stats`](FileDiff::stats),
//!   [`mode_changed`](FileDiff::mode_changed), [`eol_change`](FileDiff::eol_change).
//!
//! # Boundary
//!
//! - No GPUI, no I/O, no git subprocess, no network. Input is bytes, output is plain data.
//! - No `serde`: diff types are never persisted (the cache stores GitHub's raw bytes).
//! - Paths and contents are bytes (`bstr`), never assumed to be UTF-8.
//! - The parser expects git's default `a/` and `b/` path prefixes; callers that run git pass
//!   `--src-prefix=a/ --dst-prefix=b/` so user settings (`diff.noprefix`,
//!   `diff.mnemonicPrefix`) cannot change them.
//!
//! # Invariants
//!
//! - Parsing never panics and never loses input: anything it does not understand becomes an
//!   explicit [`Content::Unparsed`] entry the UI can show raw, and lines [`DiffReader`] does
//!   not keep are counted in [`Content::Omitted`].
//! - A patch built from a line selection applies with `git apply --cached --check` against the
//!   index the diff was taken from. Selecting every changed line yields the full content
//!   patch; selecting none yields no patch; staging a selection and then discarding its
//!   complement from the result reaches the diff's new side.
//!
//! # Threading
//!
//! Every function is synchronous and allocation-bounded by its input; large diffs are parsed
//! on a background task by the caller.

mod intraline;
mod model;
mod parse;
mod path;
mod reader;
mod selection;
mod size;

pub use intraline::intraline;
pub use model::{
    Content, Diff, DiffStats, EolChange, FileDiff, FileStatus, Hunk, Line, LineKind, LineRange,
    Mode, SplitRow,
};
pub use parse::parse;
pub use reader::DiffReader;
pub use selection::{LineId, LineSelection, PatchMode, selection_patch};
pub use size::{SizeClass, size_class};
