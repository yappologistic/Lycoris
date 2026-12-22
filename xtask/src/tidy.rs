//! `cargo xtask tidy`: repository rules the compiler and Clippy cannot check.
//!
//! 1. Every member inherits the workspace lints (`[lints] workspace = true` and nothing else);
//!    Cargo's own check for this is not stable.
//! 2. Every dependency is taken from `[workspace.dependencies]` (`foo.workspace = true`).
//! 3. Internal dependencies follow the crate graph in `ALLOWED` below;
//!    `lycoris-testkit` is only ever a dev-dependency.
//! 4. Literal colours (`rgb(0x…)`, `rgba(0x…)`, `hsla(…)`) appear only in `lycoris-theme`.
//! 5. Literal sizes (`px(` followed by a number) appear only in `lycoris-theme`, outside
//!    tests: integration tests under `tests/` and `#[cfg(test)]` items (from the attribute
//!    line to the line closing the item's braces) are exempt; code after a test module is
//!    checked like any other. GPUI's numbered spacing helpers (`p_2`, `gap_1p5`) are allowed
//!    because they match the design's spacing scale.
//! 6. No committed file names a product from an optional deny list: a local, uncommitted
//!    text file, one name per line, named by the `LYCORIS_TIDY_DENYLIST` environment
//!    variable (a relative path is taken from the workspace root). Unset, the rule is
//!    skipped; set to a file that cannot be read, tidy fails rather than pass unchecked.
//! 7. `Cargo.lock` holds one D-Bus stack: a single `zbus` version. A plain `cargo update`
//!    lifts notify-rust off its pin and brings in a second one (see the root `Cargo.toml`).
//! 8. Times follow the dates setting: the raw age words (`short_age(`, the conversation's
//!    `format::age(`) are called only where they are defined, `lycoris-app/src/clock.rs` and
//!    `lycoris-app/src/conversation/format.rs`. Every other file draws a `clock::Age` (or
//!    passes its own words through `clock::column_time`), which writes relative, absolute
//!    or both as the user chose.
//! 9. The packages under `packaging/` are at the workspace's version (`packaging.rs`).
//!
//! Each rule is a pure function over file contents, so the tests can feed it violations.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use toml::{Table, Value};

/// Internal crates each member may depend on (normal and build dependencies). Dev-dependencies
/// may also name `lycoris-testkit`. Keep in sync with the crate graph in the architecture spec.
const ALLOWED: &[(&str, &[&str])] = &[
    ("lycoris-diff", &[]),
    ("lycoris-git", &["lycoris-diff"]),
    ("lycoris-github", &[]),
    ("lycoris-store", &[]),
    ("lycoris-markdown", &[]),
    ("lycoris-syntax", &[]),
    ("lycoris-assets", &[]),
    ("lycoris-theme", &["lycoris-assets"]),
    (
        "lycoris-ui",
        &[
            "lycoris-theme",
            "lycoris-assets",
            "lycoris-diff",
            "lycoris-syntax",
        ],
    ),
    (
        "lycoris-state",
        &[
            "lycoris-diff",
            "lycoris-git",
            "lycoris-github",
            "lycoris-store",
            "lycoris-markdown",
            "lycoris-syntax",
        ],
    ),
    (
        "lycoris-app",
        &[
            "lycoris-state",
            "lycoris-ui",
            "lycoris-theme",
            "lycoris-assets",
            "lycoris-diff",
            "lycoris-git",
            "lycoris-github",
            "lycoris-store",
            "lycoris-markdown",
            "lycoris-syntax",
        ],
    ),
    ("lycoris-testkit", &[]),
    ("xtask", &[]),
];

const TESTKIT: &str = "lycoris-testkit";
const DEPENDENCY_TABLES: &[&str] = &["dependencies", "dev-dependencies", "build-dependencies"];

/// Runs every check over the tree at `root` and returns the problems found, one line each.
/// `denylist` is the value of [`DENYLIST_VAR`], read by `main` (rule 6).
pub(crate) fn check(
    root: &Path,
    denylist: Option<std::ffi::OsString>,
) -> anyhow::Result<Vec<String>> {
    let mut problems = Vec::new();
    for manifest in member_manifests(root)? {
        let text = std::fs::read_to_string(&manifest)
            .with_context(|| format!("reading {}", manifest.display()))?;
        check_manifest(&relative(root, &manifest), &text, &mut problems)?;
    }
    let theme = root.join("crates/lycoris-theme");
    for file in rust_files(&root.join("crates"))? {
        if file.starts_with(&theme) {
            continue;
        }
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let shown = relative(root, &file);
        let is_integration_test = shown.split('/').any(|part| part == "tests");
        check_source(&shown, &text, is_integration_test, &mut problems);
        check_raw_ages(&shown, &text, &mut problems);
    }
    check_denylist(root, denylist, &mut problems)?;
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).context("reading Cargo.lock")?;
    check_lockfile(&lock, &mut problems)?;
    crate::packaging::check(root, &mut problems)?;
    Ok(problems)
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn member_manifests(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut manifests = vec![root.join("xtask/Cargo.toml")];
    let crates = root.join("crates");
    for entry in
        std::fs::read_dir(&crates).with_context(|| format!("reading {}", crates.display()))?
    {
        let manifest = entry?.path().join("Cargo.toml");
        if manifest.exists() {
            manifests.push(manifest);
        }
    }
    manifests.sort();
    Ok(manifests)
}

/// Rules 1–3 for one member manifest, shown in messages as `shown`.
fn check_manifest(shown: &str, text: &str, problems: &mut Vec<String>) -> anyhow::Result<()> {
    let table: Table = text.parse().with_context(|| format!("parsing {shown}"))?;
    let name = table
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("?");

    let lints_ok = table
        .get("lints")
        .and_then(Value::as_table)
        .is_some_and(|lints| {
            lints.len() == 1 && lints.get("workspace").and_then(Value::as_bool) == Some(true)
        });
    if !lints_ok {
        problems.push(format!("{shown}: needs exactly `[lints] workspace = true`"));
    }

    let Some(allowed) = ALLOWED
        .iter()
        .find(|(member, _)| *member == name)
        .map(|(_, deps)| *deps)
    else {
        problems.push(format!(
            "{shown}: `{name}` is missing from the layering table in xtask/src/tidy.rs"
        ));
        return Ok(());
    };

    for (section, deps) in dependency_sections(&table) {
        for (dep, spec) in deps {
            let inherits = spec.as_table().is_some_and(|spec| {
                spec.get("workspace").and_then(Value::as_bool) == Some(true)
                    && spec
                        .keys()
                        .all(|key| matches!(key.as_str(), "workspace" | "features" | "optional"))
            });
            if !inherits {
                problems.push(format!(
                    "{shown}: [{section}] `{dep}` must be `{dep}.workspace = true` (features may be added)"
                ));
            }
            let is_dev = section.ends_with("dev-dependencies");
            if dep == TESTKIT && !is_dev {
                problems.push(format!("{shown}: `{TESTKIT}` may only be a dev-dependency"));
            } else if dep.starts_with("lycoris-")
                && !allowed.contains(&dep.as_str())
                && !(is_dev && dep == TESTKIT)
            {
                problems.push(format!(
                    "{shown}: `{name}` may not depend on `{dep}` (crate graph)"
                ));
            }
        }
    }
    Ok(())
}

/// Every dependency table in a manifest, including `[target.'cfg(..)'.*]` ones.
fn dependency_sections(table: &Table) -> Vec<(String, &Table)> {
    let mut sections = Vec::new();
    for key in DEPENDENCY_TABLES {
        if let Some(deps) = table.get(*key).and_then(Value::as_table) {
            sections.push(((*key).to_owned(), deps));
        }
    }
    if let Some(targets) = table.get("target").and_then(Value::as_table) {
        for (target, specs) in targets {
            for key in DEPENDENCY_TABLES {
                if let Some(deps) = specs.get(*key).and_then(Value::as_table) {
                    sections.push((format!("target.{target}.{key}"), deps));
                }
            }
        }
    }
    sections
}

/// Rules 4 and 5 for one Rust file outside `lycoris-theme`. Colours are checked everywhere;
/// sizes only in non-test code.
fn check_source(shown: &str, text: &str, is_integration_test: bool, problems: &mut Vec<String>) {
    const COLOURS: &[&str] = &["rgb(0x", "rgba(0x", "hsla("];
    for ((index, line), in_test_item) in text.lines().enumerate().zip(cfg_test_lines(text)) {
        let in_tests = is_integration_test || in_test_item;
        if COLOURS.iter().any(|pattern| line.contains(pattern)) {
            problems.push(format!(
                "{shown}:{}: literal colour outside lycoris-theme",
                index + 1
            ));
        }
        if !in_tests && has_literal_px(line) {
            problems.push(format!(
                "{shown}:{}: literal size outside lycoris-theme (add a token to `metrics`)",
                index + 1
            ));
        }
    }
}

/// The files that define the raw age words and so may call them (rule 8).
const AGE_WORD_FILES: &[&str] = &[
    "crates/lycoris-app/src/clock.rs",
    "crates/lycoris-app/src/conversation/format.rs",
];

/// Rule 8 for one Rust file: a call of `short_age(` or `format::age(` outside
/// [`AGE_WORD_FILES`] writes a time that ignores the dates setting. Comment lines may name
/// the functions.
fn check_raw_ages(shown: &str, text: &str, problems: &mut Vec<String>) {
    const CALLS: &[&str] = &["short_age(", "format::age("];
    if AGE_WORD_FILES.contains(&shown) {
        return;
    }
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        if let Some(call) = CALLS.iter().find(|call| line.contains(**call)) {
            problems.push(format!(
                "{shown}:{}: `{call}..)` ignores the dates setting (draw a `clock::Age`)",
                index + 1
            ));
        }
    }
}

/// For each line of `text`, whether it belongs to a `#[cfg(test)]` item: from the attribute's
/// own line to the line whose `}` closes the item, or whose `;` ends a braceless item such as
/// `mod tests;`. Braces inside comments, strings and character literals do not count.
fn cfg_test_lines(text: &str) -> Vec<bool> {
    let mut lexer = Lexer::default();
    let mut item: Option<TestItem> = None;
    text.lines()
        .map(|line| {
            if item.is_none() && lexer.in_code() && line.trim() == "#[cfg(test)]" {
                item = Some(TestItem::default());
            }
            let in_item = item.is_some();
            lexer.scan(line, |c| {
                if item.as_mut().is_some_and(|open| open.ends_at(c)) {
                    item = None;
                }
            });
            in_item
        })
        .collect()
}

/// The nesting of one `#[cfg(test)]` item while its code characters are fed in.
#[derive(Default)]
struct TestItem {
    /// Open `{`, `[` and `(` (the attribute's own brackets included).
    depth: usize,
    /// Whether the item has opened a brace body.
    has_body: bool,
}

impl TestItem {
    /// Takes the next code character; `true` when it ends the item.
    fn ends_at(&mut self, c: char) -> bool {
        match c {
            '{' | '[' | '(' => {
                self.depth += 1;
                self.has_body |= c == '{';
                false
            }
            '}' | ']' | ')' => {
                self.depth = self.depth.saturating_sub(1);
                c == '}' && self.depth == 0
            }
            ';' => self.depth == 0 && !self.has_body,
            _ => false,
        }
    }
}

/// Where a Rust lexer stands between lines: just enough to tell code from comments, strings
/// and character literals.
#[derive(Clone, Copy, Default)]
enum Lexer {
    #[default]
    Code,
    /// Inside `/* */`, nested this deep.
    BlockComment(usize),
    /// Inside a `"…"` or `b"…"` string.
    Str,
    /// Inside a raw string closed by `"` and this many `#`.
    RawStr(usize),
}

impl Lexer {
    fn in_code(self) -> bool {
        matches!(self, Self::Code)
    }

    /// Scans one line, calling `code` with each character that is code (outside comments,
    /// strings and character literals).
    fn scan(&mut self, line: &str, mut code: impl FnMut(char)) {
        let chars: Vec<char> = line.chars().collect();
        let at = |i: usize| chars.get(i).copied();
        let is_ident = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let mut i = 0;
        while let Some(c) = at(i) {
            let before = |n: usize| i.checked_sub(n).and_then(at);
            match *self {
                Self::Code => match c {
                    '/' if at(i + 1) == Some('/') => return,
                    '/' if at(i + 1) == Some('*') => {
                        *self = Self::BlockComment(1);
                        i += 1;
                    }
                    '"' => *self = Self::Str,
                    '\'' if at(i + 1) == Some('\\') => {
                        // An escaped character literal: skip to its closing quote.
                        i = (i + 3..chars.len())
                            .find(|&end| at(end) == Some('\''))
                            .unwrap_or(chars.len());
                    }
                    // A plain character literal; otherwise a lifetime, which is code.
                    '\'' if at(i + 2) == Some('\'') => i += 2,
                    // `r"…"`, `r#"…"#` or `br"…"`, not the end of an identifier.
                    'r' if !is_ident(before(1))
                        || (before(1) == Some('b') && !is_ident(before(2))) =>
                    {
                        let hashes = chars.iter().skip(i + 1).take_while(|&&c| c == '#').count();
                        if at(i + 1 + hashes) == Some('"') {
                            *self = Self::RawStr(hashes);
                            i += 1 + hashes;
                        }
                    }
                    _ => code(c),
                },
                Self::BlockComment(depth) => {
                    if c == '/' && at(i + 1) == Some('*') {
                        *self = Self::BlockComment(depth + 1);
                        i += 1;
                    } else if c == '*' && at(i + 1) == Some('/') {
                        *self = if depth == 1 {
                            Self::Code
                        } else {
                            Self::BlockComment(depth - 1)
                        };
                        i += 1;
                    }
                }
                Self::Str => match c {
                    '\\' => i += 1,
                    '"' => *self = Self::Code,
                    _ => {}
                },
                Self::RawStr(hashes) => {
                    if c == '"' && (1..=hashes).all(|n| at(i + n) == Some('#')) {
                        *self = Self::Code;
                        i += hashes;
                    }
                }
            }
            i += 1;
        }
    }
}

/// Whether `line` calls `px(` with a numeric literal, as in `px(12.)` or `px(-1.0)`.
fn has_literal_px(line: &str) -> bool {
    line.match_indices("px(").any(|(start, _)| {
        let preceded_by_identifier = line
            .get(..start)
            .and_then(|before| before.chars().next_back())
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let argument = line.get(start + 3..).unwrap_or_default().trim_start();
        let argument = argument.strip_prefix('-').unwrap_or(argument);
        !preceded_by_identifier && argument.starts_with(|c: char| c.is_ascii_digit() || c == '.')
    })
}

fn rust_files(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// The environment variable that names the deny list of rule 6.
pub(crate) const DENYLIST_VAR: &str = "LYCORIS_TIDY_DENYLIST";

/// Rule 6 over every tracked or untracked-but-not-ignored file.
fn check_denylist(
    root: &Path,
    denylist: Option<std::ffi::OsString>,
    problems: &mut Vec<String>,
) -> anyhow::Result<()> {
    let Some(names) = read_denylist(root, denylist)? else {
        return Ok(());
    };
    let output = crate::command("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(root)
        .output()
        .context("running git ls-files")?;
    anyhow::ensure!(output.status.success(), "git ls-files failed");
    for path in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = String::from_utf8_lossy(path);
        let Ok(text) = std::fs::read_to_string(root.join(path.as_ref())) else {
            continue; // Binary files.
        };
        check_denied_names(&path, &text, &names, problems);
    }
    Ok(())
}

/// The names of the deny list that `var` (the value of [`DENYLIST_VAR`]) points at, a
/// relative path taken from `root`. `None` when the variable is unset or empty: the rule is
/// optional. A list that is named but cannot be read is an error, so a mistyped path never
/// turns the rule off unnoticed.
fn read_denylist(
    root: &Path,
    var: Option<std::ffi::OsString>,
) -> anyhow::Result<Option<Vec<String>>> {
    let Some(path) = var.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let path = root.join(path);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading the deny list {DENYLIST_VAR} names"))?;
    Ok(Some(parse_denylist(&text)))
}

/// The names in a deny list: one per line, lowercased; blank lines and `#` comments skipped.
fn parse_denylist(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_lowercase)
        .collect()
}

fn check_denied_names(shown: &str, text: &str, names: &[String], problems: &mut Vec<String>) {
    for (index, line) in text.lines().enumerate() {
        let lower = line.to_lowercase();
        if let Some(name) = names.iter().find(|name| lower.contains(name.as_str())) {
            problems.push(format!("{shown}:{}: names `{name}` (deny list)", index + 1));
        }
    }
}

/// Rule 7 over the text of `Cargo.lock`.
fn check_lockfile(text: &str, problems: &mut Vec<String>) -> anyhow::Result<()> {
    let lock: Table = text.parse().context("parsing Cargo.lock")?;
    let zbus: Vec<&str> = lock
        .get("package")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|package| package.get("name").and_then(Value::as_str) == Some("zbus"))
        .filter_map(|package| package.get("version").and_then(Value::as_str))
        .collect();
    if zbus.len() > 1 {
        problems.push(format!(
            "Cargo.lock: two D-Bus stacks (zbus {}); restore the notify-rust pin with \
             `cargo update -p notify-rust --precise 4.18.2` (see the root Cargo.toml)",
            zbus.join(" and ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_problems(name: &str, body: &str) -> Vec<String> {
        let text = format!("[package]\nname = \"{name}\"\n{body}");
        let mut problems = Vec::new();
        check_manifest("Cargo.toml", &text, &mut problems).unwrap();
        problems
    }

    fn source_problems(text: &str, is_integration_test: bool) -> Vec<String> {
        let mut problems = Vec::new();
        check_source("lib.rs", text, is_integration_test, &mut problems);
        problems
    }

    const LINTS: &str = "[lints]\nworkspace = true\n";

    fn lockfile_problems(zbus_versions: &[&str]) -> Vec<String> {
        let packages: Vec<String> = zbus_versions
            .iter()
            .map(|version| format!("[[package]]\nname = \"zbus\"\nversion = \"{version}\"\n"))
            .collect();
        let text = format!(
            "version = 4\n\n[[package]]\nname = \"notify-rust\"\nversion = \"4.18.2\"\n\n{}",
            packages.join("\n")
        );
        let mut problems = Vec::new();
        check_lockfile(&text, &mut problems).unwrap();
        problems
    }

    #[test]
    fn a_second_zbus_in_the_lock_file_is_reported_with_the_fix() {
        assert_eq!(lockfile_problems(&["5.19.0"]), Vec::<String>::new());
        assert_eq!(
            lockfile_problems(&["5.19.0", "6.0.1"]),
            [
                "Cargo.lock: two D-Bus stacks (zbus 5.19.0 and 6.0.1); restore the notify-rust \
                 pin with `cargo update -p notify-rust --precise 4.18.2` (see the root Cargo.toml)"
            ]
        );
    }

    #[test]
    fn allowed_manifest_passes() {
        let body = format!(
            "[dependencies]\nlycoris-diff.workspace = true\nbstr = {{ workspace = true, features = [\"serde\"] }}\n\
             [dev-dependencies]\nlycoris-testkit.workspace = true\n{LINTS}"
        );
        assert_eq!(
            manifest_problems("lycoris-git", &body),
            Vec::<String>::new()
        );
    }

    #[test]
    fn layering_violations_are_reported() {
        let upward = format!("[dependencies]\nlycoris-state.workspace = true\n{LINTS}");
        let problems = manifest_problems("lycoris-git", &upward);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("may not depend on `lycoris-state`")),
            "{problems:?}"
        );

        let target_specific =
            format!("[target.'cfg(unix)'.dependencies]\nlycoris-ui.workspace = true\n{LINTS}");
        assert_eq!(manifest_problems("lycoris-diff", &target_specific).len(), 1);

        let testkit = format!("[dependencies]\nlycoris-testkit.workspace = true\n{LINTS}");
        let problems = manifest_problems("lycoris-store", &testkit);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("only be a dev-dependency")),
            "{problems:?}"
        );
    }

    #[test]
    fn dependencies_must_come_from_the_workspace() {
        for spec in [
            "serde = \"1\"",
            "serde = { version = \"1\" }",
            "serde = { workspace = true, default-features = false }",
        ] {
            let body = format!("[dependencies]\n{spec}\n{LINTS}");
            assert_eq!(manifest_problems("lycoris-store", &body).len(), 1, "{spec}");
        }
    }

    #[test]
    fn lints_must_be_inherited_exactly() {
        assert_eq!(manifest_problems("lycoris-store", "").len(), 1);
        let extra = format!("{LINTS}rust = {{ missing_docs = \"allow\" }}\n");
        assert_eq!(manifest_problems("lycoris-store", &extra).len(), 1);
    }

    #[test]
    fn unknown_members_are_reported() {
        let problems = manifest_problems("lycoris-http", LINTS);
        assert!(problems[0].contains("missing from the layering table"));
    }

    #[test]
    fn literal_colours_are_reported_everywhere() {
        assert_eq!(source_problems("let c = rgb(0x123456);", false).len(), 1);
        assert_eq!(
            source_problems("let c = gpui::hsla(0.1, 0.2, 0.3, 1.);", true).len(),
            1
        );
        assert_eq!(
            source_problems("let c = theme.colors.bg_panel;", false),
            Vec::<String>::new()
        );
    }

    #[test]
    fn literal_sizes_are_reported_outside_tests() {
        assert_eq!(source_problems("div().w(px(12.))", false).len(), 1);
        assert_eq!(source_problems("div().mt(px( -1.5))", false).len(), 1);
        assert_eq!(source_problems("div().w(px(.5))", false).len(), 1);
        // Tokens, variables and other functions ending in `px` are fine.
        let tokens = "div().w(metrics::ROW_HEIGHT).h(px(height))";
        assert_eq!(source_problems(tokens, false), Vec::<String>::new());
        assert_eq!(
            source_problems("let w = to_px(3.0);", false),
            Vec::<String>::new()
        );
        // Tests may use literal sizes.
        let integration_test = "assert_eq!(w, px(224.));";
        assert_eq!(
            source_problems(integration_test, true),
            Vec::<String>::new()
        );
        let unit_tests = "fn f() {}\n#[cfg(test)]\nmod tests { const W: Pixels = px(8.); }";
        assert_eq!(source_problems(unit_tests, false), Vec::<String>::new());
    }

    #[test]
    fn literal_sizes_after_a_test_item_are_reported() {
        let after_module = "#[cfg(test)]\nmod tests {\n    const W: Pixels = px(8.);\n}\n\
                            fn later() -> Pixels { px(3.) }";
        assert_eq!(
            source_problems(after_module, false),
            ["lib.rs:5: literal size outside lycoris-theme (add a token to `metrics`)"]
        );
        let after_helper = "#[cfg(test)]\n#[allow(dead_code)]\nfn helper() -> Pixels {\n    px(4.)\n}\nfn real() -> Pixels { px(4.) }";
        assert_eq!(source_problems(after_helper, false).len(), 1);
        let after_declaration = "#[cfg(test)]\nmod tests;\nfn real() -> Pixels { px(4.) }";
        assert_eq!(source_problems(after_declaration, false).len(), 1);
        let after_const =
            "#[cfg(test)]\nconst SIZES: [Pixels; 1] = [px(1.)];\nconst W: Pixels = px(2.);";
        assert_eq!(source_problems(after_const, false).len(), 1);
    }

    #[test]
    fn braces_in_comments_strings_and_characters_do_not_end_a_test_module() {
        let module = r##"#[cfg(test)]
mod tests {
    fn f<'a>(s: &'a str) { let _ = ("\"}", '}', '\'', ('\\','}'), r#""}"#, b"}"); } // }
    /* } /* } */ } */
    const S: &str = "multi-line }
}";
    const W: Pixels = px(8.);
}
const AFTER: Pixels = px(1.);"##;
        assert_eq!(
            source_problems(module, false),
            ["lib.rs:9: literal size outside lycoris-theme (add a token to `metrics`)"]
        );
    }

    #[test]
    fn raw_age_words_are_reported_outside_the_files_that_define_them() {
        let raw = |shown: &str, text: &str| {
            let mut problems = Vec::new();
            check_raw_ages(shown, text, &mut problems);
            problems
        };
        let screen = "crates/lycoris-app/src/screens/stashes.rs";
        assert_eq!(
            raw(screen, "fn f() {}\nlet age = short_age(now - time);"),
            [format!(
                "{screen}:2: `short_age(..)` ignores the dates setting (draw a `clock::Age`)"
            )]
        );
        assert_eq!(
            raw(screen, "let said = crate::conversation::format::age(at);").len(),
            1
        );
        assert_eq!(
            raw(
                screen,
                "/// Unlike `short_age(seconds)`, follows the setting.\nAge::short(id, at)"
            ),
            Vec::<String>::new(),
            "a comment may name it; `Age` is the way"
        );
        assert_eq!(
            raw(screen, "format::age_in(at, style); image(at); message(at)"),
            Vec::<String>::new(),
            "other names that end in age"
        );
        for file in AGE_WORD_FILES {
            assert_eq!(
                raw(file, "pub(crate) fn short_age(seconds: i64) -> String {}"),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn deny_list_matches_case_insensitively() {
        let names = parse_denylist("# comment\n\nSome Client\nother-app\n");
        assert_eq!(names, ["some client", "other-app"]);
        let mut problems = Vec::new();
        check_denied_names(
            "README.md",
            "fine\nUnlike SOME CLIENT, we",
            &names,
            &mut problems,
        );
        assert_eq!(problems, ["README.md:2: names `some client` (deny list)"]);
    }

    /// The deny list is optional: unset or empty, the rule is skipped; named, it is read
    /// relative to the workspace root (or from an absolute path); named but missing, tidy
    /// fails instead of passing without the rule.
    #[test]
    fn the_deny_list_is_optional_but_never_silently_lost() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("names.txt"), "# local\nSome Client\n").unwrap();

        assert_eq!(read_denylist(root.path(), None).unwrap(), None);
        assert_eq!(read_denylist(root.path(), Some("".into())).unwrap(), None);
        assert_eq!(
            read_denylist(root.path(), Some("names.txt".into())).unwrap(),
            Some(vec!["some client".to_owned()])
        );
        assert_eq!(
            read_denylist(root.path(), Some(root.path().join("names.txt").into())).unwrap(),
            Some(vec!["some client".to_owned()])
        );
        let missing = read_denylist(root.path(), Some("missing.txt".into())).unwrap_err();
        assert!(
            format!("{missing:#}").contains(DENYLIST_VAR),
            "the error names the variable: {missing:#}"
        );
    }
}
