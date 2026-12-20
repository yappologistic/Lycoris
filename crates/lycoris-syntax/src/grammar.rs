//! The compiled-in grammars, their highlight and injection queries, and the compiled
//! highlight configurations.
//!
//! Most grammars use their crate's own `highlights.scm` unchanged. Where upstream's captures
//! disagree with the design's colours, or a query relies on a Neovim-only predicate, a short
//! pattern list is appended (tree-sitter-highlight lets the last matching pattern decide) or
//! the query is adapted on load ([`adapt_lua_match`]); each such list says why.

use std::{borrow::Cow, sync::OnceLock};

use tree_sitter_highlight::HighlightConfiguration;

use crate::{Language, highlight::CAPTURES};

/// A grammar with its queries: every [`Language`] plus the grammars only reached through
/// injections (Markdown's inline grammar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grammar {
    Bash,
    C,
    CMake,
    /// C++ highlighted with the C grammar plus C++ keyword patterns (the C++ grammar is not
    /// bundled; see the crate docs).
    Cpp,
    Css,
    Diff,
    Dockerfile,
    Go,
    GraphQl,
    Html,
    Ini,
    Java,
    JavaScript,
    Json,
    Lua,
    Make,
    Markdown,
    MarkdownInline,
    Nix,
    Php,
    Protobuf,
    Python,
    Ruby,
    Rust,
    Scss,
    Svelte,
    Toml,
    TypeScript,
    Xml,
    Yaml,
    Zig,
}

impl Grammar {
    /// The number of variants; sizes the table of compiled configurations. A grammar past it
    /// would never highlight, which `every_language_highlights_something` catches.
    const COUNT: usize = 31;

    /// The grammar an injection query names: a language name from a code fence, or one of
    /// the fixed names the bundled queries use (`markdown_inline`, `javascript`, `css`, `html`,
    /// `bash`, `c`, …).
    pub(crate) fn for_injection(name: &str) -> Option<Grammar> {
        if name == "markdown_inline" {
            return Some(Grammar::MarkdownInline);
        }
        Language::from_name(name).map(Language::grammar)
    }

    /// The compiled highlight configuration, built on first use and shared by every thread.
    /// `None` only if a bundled query fails to compile, which the tests rule out.
    pub(crate) fn configuration(self) -> Option<&'static HighlightConfiguration> {
        static CONFIGURATIONS: [OnceLock<Option<HighlightConfiguration>>; Grammar::COUNT] =
            [const { OnceLock::new() }; Grammar::COUNT];
        CONFIGURATIONS
            .get(self as usize)?
            .get_or_init(|| self.build())
            .as_ref()
    }

    /// Text the highlighter parses before the source and then drops, for grammars that read
    /// a fragment differently from a whole file. PHP's grammar treats everything before an
    /// opening `<?php` tag as HTML, so a diff hunk or Markdown block from the middle of a PHP
    /// file would show as plain text; it is parsed after a synthetic opening tag unless it
    /// has one of its own.
    pub(crate) fn prelude(self, source: &[u8]) -> &'static [u8] {
        let has_tag = |tag: &[u8]| source.windows(tag.len()).any(|window| window == tag);
        match self {
            Grammar::Php if !has_tag(b"<?php") && !has_tag(b"<?=") => b"<?php\n",
            _ => b"",
        }
    }

    /// The grammar's parser, its name in injection queries, its highlight query parts (joined
    /// in order; later patterns win) and its injection query parts.
    fn parts(self) -> Parts {
        use tree_sitter_javascript as js;
        let (language, name, highlights, injections): (
            tree_sitter::Language,
            &'static str,
            Vec<&'static str>,
            Vec<&'static str>,
        ) = match self {
            Grammar::Bash => (
                tree_sitter_bash::LANGUAGE.into(),
                "bash",
                vec![tree_sitter_bash::HIGHLIGHT_QUERY],
                vec![],
            ),
            Grammar::C => (
                tree_sitter_c::LANGUAGE.into(),
                "c",
                vec![tree_sitter_c::HIGHLIGHT_QUERY, C_EXTRA],
                vec![],
            ),
            Grammar::CMake => (
                tree_sitter_cmake::LANGUAGE.into(),
                "cmake",
                vec![tree_sitter_cmake::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Cpp => (
                tree_sitter_c::LANGUAGE.into(),
                "cpp",
                vec![tree_sitter_c::HIGHLIGHT_QUERY, C_EXTRA, CPP_EXTRA],
                vec![],
            ),
            Grammar::Css => (
                tree_sitter_css::LANGUAGE.into(),
                "css",
                vec![tree_sitter_css::HIGHLIGHTS_QUERY, CSS_EXTRA],
                vec![],
            ),
            Grammar::Diff => (
                tree_sitter_diff::LANGUAGE.into(),
                "diff",
                vec![tree_sitter_diff::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Dockerfile => (
                tree_sitter_containerfile::LANGUAGE.into(),
                "dockerfile",
                vec![tree_sitter_containerfile::HIGHLIGHTS_QUERY],
                vec![tree_sitter_containerfile::INJECTIONS_QUERY],
            ),
            Grammar::Go => (
                tree_sitter_go::LANGUAGE.into(),
                "go",
                vec![tree_sitter_go::HIGHLIGHTS_QUERY, GO_EXTRA],
                vec![],
            ),
            Grammar::GraphQl => (
                tree_sitter_graphql::LANGUAGE.into(),
                "graphql",
                vec![GRAPHQL_HIGHLIGHTS],
                vec![],
            ),
            Grammar::Html => (
                tree_sitter_html::LANGUAGE.into(),
                "html",
                vec![tree_sitter_html::HIGHLIGHTS_QUERY],
                vec![tree_sitter_html::INJECTIONS_QUERY],
            ),
            Grammar::Ini => (
                tree_sitter_ini::LANGUAGE.into(),
                "ini",
                vec![tree_sitter_ini::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Java => (
                tree_sitter_java::LANGUAGE.into(),
                "java",
                vec![tree_sitter_java::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::JavaScript => (
                js::LANGUAGE.into(),
                "javascript",
                vec![js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY],
                vec![js::INJECTIONS_QUERY],
            ),
            Grammar::Json => (
                tree_sitter_json::LANGUAGE.into(),
                "json",
                vec![tree_sitter_json::HIGHLIGHTS_QUERY, JSON_EXTRA],
                vec![],
            ),
            Grammar::Lua => (
                tree_sitter_lua::LANGUAGE.into(),
                "lua",
                vec![tree_sitter_lua::HIGHLIGHTS_QUERY],
                vec![tree_sitter_lua::INJECTIONS_QUERY],
            ),
            Grammar::Make => (
                tree_sitter_make::LANGUAGE.into(),
                "make",
                vec![tree_sitter_make::HIGHLIGHTS_QUERY, MAKE_EXTRA],
                vec![],
            ),
            Grammar::Markdown => (
                tree_sitter_md::LANGUAGE.into(),
                "markdown",
                vec![MARKDOWN_HIGHLIGHTS],
                vec![MARKDOWN_INJECTIONS],
            ),
            Grammar::MarkdownInline => (
                tree_sitter_md::INLINE_LANGUAGE.into(),
                "markdown_inline",
                vec![tree_sitter_md::HIGHLIGHT_QUERY_INLINE],
                vec![tree_sitter_md::INJECTION_QUERY_INLINE],
            ),
            Grammar::Nix => (
                tree_sitter_nix::LANGUAGE.into(),
                "nix",
                vec![tree_sitter_nix::HIGHLIGHTS_QUERY, NIX_EXTRA],
                vec![tree_sitter_nix::INJECTIONS_QUERY],
            ),
            Grammar::Php => (
                tree_sitter_php::LANGUAGE_PHP.into(),
                "php",
                vec![tree_sitter_php::HIGHLIGHTS_QUERY, PHP_EXTRA],
                vec![tree_sitter_php::INJECTIONS_QUERY, PHP_TEXT_INJECTIONS],
            ),
            Grammar::Protobuf => (
                tree_sitter_proto::LANGUAGE.into(),
                "proto",
                vec![tree_sitter_proto::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Python => (
                tree_sitter_python::LANGUAGE.into(),
                "python",
                vec![tree_sitter_python::HIGHLIGHTS_QUERY, PYTHON_EXTRA],
                vec![],
            ),
            Grammar::Ruby => (
                tree_sitter_ruby::LANGUAGE.into(),
                "ruby",
                vec![tree_sitter_ruby::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Rust => (
                tree_sitter_rust::LANGUAGE.into(),
                "rust",
                vec![tree_sitter_rust::HIGHLIGHTS_QUERY, RUST_EXTRA],
                vec![tree_sitter_rust::INJECTIONS_QUERY],
            ),
            Grammar::Scss => (
                tree_sitter_scss::language(),
                "scss",
                vec![
                    tree_sitter_css::HIGHLIGHTS_QUERY,
                    tree_sitter_scss::HIGHLIGHTS_QUERY,
                    CSS_EXTRA,
                ],
                vec![],
            ),
            Grammar::Svelte => (
                tree_sitter_svelte_ng::LANGUAGE.into(),
                "svelte",
                vec![tree_sitter_html::HIGHLIGHTS_QUERY, SVELTE_HIGHLIGHTS],
                vec![SVELTE_INJECTIONS],
            ),
            Grammar::Toml => (
                tree_sitter_toml_ng::LANGUAGE.into(),
                "toml",
                vec![tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
                vec![],
            ),
            // TypeScript's queries only add to JavaScript's, so they come last.
            Grammar::TypeScript => (
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                "typescript",
                vec![
                    js::HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                vec![],
            ),
            Grammar::Xml => (
                tree_sitter_xml::LANGUAGE_XML.into(),
                "xml",
                vec![tree_sitter_xml::XML_HIGHLIGHT_QUERY],
                vec![],
            ),
            Grammar::Yaml => (
                tree_sitter_yaml::LANGUAGE.into(),
                "yaml",
                vec![tree_sitter_yaml::HIGHLIGHTS_QUERY],
                vec![],
            ),
            Grammar::Zig => (
                tree_sitter_zig::LANGUAGE.into(),
                "zig",
                vec![tree_sitter_zig::HIGHLIGHTS_QUERY],
                vec![],
            ),
        };
        // Ruby's highlights tell parameters and local variables from method calls (both are
        // bare identifiers) through its locals query.
        let locals = match self {
            Grammar::Ruby => tree_sitter_ruby::LOCALS_QUERY,
            _ => "",
        };
        Parts {
            language,
            name,
            highlights,
            injections,
            locals,
        }
    }

    fn build(self) -> Option<HighlightConfiguration> {
        let Parts {
            language,
            name,
            highlights,
            injections,
            locals,
        } = self.parts();
        let highlights = adapt(&highlights.join("\n"));
        let injections = injections.join("\n");
        match HighlightConfiguration::new(language, name, &highlights, &injections, locals) {
            Ok(mut configuration) => {
                let names: Vec<&str> = CAPTURES.iter().map(|&(name, _)| name).collect();
                configuration.configure(&names);
                Some(configuration)
            }
            Err(error) => {
                debug_assert!(false, "the bundled {name} queries do not compile: {error}");
                None
            }
        }
    }
}

/// What [`HighlightConfiguration::new`] needs for one grammar.
struct Parts {
    language: tree_sitter::Language,
    name: &'static str,
    highlights: Vec<&'static str>,
    injections: Vec<&'static str>,
    locals: &'static str,
}

/// Adapts a highlight query written for Neovim to tree-sitter-highlight: drops the
/// spell-checking captures and rewrites `#lua-match?` ([`adapt_lua_match`]).
///
/// Neovim writes `(comment) @comment @spell`. tree-sitter-highlight gives a node the last
/// capture that matches it, and `@spell` names no class, so the comment would come out
/// plain; without the extra captures the class shows.
fn adapt(query: &str) -> String {
    let mut out = adapt_lua_match(query).into_owned();
    for capture in ["@nospell", "@spell"] {
        out = remove_capture(&out, capture);
    }
    out
}

/// `query` without every `capture` token (the capture name and nothing longer: `@spell`
/// but not `@spelling`).
fn remove_capture(query: &str, capture: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    while let Some(at) = rest.find(capture) {
        let after = rest.get(at + capture.len()..).unwrap_or_default();
        let whole = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.');
        out.push_str(rest.get(..at).unwrap_or_default());
        if !whole {
            out.push_str(capture);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Rewrites Neovim's `#lua-match?` predicate as `#match?`, translating the Lua pattern into a
/// regular expression. tree-sitter-highlight evaluates only `#eq?`, `#match?`, `#any-of?`
/// and their negations; it ignores any other predicate, so a `#lua-match?` pattern would
/// match every node (every Zig identifier a constant). The Zig and `CMake` queries use it.
///
/// Lua's `%u %l %d %a %w %s` classes become their ASCII ranges (inside a bracket set or as
/// one of their own), `%` before punctuation becomes a backslash escape, and everything
/// else is the same in both syntaxes for the anchors, sets and repetitions upstream uses.
fn adapt_lua_match(query: &str) -> Cow<'_, str> {
    const PREDICATE: &str = "#lua-match?";
    if !query.contains(PREDICATE) {
        return Cow::Borrowed(query);
    }
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    while let Some(at) = rest.find(PREDICATE) {
        out.push_str(rest.get(..at).unwrap_or_default());
        out.push_str("#match?");
        rest = rest.get(at + PREDICATE.len()..).unwrap_or_default();
        // The pattern is the predicate's first string literal: copy up to it, translate it.
        let (Some(open), Some(close)) = (
            rest.find('"'),
            rest.find('"')
                .and_then(|open| rest.get(open + 1..)?.find('"').map(|len| open + 1 + len)),
        ) else {
            break;
        };
        out.push_str(rest.get(..=open).unwrap_or_default());
        out.push_str(&lua_pattern_to_regex(
            rest.get(open + 1..close).unwrap_or_default(),
        ));
        out.push('"');
        rest = rest.get(close + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Translates one Lua pattern (as written inside a query string literal) to a regular
/// expression written the same way; see [`adapt_lua_match`].
fn lua_pattern_to_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut in_set = false;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '[' if !in_set => {
                in_set = true;
                out.push(c);
            }
            ']' if in_set => {
                in_set = false;
                out.push(c);
            }
            '%' => {
                let Some(class) = chars.next() else {
                    break;
                };
                let range = match class {
                    'u' => "A-Z",
                    'l' => "a-z",
                    'd' => "0-9",
                    'a' => "A-Za-z",
                    'w' => "A-Za-z0-9",
                    's' => " \\\\t\\\\n\\\\r",
                    // `%.`, `%-`, `%%`: an escaped character (a doubled backslash in a query
                    // string is one backslash in the regular expression).
                    other => {
                        out.push_str("\\\\");
                        out.push(other);
                        continue;
                    }
                };
                if in_set {
                    out.push_str(range);
                } else {
                    out.push('[');
                    out.push_str(range);
                    out.push(']');
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Markdown's block highlight query: upstream's, adjusted (the file says why).
const MARKDOWN_HIGHLIGHTS: &str = include_str!("../queries/markdown-highlights.scm");
/// Markdown's block injection query: upstream's, adjusted (the file says why).
const MARKDOWN_INJECTIONS: &str = include_str!("../queries/markdown-injections.scm");
/// GraphQL's highlight query: the grammar ships none, so this crate has its own.
const GRAPHQL_HIGHLIGHTS: &str = include_str!("../queries/graphql-highlights.scm");

// Patterns appended to upstream highlight queries. tree-sitter-highlight 0.27 lets the last
// pattern that matches a node decide its capture, so these override upstream's choices.

/// Rust: uppercase identifiers are constructors (`Ok`, `Some`) even when called, and all-caps
/// ones are constants, as the design colours them.
const RUST_EXTRA: &str = r#"
((identifier) @constructor (#match? @constructor "^[A-Z]"))
((identifier) @constant (#match? @constant "^[A-Z][A-Z\\d_]+$"))
"#;
/// Go: function and method names are functions; upstream's catch-all `identifier` and
/// `field_identifier` patterns come after its function patterns and would otherwise win.
const GO_EXTRA: &str = r"
(call_expression function: (identifier) @function)
(call_expression function: (selector_expression field: (field_identifier) @function.method))
(function_declaration name: (identifier) @function)
(method_declaration name: (field_identifier) @function.method)
";
/// JSON: object keys are properties, not strings.
const JSON_EXTRA: &str = "\n(pair key: (_) @string.special.key)\n";
/// Python: operator words are keywords, and so are `self` and `cls`.
const PYTHON_EXTRA: &str = r#"
["and" "in" "is" "not" "or" "is not" "not in"] @keyword
((identifier) @variable.builtin (#any-of? @variable.builtin "self" "cls"))
"#;
/// C: upstream's query is short. Character literals are strings and `true`, `false` and
/// `NULL` are coloured like numbers; the keywords it leaves out are keywords;
/// `#include` paths are strings; a function-like macro's name is a function wherever it is
/// called.
const C_EXTRA: &str = r##"
(char_literal) @string
(escape_sequence) @escape
[(true) (false) (null)] @constant.builtin
["goto" "register" "restrict" "_Atomic" "_Noreturn" "noreturn" "_Alignas" "_Alignof"
 "alignof" "offsetof" "_Generic" "asm" "__asm__" "constexpr" "thread_local" "__attribute__"
 "__declspec" "__restrict__" "__inline" "__extension__" "#elifdef" "#elifndef" "defined"] @keyword
(storage_class_specifier) @keyword
(type_qualifier) @keyword
(preproc_include path: (_) @string)
(preproc_def name: (identifier) @constant)
"##;
/// C++ on the C grammar: the C++ grammar is 3.4 MB, so C++ files are parsed as C. The
/// constructs C lacks (classes, namespaces, templates) parse as errors whose words come out
/// as identifiers; these patterns colour C++'s keywords and literals among them, so a C++
/// file reads with its keywords, strings, comments, numbers, calls and types coloured.
/// `std::` and `public:` parse as goto labels, so labels are plain (C++ code rarely has
/// real ones) unless they are keywords.
const CPP_EXTRA: &str = r#"
(statement_identifier) @variable
([(identifier) (type_identifier) (field_identifier) (statement_identifier)] @keyword
 (#any-of? @keyword
  "alignas" "and" "and_eq" "asm" "bitand" "bitor" "catch" "class" "compl" "concept"
  "consteval" "constexpr" "constinit" "const_cast" "co_await" "co_return" "co_yield"
  "decltype" "default" "delete" "dynamic_cast" "explicit" "export" "final" "friend"
  "import" "module" "mutable" "namespace" "new" "noexcept" "not" "not_eq" "operator" "or"
  "or_eq" "override" "private" "protected" "public" "reinterpret_cast" "requires"
  "static_assert" "static_cast" "template" "this" "thread_local" "throw" "try"
  "typeid" "typename" "using" "virtual" "xor" "xor_eq"))
([(identifier) (type_identifier)] @constant.builtin
 (#any-of? @constant.builtin "nullptr"))
([(identifier) (type_identifier)] @type
 (#any-of? @type "wchar_t" "char8_t" "char16_t" "char32_t"))
"#;
/// Nix: upstream ends with a catch-all `(identifier) @variable`, and since the last matching
/// pattern wins it would turn every attribute name, called function and `true` plain. These
/// restate upstream's own choices after it, with `true`, `false` and `null` coloured like
/// numbers.
const NIX_EXTRA: &str = r#"
(binding attrpath: (attrpath (identifier) @property))
(select_expression attrpath: (attrpath (identifier) @property))
(inherited_attrs attr: (identifier) @property)
(apply_expression function: (variable_expression (identifier) @function))
(apply_expression
  function: (select_expression attrpath: (attrpath attr: (identifier) @function .)))
((identifier) @function.builtin
 (#any-of? @function.builtin "import" "derivation" "throw" "abort" "toString" "map"
  "baseNameOf" "dirOf" "fetchTarball" "fetchGit" "removeAttrs" "isNull" "placeholder"))
((identifier) @constant.builtin (#any-of? @constant.builtin "true" "false" "null"))
"#;
/// Make: variables are constants. Upstream captures the well-known ones (`CC`, `CFLAGS`) as
/// `@constant.builtin`, which the design keeps for `true`/`false`/`null` (coloured like
/// numbers), so every variable name and reference is a constant here.
const MAKE_EXTRA: &str = r"
(variable_assignment name: (word) @constant)
(variable_reference (word) @constant)
";
/// CSS and SCSS: upstream colours selectors' tag names as tags and property names as
/// properties already; class and id selectors are types in the design's palette, like the
/// names a stylesheet defines elsewhere.
const CSS_EXTRA: &str = r"
(class_name) @type
(id_name) @type
";
/// PHP: upstream colours a class name where it is used but not where it is declared or
/// extended; these make declarations, `extends` and `implements` types too.
const PHP_EXTRA: &str = r"
(class_declaration name: (name) @type)
(interface_declaration name: (name) @type)
(trait_declaration name: (name) @type)
(enum_declaration name: (name) @type)
(base_clause [(name) (qualified_name (name))] @type)
(class_interface_clause [(name) (qualified_name (name))] @type)
";
/// PHP: the crate exports its heredoc and doc-comment injections; this is upstream's
/// `injections-text.scm` (not exported), which highlights the HTML around `<?php … ?>`.
const PHP_TEXT_INJECTIONS: &str = r#"
((text) @injection.content
 (#set! injection.language "html")
 (#set! injection.combined))
"#;
/// Svelte: HTML's highlights (upstream's query starts `; inherits: html`, a Neovim directive
/// tree-sitter-highlight does not read) and then upstream's own patterns, except its
/// `(raw_text) @none`: a capture on the node an injection fills makes tree-sitter-highlight
/// misplace the injected language's first captures (a `<style>`'s selector went plain and a
/// value came out as a tag).
const SVELTE_HIGHLIGHTS: &str = r##"
["as" "key" "html" "snippet" "render" "if" "else" "then" "each" "await" "catch" "debug"]
@keyword
"const" @type.qualifier
["{" "}"] @punctuation.bracket
["#" ":" "/" "@"] @tag.delimiter
"##;
/// Svelte: `<script>` and `<style>` bodies, in the language their `lang` attribute names
/// (TypeScript, SCSS) or else JavaScript and CSS, and `{…}` expressions as JavaScript.
/// Upstream's query inherits HTML's and then injects JavaScript into every raw text, styles
/// included; this keeps its `lang` patterns and scopes the defaults to their elements.
const SVELTE_INJECTIONS: &str = r#"
((script_element
  (start_tag
    (attribute
      (attribute_name) @_attr
      (quoted_attribute_value (attribute_value) @_lang)))
  (raw_text) @injection.content)
 (#eq? @_attr "lang")
 (#any-of? @_lang "ts" "typescript")
 (#set! injection.language "typescript"))

((script_element
  (start_tag (tag_name) .)
  (raw_text) @injection.content)
 (#set! injection.language "javascript"))

((style_element
  (start_tag
    (attribute
      (attribute_name) @_attr
      (quoted_attribute_value (attribute_value) @_lang)))
  (raw_text) @injection.content)
 (#eq? @_attr "lang")
 (#any-of? @_lang "scss" "postcss")
 (#set! injection.language "scss"))

((style_element
  (start_tag (tag_name) .)
  (raw_text) @injection.content)
 (#set! injection.language "css"))

((svelte_raw_text) @injection.content
 (#set! injection.language "javascript"))
"#;
