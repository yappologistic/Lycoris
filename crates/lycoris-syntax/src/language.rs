//! The bundled languages and their names. Picking one from a path, a `#!` line or a code-fence
//! name is in `detect`; the grammar behind each is in `grammar`.

use crate::grammar::Grammar;

/// A language with a bundled grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    /// Bash and POSIX shell scripts, `PKGBUILD`s.
    Bash,
    /// C, including headers (`.h` is taken to be C).
    C,
    /// `CMake` (`CMakeLists.txt`, `.cmake`).
    CMake,
    /// C++, highlighted with the C grammar plus C++'s keywords: the C++ grammar costs
    /// 3.4 MB of binary, so classes, templates and namespaces are coloured by keyword rather
    /// than by structure (see the crate docs).
    Cpp,
    /// CSS.
    Css,
    /// Unified diffs and patches.
    Diff,
    /// Dockerfiles and Containerfiles, with `RUN` commands highlighted as Bash.
    Dockerfile,
    /// Go.
    Go,
    /// GraphQL schemas and documents.
    GraphQl,
    /// HTML, with `<script>` as JavaScript and `<style>` as CSS.
    Html,
    /// INI-style configuration (`.ini`, `.gitconfig`, systemd units, desktop entries).
    Ini,
    /// Java.
    Java,
    /// JavaScript, including JSX.
    JavaScript,
    /// JSON and JSON with comments.
    Json,
    /// Lua.
    Lua,
    /// Makefiles.
    Make,
    /// Markdown (`CommonMark` and GitHub extensions), with fenced code blocks highlighted in
    /// their own language.
    Markdown,
    /// Nix.
    Nix,
    /// PHP, with the HTML around `<?php … ?>` highlighted as HTML.
    Php,
    /// Protocol Buffers.
    Protobuf,
    /// Python.
    Python,
    /// Ruby.
    Ruby,
    /// Rust, with macro bodies highlighted as Rust.
    Rust,
    /// SCSS.
    Scss,
    /// Svelte components, with their scripts and styles in their own languages.
    Svelte,
    /// TOML, including `Cargo.lock`.
    Toml,
    /// TypeScript. `.tsx` files use it too: the separate TSX grammar costs 1.4 MiB of binary
    /// for JSX colouring, so JSX elements in them show as plain text (see the crate docs).
    TypeScript,
    /// XML, including SVG and build files such as `.csproj`.
    Xml,
    /// YAML.
    Yaml,
    /// Zig.
    Zig,
}

impl Language {
    /// Every bundled language.
    pub const ALL: [Language; 30] = [
        Language::Bash,
        Language::C,
        Language::CMake,
        Language::Cpp,
        Language::Css,
        Language::Diff,
        Language::Dockerfile,
        Language::Go,
        Language::GraphQl,
        Language::Html,
        Language::Ini,
        Language::Java,
        Language::JavaScript,
        Language::Json,
        Language::Lua,
        Language::Make,
        Language::Markdown,
        Language::Nix,
        Language::Php,
        Language::Protobuf,
        Language::Python,
        Language::Ruby,
        Language::Rust,
        Language::Scss,
        Language::Svelte,
        Language::Toml,
        Language::TypeScript,
        Language::Xml,
        Language::Yaml,
        Language::Zig,
    ];

    /// The language's name as people write it ("Rust", "C++").
    pub fn name(self) -> &'static str {
        match self {
            Language::Bash => "Bash",
            Language::C => "C",
            Language::CMake => "CMake",
            Language::Cpp => "C++",
            Language::Css => "CSS",
            Language::Diff => "Diff",
            Language::Dockerfile => "Dockerfile",
            Language::Go => "Go",
            Language::GraphQl => "GraphQL",
            Language::Html => "HTML",
            Language::Ini => "INI",
            Language::Java => "Java",
            Language::JavaScript => "JavaScript",
            Language::Json => "JSON",
            Language::Lua => "Lua",
            Language::Make => "Makefile",
            Language::Markdown => "Markdown",
            Language::Nix => "Nix",
            Language::Php => "PHP",
            Language::Protobuf => "Protocol Buffers",
            Language::Python => "Python",
            Language::Ruby => "Ruby",
            Language::Rust => "Rust",
            Language::Scss => "SCSS",
            Language::Svelte => "Svelte",
            Language::Toml => "TOML",
            Language::TypeScript => "TypeScript",
            Language::Xml => "XML",
            Language::Yaml => "YAML",
            Language::Zig => "Zig",
        }
    }

    pub(crate) fn grammar(self) -> Grammar {
        match self {
            Language::Bash => Grammar::Bash,
            Language::C => Grammar::C,
            Language::CMake => Grammar::CMake,
            Language::Cpp => Grammar::Cpp,
            Language::Css => Grammar::Css,
            Language::Diff => Grammar::Diff,
            Language::Dockerfile => Grammar::Dockerfile,
            Language::Go => Grammar::Go,
            Language::GraphQl => Grammar::GraphQl,
            Language::Html => Grammar::Html,
            Language::Ini => Grammar::Ini,
            Language::Java => Grammar::Java,
            Language::JavaScript => Grammar::JavaScript,
            Language::Json => Grammar::Json,
            Language::Lua => Grammar::Lua,
            Language::Make => Grammar::Make,
            Language::Markdown => Grammar::Markdown,
            Language::Nix => Grammar::Nix,
            Language::Php => Grammar::Php,
            Language::Protobuf => Grammar::Protobuf,
            Language::Python => Grammar::Python,
            Language::Ruby => Grammar::Ruby,
            Language::Rust => Grammar::Rust,
            Language::Scss => Grammar::Scss,
            Language::Svelte => Grammar::Svelte,
            Language::Toml => Grammar::Toml,
            Language::TypeScript => Grammar::TypeScript,
            Language::Xml => Grammar::Xml,
            Language::Yaml => Grammar::Yaml,
            Language::Zig => Grammar::Zig,
        }
    }
}
