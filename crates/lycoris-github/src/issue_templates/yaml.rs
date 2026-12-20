//! A small YAML reader for issue templates: the subset GitHub's issue forms, `config.yml` and
//! Markdown front matter use in practice.
//!
//! Supported: block mappings and sequences (including sequences at their parent key's
//! indentation and compact `- key: value` items), flow sequences of scalars (`[bug, "triage"]`),
//! plain scalars (with continuation lines folded into one), single- and double-quoted
//! scalars (with their escapes, also across lines), literal and folded block scalars (`|`,
//! `>`, with `-`/`+` chomping and an explicit indentation digit), comments and a leading
//! `---`.
//!
//! Not supported, and reported as an error naming the line: anchors and aliases, tags, flow
//! mappings, complex keys and several documents. A template using them is skipped with the
//! reason, never misread.
//!
//! Nesting is capped at [`MAX_DEPTH`] collections: the reader recurses once per level, on a
//! background worker's 2 MiB stack, and a template comes from the repository (anyone's), so
//! twenty kilobytes of `- - - …` would otherwise abort the app. Deeper is an error like any
//! other unsupported syntax; real templates nest a handful of levels.
//!
//! Scalars stay text: the caller reads `true`, `0` or a label as the key it belongs to
//! expects, the way GitHub's own schema does. Only `~`, `null` and an empty value are
//! [`Node::Null`].

use std::fmt;

/// The deepest nesting the reader follows, counting every node on the way down: mappings,
/// sequences and the scalar at the bottom (module docs).
pub(crate) const MAX_DEPTH: usize = 32;

/// A parsed YAML value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
    /// No value: an empty value, `~` or `null`.
    Null,
    /// A scalar, unquoted and unescaped.
    Scalar(String),
    /// A sequence, in order.
    Seq(Vec<Node>),
    /// A mapping, in document order. Duplicate keys are kept; [`Node::get`] returns the first.
    Map(Vec<(String, Node)>),
}

impl Node {
    /// The value of `key` when this is a mapping that has it.
    pub(crate) fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Map(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The text of a scalar.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Node::Scalar(text) => Some(text),
            _ => None,
        }
    }
}

/// Why a document could not be read: the 1-based line and what was wrong there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct YamlError {
    /// The 1-based line number.
    pub(crate) line: usize,
    /// What the reader did not accept.
    pub(crate) message: &'static str,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Parses one YAML document. An empty document is [`Node::Null`].
pub(crate) fn parse(text: &str) -> Result<Node, YamlError> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // A leading document marker is allowed; a second one would start another document.
    if let Some(first) = lines.iter().position(|line| !is_blank_or_comment(line))
        && let Some(line) = lines.get_mut(first)
        && line.trim_end() == "---"
    {
        line.clear();
    }
    let mut parser = Parser {
        lines,
        pos: 0,
        depth: 0,
    };
    parser.skip_blank();
    if parser.at_end() {
        return Ok(Node::Null);
    }
    let node = parser.block(0)?;
    parser.skip_blank();
    if parser.at_end() {
        Ok(node)
    } else {
        Err(parser.error("unexpected content after the document"))
    }
}

struct Parser {
    lines: Vec<String>,
    pos: usize,
    /// How many [`Parser::block`] calls are under way: the nesting depth.
    depth: usize,
}

impl Parser {
    fn at_end(&self) -> bool {
        self.pos >= self.lines.len()
    }

    fn line(&self) -> &str {
        self.lines.get(self.pos).map_or("", String::as_str)
    }

    fn error(&self, message: &'static str) -> YamlError {
        YamlError {
            line: self.pos + 1,
            message,
        }
    }

    /// Moves past blank and comment-only lines.
    fn skip_blank(&mut self) {
        while !self.at_end() && is_blank_or_comment(self.line()) {
            self.pos += 1;
        }
    }

    /// The indentation of the current line, or an error when it uses tabs.
    fn indent(&self) -> Result<usize, YamlError> {
        let line = self.line();
        let spaces = line.len() - line.trim_start_matches(' ').len();
        if tail(line, spaces).starts_with('\t') {
            return Err(self.error("tabs cannot indent YAML"));
        }
        Ok(spaces)
    }

    /// The node starting on the current (non-blank) line, which is indented by at least
    /// `min_indent`. Every nested collection comes through here, so this is where the depth
    /// is capped ([`MAX_DEPTH`]); the cap also bounds the recursion of dropping the tree.
    fn block(&mut self, min_indent: usize) -> Result<Node, YamlError> {
        if self.depth >= MAX_DEPTH {
            return Err(self.error("nested more than 32 levels deep"));
        }
        self.depth += 1;
        let node = self.block_within(min_indent);
        self.depth -= 1;
        node
    }

    /// [`Parser::block`] once the depth is checked.
    fn block_within(&mut self, min_indent: usize) -> Result<Node, YamlError> {
        let indent = self.indent()?;
        if indent < min_indent {
            return Ok(Node::Null);
        }
        let content = tail(self.line(), indent);
        if is_sequence_entry(content) {
            self.sequence(indent)
        } else if split_key(content).is_some() {
            self.mapping(indent)
        } else {
            let content = content.to_owned();
            self.pos += 1;
            // A scalar standing alone on its line: its continuation lines are indented at
            // least as far as it is.
            self.inline_value(&content, indent.saturating_sub(1))
        }
    }

    fn sequence(&mut self, indent: usize) -> Result<Node, YamlError> {
        let mut items = Vec::new();
        loop {
            self.skip_blank();
            if self.at_end() || self.indent()? != indent {
                break;
            }
            let content = tail(self.line(), indent);
            if !is_sequence_entry(content) {
                break;
            }
            let rest = tail(content, 1).trim_start_matches(' ');
            if strip_comment(rest).is_empty() {
                self.pos += 1;
                self.skip_blank();
                let nested = !self.at_end() && self.indent()? > indent;
                items.push(if nested {
                    self.block(indent + 1)?
                } else {
                    Node::Null
                });
            } else {
                // A compact item: blank out the dash so the item reads as a node indented to
                // where its content starts, and its following lines line up with it.
                let column = self.line().len() - rest.len();
                if let Some(line) = self.lines.get_mut(self.pos) {
                    line.replace_range(indent..column, &" ".repeat(column - indent));
                }
                items.push(self.block(column)?);
            }
        }
        Ok(Node::Seq(items))
    }

    fn mapping(&mut self, indent: usize) -> Result<Node, YamlError> {
        let mut entries = Vec::new();
        loop {
            self.skip_blank();
            if self.at_end() {
                break;
            }
            let current = self.indent()?;
            if current < indent {
                break;
            }
            if current > indent {
                return Err(self.error("unexpected indentation"));
            }
            let content = tail(self.line(), indent).to_owned();
            if is_sequence_entry(&content) {
                break;
            }
            let Some((key, rest)) = split_key(&content) else {
                return Err(self.error("expected `key: value`"));
            };
            let key = scalar_key(&key).ok_or_else(|| self.error("unsupported key"))?;
            self.pos += 1;
            let value = if strip_comment(rest).is_empty() {
                self.skip_blank();
                if self.at_end() {
                    Node::Null
                } else {
                    let next = self.indent()?;
                    let line = tail(self.line(), next);
                    if next > indent || (next == indent && is_sequence_entry(line)) {
                        self.block(next)?
                    } else {
                        Node::Null
                    }
                }
            } else {
                self.inline_value(rest, indent)?
            };
            entries.push((key, value));
        }
        Ok(Node::Map(entries))
    }

    /// A value that starts on an already consumed line: `text` is what follows `key:` or the
    /// scalar itself; continuation lines must be indented further than `parent`.
    fn inline_value(&mut self, text: &str, parent: usize) -> Result<Node, YamlError> {
        let text = text.trim();
        match text.chars().next() {
            Some('|' | '>') => self.block_scalar(text, parent),
            Some('[') => self.flow_sequence(text, parent),
            Some('"' | '\'') => self.quoted(text, parent),
            Some('{') => Err(self.previous_error("flow mappings are not supported")),
            Some('&' | '*') => Err(self.previous_error("anchors and aliases are not supported")),
            Some('!') => Err(self.previous_error("tags are not supported")),
            _ => Ok(self.plain(text, parent)),
        }
    }

    /// An error on the line just consumed.
    fn previous_error(&self, message: &'static str) -> YamlError {
        YamlError {
            line: self.pos,
            message,
        }
    }

    /// A plain scalar and its continuation lines, folded with spaces (a blank line between
    /// them is a line break).
    fn plain(&mut self, first: &str, parent: usize) -> Node {
        let mut text = strip_comment(first).to_owned();
        let mut breaks = 0;
        while !self.at_end() {
            let line = self.line();
            if line.trim().is_empty() {
                breaks += 1;
                self.pos += 1;
                continue;
            }
            let indent = line.len() - line.trim_start_matches(' ').len();
            let content = tail(line, indent).trim_end();
            if indent <= parent || content.starts_with('#') || split_key(content).is_some() {
                break;
            }
            if breaks > 0 {
                text.push_str(&"\n".repeat(breaks));
            } else {
                text.push(' ');
            }
            breaks = 0;
            text.push_str(strip_comment(content));
            self.pos += 1;
        }
        // Blank lines after the scalar belong to whatever follows.
        self.pos -= breaks;
        match text.as_str() {
            "" | "~" | "null" | "Null" | "NULL" => Node::Null,
            _ => Node::Scalar(text),
        }
    }

    /// A single- or double-quoted scalar, possibly continuing over several lines (line breaks
    /// fold to spaces, as in YAML). Anything after the closing quote must be a comment.
    fn quoted(&mut self, first: &str, parent: usize) -> Result<Node, YamlError> {
        let start_line = self.pos;
        let mut source = first.to_owned();
        loop {
            if let Some(end) = close_quote(&source) {
                let after = tail(&source, end).trim();
                if !after.is_empty() && !after.starts_with('#') {
                    return Err(YamlError {
                        line: self.pos.max(start_line),
                        message: "unexpected text after a quoted value",
                    });
                }
                // Line breaks fold before escapes resolve, so an escaped `\n` stays.
                let inner = fold_quoted_breaks(source.get(1..end - 1).unwrap_or(""));
                let text = if source.starts_with('"') {
                    unescape_double(&inner).ok_or(YamlError {
                        line: start_line,
                        message: "invalid escape in a double-quoted value",
                    })?
                } else {
                    inner.replace("''", "'")
                };
                return Ok(Node::Scalar(text));
            }
            let indent_ok = !self.at_end() && {
                let line = self.line();
                line.trim().is_empty() || line.len() - line.trim_start_matches(' ').len() > parent
            };
            if !indent_ok {
                return Err(YamlError {
                    line: start_line,
                    message: "a quoted value is not closed",
                });
            }
            source.push('\n');
            source.push_str(self.line().trim());
            self.pos += 1;
        }
    }

    /// A flow sequence of scalars, possibly over several lines.
    fn flow_sequence(&mut self, first: &str, parent: usize) -> Result<Node, YamlError> {
        let start_line = self.pos;
        let mut source = strip_flow_comment(first).to_owned();
        while !flow_closed(&source) {
            let continues = !self.at_end() && {
                let line = self.line();
                line.len() - line.trim_start_matches(' ').len() > parent
            };
            if !continues {
                return Err(YamlError {
                    line: start_line,
                    message: "a `[` list is not closed",
                });
            }
            source.push(' ');
            source.push_str(strip_flow_comment(self.line().trim()));
            self.pos += 1;
        }
        parse_flow_items(&source).ok_or(YamlError {
            line: start_line,
            message: "unsupported `[` list (only lists of plain or quoted values)",
        })
    }

    /// A literal (`|`) or folded (`>`) block scalar whose header is `header`.
    fn block_scalar(&mut self, header: &str, parent: usize) -> Result<Node, YamlError> {
        let header_line = self.pos;
        let header = strip_comment(header);
        let literal = header.starts_with('|');
        let mut chomp = Chomp::Clip;
        let mut explicit = None;
        for c in header.chars().skip(1) {
            match c {
                '-' => chomp = Chomp::Strip,
                '+' => chomp = Chomp::Keep,
                '1'..='9' => explicit = c.to_digit(10).map(|digit| digit as usize),
                _ => {
                    return Err(YamlError {
                        line: header_line,
                        message: "invalid block scalar header",
                    });
                }
            }
        }
        // The content's indentation: explicit, or that of the first non-blank line.
        let block_indent = match explicit {
            Some(digit) => parent + digit,
            None => self
                .lines
                .iter()
                .skip(self.pos)
                .find(|line| !line.trim().is_empty())
                .map(|line| line.len() - line.trim_start_matches(' ').len())
                .filter(|indent| *indent > parent)
                .unwrap_or(parent + 1),
        };
        let mut lines = Vec::new();
        while !self.at_end() {
            let line = self.line();
            let indent = line.len() - line.trim_start_matches(' ').len();
            if line.trim().is_empty() || indent >= block_indent {
                lines.push(tail(line, block_indent).to_owned());
            } else {
                break;
            }
            self.pos += 1;
        }
        // Trailing blank lines are subject to chomping, and lines after them are not ours.
        let trailing = lines
            .iter()
            .rev()
            .take_while(|line| line.trim().is_empty())
            .count();
        let content = lines.get(..lines.len() - trailing).unwrap_or_default();
        let mut text = if literal {
            content.join("\n")
        } else {
            fold_lines(content)
        };
        if !content.is_empty() {
            match chomp {
                Chomp::Strip => {}
                Chomp::Clip => text.push('\n'),
                Chomp::Keep => text.push_str(&"\n".repeat(trailing + 1)),
            }
        }
        Ok(Node::Scalar(text))
    }
}

#[derive(Clone, Copy)]
enum Chomp {
    Strip,
    Clip,
    Keep,
}

/// `text` from byte `at` on; empty when `at` is past the end or not a character boundary
/// (indentation is ASCII spaces, so the indexes used here always are).
fn tail(text: &str, at: usize) -> &str {
    text.get(at..).unwrap_or("")
}

/// A flow sequence's text without a trailing comment; a `#` inside quotes is text.
fn strip_flow_comment(text: &str) -> &str {
    let mut quote = None;
    let mut previous = ' ';
    for (index, c) in text.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && previous == ' ' => {
                return text.get(..index).unwrap_or(text).trim_end();
            }
            Some(_) | None => {}
        }
        previous = c;
    }
    text.trim_end()
}

fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn is_sequence_entry(content: &str) -> bool {
    content == "-" || content.starts_with("- ") || content.trim_end() == "-"
}

/// Splits `key: rest` when `content` is a mapping entry. The key may be quoted; the colon
/// must be followed by a space or the end of the line.
fn split_key(content: &str) -> Option<(String, &str)> {
    let content = content.trim_end();
    if content.starts_with('"') || content.starts_with('\'') {
        let end = close_quote(content)?;
        let rest = tail(content, end).trim_start().strip_prefix(':')?;
        if !(rest.is_empty() || rest.starts_with(' ')) {
            return None;
        }
        return Some((content.get(..end)?.to_owned(), rest.trim_start()));
    }
    if content.starts_with(['[', '{', '#', '|', '>', '&', '*', '!']) || content.starts_with("- ") {
        return None;
    }
    let mut previous = ' ';
    for (index, c) in content.char_indices() {
        if c == '#' && previous == ' ' {
            return None;
        }
        if c == ':' {
            let rest = tail(content, index + 1);
            if rest.is_empty() || rest.starts_with(' ') {
                let key = content.get(..index)?.trim_end();
                return (!key.is_empty()).then(|| (key.to_owned(), rest.trim_start()));
            }
        }
        previous = c;
    }
    None
}

/// The text of a key as written: plain or quoted.
fn scalar_key(key: &str) -> Option<String> {
    if key.starts_with('"') {
        unescape_double(key.get(1..key.len() - 1)?)
    } else if key.starts_with('\'') {
        Some(key.get(1..key.len() - 1)?.replace("''", "'"))
    } else if key.starts_with('?') {
        None
    } else {
        Some(key.to_owned())
    }
}

/// `text` without a trailing ` # comment` (a `#` that starts the text is a comment too).
fn strip_comment(text: &str) -> &str {
    if text.starts_with('#') {
        return "";
    }
    match text.find(" #") {
        Some(index) => text.get(..index).unwrap_or(text).trim_end(),
        None => text.trim_end(),
    }
}

/// The byte index just past the closing quote of a quoted scalar starting at `text[0]`.
fn close_quote(text: &str) -> Option<usize> {
    let quote = text.chars().next()?;
    let mut chars = text.char_indices().skip(1).peekable();
    while let Some((index, c)) = chars.next() {
        if quote == '"' && c == '\\' {
            chars.next();
        } else if c == quote {
            if quote == '\'' && chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
            } else {
                return Some(index + 1);
            }
        }
    }
    None
}

/// Resolves the escapes of a double-quoted scalar. `None` for an unknown escape.
fn unescape_double(inner: &str) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            ' ' => out.push(' '),
            'u' => {
                let code: String = chars.by_ref().take(4).collect();
                out.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Folds the line breaks inside a multi-line quoted scalar: one break is a space, each extra
/// blank line is a break.
fn fold_quoted_breaks(text: &str) -> String {
    if !text.contains('\n') {
        return text.to_owned();
    }
    let parts: Vec<&str> = text.split('\n').collect();
    fold_lines(
        &parts
            .iter()
            .map(|part| part.trim().to_owned())
            .collect::<Vec<_>>(),
    )
}

/// YAML line folding: lines join with a space, a blank line is a line break, and lines that
/// start with whitespace (more indented) keep their breaks.
fn fold_lines(lines: &[String]) -> String {
    let mut out = String::new();
    let mut previous_kept = false;
    for (index, line) in lines.iter().enumerate() {
        let more_indented = line.starts_with(' ') || line.starts_with('\t');
        if index > 0 {
            if line.is_empty() {
                out.push('\n');
                previous_kept = true;
                continue;
            }
            if previous_kept || more_indented {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            } else {
                out.push(' ');
            }
        }
        out.push_str(line);
        previous_kept = more_indented;
    }
    out
}

/// Whether a flow sequence's brackets balance (outside quotes).
fn flow_closed(source: &str) -> bool {
    let mut depth = 0i32;
    let mut quote = None;
    for c in source.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

/// The items of a one-level flow sequence (`[a, "b c", 'd']`). `None` for nested
/// collections or text after the closing bracket.
fn parse_flow_items(source: &str) -> Option<Node> {
    let inner = source.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut rest = inner.trim();
    while !rest.is_empty() {
        let (item, after) = if rest.starts_with('"') || rest.starts_with('\'') {
            let end = close_quote(rest)?;
            let inner = rest.get(1..end - 1)?;
            let text = if rest.starts_with('"') {
                unescape_double(inner)?
            } else {
                inner.replace("''", "'")
            };
            (Node::Scalar(text), tail(rest, end).trim_start())
        } else {
            if rest.starts_with(['[', '{']) {
                return None;
            }
            let end = rest.find(',').unwrap_or(rest.len());
            let text = rest.get(..end).unwrap_or(rest).trim();
            let node = if text.is_empty() || text == "~" || text == "null" {
                Node::Null
            } else {
                Node::Scalar(text.to_owned())
            };
            (node, tail(rest, end))
        };
        items.push(item);
        rest = match after.strip_prefix(',') {
            Some(after) => after.trim_start(),
            None if after.trim().is_empty() => "",
            None => return None,
        };
    }
    Some(Node::Seq(items))
}

#[cfg(test)]
mod tests {
    use super::{Node, parse};

    fn s(text: &str) -> Node {
        Node::Scalar(text.to_owned())
    }

    fn map(entries: &[(&str, Node)]) -> Node {
        Node::Map(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect(),
        )
    }

    #[test]
    fn reads_the_documented_bug_report_form() {
        // The example from docs.github.com "Syntax for issue forms" (2026-12-04), trimmed.
        let text = r#"name: Bug Report
description: File a bug report.
title: "[Bug]: "
labels: ["bug", "triage"]
assignees:
  - octocat
body:
  - type: markdown
    attributes:
      value: |
        Thanks for taking the time to fill out this bug report!
  - type: dropdown
    id: version
    attributes:
      label: Version
      options:
        - 1.0.2 (Default)
        - 1.0.3 (Edge)
      default: 0
    validations:
      required: true
"#;
        let node = parse(text).unwrap();
        assert_eq!(node.get("title"), Some(&s("[Bug]: ")));
        assert_eq!(
            node.get("labels"),
            Some(&Node::Seq(vec![s("bug"), s("triage")]))
        );
        assert_eq!(node.get("assignees"), Some(&Node::Seq(vec![s("octocat")])));
        let Some(Node::Seq(body)) = node.get("body") else {
            panic!("body is a sequence: {node:?}");
        };
        assert_eq!(body.len(), 2);
        assert_eq!(
            body[0],
            map(&[
                ("type", s("markdown")),
                (
                    "attributes",
                    map(&[(
                        "value",
                        s("Thanks for taking the time to fill out this bug report!\n")
                    )])
                ),
            ])
        );
        let attributes = body[1].get("attributes").unwrap();
        assert_eq!(
            attributes.get("options"),
            Some(&Node::Seq(vec![s("1.0.2 (Default)"), s("1.0.3 (Edge)")]))
        );
        assert_eq!(attributes.get("default"), Some(&s("0")));
        assert_eq!(
            body[1].get("validations").and_then(|v| v.get("required")),
            Some(&s("true"))
        );
    }

    #[test]
    fn sequences_may_sit_at_their_keys_indentation() {
        let text = "body:\n- type: textarea\n  attributes:\n    label: Steps\n- type: input\n";
        let node = parse(text).unwrap();
        let Some(Node::Seq(body)) = node.get("body") else {
            panic!("{node:?}");
        };
        assert_eq!(body.len(), 2);
        assert_eq!(body[1], map(&[("type", s("input"))]));
        assert_eq!(
            body[0].get("attributes").and_then(|a| a.get("label")),
            Some(&s("Steps"))
        );
    }

    #[test]
    fn plain_scalars_fold_their_continuation_lines() {
        // From the form-schema docs: a description wrapped onto a second line.
        let text = "description: The Code of Conduct helps. We require\n  that everyone agrees to it.\nnext: x\n";
        let node = parse(text).unwrap();
        assert_eq!(
            node.get("description"),
            Some(&s(
                "The Code of Conduct helps. We require that everyone agrees to it."
            ))
        );
        assert_eq!(node.get("next"), Some(&s("x")));
    }

    #[test]
    fn block_scalars_keep_or_fold_lines_and_chomp() {
        let text = "a: |\n  one\n\n    two\n  three\n\nb: >\n  folded\n  text\n\n  para\nc: |-\n  stripped\nd: |+\n  kept\n\ne: x\n";
        let node = parse(text).unwrap();
        assert_eq!(node.get("a"), Some(&s("one\n\n  two\nthree\n")));
        assert_eq!(node.get("b"), Some(&s("folded text\npara\n")));
        assert_eq!(node.get("c"), Some(&s("stripped")));
        assert_eq!(node.get("d"), Some(&s("kept\n\n")));
        assert_eq!(node.get("e"), Some(&s("x")));
    }

    #[test]
    fn quoting_comments_and_nulls() {
        let text = "a: \"## Heading\" # trailing comment\nb: 'it''s'\nc: \"tab\\tline\\n\\u00e9\"\nd:\ne: ~\nf: plain # comment\ng: http://example.com/#anchor\n\"h\": 1\n";
        let node = parse(text).unwrap();
        assert_eq!(node.get("a"), Some(&s("## Heading")));
        assert_eq!(node.get("b"), Some(&s("it's")));
        assert_eq!(node.get("c"), Some(&s("tab\tline\n\u{e9}")));
        assert_eq!(node.get("d"), Some(&Node::Null));
        assert_eq!(node.get("e"), Some(&Node::Null));
        assert_eq!(node.get("f"), Some(&s("plain")));
        assert_eq!(node.get("g"), Some(&s("http://example.com/#anchor")));
        assert_eq!(node.get("h"), Some(&s("1")));
    }

    #[test]
    fn multi_line_quoted_and_flow_values() {
        let text =
            "a: \"first\n  second\"\nb: [one, \"#x\", # note\n  'two, three', four]\nc: \"x #y\"\n";
        let node = parse(text).unwrap();
        assert_eq!(node.get("a"), Some(&s("first second")));
        assert_eq!(
            node.get("b"),
            Some(&Node::Seq(vec![
                s("one"),
                s("#x"),
                s("two, three"),
                s("four")
            ]))
        );
        assert_eq!(node.get("c"), Some(&s("x #y")));
    }

    #[test]
    fn sequences_of_mappings_with_nested_lists() {
        let text = "options:\n  - label: macOS\n    required: true\n  - label: Linux\n  -\n    label: Nested\n";
        let node = parse(text).unwrap();
        assert_eq!(
            node.get("options"),
            Some(&Node::Seq(vec![
                map(&[("label", s("macOS")), ("required", s("true"))]),
                map(&[("label", s("Linux"))]),
                map(&[("label", s("Nested"))]),
            ]))
        );
    }

    #[test]
    fn a_leading_document_marker_and_comments_are_ignored() {
        let node = parse("# comment\n---\nname: x\n# another\n").unwrap();
        assert_eq!(node, map(&[("name", s("x"))]));
        assert_eq!(parse("").unwrap(), Node::Null);
    }

    #[test]
    fn nesting_stops_at_the_cap_with_the_line() {
        let nested = |depth: usize| format!("key:\n{}x\n", "- ".repeat(depth));
        // Every node read is a level: the mapping, one sequence per `- `, and the scalar `x`.
        assert!(parse(&nested(super::MAX_DEPTH - 2)).is_ok());
        let error = parse(&nested(super::MAX_DEPTH - 1)).unwrap_err();
        assert_eq!(error.to_string(), "line 2: nested more than 32 levels deep");
        assert!(
            parse(&nested(100_000)).is_err(),
            "never deeper, however long"
        );
        assert_eq!(super::MAX_DEPTH, 32, "the message names the cap");
    }

    #[test]
    fn unsupported_syntax_is_an_error_with_its_line() {
        for (text, line) in [
            ("a: &anchor x\n", 1),
            ("a: 1\nb: *ref\n", 2),
            ("a: !!str x\n", 1),
            ("a: {b: c}\n", 1),
            ("a: 'open\n", 1),
            ("a: [x\n", 1),
            ("a: 1\n  b: 2\n", 2),
            ("a:\n\tb: 1\n", 2),
            ("a: 1\n---\nb: 2\n", 2),
        ] {
            let error = parse(text).expect_err(text);
            assert_eq!(error.line, line, "{text:?}: {error}");
        }
    }
}
