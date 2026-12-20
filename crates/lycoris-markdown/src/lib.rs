//! GitHub-flavoured Markdown parsed into a UI-agnostic render tree.
//!
//! Pull request and issue bodies, comments and README files are parsed locally with
//! `comrak` into plain [`Block`] and [`Inline`] nodes; `lycoris-app` turns those into GPUI
//! elements. This crate never renders.
//!
//! - [`parse`]: Markdown text to a [`Document`], as github.com renders it: tables, task
//!   lists, strikethrough, autolinked URLs, footnotes, alerts, emoji shortcodes (`:tada:`
//!   becomes 🎉), math by GitHub's own dollar rules (`dollars`), and the HTML GitHub's
//!   sanitizer allows, interpreted as structure (`<details>`, `<p align>`, `<kbd>`,
//!   `<sup>`, `<picture>`, HTML tables).
//! - [`Inline::Mention`], [`Inline::Issue`] and [`Inline::Commit`]: `@user`, `@org/team`,
//!   `#123`, `owner/repo#123`, `GH-123` and commit hashes found in text outside code and
//!   links. They are classified here and turned into URLs by the view, which knows the
//!   repository and its host.
//! - [`parse_title`] and [`parse_commit_message`]: the two texts GitHub does not render as
//!   Markdown (a title shows only its code spans; a commit message is plain text with links).
//! - [`math::render`]: TeX laid out with `RaTeX` and drawn as monochrome vector outlines.
//! - [`html`]: the tolerant HTML tokenizer the parser uses, public so the app can compare
//!   its rendering with GitHub's own HTML.
//! - [`toggle_task`]: ticks or unticks a task list checkbox by changing the one character
//!   between its brackets, at the offset [`ListItem::task_offset`] gives.
//! - [`Destination`]: every link and image target, classified as [`Destination::Web`]
//!   (absolute `http`/`https`, the only kind a view may open) or [`Destination::Other`].
//!
//! # Fidelity
//!
//! Every rule was checked against GitHub's own rendering (`POST /markdown`, and the
//! `bodyHTML` of thousands of real bodies through the app's oracle tests). What only the
//! server knows stays out of reach: whether a user, team or repository exists (every
//! well-formed mention links) and the canonical case of a login. Whether a commit exists
//! is the caller's to say: [`parse_unverified`] keeps every hash-shaped word for a lookup in
//! a local clone ([`Document::retain_commits`]); [`parse`] keeps the hashes that mix letters
//! and digits ([`CommitReference::looks_like_hash`]).
//!
//! # Untrusted content
//!
//! Bodies come from anyone who can comment. Only the HTML GitHub allows becomes structure;
//! the tags its filter shows as text (`<script>`, `<style>`, `<iframe>`, `<textarea>`, …)
//! stay text, unknown tags are unwrapped, attributes other than alignment, sizes, `href`,
//! `src`, `alt` and `open` are ignored, and comments are dropped, as GitHub hides them.
//! Images are kept as alt text and a destination: nothing here fetches anything. Math input
//! is bounded ([`math::MAX_TEX_LEN`]) and never panics. Nesting is bounded
//! ([`MAX_DEPTH`]), so walking a [`Document`] recursively needs a bounded stack.
//!
//! # Invariants
//!
//! Adjacent [`Inline::Text`] runs are merged. Every table row has one cell per column.
//! Footnotes are numbered from 1 in the order of their first reference, and only referenced
//! ones are kept. Parsing never fails.
//!
//! # Boundary
//!
//! No GPUI, no network, no I/O. Links, mentions and issue references are classified but
//! never resolved here.
//!
//! # Threading
//!
//! [`parse`] is synchronous and takes time linear in the input; the app runs it on a
//! background task.
//!
//! # Binary size
//!
//! comrak's parser and this crate added about 0.73 MB to a stripped release binary (fat
//! LTO, measured 2026-12-04). Since then: the emoji table, 33 KB of text (GitHub's 1,913
//! shortcodes; comrak's own `shortcodes` feature would cost 0.84 MB); and math, about
//! 1 MB estimated and not yet measured: the `KaTeX` fonts `RaTeX` embeds are 0.52 MB, plus
//! `RaTeX`'s parser and layout.

mod document;
mod dollars;
mod emoji;
pub mod html;
mod html_blocks;
mod inline;
pub mod math;
mod parse;
mod plain;
mod references;
mod tasks;

pub use document::{
    Alert, AlertKind, Alignment, Block, Cell, CodeBlock, CommitReference, Destination, Details,
    Document, Footnote, Image, Inline, IssueReference, Link, List, ListItem, MAX_DEPTH, Mention,
    RepositoryName, Table, TaskState, ThemedSources,
};
pub use parse::{parse, parse_unverified};
pub use plain::{parse_commit_message, parse_title};
pub use tasks::toggle_task;
