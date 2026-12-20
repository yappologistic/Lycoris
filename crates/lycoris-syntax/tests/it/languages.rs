//! Every bundled language on a realistic snippet: its key tokens (keywords, strings,
//! comments, function names, type names, where the language has them) get the class the
//! design gives them, so each grammar's captures land on the same colours as Rust's.
//!
//! [`sample`] matches every [`Language`] without a wildcard, so a language added without a
//! sample does not compile.

use lycoris_syntax::{Highlight, Language, highlight};

use crate::support::assert_well_formed;

use Highlight::{Comment, Constant, Function, Keyword, Number, Property, String, Tag, Type};

/// A snippet and the classes of some of its tokens. Each token is looked up by its first
/// occurrence in the snippet and must lie inside one span of that class.
struct Sample {
    source: &'static str,
    tokens: &'static [(&'static str, Highlight)],
}

/// The sample of `language`.
fn sample(language: Language) -> Sample {
    match language {
        Language::Bash => Sample {
            source: "#!/bin/sh\n# build\nfor f in *.rs; do echo \"done\"; done\n",
            tokens: &[
                ("# build", Comment),
                ("for", Keyword),
                ("echo", Function),
                ("\"done\"", String),
            ],
        },
        Language::C => Sample {
            source: r#"#include <stdio.h>
#define MAX_LEN 64

/* Counts the lines. */
static int count_lines(const char *path, struct stats *out) {
    FILE *file = fopen(path, "r");
    if (file == NULL) return -1;
    char c = '\n';
    out->total = 0; // reset
    return true;
}
"#,
            tokens: &[
                ("#include", Keyword),
                ("<stdio.h>", String),
                ("MAX_LEN", Constant),
                ("/* Counts the lines. */", Comment),
                ("static", Keyword),
                ("int", Type),
                ("count_lines", Function),
                ("stats", Type),
                ("FILE", Type),
                ("fopen", Function),
                ("\"r\"", String),
                ("NULL", Number),
                ("'\\n'", String),
                ("total", Property),
                ("// reset", Comment),
                ("true", Number),
            ],
        },
        Language::CMake => Sample {
            source: "# Project\ncmake_minimum_required(VERSION 3.20)\nset(SOURCES main.c \"util.c\")\nif(WIN32)\nendif()\n",
            tokens: &[
                ("# Project", Comment),
                ("cmake_minimum_required", Function),
                ("VERSION", Constant),
                ("\"util.c\"", String),
                ("if", Keyword),
                ("endif", Keyword),
            ],
        },
        Language::Cpp => Sample {
            source: r#"#include <vector>
namespace app {
// A widget.
class Widget : public Base {
public:
    explicit Widget(int n) : n_(n) {}
    std::vector<int> items() const override { return {n_}; }
private:
    int n_ = 0;
};
template <typename T> T twice(T v) { return v * 2; }
const char *s = "text";
}
"#,
            tokens: &[
                ("#include", Keyword),
                ("<vector>", String),
                ("namespace", Keyword),
                ("// A widget.", Comment),
                ("class", Keyword),
                ("public", Keyword),
                ("explicit", Keyword),
                ("int", Type),
                ("items", Function),
                ("override", Keyword),
                ("private", Keyword),
                ("template", Keyword),
                ("typename", Keyword),
                ("twice", Function),
                ("\"text\"", String),
            ],
        },
        Language::Css => Sample {
            source: "/* Layout */\n.panel > nav:hover, #main {\n  color: #fff;\n  margin: 4px calc(100% - 2rem);\n}\n@media (max-width: 600px) { .panel { display: none; } }\n",
            tokens: &[
                ("/* Layout */", Comment),
                ("panel", Type),
                ("nav", Tag),
                ("main", Type),
                ("color", Property),
                ("4", Number),
                ("calc", Function),
                ("@media", Keyword),
            ],
        },
        Language::Diff => Sample {
            source: "diff --git a/src/main.c b/src/main.c\nindex 1234567..89abcde 100644\n--- a/src/main.c\n+++ b/src/main.c\n@@ -1,3 +1,4 @@ int main(void)\n-int x = 1;\n+int x = 2;\n",
            tokens: &[
                ("diff --git", Keyword),
                ("1234567", Constant),
                ("+int x = 2;", String),
                ("-int x = 1;", Keyword),
                ("@@ -1,3 +1,4 @@", Type),
            ],
        },
        Language::Dockerfile => Sample {
            source: "# Build stage\nFROM rust:1.90 AS build\nENV CARGO_HOME=/cargo\nRUN apt-get update && echo \"done\"\nCMD [\"app\", \"--serve\"]\n",
            tokens: &[
                ("# Build stage", Comment),
                ("FROM", Keyword),
                ("AS", Keyword),
                ("CARGO_HOME", Property),
                ("RUN", Keyword),
                // The command is Bash, through the grammar's injection.
                ("echo", Function),
                ("\"done\"", String),
                ("\"--serve\"", String),
            ],
        },
        Language::Go => Sample {
            source: "package sync\n\n// Doubles the wait.\nfunc (b *Backoff) Delay(n int) string { return \"x\" }\n",
            tokens: &[
                ("package", Keyword),
                ("// Doubles the wait.", Comment),
                ("Backoff", Type),
                ("Delay", Function),
                ("\"x\"", String),
            ],
        },
        Language::GraphQl => Sample {
            source: r#"# Issue counts
query Repo($owner: String!, $limit: Int = 10) {
  repository(owner: $owner, name: "lycoris") {
    issues(first: $limit, states: OPEN) @include(if: true) { totalCount }
    ...Fields
  }
}
"""A user."""
type User implements Node { id: ID! }
fragment Fields on Repository { name }
"#,
            tokens: &[
                ("# Issue counts", Comment),
                ("query", Keyword),
                ("Repo", Function),
                ("String", Type),
                ("10", Number),
                ("repository", Property),
                ("\"lycoris\"", String),
                ("OPEN", Constant),
                ("@include", Type),
                ("true", Number),
                ("\"\"\"A user.\"\"\"", Comment),
                ("implements", Keyword),
                ("Node", Type),
                ("fragment", Keyword),
            ],
        },
        Language::Html => Sample {
            source: "<!DOCTYPE html>\n<html lang=\"en\">\n<!-- page -->\n<head><style>body { color: red; }</style></head>\n<body><script>const n = 1; log(\"hi\");</script></body>\n</html>\n",
            tokens: &[
                ("lang", Type),
                ("en", String),
                ("<!-- page -->", Comment),
                ("head", Tag),
                // `<style>` is CSS and `<script>` JavaScript, through HTML's injections.
                ("color", Property),
                ("const", Keyword),
                ("log", Function),
                ("\"hi\"", String),
            ],
        },
        Language::Ini => Sample {
            source: "; settings\n[core]\neditor = vim\n",
            tokens: &[
                ("; settings", Comment),
                ("core", Type),
                ("editor", Property),
            ],
        },
        Language::Java => Sample {
            source: r#"package app.sync;

/** Retries a fetch. */
public final class Backoff implements Policy {
    private static final int LIMIT = 3;
    @Override
    public String describe(int attempt) {
        return String.format("attempt %d", attempt); // formatted
    }
}
"#,
            tokens: &[
                ("package", Keyword),
                ("/** Retries a fetch. */", Comment),
                ("public final class", Keyword),
                ("Backoff", Type),
                ("Policy", Type),
                ("LIMIT", Constant),
                ("3", Number),
                ("Override", Type),
                ("describe", Function),
                ("format", Function),
                ("\"attempt %d\"", String),
                ("// formatted", Comment),
            ],
        },
        Language::JavaScript => Sample {
            source: "// entry point\nexport default function run() { return `n=${view}`; }\n",
            tokens: &[
                ("// entry point", Comment),
                ("export default function", Keyword),
                ("run", Function),
                ("`n=", String),
            ],
        },
        Language::Json => Sample {
            source: r#"{"name": "lycoris", "size": 12.5, "ok": true}"#,
            tokens: &[
                ("\"name\"", Property),
                ("\"lycoris\"", String),
                ("12.5", Number),
                ("true", Number),
            ],
        },
        Language::Lua => Sample {
            source: r#"-- Retries a call.
local function retry(fn, times)
  for i = 1, times do
    if pcall(fn) then return true end
  end
  print("failed: " .. times)
  return nil
end
"#,
            tokens: &[
                ("-- Retries a call.", Comment),
                ("local function", Keyword),
                ("retry", Function),
                ("for", Keyword),
                ("do", Keyword),
                ("pcall", Function),
                ("then", Keyword),
                ("true", Number),
                ("\"failed: \"", String),
                ("nil", Number),
            ],
        },
        Language::Make => Sample {
            source: "# Build everything\nCC := gcc\n.PHONY: all\nall: main.o\n\t$(CC) -o app $^\nifeq ($(DEBUG),1)\n  CFLAGS += -g\nendif\n",
            tokens: &[
                ("# Build everything", Comment),
                ("CC", Constant),
                ("gcc", String),
                (".PHONY", Constant),
                ("ifeq", Keyword),
                ("DEBUG", Constant),
                ("endif", Keyword),
            ],
        },
        Language::Markdown => Sample {
            source: "# Title\n\nSome `code`.\n\n```c\nint main(void) { return 0; }\n```\n",
            tokens: &[
                ("Title", Highlight::Heading),
                ("code", String),
                // The fence is C, through Markdown's injection.
                ("int", Type),
                ("return", Keyword),
            ],
        },
        Language::Nix => Sample {
            source: "# Dev shell\n{ pkgs ? import <nixpkgs> {} }:\nlet name = \"lycoris\"; in\npkgs.mkShell {\n  buildInputs = [ pkgs.cargo ];\n  enable = true;\n}\n",
            tokens: &[
                ("# Dev shell", Comment),
                ("import", Function),
                ("<nixpkgs>", String),
                ("let", Keyword),
                ("\"lycoris\"", String),
                ("mkShell", Function),
                ("buildInputs", Property),
                ("true", Number),
            ],
        },
        Language::Php => Sample {
            source: r#"<?php
namespace App\Http;

// Greets someone.
function greet(string $name): string {
    return strtoupper("Hello, " . $name);
}
class User extends Model {}
"#,
            tokens: &[
                ("namespace", Keyword),
                ("// Greets someone.", Comment),
                ("function", Keyword),
                ("greet", Function),
                ("string", Type),
                ("strtoupper", Function),
                ("\"Hello, \"", String),
                ("class", Keyword),
                ("User", Type),
                ("Model", Type),
            ],
        },
        Language::Protobuf => Sample {
            source: "syntax = \"proto3\";\n// A user.\nmessage User {\n  string name = 1;\n}\nservice Users { rpc Get(User) returns (User); }\n",
            tokens: &[
                ("syntax", Keyword),
                ("// A user.", Comment),
                ("message", Keyword),
                ("User", Type),
                ("string", Type),
                ("name", Property),
                ("1", Number),
                ("rpc", Keyword),
                ("Get", Function),
            ],
        },
        Language::Python => Sample {
            source: "@cache\ndef fetch(remote: str) -> bool:\n    \"\"\"Fetch once.\"\"\"\n    return True  # done\n",
            tokens: &[
                ("def", Keyword),
                ("fetch", Function),
                ("str", Type),
                ("\"\"\"Fetch once.\"\"\"", String),
                ("# done", Comment),
            ],
        },
        Language::Ruby => Sample {
            source: r#"# Fetches a remote.
class Fetcher < Base
  def initialize(remote, retries: 3)
    @remote = remote
    puts "fetching #{remote}"
  end

  def call = run(:fast)
end
"#,
            tokens: &[
                ("# Fetches a remote.", Comment),
                ("class", Keyword),
                ("Fetcher", Type),
                ("Base", Type),
                ("def", Keyword),
                ("initialize", Function),
                ("3", Number),
                ("@remote", Property),
                ("puts", Function),
                ("\"fetching", String),
                ("end", Keyword),
                (":fast", Constant),
            ],
        },
        Language::Rust => Sample {
            source: "/// Retries.\npub fn defer(secs: u64) -> Option<u64> { Some(\"x\".len() as u64) }\n",
            tokens: &[
                ("/// Retries.", Comment),
                ("pub fn", Keyword),
                ("defer", Function),
                ("u64", Type),
                ("Option", Type),
                ("\"x\"", String),
            ],
        },
        Language::Scss => Sample {
            source: "// Mixins\n$gap: 4px;\n@mixin row($size) { display: flex; }\n.panel { @include row(2px); &:hover { color: darken($c, 10%); } }\n",
            tokens: &[
                ("// Mixins", Comment),
                ("$gap", Property),
                ("@mixin", Keyword),
                ("display", Property),
                ("panel", Type),
                ("@include", Keyword),
                ("darken", Function),
            ],
        },
        Language::Svelte => Sample {
            source: "<script lang=\"ts\">\n  let count: number = 0;\n</script>\n<!-- counter -->\n<button>{count > 1}</button>\n{#if count}<p class=\"row\">many</p>{/if}\n<style>strong { color: red; }</style>\n",
            tokens: &[
                ("script", Tag),
                // `lang="ts"` makes the script TypeScript.
                ("let", Keyword),
                ("number", Type),
                ("<!-- counter -->", Comment),
                ("button", Tag),
                // Expressions are JavaScript.
                ("1", Number),
                ("if", Keyword),
                ("row", String),
                // The style is CSS, selector included.
                ("strong", Tag),
                ("color", Property),
            ],
        },
        Language::Toml => Sample {
            source: "# Workspace\n[package]\nname = \"lycoris\"\n",
            tokens: &[
                ("# Workspace", Comment),
                ("package", Type),
                ("name", Property),
                ("\"lycoris\"", String),
            ],
        },
        Language::TypeScript => Sample {
            source: "// typed\ninterface Remote { name: string }\nfunction delay(r: Remote): number { return 2; }\n",
            tokens: &[
                ("// typed", Comment),
                ("interface", Keyword),
                ("Remote", Type),
                ("string", Type),
                ("delay", Function),
            ],
        },
        Language::Xml => Sample {
            source: "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- config -->\n<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <name>lycoris</name>\n</project>\n",
            tokens: &[
                ("xml", Keyword),
                ("version", Property),
                ("UTF-8", String),
                ("<!-- config -->", Comment),
                ("project", Tag),
                ("http://maven.apache.org/POM/4.0.0", String),
            ],
        },
        Language::Yaml => Sample {
            source: "# CI\non:\n  push:\n    branches: [main]\nenv:\n  RETRIES: 3\n",
            tokens: &[("# CI", Comment), ("on", Property), ("3", Number)],
        },
        Language::Zig => Sample {
            source: r#"const std = @import("std");
const MAX: u32 = 8;

/// Adds two numbers.
pub fn add(a: u32, b: u32) u32 {
    return a + b; // sum
}
const Point = struct { x: i32 };
"#,
            tokens: &[
                ("const", Keyword),
                ("\"std\"", String),
                ("MAX", Constant),
                ("u32", Type),
                ("/// Adds two numbers.", Comment),
                ("pub fn", Keyword),
                ("add", Function),
                ("// sum", Comment),
                ("Point", Type),
                ("struct", Keyword),
                ("x", Property),
            ],
        },
    }
}

/// The mismatches between `sample`'s tokens and the classes they get, one line each.
fn mismatches(language: Language, sample: &Sample) -> Vec<std::string::String> {
    let spans = highlight(language, sample.source.as_bytes());
    assert_well_formed(sample.source, &spans);
    let mut wrong = Vec::new();
    for &(token, want) in sample.tokens {
        let Some(start) = sample.source.find(token) else {
            wrong.push(format!("{token:?} is not in the sample"));
            continue;
        };
        let range = start..start + token.len();
        let got = spans
            .iter()
            .find(|span| span.range.start <= range.start && range.end <= span.range.end)
            .map(|span| span.class);
        if got != Some(want) {
            wrong.push(format!(
                "{}: {token:?} is {got:?}, expected {want:?}",
                language.name()
            ));
        }
    }
    wrong
}

/// Every language at once, so one run lists every mismatch.
#[test]
fn every_language_colours_its_key_tokens() {
    let wrong: Vec<std::string::String> = Language::ALL
        .into_iter()
        .flat_map(|language| mismatches(language, &sample(language)))
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The C++ highlighting runs the C grammar, so this is the place a C++-only construct would
/// show up wrong: C++'s keywords inside classes, templates and namespaces are keywords, and
/// `std::` and access labels are not mistaken for C labels (constants).
#[test]
fn cpp_constructs_are_not_coloured_as_c_labels() {
    let source = "std::string name;\npublic:\nvirtual ~Widget() = default;\n";
    let spans = highlight(Language::Cpp, source.as_bytes());
    let class_at = |token: &str| {
        let start = source.find(token).unwrap();
        spans
            .iter()
            .find(|span| span.range.contains(&start))
            .map(|span| span.class)
    };
    assert_eq!(class_at("std"), None, "`std` is plain");
    assert_eq!(class_at("public"), Some(Keyword));
    assert_eq!(class_at("virtual"), Some(Keyword));
    assert_eq!(class_at("default"), Some(Keyword));
}

/// A PHP diff hunk or code block from the middle of a file has no `<?php` tag, which the
/// grammar would read as HTML text; it is highlighted as PHP all the same, with spans on the
/// hunk's own bytes.
#[test]
fn php_without_an_opening_tag_is_still_php() {
    let hunk = "    return strtoupper($text); // done\n";
    let spans = highlight(Language::Php, hunk.as_bytes());
    assert_well_formed(hunk, &spans);
    let text = |class| {
        spans
            .iter()
            .filter(|span| span.class == class)
            .map(|span| &hunk[span.range.clone()])
            .collect::<Vec<_>>()
    };
    assert_eq!(text(Keyword), ["return"]);
    assert_eq!(text(Function), ["strtoupper"]);
    assert_eq!(text(Comment), ["// done"]);
    // With a tag of its own, the text before it stays HTML.
    let page = "<p>Hi</p>\n<?php echo 1; ?>\n";
    let spans = highlight(Language::Php, page.as_bytes());
    let first = spans.iter().find(|span| span.class == Tag).unwrap();
    assert_eq!(&page[first.range.clone()], "p");
}

/// Ruby writes a local variable and a method call the same way; the grammar's locals query
/// tells them apart, so a parameter used in the body stays plain instead of looking called.
#[test]
fn ruby_parameters_are_not_method_calls() {
    let source = "def greet(origin)\n  puts origin.strip\nend\n";
    let spans = highlight(Language::Ruby, source.as_bytes());
    let use_site = source.rfind("origin").unwrap();
    let class = spans
        .iter()
        .find(|span| span.range.contains(&use_site))
        .map(|span| span.class);
    assert_eq!(class, None, "the parameter's use is plain");
    let puts = source.find("puts").unwrap();
    assert!(
        spans
            .iter()
            .any(|span| span.range.start == puts && span.class == Function)
    );
}
