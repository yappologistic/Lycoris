//! Picking a [`Language`]: from a file's path, from a script's `#!` line, or from the name a
//! Markdown code fence gives. One place for all three, so the diff view, the file views and
//! Markdown code blocks agree.
//!
//! The tables follow how people name files and fences in practice (GitHub's linguist aliases
//! for fences). Where a name is ambiguous the common case wins: `.h` is C, since C++ headers
//! more often say `.hpp`, and the C++ highlighting is the C grammar anyway.

use std::path::Path;

use crate::Language;

impl Language {
    /// The language of the file at `path`, from its whole name (`Makefile`, `Cargo.lock`,
    /// `Dockerfile.dev`, `CMakeLists.txt`) or else its extension (case-insensitive). `None`
    /// when no bundled grammar fits.
    pub fn for_path(path: &Path) -> Option<Language> {
        let name = path.file_name()?.to_str()?;
        Self::for_file_name(name)
            .or_else(|| {
                // `.git/config` and friends are INI-style without saying so.
                (path.ends_with(".git/config") || path.ends_with(".git/modules/config"))
                    .then_some(Language::Ini)
            })
            .or_else(|| {
                let extension = path.extension()?.to_str()?.to_ascii_lowercase();
                Self::for_extension(&extension)
            })
    }

    /// The language a whole file name implies, before looking at its extension.
    fn for_file_name(name: &str) -> Option<Language> {
        let language = match name {
            "Cargo.lock" | "Pipfile" | "uv.lock" | "poetry.lock" => Language::Toml,
            "PKGBUILD" | "APKBUILD" | ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile"
            | ".zshrc" | ".zprofile" | ".zshenv" | ".zlogin" | ".envrc" => Language::Bash,
            "flake.lock" | ".prettierrc" | ".eslintrc" | ".babelrc" => Language::Json,
            "Makefile" | "makefile" | "GNUmakefile" => Language::Make,
            "CMakeLists.txt" => Language::CMake,
            "Gemfile" | "Rakefile" | "Guardfile" | "Podfile" | "Vagrantfile" | "Brewfile"
            | "Fastfile" | "Appfile" | "Dangerfile" | "Berksfile" | "Capfile" => Language::Ruby,
            ".gitconfig" | ".gitmodules" | ".editorconfig" | ".npmrc" | ".pylintrc" | ".flake8" => {
                Language::Ini
            }
            _ => {
                // `Dockerfile`, `Dockerfile.dev`, `Containerfile.arm64`, `prod.dockerfile`.
                let lower = name.to_ascii_lowercase();
                let is_docker = |stem: &str| {
                    lower == stem
                        || lower
                            .strip_prefix(stem)
                            .is_some_and(|rest| rest.starts_with('.'))
                };
                return (is_docker("dockerfile") || is_docker("containerfile"))
                    .then_some(Language::Dockerfile);
            }
        };
        Some(language)
    }

    /// The language a lower-case file extension implies.
    fn for_extension(extension: &str) -> Option<Language> {
        let language = match extension {
            "sh" | "bash" | "zsh" | "ksh" | "ebuild" | "eclass" => Language::Bash,
            "c" | "h" => Language::C,
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl"
            | "ino" => Language::Cpp,
            "cmake" => Language::CMake,
            "css" => Language::Css,
            "diff" | "patch" => Language::Diff,
            "dockerfile" | "containerfile" => Language::Dockerfile,
            "go" => Language::Go,
            "graphql" | "gql" | "graphqls" => Language::GraphQl,
            "html" | "htm" | "xhtml" => Language::Html,
            "ini" | "cfg" | "desktop" | "service" | "socket" | "timer" => Language::Ini,
            "java" => Language::Java,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "json" | "jsonc" => Language::Json,
            "lua" | "rockspec" => Language::Lua,
            "mk" | "mak" | "make" => Language::Make,
            "md" | "markdown" => Language::Markdown,
            "nix" => Language::Nix,
            "php" | "phtml" | "php3" | "php4" | "php5" | "php7" | "php8" => Language::Php,
            "proto" => Language::Protobuf,
            "py" | "pyi" | "pyw" => Language::Python,
            "rb" | "rake" | "gemspec" | "podspec" | "ru" => Language::Ruby,
            "rs" => Language::Rust,
            "scss" => Language::Scss,
            "svelte" => Language::Svelte,
            "toml" => Language::Toml,
            "ts" | "mts" | "cts" | "tsx" => Language::TypeScript,
            "xml" | "svg" | "xsd" | "xsl" | "xslt" | "plist" | "csproj" | "fsproj" | "vbproj"
            | "vcxproj" | "props" | "targets" | "resx" | "xaml" | "rss" | "atom" | "kml"
            | "gpx" => Language::Xml,
            "yml" | "yaml" => Language::Yaml,
            "zig" | "zon" => Language::Zig,
            _ => return None,
        };
        Some(language)
    }

    /// The language a Markdown code fence's info string names (`rust`, `py`, `c++`,
    /// `shell`, …), case-insensitive, with the aliases GitHub accepts. Only the first word
    /// counts, so `rust,ignore` and `js title="x"` work. `None` when no bundled grammar fits.
    pub fn from_name(name: &str) -> Option<Language> {
        let word = name
            .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let language = match word.as_str() {
            "bash" | "sh" | "shell" | "zsh" | "ksh" | "console" | "shellsession" => Language::Bash,
            "c" | "h" => Language::C,
            "cpp" | "c++" | "cxx" | "cc" | "hpp" => Language::Cpp,
            "cmake" => Language::CMake,
            "css" => Language::Css,
            "diff" | "patch" | "udiff" => Language::Diff,
            "dockerfile" | "docker" | "containerfile" => Language::Dockerfile,
            "go" | "golang" => Language::Go,
            "graphql" | "gql" => Language::GraphQl,
            "html" | "htm" | "xhtml" => Language::Html,
            "ini" | "dosini" | "cfg" | "gitconfig" | "editorconfig" | "systemd" => Language::Ini,
            "java" => Language::Java,
            "javascript" | "js" | "jsx" | "mjs" | "cjs" | "node" => Language::JavaScript,
            "json" | "jsonc" | "geojson" => Language::Json,
            "lua" => Language::Lua,
            "make" | "makefile" | "mk" | "bsdmake" => Language::Make,
            "markdown" | "md" => Language::Markdown,
            "nix" => Language::Nix,
            "php" => Language::Php,
            "proto" | "protobuf" => Language::Protobuf,
            "python" | "py" | "python3" | "py3" => Language::Python,
            "ruby" | "rb" | "jruby" => Language::Ruby,
            "rust" | "rs" => Language::Rust,
            "scss" => Language::Scss,
            "svelte" => Language::Svelte,
            "toml" => Language::Toml,
            "typescript" | "ts" | "tsx" | "mts" | "cts" => Language::TypeScript,
            "xml" | "svg" | "xsd" | "xsl" | "rss" | "atom" | "wsdl" | "plist" => Language::Xml,
            "yaml" | "yml" => Language::Yaml,
            "zig" => Language::Zig,
            _ => return None,
        };
        Some(language)
    }

    /// The language a script's first line names with `#!`: `#!/bin/sh`,
    /// `#!/usr/bin/env python3`, `#!/usr/bin/env -S node --flag`. The interpreter's version
    /// suffix is ignored (`python3.12`, `lua5.4`). `None` when the line is not a `#!` line or
    /// names no bundled language.
    pub fn from_shebang(first_line: &[u8]) -> Option<Language> {
        let line = first_line.strip_prefix(b"#!")?;
        let line = line.split(|&byte| byte == b'\n').next().unwrap_or_default();
        let line = std::str::from_utf8(line).ok()?;
        let mut words = line.split_ascii_whitespace();
        let mut program = base_name(words.next()?);
        if program == "env" {
            // Skip `env`'s own options (`-S`, `-i`) and variable assignments.
            program = base_name(words.find(|word| !word.starts_with('-') && !word.contains('='))?);
        }
        let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        let language = match program {
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "ash" => Language::Bash,
            "python" | "pypy" => Language::Python,
            "node" | "nodejs" | "bun" => Language::JavaScript,
            "ts-node" | "tsx" => Language::TypeScript,
            "ruby" | "jruby" => Language::Ruby,
            "php" => Language::Php,
            "lua" | "luajit" => Language::Lua,
            "make" | "gmake" => Language::Make,
            _ => return None,
        };
        Some(language)
    }

    /// The language of a file from its path or, when the path tells nothing (`bin/deploy`),
    /// the `#!` line at the start of `contents`. The path wins when both say something.
    ///
    /// ```
    /// use std::path::Path;
    /// use lycoris_syntax::Language;
    ///
    /// let script = b"#!/usr/bin/env bash\nset -eu\n";
    /// assert_eq!(Language::detect(Path::new("bin/deploy"), script), Some(Language::Bash));
    /// assert_eq!(Language::detect(Path::new("tool.py"), script), Some(Language::Python));
    /// ```
    pub fn detect(path: &Path, contents: &[u8]) -> Option<Language> {
        Self::for_path(path).or_else(|| Self::from_shebang(contents))
    }
}

/// The last `/`-separated part of an interpreter path.
fn base_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}
