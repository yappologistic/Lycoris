//! The highlight classes and how tree-sitter capture names map onto them.

use std::ops::Range;

/// The class of a highlighted span: one variant per `syn.*` colour token of the design
/// system. `lycoris-ui` maps each to its colour with an exhaustive `match`.
///
/// [`Highlight::Text`] is the default class. Text that no query captures, or that a query
/// captures as a plain variable, gets no [`Span`] at all; the variant exists so views can name
/// the default colour through the same mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Highlight {
    /// Default text and variables.
    Text,
    /// Keywords, storage, operator words, `self`.
    Keyword,
    /// Functions, methods, macros.
    Function,
    /// Types, classes, traits, attributes, constructors.
    Type,
    /// Strings, characters, regular expressions, escapes, inline code in Markdown.
    String,
    /// Numbers and booleans (including `true`, `false`, `null` and `nil`).
    Number,
    /// Constants, enum variants that are not constructors, lifetimes, labels.
    Constant,
    /// Fields, properties, keys.
    Property,
    /// Punctuation and operators.
    Punctuation,
    /// Comments and doc comments.
    Comment,
    /// Markup tags (JSX elements).
    Tag,
    /// Markup headings; rendered at weight 600.
    Heading,
}

/// A highlighted byte range. Spans returned by this crate are sorted, non-overlapping and
/// never empty; adjacent spans of the same class are merged.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    /// Byte range in the highlighted source (or line, for
    /// [`highlight_lines`](crate::highlight_lines)).
    pub range: Range<usize>,
    /// The class that decides the colour.
    pub class: Highlight,
}

/// The capture names this crate recognises, each with its class.
///
/// tree-sitter-highlight matches a capture against these names by dot-separated parts and
/// picks the recognised name with the most matching parts, so `function.method.builtin`
/// resolves to `function` and `string.special.key` to `string.special.key`. Captures that
/// match nothing are ignored, which lets the enclosing capture's class show through.
pub(crate) const CAPTURES: &[(&str, Highlight)] = &[
    ("attribute", Highlight::Type),
    ("boolean", Highlight::Number),
    // Zig and XML character literals.
    ("character", Highlight::String),
    ("comment", Highlight::Comment),
    // Older Neovim names (Lua, Make): `if`, `for`, `#include`, `try`, `#define`.
    ("conditional", Highlight::Keyword),
    ("constant", Highlight::Constant),
    // `true`, `false`, `null`, `nil`, `iota`: the design colours booleans like numbers.
    ("constant.builtin", Highlight::Number),
    // Uppercase constructors (`Ok`, `Some`, `Foo::Bar`) read as types, as in the design.
    ("constructor", Highlight::Type),
    // C's `;` and `.`.
    ("delimiter", Highlight::Punctuation),
    ("embedded", Highlight::Text),
    ("escape", Highlight::String),
    ("exception", Highlight::Keyword),
    // Lua's older name for fields.
    ("field", Highlight::Property),
    ("function", Highlight::Function),
    ("include", Highlight::Keyword),
    ("keyword", Highlight::Keyword),
    // `fn`, `function`, `def`, `rpc` and `struct`, `enum`: named twice so the keyword class
    // wins over `function` and `type`, which match one part each as well.
    ("keyword.function", Highlight::Keyword),
    ("keyword.type", Highlight::Keyword),
    // Rust lifetimes and YAML anchors.
    ("label", Highlight::Constant),
    // Lua's older name for methods.
    ("method", Highlight::Function),
    ("none", Highlight::Text),
    ("number", Highlight::Number),
    ("operator", Highlight::Punctuation),
    ("property", Highlight::Property),
    ("preproc", Highlight::Keyword),
    ("punctuation", Highlight::Punctuation),
    ("repeat", Highlight::Keyword),
    ("string", Highlight::String),
    // JSON object keys.
    ("string.special.key", Highlight::Property),
    // Ruby's `:symbol` and the `"proto3"` of Protocol Buffers' `syntax` read as named
    // constants.
    ("string.special.symbol", Highlight::Constant),
    ("tag", Highlight::Tag),
    // Markdown: code spans, links, headings. Emphasis and strong text stay plain (the design
    // has no italics and keeps weight changes for headings).
    ("text.literal", Highlight::String),
    ("text.reference", Highlight::Function),
    ("text.title", Highlight::Heading),
    ("text.uri", Highlight::Function),
    ("type", Highlight::Type),
    // `const`, `volatile`, Svelte's `{@const}`: modifiers, not types.
    ("type.qualifier", Highlight::Keyword),
    ("variable", Highlight::Text),
    // `self`, `this`, `super`.
    ("variable.builtin", Highlight::Keyword),
    // Struct fields in Zig and Protocol Buffers.
    ("variable.member", Highlight::Property),
];

/// The class of recognised capture name number `index` in [`CAPTURES`].
pub(crate) fn class_of(index: usize) -> Highlight {
    CAPTURES
        .get(index)
        .map_or(Highlight::Text, |&(_, class)| class)
}
