//! Syntax highlighting of source text into classed spans.
//!
//! tree-sitter grammars parse the text; their highlight queries' captures are folded into a
//! small, fixed set of [`Highlight`] classes, one per `syn.*` colour token of the design
//! system. `lycoris-ui` maps classes to colours; this crate knows nothing about colours.
//!
//! - [`Language`]: the bundled languages, picked by [`Language::for_path`],
//!   [`Language::from_shebang`] or both at once ([`Language::detect`]), and, for Markdown
//!   code fences, [`Language::from_name`] (GitHub's aliases: `c++`, `sh`, `yml`, …).
//! - [`highlight`]: a whole file (the code view).
//! - [`highlight_lines`]: lines that belong together, such as one side of a diff hunk, with
//!   spans relative to each line.
//! - Both highlight a line longer than [`MAX_HIGHLIGHTED_LINE_BYTES`] only up to there, past
//!   what any view draws, so a megabyte minified line costs no more than its drawn part.
//!
//! Injection queries highlight embedded languages: fenced code in Markdown, macro bodies in
//! Rust, `<script>` and `<style>` in HTML and Svelte, the HTML around PHP, `RUN` commands in
//! Dockerfiles, shell snippets in Nix. Each grammar's own `highlights.scm` is used, with short
//! documented additions where its captures disagree with the design or rely on Neovim-only
//! syntax (`grammar` module).
//!
//! # Boundary
//!
//! No GPUI, no I/O, no colours. Input is bytes, output is plain data. Grammars are compiled
//! in, so each language is a binary-size decision.
//!
//! # Binary size
//!
//! What each grammar adds to a stripped release binary (fat LTO, the grammars at
//! `opt-level = 3` as in the workspace), in MB, measured 2026-12-04 by linking one grammar at
//! a time, with its queries, into a minimal binary against the tree-sitter runtime alone.
//! Nearly all of it is parse tables, read-only data that no optimization level shrinks.
//!
//! | Grammar | MB |
//! |---|---|
//! | Ruby | 2.11 |
//! | TypeScript | 1.43 |
//! | Bash | 1.35 |
//! | Rust | 1.13 |
//! | PHP | 1.08 |
//! | Markdown (block and inline) | 0.71 |
//! | Zig | 0.70 |
//! | C (and C++) | 0.63 |
//! | Python | 0.47 |
//! | Java | 0.43 |
//! | JavaScript (with JSX) | 0.42 |
//! | Go | 0.23 |
//! | YAML | 0.20 |
//! | Make | 0.16 |
//! | SCSS | 0.15 |
//! | CSS | 0.12 |
//! | Dockerfile | 0.10 |
//! | Nix | 0.09 |
//! | `CMake` | 0.08 |
//! | Protocol Buffers | 0.08 |
//! | Lua | 0.06 |
//! | XML | 0.06 |
//! | GraphQL | 0.06 |
//! | Svelte | 0.05 |
//! | Diff | 0.03 |
//! | TOML | 0.03 |
//! | HTML | 0.02 |
//! | INI | 0.01 |
//! | JSON | 0.01 |
//! | Total | about 12.0 |
//!
//! The minimal binary with the tree-sitter runtime alone is 0.31 MB.
//!
//! Measured and left out, each over about 2 MB: C++ 3.44 (C++ files use the C grammar with
//! C++'s keywords, so classes and templates are coloured by keyword rather than by
//! structure), C# 7.24, Kotlin 3.44, Swift 4.15, SQL 13.39, Haskell 3.88 and Scala 4.59.
//! TSX, 1.45: `.tsx` files use the TypeScript grammar, so JSX elements mostly show as plain
//! text. Dart 1.48, Elixir 1.42 and R 0.49: not small, and not among the languages the app
//! must cover. Those languages show as plain text.
//!
//! # Invariants
//!
//! Spans are byte ranges into the input, sorted, non-overlapping and non-empty, and never
//! split a UTF-8 sequence that the input encodes correctly (tree-sitter reports node
//! boundaries at character boundaries). Highlighting never fails: problems degrade to fewer
//! spans.
//!
//! # Threading
//!
//! Everything is synchronous. Each thread lazily creates its own parser; the compiled
//! queries are built once on first use and shared. Highlighting takes about 20 ms per
//! thousand lines of Rust in a release build (a 5,000-line file: about 95 ms, half of it
//! parsing), so callers run it on a background task and keep the result.

mod detect;
mod grammar;
mod highlight;
mod highlighter;
mod language;

pub use highlight::{Highlight, Span};
pub use highlighter::{MAX_HIGHLIGHTED_LINE_BYTES, highlight, highlight_lines};
pub use language::Language;
