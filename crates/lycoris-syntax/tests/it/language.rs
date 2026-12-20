//! Choosing a language from a path, a `#!` line or a code-fence name.

use std::path::Path;

use lycoris_syntax::Language;

#[test]
fn paths_pick_languages_by_extension_and_name() {
    let cases = [
        ("crates/sync/src/fetch.rs", Some(Language::Rust)),
        ("Cargo.toml", Some(Language::Toml)),
        ("Cargo.lock", Some(Language::Toml)),
        ("package.json", Some(Language::Json)),
        ("tsconfig.jsonc", Some(Language::Json)),
        ("README.MD", Some(Language::Markdown)),
        ("docs/guide.markdown", Some(Language::Markdown)),
        ("tools/subset.py", Some(Language::Python)),
        ("web/app.mjs", Some(Language::JavaScript)),
        ("web/view.jsx", Some(Language::JavaScript)),
        ("web/model.ts", Some(Language::TypeScript)),
        ("web/row.tsx", Some(Language::TypeScript)),
        ("cmd/main.go", Some(Language::Go)),
        ("scripts/build.sh", Some(Language::Bash)),
        ("PKGBUILD", Some(Language::Bash)),
        ("home/.bashrc", Some(Language::Bash)),
        (".github/workflows/ci.yml", Some(Language::Yaml)),
        ("web/types.d.ts", Some(Language::TypeScript)),
        ("web/Row.TSX", Some(Language::TypeScript)),
        ("web/row.test.tsx", Some(Language::TypeScript)),
        ("web/legacy.cts", Some(Language::TypeScript)),
        ("src/main.rs/", Some(Language::Rust)),
        ("src.rs/notes", None),
        (".rs", None),
        ("archive.tsx.orig", None),
        ("assets/icon.png", None),
        ("LICENSE", None),
        ("", None),
        // C and C++: an ambiguous `.h` is C.
        ("src/main.c", Some(Language::C)),
        ("include/util.h", Some(Language::C)),
        ("src/app.cc", Some(Language::Cpp)),
        ("src/app.cpp", Some(Language::Cpp)),
        ("src/App.CXX", Some(Language::Cpp)),
        ("include/app.hpp", Some(Language::Cpp)),
        ("include/app.hh", Some(Language::Cpp)),
        ("sketch/blink.ino", Some(Language::Cpp)),
        ("src/Main.java", Some(Language::Java)),
        ("app/models/user.rb", Some(Language::Ruby)),
        ("tasks/deploy.rake", Some(Language::Ruby)),
        ("lycoris.gemspec", Some(Language::Ruby)),
        ("Gemfile", Some(Language::Ruby)),
        ("Rakefile", Some(Language::Ruby)),
        ("Gemfile.lock", None),
        ("public/index.php", Some(Language::Php)),
        ("site/index.html", Some(Language::Html)),
        ("site/old.HTM", Some(Language::Html)),
        ("site/style.css", Some(Language::Css)),
        ("site/theme.scss", Some(Language::Scss)),
        ("nvim/init.lua", Some(Language::Lua)),
        ("src/main.zig", Some(Language::Zig)),
        ("build.zig.zon", Some(Language::Zig)),
        ("flake.nix", Some(Language::Nix)),
        ("web/App.svelte", Some(Language::Svelte)),
        ("api/user.proto", Some(Language::Protobuf)),
        (
            "crates/lycoris-github/src/graphql/repo.graphql",
            Some(Language::GraphQl),
        ),
        ("schema.gql", Some(Language::GraphQl)),
        ("fix.patch", Some(Language::Diff)),
        ("changes.diff", Some(Language::Diff)),
        ("pom.xml", Some(Language::Xml)),
        ("assets/icon.svg", Some(Language::Xml)),
        ("App.csproj", Some(Language::Xml)),
        // Build files known by name.
        ("Dockerfile", Some(Language::Dockerfile)),
        ("docker/Dockerfile.dev", Some(Language::Dockerfile)),
        ("Containerfile", Some(Language::Dockerfile)),
        ("prod.dockerfile", Some(Language::Dockerfile)),
        ("Dockerfiles", None),
        ("Makefile", Some(Language::Make)),
        ("makefile", Some(Language::Make)),
        ("GNUmakefile", Some(Language::Make)),
        ("rules.mk", Some(Language::Make)),
        ("CMakeLists.txt", Some(Language::CMake)),
        ("cmake/FindFoo.cmake", Some(Language::CMake)),
        ("notes.txt", None),
        // INI-style configuration.
        ("setup.cfg", Some(Language::Ini)),
        ("tox.ini", Some(Language::Ini)),
        (".gitconfig", Some(Language::Ini)),
        (".editorconfig", Some(Language::Ini)),
        ("repo/.git/config", Some(Language::Ini)),
        ("assets/linux/lycoris.desktop", Some(Language::Ini)),
        ("systemd/sync.service", Some(Language::Ini)),
        ("config", None),
        // Shell start-up files.
        (".zshrc", Some(Language::Bash)),
    ];
    for (path, want) in cases {
        assert_eq!(Language::for_path(Path::new(path)), want, "{path}");
    }
}

/// A file name that is not UTF-8 (possible on Linux) has no language rather than a wrong one.
#[test]
fn non_utf8_names_have_no_language() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
    let name = OsStr::from_bytes(b"caf\xe9.rs");
    assert_eq!(Language::for_path(Path::new(name)), None);
}

#[test]
fn fence_names_use_their_first_word() {
    let cases = [
        ("rust", Some(Language::Rust)),
        ("rust,ignore", Some(Language::Rust)),
        ("RS", Some(Language::Rust)),
        ("js title=\"x\"", Some(Language::JavaScript)),
        ("shell", Some(Language::Bash)),
        ("console", Some(Language::Bash)),
        ("py", Some(Language::Python)),
        ("yml", Some(Language::Yaml)),
        ("golang", Some(Language::Go)),
        ("tsx", Some(Language::TypeScript)),
        ("", None),
        // GitHub's aliases, case-insensitive.
        ("c", Some(Language::C)),
        ("C", Some(Language::C)),
        ("h", Some(Language::C)),
        ("cpp", Some(Language::Cpp)),
        ("c++", Some(Language::Cpp)),
        ("CPP", Some(Language::Cpp)),
        ("js", Some(Language::JavaScript)),
        ("ts", Some(Language::TypeScript)),
        ("rb", Some(Language::Ruby)),
        ("ruby", Some(Language::Ruby)),
        ("sh", Some(Language::Bash)),
        ("zsh", Some(Language::Bash)),
        ("dockerfile", Some(Language::Dockerfile)),
        ("Dockerfile", Some(Language::Dockerfile)),
        ("makefile", Some(Language::Make)),
        ("java", Some(Language::Java)),
        ("php", Some(Language::Php)),
        ("html", Some(Language::Html)),
        ("css", Some(Language::Css)),
        ("scss", Some(Language::Scss)),
        ("lua", Some(Language::Lua)),
        ("zig", Some(Language::Zig)),
        ("nix", Some(Language::Nix)),
        ("cmake", Some(Language::CMake)),
        ("xml", Some(Language::Xml)),
        ("svelte", Some(Language::Svelte)),
        ("diff", Some(Language::Diff)),
        ("patch", Some(Language::Diff)),
        ("ini", Some(Language::Ini)),
        ("proto", Some(Language::Protobuf)),
        ("graphql", Some(Language::GraphQl)),
        ("gql", Some(Language::GraphQl)),
        ("python3", Some(Language::Python)),
        // Languages without a bundled grammar.
        ("cs", None),
        ("csharp", None),
        ("kotlin", None),
        ("swift", None),
        ("sql", None),
        ("text", None),
    ];
    for (name, want) in cases {
        assert_eq!(Language::from_name(name), want, "{name:?}");
    }
}

#[test]
fn names_are_distinct() {
    let mut names: Vec<_> = Language::ALL
        .iter()
        .map(|language| language.name())
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), Language::ALL.len());
}

#[test]
fn shebangs_name_the_interpreter() {
    let cases: [(&[u8], Option<Language>); 16] = [
        (b"#!/bin/sh", Some(Language::Bash)),
        (b"#!/bin/bash -eu\nset -x\n", Some(Language::Bash)),
        (b"#!/usr/bin/env zsh", Some(Language::Bash)),
        (b"#!/usr/bin/env python3", Some(Language::Python)),
        (b"#!/usr/bin/python3.12", Some(Language::Python)),
        (
            b"#!/usr/bin/env -S node --no-warnings",
            Some(Language::JavaScript),
        ),
        (b"#!/usr/bin/env -i PATH=/bin ruby", Some(Language::Ruby)),
        (b"#!/usr/bin/env php", Some(Language::Php)),
        (b"#!/usr/bin/env lua5.4", Some(Language::Lua)),
        (b"#!/usr/bin/make -f", Some(Language::Make)),
        (b"#! /bin/sh", Some(Language::Bash)),
        (b"#!/usr/bin/env perl", None),
        (b"#!/usr/bin/env", None),
        (b"# not a shebang", None),
        (b"", None),
        (b"#!/bin/\xff", None),
    ];
    for (line, want) in cases {
        assert_eq!(
            Language::from_shebang(line),
            want,
            "{:?}",
            String::from_utf8_lossy(line)
        );
    }
}

/// The path decides when it says something; the `#!` line only for files without a telling
/// name.
#[test]
fn detect_prefers_the_path_and_falls_back_to_the_shebang() {
    let script = b"#!/usr/bin/env ruby\nputs 1\n";
    assert_eq!(
        Language::detect(Path::new("bin/release"), script),
        Some(Language::Ruby)
    );
    assert_eq!(
        Language::detect(Path::new("bin/release.py"), script),
        Some(Language::Python)
    );
    assert_eq!(
        Language::detect(Path::new("bin/release"), b"puts 1\n"),
        None
    );
    assert_eq!(Language::detect(Path::new("bin/release"), b""), None);
}
