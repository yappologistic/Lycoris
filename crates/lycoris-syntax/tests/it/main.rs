//! Integration tests for syntax highlighting: exact span output for the core grammars, the
//! key tokens of every bundled language, language detection, line splitting and the
//! highlighting budget.

mod budget;
mod grammars;
mod language;
mod languages;
mod lines;
// The cost of comment blocks, and long lines highlighted up to
// `MAX_HIGHLIGHTED_LINE_BYTES`.
#[cfg(test)]
mod comment_block_cost;
#[cfg(test)]
mod long_line_masking;
#[cfg(test)]
mod long_line_prototype;
#[cfg(test)]
mod long_lines;
#[cfg(test)]
mod support;
