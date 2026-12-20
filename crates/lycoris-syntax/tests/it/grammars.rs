//! Span output for a representative snippet of every bundled grammar. Each expectation was
//! reviewed against the design's capture table.

use expect_test::{Expect, expect};
use lycoris_syntax::{Language, highlight};

use crate::support::{assert_well_formed, render};

#[track_caller]
fn check(language: Language, source: &str, expect: &Expect) {
    let spans = highlight(language, source.as_bytes());
    assert_well_formed(source, &spans);
    expect.assert_eq(&render(source, &spans));
}

#[test]
fn rust() {
    check(
        Language::Rust,
        r#"/// Retries later.
#[derive(Debug)]
pub struct Backoff<'a> { delay: u64, name: &'a str }

impl Backoff<'_> {
    pub fn defer(&mut self, secs: u64) -> Option<u64> {
        let label = format!("{} waits {secs}", self.name);
        self.delay = secs * 2;
        Some(self.delay) // doubled
    }
}
"#,
        &expect![[r##"
            Comment "/// Retries later."
            Type "#"
            Punctuation "["
            Type "derive"
            Punctuation "("
            Type "Debug"
            Punctuation ")]"
            Keyword "pub struct"
            Type "Backoff"
            Punctuation "<'"
            Constant "a"
            Punctuation "> {"
            Property "delay"
            Punctuation ":"
            Type "u64"
            Punctuation ","
            Property "name"
            Punctuation ": &'"
            Constant "a"
            Type "str"
            Punctuation "}"
            Keyword "impl"
            Type "Backoff"
            Punctuation "<'"
            Constant "_"
            Punctuation "> {"
            Keyword "pub fn"
            Function "defer"
            Punctuation "(&"
            Keyword "mut self"
            Punctuation ","
            Punctuation ":"
            Type "u64"
            Punctuation ")"
            Type "Option"
            Punctuation "<"
            Type "u64"
            Punctuation "> {"
            Keyword "let"
            Function "format!"
            Punctuation "("
            String "\"{} waits {secs}\""
            Punctuation ","
            Keyword "self"
            Punctuation "."
            Property "name"
            Punctuation ");"
            Keyword "self"
            Punctuation "."
            Property "delay"
            Punctuation "*"
            Number "2"
            Punctuation ";"
            Type "Some"
            Punctuation "("
            Keyword "self"
            Punctuation "."
            Property "delay"
            Punctuation ")"
            Comment "// doubled"
            Punctuation "}\n}"
        "##]],
    );
}

#[test]
fn toml() {
    check(
        Language::Toml,
        r#"# Workspace
[package]
name = "lycoris"
version = 3
publish = false
"#,
        &expect![[r##"
            Comment "# Workspace"
            Punctuation "["
            Type "package"
            Punctuation "]"
            Property "name"
            Punctuation "="
            String "\"lycoris\""
            Property "version"
            Punctuation "="
            Number "3"
            Property "publish"
            Punctuation "="
            Number "false"
        "##]],
    );
}

#[test]
fn json() {
    check(
        Language::Json,
        r#"{"name": "lycoris", "size": 12.5, "ok": true, "tags": [null]}"#,
        &expect![[r#"
            Property "\"name\""
            String "\"lycoris\""
            Property "\"size\""
            Number "12.5"
            Property "\"ok\""
            Number "true"
            Property "\"tags\""
            Number "null"
        "#]],
    );
}

#[test]
fn markdown_with_a_fenced_rust_block() {
    check(
        Language::Markdown,
        "# Title\n\nSome `code` and a [link](https://example.com).\n\n```rust\nlet x = 1;\n```\n",
        &expect![[r##"
            Punctuation "#"
            Heading "Title"
            Punctuation "`"
            String "code"
            Punctuation "`"
            Punctuation "["
            Function "link"
            Punctuation "]("
            Function "https://example.com"
            Punctuation ")"
            Punctuation "```"
            Keyword "let"
            Number "1"
            Punctuation "```"
        "##]],
    );
}

#[test]
fn python() {
    check(
        Language::Python,
        r#"@cache
def fetch(remote: str, retries=3) -> bool:
    """Fetch once."""
    return self.ok and retries > 0  # done
"#,
        &expect![[r##"
            Function "@cache"
            Keyword "def"
            Function "fetch"
            Type "str"
            Punctuation "="
            Number "3"
            Punctuation "->"
            Type "bool"
            String "\"\"\"Fetch once.\"\"\""
            Keyword "return self"
            Property "ok"
            Keyword "and"
            Punctuation ">"
            Number "0"
            Comment "# done"
        "##]],
    );
}

#[test]
fn javascript_with_jsx() {
    check(
        Language::JavaScript,
        r#"const view = (props) => <Panel title="x">{props.count + 1}</Panel>;
export default function run() { return `n=${view}`; }
"#,
        &expect![[r#"
            Keyword "const"
            Function "view"
            Punctuation "= ("
            Punctuation ") => <"
            Type "Panel title"
            Punctuation "="
            String "\"x\""
            Punctuation ">{"
            Punctuation "."
            Property "count"
            Punctuation "+"
            Number "1"
            Punctuation "}</"
            Type "Panel"
            Punctuation ">;"
            Keyword "export default function"
            Function "run"
            Punctuation "() {"
            Keyword "return"
            String "`n="
            Punctuation "${"
            Punctuation "}"
            String "`"
            Punctuation "; }"
        "#]],
    );
}

#[test]
fn typescript() {
    check(
        Language::TypeScript,
        r"interface Remote { name: string; retries: number }
function delay(r: Remote): number { return r.retries * 2; }
",
        &expect![[r#"
            Keyword "interface"
            Type "Remote"
            Punctuation "{"
            Property "name"
            Type "string"
            Punctuation ";"
            Property "retries"
            Type "number"
            Punctuation "}"
            Keyword "function"
            Function "delay"
            Punctuation "("
            Type "Remote"
            Punctuation ")"
            Type "number"
            Punctuation "{"
            Keyword "return"
            Punctuation "."
            Property "retries"
            Punctuation "*"
            Number "2"
            Punctuation "; }"
        "#]],
    );
}

/// `.tsx` files use the TypeScript grammar (the TSX grammar is not bundled, for size): the
/// TypeScript around JSX keeps its colours and the JSX itself degrades to fewer spans, never
/// to malformed ones.
#[test]
fn tsx_falls_back_to_typescript() {
    let language = Language::for_path(std::path::Path::new("web/row.tsx")).unwrap();
    assert_eq!(language, Language::TypeScript);
    check(
        language,
        r"const Row = ({ n }: { n: number }) => <li key={n}>{n}</li>;
",
        &expect![[r#"
            Keyword "const"
            Type "Row"
            Punctuation "= ({"
            Punctuation "}"
            Punctuation "{"
            Property "n"
            Type "number"
            Punctuation "}) => <"
            Type "li"
            Punctuation "={"
            Punctuation "}>{"
            Punctuation "}</"
        "#]],
    );
}

#[test]
fn go() {
    check(
        Language::Go,
        r"package sync

// Delay doubles.
func (b *Backoff) Delay(n int) time.Duration {
	if n == 0 { return nil }
	return b.base * time.Duration(len(b.tries))
}
",
        &expect![[r#"
            Keyword "package"
            Comment "// Delay doubles."
            Keyword "func"
            Punctuation "*"
            Type "Backoff"
            Function "Delay"
            Type "int"
            Type "Duration"
            Keyword "if"
            Punctuation "=="
            Number "0"
            Keyword "return"
            Number "nil"
            Keyword "return"
            Property "base"
            Punctuation "*"
            Function "Duration"
            Function "len"
            Property "tries"
        "#]],
    );
}

#[test]
fn bash() {
    check(
        Language::Bash,
        r#"#!/bin/sh
# build
for f in *.rs; do echo "$f" | wc -l; done
export PATH="$HOME/bin:$PATH"
"#,
        &expect![[r##"
            Comment "#!/bin/sh\n# build"
            Keyword "for"
            Property "f"
            Keyword "in"
            Keyword "do"
            Function "echo"
            String "\""
            Punctuation "$"
            Property "f"
            String "\""
            Punctuation "|"
            Function "wc"
            Constant "-l"
            Keyword "done\nexport"
            Property "PATH"
            String "\""
            Punctuation "$"
            Property "HOME"
            String "/bin:"
            Punctuation "$"
            Property "PATH"
            String "\""
        "##]],
    );
}

#[test]
fn yaml() {
    check(
        Language::Yaml,
        r"# CI
name: build
on: [push]
jobs:
  test:
    timeout: 10
    enabled: true
",
        &expect![[r##"
            Comment "# CI"
            Property "name"
            Punctuation ":"
            String "build"
            Property "on"
            Punctuation ": ["
            String "push"
            Punctuation "]"
            Property "jobs"
            Punctuation ":"
            Property "test"
            Punctuation ":"
            Property "timeout"
            Punctuation ":"
            Number "10"
            Property "enabled"
            Punctuation ":"
            Number "true"
        "##]],
    );
}

#[test]
fn empty_and_binary_input_give_well_formed_results() {
    for language in Language::ALL {
        assert!(highlight(language, b"").is_empty(), "{language:?}");
        let garbage = [0xff, 0xfe, b'{', 0, b'"', 0x80, b'\n', b'}'];
        let spans = highlight(language, &garbage);
        for span in &spans {
            assert!(span.range.end <= garbage.len());
        }
    }
}
