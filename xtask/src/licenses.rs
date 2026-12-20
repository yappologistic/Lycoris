//! `cargo xtask licenses [--check]`: writes `THIRD-PARTY-NOTICES` from `cargo metadata`.
//!
//! The notices cover every crate compiled into the shipped binary: the normal dependencies
//! of `lycoris-app` for `x86_64` Linux, as `cargo tree -p lycoris-app -e normal` lists them.
//! `cargo tree` resolves features the way the release build does; `cargo metadata`'s own
//! graph unifies the features of the whole workspace, dev-dependencies included, and would
//! list test-only crates. Build scripts' dependencies and dev-dependencies never reach the
//! binary and are left out; our own workspace crates are covered by the project license
//! (`GPL-3.0-or-later`, the `LICENSE` file) and are never checked against the policy below.
//! `cargo metadata` supplies each crate's license expression and source directory.
//!
//! For each crate the file records its license expression, the license Lycoris uses it under
//! (one alternative of an `OR`, every part of an `AND`), and the license texts the crate
//! ships. Identical texts (after collapsing whitespace) are printed once and referenced by
//! number, which keeps hundreds of copies of the Apache license out of the file.
//!
//! A crate that embeds font files (an `include_bytes!` of a `.ttf`, `.otf`, `.ttc`, `.woff`
//! or `.woff2` in its sources) ships them under the fonts' own license, which its `license`
//! field does not cover: `ratex-katex-fonts` is MIT, its `KaTeX` fonts `OFL-1.1`. Such a crate
//! must be listed in [`EMBEDDED_FONTS`] with the fonts' license and the files holding its
//! text, and its entry gains an "Embedded fonts" part with those texts. Lycoris's own fonts
//! (Inter, JetBrains Mono, embedded by a workspace crate) are not third-party crates: their
//! license files are installed next to this file instead.
//!
//! Images taken from another project and embedded by a workspace crate (the reaction emoji,
//! from Noto Emoji) are no crates either, so cargo knows nothing of them: they are listed in
//! [`BUNDLED_IMAGES`] with their license, which must be one of [`ALLOWED`], and the file
//! holding its text, and the notices gain a "Bundled images" part.
//!
//! Policy: an expression is accepted only if the allowed licenses
//! satisfy it ([`ALLOWED`]), or the crate is listed in [`EXCEPTIONS`]; embedded fonts only
//! under [`ALLOWED_FONT_LICENSES`]. The command fails without writing anything when a crate
//! breaks the policy, embeds fonts it does not list, or ships no usable license text.
//! `--check` runs every one of those checks, then compares the generated text with the
//! committed file instead of writing it.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use std::fmt::Write as _;

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;

/// The notices file, relative to the workspace root.
pub(crate) const NOTICES: &str = "THIRD-PARTY-NOTICES";

/// The package whose dependency graph is shipped.
const BINARY_PACKAGE: &str = "lycoris-app";

/// The platform the binary is built for; dependencies of other platforms are left out.
const TARGET: &str = "x86_64-unknown-linux-gnu";

/// Licenses allowed for dependencies, in order of preference: when an
/// `OR` offers a choice, the alternative whose licenses come first here is used.
///
/// Every license here must be compatible with the project's own `GPL-3.0-or-later`, since
/// the dependencies are linked into one binary distributed under it. A license that is not
/// (GPL-2.0-only, a non-commercial or source-available license) never belongs on this list.
const ALLOWED: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "ISC",
    "BSD-3-Clause",
    "BSD-2-Clause",
    "Zlib",
    "BSL-1.0",
    "Unicode-3.0",
    "CC0-1.0",
];

/// `WITH` exceptions that only add permissions to the license they modify.
const ALLOWED_EXCEPTIONS: &[&str] = &["LLVM-exception"];

/// Crates accepted although their license is outside [`ALLOWED`]: `(crate, exact license
/// expression, why)`. An entry applies only while the crate's expression is unchanged.
const EXCEPTIONS: &[(&str, &str, &str)] = &[
    (
        "option-ext",
        "MPL-2.0",
        "unmodified dependency of GPUI's font loading; MPL-2.0 is file-level copyleft and its \
         source is published on crates.io",
    ),
    (
        "finl_unicode",
        "(MIT OR Apache-2.0) AND Unicode-DFS-2016",
        "dependency of comrak; Unicode-DFS-2016 is the earlier version of the allowed \
         Unicode-3.0, with the same permissive terms",
    ),
    (
        "uluru",
        "MPL-2.0",
        "unmodified dependency of GPUI's text shaping; MPL-2.0 is file-level copyleft and its \
         source is published on crates.io",
    ),
];

/// Licenses allowed for fonts a crate embeds: the SIL Open Font License, which the app's own
/// Inter and JetBrains Mono use too.
const ALLOWED_FONT_LICENSES: &[&str] = &["OFL-1.1"];

/// Fonts a crate embeds under a license of their own.
struct EmbeddedFonts {
    /// The crate's name.
    krate: &'static str,
    /// What the fonts are, for the notices.
    fonts: &'static str,
    /// The fonts' license (SPDX).
    license: &'static str,
    /// The files holding the license text and any notice, relative to the crate's root.
    files: &'static [&'static str],
}

/// Every shipped crate that embeds fonts ([`embedded_font_files`] finds them). A crate that
/// embeds fonts and is missing here fails the run.
const EMBEDDED_FONTS: &[EmbeddedFonts] = &[EmbeddedFonts {
    krate: "ratex-katex-fonts",
    fonts: "the KaTeX fonts (fonts/KaTeX_*.ttf), used to draw math",
    license: "OFL-1.1",
    files: &["fonts/OFL.txt", "fonts/FONT_NOTICE.txt"],
}];

/// Images from another project that a workspace crate embeds.
struct BundledImages {
    /// The project and the version the images were taken from.
    project: &'static str,
    /// Which files they are, and what they are for.
    what: &'static str,
    /// Their license (SPDX), one of [`ALLOWED`].
    license: &'static str,
    repository: &'static str,
    /// The file holding the license text, relative to the workspace root.
    file: &'static str,
}

/// Every set of images in `assets/` that comes from another project.
const BUNDLED_IMAGES: &[BundledImages] = &[BundledImages {
    project: "Noto Emoji v2.042",
    what: "assets/emoji/*.png, the eight reaction emoji",
    license: "Apache-2.0",
    repository: "https://github.com/googlefonts/noto-emoji",
    file: "assets/emoji/LICENSE",
}];

/// Runs the command: `args` is empty (write the file) or `--check` (compare it).
pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => bail!("usage: cargo xtask licenses [--check]"),
    };
    let metadata = metadata(root)?;
    let crates = shipped_crates(&metadata, &shipped_names(&tree(root)?))?;
    let images = shipped_images(root, BUNDLED_IMAGES)?;
    let notices = render(&crates, &images, &standard_texts())?;
    let path = root.join(NOTICES);
    if check {
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        ensure!(
            committed == notices,
            "{NOTICES} is stale: run `cargo xtask licenses`"
        );
        println!(
            "licenses: {NOTICES} is up to date ({} crates)",
            crates.len()
        );
    } else {
        std::fs::write(&path, notices).with_context(|| format!("writing {}", path.display()))?;
        println!("licenses: wrote {NOTICES} ({} crates)", crates.len());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// cargo metadata

/// The parts of `cargo metadata --format-version 1` this command reads.
#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    license: Option<String>,
    license_file: Option<PathBuf>,
    repository: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    manifest_path: PathBuf,
}

fn metadata(root: &Path) -> anyhow::Result<Metadata> {
    let output = crate::command("cargo")
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(["--filter-platform", TARGET])
        .output()
        .context("running cargo metadata")?;
    ensure!(
        output.status.success(),
        "cargo metadata failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).context("parsing cargo metadata")
}

/// `cargo tree`'s list of the packages compiled into the binary, one `name vX.Y.Z …` per line.
fn tree(root: &Path) -> anyhow::Result<String> {
    let output = crate::command("cargo")
        .current_dir(root)
        .args([
            "tree",
            "--locked",
            "--package",
            BINARY_PACKAGE,
            "--edges",
            "normal",
        ])
        .args(["--target", TARGET, "--prefix", "none", "--format", "{p}"])
        .output()
        .context("running cargo tree")?;
    ensure!(
        output.status.success(),
        "cargo tree failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The `(name, version)` pairs in `cargo tree` output. Each line starts with the name and the
/// `v`-prefixed version; what follows (a path, `(proc-macro)`, `(*)` for a repeat) is ignored.
fn shipped_names(tree: &str) -> BTreeSet<(String, String)> {
    tree.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            let version = words.next()?.strip_prefix('v')?;
            Some((name.to_owned(), version.to_owned()))
        })
        .collect()
}

/// A crate compiled into the binary, with what the notices need to say about it.
#[derive(Debug)]
struct ShippedCrate {
    name: String,
    version: String,
    expression: String,
    /// The licenses Lycoris uses the crate under.
    used: Vec<String>,
    repository: Option<String>,
    authors: Vec<String>,
    /// The license files the crate ships, filtered to the licenses used.
    files: Vec<PathBuf>,
    /// The fonts it embeds under their own license, if any.
    fonts: Option<ShippedFonts>,
}

/// Fonts embedded by a shipped crate, with their license's files.
#[derive(Debug)]
struct ShippedFonts {
    what: &'static str,
    license: &'static str,
    files: Vec<PathBuf>,
}

/// Bundled images whose license the policy allows, with the file holding its text.
#[derive(Debug)]
struct ShippedImages {
    project: &'static str,
    what: &'static str,
    license: &'static str,
    repository: &'static str,
    file: PathBuf,
}

/// `bundled` as the notices list them. Fails for a license outside [`ALLOWED`] or a missing
/// license file.
fn shipped_images(root: &Path, bundled: &[BundledImages]) -> anyhow::Result<Vec<ShippedImages>> {
    bundled
        .iter()
        .map(|images| {
            ensure!(
                ALLOWED.contains(&images.license),
                "{}: `{}` is not an allowed license",
                images.project,
                images.license
            );
            let file = root.join(images.file);
            ensure!(
                file.is_file(),
                "{}: the license file {} is missing",
                images.project,
                images.file
            );
            Ok(ShippedImages {
                project: images.project,
                what: images.what,
                license: images.license,
                repository: images.repository,
                file,
            })
        })
        .collect()
}

/// The third-party packages among `shipped` (from [`shipped_names`]), sorted by name and
/// version. Fails listing every crate that breaks the license policy, or that `cargo tree`
/// names but `cargo metadata` does not know.
fn shipped_crates(
    metadata: &Metadata,
    shipped: &BTreeSet<(String, String)>,
) -> anyhow::Result<Vec<ShippedCrate>> {
    let workspace: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let packages: HashMap<(&str, &str), &Package> = metadata
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.version.as_str()), p))
        .collect();

    let mut crates = Vec::new();
    let mut problems = Vec::new();
    for (name, version) in shipped {
        let Some(package) = packages.get(&(name.as_str(), version.as_str())) else {
            problems.push(format!("{name} {version}: not in cargo metadata"));
            continue;
        };
        if workspace.contains(package.id.as_str()) {
            continue;
        }
        match shipped_crate(package) {
            Ok(shipped) => crates.push(shipped),
            Err(problem) => problems.push(format!("{name} {version}: {problem:#}")),
        }
    }
    if !problems.is_empty() {
        bail!("license policy violations:\n  {}", problems.join("\n  "));
    }
    Ok(crates)
}

fn shipped_crate(package: &Package) -> anyhow::Result<ShippedCrate> {
    let expression = package
        .license
        .clone()
        .context("no `license` expression in the manifest")?;
    let parsed = Expr::parse(&expression)?;
    let excepted = EXCEPTIONS
        .iter()
        .any(|(name, license, _)| *name == package.name && *license == expression);
    // An excepted crate is used under every license its expression names.
    let used = match parsed.choose() {
        Some(used) => used,
        None if excepted => parsed.ids(),
        None => bail!("`{expression}` is not satisfied by the allowed licenses"),
    };
    let dir = package
        .manifest_path
        .parent()
        .context("manifest path has no parent")?;
    let mut files = license_files(dir, &used)?;
    if let Some(file) = &package.license_file {
        let file = dir.join(file);
        if !files.contains(&file) {
            files.push(file);
        }
    }
    let fonts = shipped_fonts(&package.name, dir)?;
    Ok(ShippedCrate {
        name: package.name.clone(),
        version: package.version.clone(),
        expression,
        used,
        repository: package.repository.clone(),
        authors: package.authors.clone(),
        files,
        fonts,
    })
}

/// The fonts the crate in `dir` embeds and their license, from [`EMBEDDED_FONTS`]. Fails
/// when it embeds fonts that are not listed there, under a license outside
/// [`ALLOWED_FONT_LICENSES`], or with a listed license file missing.
fn shipped_fonts(name: &str, dir: &Path) -> anyhow::Result<Option<ShippedFonts>> {
    let embedded = embedded_font_files(dir)?;
    let listed = EMBEDDED_FONTS.iter().find(|fonts| fonts.krate == name);
    let Some(listed) = listed else {
        ensure!(
            embedded.is_empty(),
            "embeds fonts whose license is not recorded ({}): add the crate to EMBEDDED_FONTS",
            embedded.join(", ")
        );
        return Ok(None);
    };
    ensure!(
        !embedded.is_empty(),
        "listed in EMBEDDED_FONTS but embeds no font any more: remove the entry"
    );
    ensure!(
        ALLOWED_FONT_LICENSES.contains(&listed.license),
        "embeds fonts under {}, which is not an allowed font license",
        listed.license
    );
    let files = listed
        .files
        .iter()
        .map(|file| dir.join(file))
        .collect::<Vec<_>>();
    if let Some(missing) = files.iter().find(|file| !file.is_file()) {
        bail!("the font license file {} is missing", missing.display());
    }
    Ok(Some(ShippedFonts {
        what: listed.fonts,
        license: listed.license,
        files,
    }))
}

/// The font files the crate in `dir` embeds: the string literals naming a font
/// (`.ttf`, `.otf`, `.ttc`, `.woff`, `.woff2`) inside an `include_bytes!` in a Rust file under
/// `src/` or in `build.rs`, sorted. Tests, examples and benches never reach the binary and
/// are not read, nor are `#[cfg(test)]` items in `src/` (a crate's unit tests often load a
/// font from outside the published crate).
fn embedded_font_files(dir: &Path) -> anyhow::Result<Vec<String>> {
    const EXTENSIONS: &[&str] = &[".ttf", ".otf", ".ttc", ".woff", ".woff2"];
    let mut sources = Vec::new();
    let build = dir.join("build.rs");
    if build.is_file() {
        sources.push(build);
    }
    let mut pending = vec![dir.join("src")];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(path);
            }
        }
    }
    let mut fonts = BTreeSet::new();
    for source in sources {
        let text = std::fs::read_to_string(&source)
            .with_context(|| format!("reading {}", source.display()))?;
        let text = without_test_items(&text);
        for (start, _) in text.match_indices("include_bytes!(") {
            let call = macro_arguments(text.get(start..).unwrap_or_default());
            for literal in call.split('"').skip(1).step_by(2) {
                let lower = literal.to_ascii_lowercase();
                if EXTENSIONS
                    .iter()
                    .any(|extension| lower.ends_with(extension))
                {
                    fonts.insert(literal.to_owned());
                }
            }
        }
    }
    Ok(fonts.into_iter().collect())
}

/// `text` without the items marked `#[cfg(test)]`: from the attribute to the end of the
/// item, its first `;` or the brace that closes its first `{`. Braces in string and
/// character literals do not count.
fn without_test_items(text: &str) -> String {
    const MARK: &str = "#[cfg(test)]";
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(MARK) {
        kept.push_str(rest.get(..start).unwrap_or_default());
        let item = rest.get(start + MARK.len()..).unwrap_or_default();
        rest = item.get(item_len(item)..).unwrap_or_default();
    }
    kept.push_str(rest);
    kept
}

/// The length of the item at the start of `item`: through its first `;` outside braces, or
/// through the brace closing its first `{`.
fn item_len(item: &str) -> usize {
    let bytes = item.as_bytes();
    let mut depth = 0_usize;
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b'r' if bytes
                .get(index + 1)
                .is_some_and(|b| matches!(b, b'"' | b'#')) =>
            {
                // A raw string: `r"…"` or `r#"…"#`.
                let hashes = bytes
                    .get(index + 1..)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|&&b| b == b'#')
                    .count();
                if bytes.get(index + 1 + hashes) == Some(&b'"') {
                    let close = format!("\"{}", "#".repeat(hashes));
                    let body = index + 2 + hashes;
                    index = item
                        .get(body..)
                        .and_then(|after| after.find(&close))
                        .map_or(bytes.len(), |end| body + end + close.len());
                    continue;
                }
            }
            b'"' => {
                index += 1;
                while let Some(&b) = bytes.get(index) {
                    match b {
                        b'\\' => index += 1,
                        b'"' => break,
                        _ => {}
                    }
                    index += 1;
                }
            }
            b'\'' if bytes.get(index + 2) == Some(&b'\'') => index += 2,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1;
                }
            }
            b';' if depth == 0 => return index + 1,
            _ => {}
        }
        index += 1;
    }
    bytes.len()
}

/// `call` up to the parenthesis that closes its first one, so the arguments of
/// `include_bytes!(concat!(env!("OUT_DIR"), "/f.ttf"))` are all inside; parentheses in
/// string literals do not count.
fn macro_arguments(call: &str) -> &str {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (index, c) in call.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return call.get(..index).unwrap_or(call);
                }
            }
            _ => {}
        }
    }
    call
}

// ---------------------------------------------------------------------------------------------
// License expressions

/// A parsed SPDX license expression. Cargo's legacy `/` separator reads as `OR`.
#[derive(Debug, PartialEq, Eq)]
enum Expr {
    License {
        id: String,
        exception: Option<String>,
    },
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

impl Expr {
    /// Parses `text` with the usual precedence (`WITH` binds tighter than `AND`, `AND` than
    /// `OR`) and parentheses.
    fn parse(text: &str) -> anyhow::Result<Expr> {
        let spaced = text
            .replace('/', " OR ")
            .replace('(', " ( ")
            .replace(')', " ) ");
        let tokens: Vec<&str> = spaced.split_whitespace().collect();
        let mut parser = Parser {
            tokens: &tokens,
            position: 0,
        };
        let expr = parser.or()?;
        ensure!(
            parser.position == tokens.len(),
            "unexpected `{}` in `{text}`",
            tokens.get(parser.position).copied().unwrap_or_default()
        );
        Ok(expr)
    }

    /// The licenses to use the crate under, or `None` when the allowed licenses cannot
    /// satisfy the expression. For an `OR`, the satisfiable alternative with the most
    /// preferred licenses (earliest in [`ALLOWED`]) wins.
    fn choose(&self) -> Option<Vec<String>> {
        match self {
            Expr::License { id, exception } => {
                let allowed = ALLOWED.contains(&id.as_str())
                    && exception
                        .as_deref()
                        .is_none_or(|exception| ALLOWED_EXCEPTIONS.contains(&exception));
                allowed.then(|| vec![id.clone()])
            }
            Expr::And(parts) => {
                let mut used = BTreeSet::new();
                for part in parts {
                    used.extend(part.choose()?);
                }
                Some(used.into_iter().collect())
            }
            Expr::Or(alternatives) => alternatives
                .iter()
                .filter_map(Expr::choose)
                .min_by_key(|used| used.iter().map(|id| preference(id)).sum::<usize>()),
        }
    }
}

impl Expr {
    /// Every license the expression names, sorted and without repeats.
    fn ids(&self) -> Vec<String> {
        let mut ids = BTreeSet::new();
        let mut pending = vec![self];
        while let Some(expr) = pending.pop() {
            match expr {
                Expr::License { id, .. } => {
                    ids.insert(id.clone());
                }
                Expr::And(parts) | Expr::Or(parts) => pending.extend(parts),
            }
        }
        ids.into_iter().collect()
    }
}

/// The position of `id` in [`ALLOWED`]; lower is preferred.
fn preference(id: &str) -> usize {
    ALLOWED
        .iter()
        .position(|allowed| *allowed == id)
        .unwrap_or(ALLOWED.len())
}

struct Parser<'a> {
    tokens: &'a [&'a str],
    position: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.position).copied()
    }

    fn next(&mut self) -> anyhow::Result<&'a str> {
        let token = self.peek().context("license expression ends early")?;
        self.position += 1;
        Ok(token)
    }

    fn or(&mut self) -> anyhow::Result<Expr> {
        let mut alternatives = vec![self.and()?];
        while self.peek() == Some("OR") {
            self.position += 1;
            alternatives.push(self.and()?);
        }
        Ok(flatten(alternatives, Expr::Or))
    }

    fn and(&mut self) -> anyhow::Result<Expr> {
        let mut parts = vec![self.with()?];
        while self.peek() == Some("AND") {
            self.position += 1;
            parts.push(self.with()?);
        }
        Ok(flatten(parts, Expr::And))
    }

    fn with(&mut self) -> anyhow::Result<Expr> {
        let token = self.next()?;
        if token == "(" {
            let inner = self.or()?;
            ensure!(self.next()? == ")", "unbalanced parentheses");
            return Ok(inner);
        }
        ensure!(
            !matches!(token, ")" | "AND" | "OR" | "WITH"),
            "expected a license, found `{token}`"
        );
        let id = token.to_owned();
        let exception = if self.peek() == Some("WITH") {
            self.position += 1;
            Some(self.next()?.to_owned())
        } else {
            None
        };
        Ok(Expr::License { id, exception })
    }
}

fn flatten(mut items: Vec<Expr>, wrap: fn(Vec<Expr>) -> Expr) -> Expr {
    if items.len() == 1
        && let Some(item) = items.pop()
    {
        return item;
    }
    wrap(items)
}

// ---------------------------------------------------------------------------------------------
// License files

/// What a license file's name says about its license, matched against the upper-cased file
/// name: `LICENSE-MIT` is MIT, `UNLICENSE` is the Unlicense, a plain `LICENSE` says nothing.
const NAME_HINTS: &[(&str, &str)] = &[
    ("UNLICENSE", "Unlicense"),
    ("APACHE", "Apache-2.0"),
    ("MIT", "MIT"),
    ("ZLIB", "Zlib"),
    ("BSD", "BSD"),
    ("ISC", "ISC"),
    ("BOOST", "BSL-1.0"),
    ("BSL", "BSL-1.0"),
    ("UNICODE", "Unicode-3.0"),
    ("CC0", "CC0-1.0"),
    ("MPL", "MPL-2.0"),
];

/// The license and notice files at the top of a crate (and in a REUSE-style `LICENSES/`
/// directory), sorted by name. Files whose name says they hold a license the crate is not
/// used under (the Apache text of an `MIT OR Apache-2.0` crate used as MIT) are left out;
/// files whose name says nothing are kept.
fn license_files(dir: &Path, used: &[String]) -> anyhow::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let upper = name.to_ascii_uppercase();
        if path.is_dir() && upper == "LICENSES" {
            for inner in std::fs::read_dir(&path)? {
                found.push(inner?.path());
            }
        } else if path.is_file()
            && [
                "LICENSE",
                "LICENCE",
                "COPYING",
                "NOTICE",
                "COPYRIGHT",
                "UNLICENSE",
            ]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        {
            found.push(path);
        }
    }
    found.retain(|path| {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_uppercase();
        // The first hint that matches decides, so `UNLICENSE` is not read as a license hint
        // for anything else.
        match NAME_HINTS.iter().find(|(hint, _)| name.contains(hint)) {
            None => true,
            Some((_, license)) => used.iter().any(|id| id.starts_with(license)),
        }
    });
    found.sort();
    Ok(found)
}

/// Standard license texts for crates that ship no license file, keyed by license ID.
struct StandardTexts(BTreeMap<&'static str, String>);

/// The MIT license without a copyright line: crates that ship no license file have no
/// copyright line to copy, so their entry names the crate's authors instead.
const MIT_TEXT: &str = "\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the \"Software\"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
";

/// The Apache License 2.0, unmodified and without its appendix, for crates used under it
/// that ship no license file. Lycoris itself is not under this license; the text is kept
/// beside this module only to be printed in the notices.
const APACHE_TEXT: &str = include_str!("licenses/Apache-2.0.txt");

/// The MIT and Apache 2.0 texts above.
fn standard_texts() -> StandardTexts {
    StandardTexts(BTreeMap::from([
        ("MIT", MIT_TEXT.to_owned()),
        ("Apache-2.0", APACHE_TEXT.to_owned()),
    ]))
}

// ---------------------------------------------------------------------------------------------
// Rendering

const HEADER: &str = "\
Third-party notices for Lycoris
===============================

The Lycoris binary includes the Rust crates listed below. Each entry gives the crate's
license expression, the license Lycoris uses it under, and the numbers of its license texts,
which follow the list. Identical texts are printed once.

The Rust standard library, also compiled into the binary, is licensed under MIT OR
Apache-2.0. Fonts a crate embeds are listed with that crate, with their own license. Images
taken from other projects are listed after the crates. The interface fonts and icons have
their own license files next to this one.

This file is generated by `cargo xtask licenses` from Cargo.lock; do not edit it by hand.
";

/// Renders the notices. Text numbers follow first use in crate order, then the bundled
/// images', so the output depends only on the crates, the images and their files.
fn render(
    crates: &[ShippedCrate],
    images: &[ShippedImages],
    standard: &StandardTexts,
) -> anyhow::Result<String> {
    let mut texts = TextTable::default();
    let mut entries = String::new();
    for shipped in crates {
        let mut numbers = Vec::new();
        for file in &shipped.files {
            let raw = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
            numbers.push(texts.add(&String::from_utf8_lossy(&raw), &shipped.name));
        }
        let mut note = None;
        if numbers.is_empty() {
            let (id, text) = shipped
                .used
                .iter()
                .find_map(|id| standard.0.get_key_value(id.as_str()))
                .with_context(|| {
                    format!(
                        "{} {} ships no license file and is not used under a license with a \
                         standard text ({})",
                        shipped.name,
                        shipped.version,
                        shipped.used.join(", ")
                    )
                })?;
            numbers.push(texts.add(text, &shipped.name));
            note = Some(format!(
                "  The crate ships no license file; the standard {id} text applies."
            ));
        }
        writeln!(entries, "\n{} {}", shipped.name, shipped.version)?;
        writeln!(
            entries,
            "  License: {} (used under {})",
            shipped.expression,
            shipped.used.join(" AND ")
        )?;
        if let Some(repository) = &shipped.repository {
            writeln!(entries, "  Repository: {repository}")?;
        }
        if let Some(note) = note {
            if !shipped.authors.is_empty() {
                writeln!(entries, "  Authors: {}", shipped.authors.join(", "))?;
            }
            writeln!(entries, "{note}")?;
        }
        let numbers: Vec<String> = numbers.iter().map(|n| format!("[{n}]")).collect();
        writeln!(entries, "  Texts: {}", numbers.join(" "))?;
        if let Some(fonts) = &shipped.fonts {
            let mut numbers = Vec::new();
            for file in &fonts.files {
                let raw =
                    std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
                numbers.push(format!(
                    "[{}]",
                    texts.add(&String::from_utf8_lossy(&raw), &shipped.name)
                ));
            }
            writeln!(entries, "  Embedded fonts: {}", fonts.what)?;
            writeln!(entries, "    License: {}", fonts.license)?;
            writeln!(entries, "    Texts: {}", numbers.join(" "))?;
        }
    }

    let mut bundled = String::new();
    for shipped in images {
        let raw = std::fs::read(&shipped.file)
            .with_context(|| format!("reading {}", shipped.file.display()))?;
        let number = texts.add(&String::from_utf8_lossy(&raw), shipped.project);
        writeln!(bundled, "\n{}", shipped.project)?;
        writeln!(bundled, "  Files: {}", shipped.what)?;
        writeln!(bundled, "  License: {}", shipped.license)?;
        writeln!(bundled, "  Repository: {}", shipped.repository)?;
        writeln!(bundled, "  Texts: [{number}]")?;
    }

    let rule = "-".repeat(40);
    let mut out = String::from(HEADER);
    writeln!(out, "\n\nCrates ({})\n{rule}", crates.len())?;
    out.push_str(&entries);
    if !images.is_empty() {
        writeln!(out, "\n\nBundled images ({})\n{rule}", images.len())?;
        out.push_str(&bundled);
    }
    writeln!(out, "\n\nLicense texts ({})\n{rule}", texts.texts.len())?;
    for (index, text) in texts.texts.iter().enumerate() {
        writeln!(
            out,
            "\n[{}] Used by: {}\n\n{}",
            index + 1,
            text.users.join(", "),
            text.body
        )?;
    }
    Ok(out)
}

/// License texts, deduplicated on their words so that line wrapping and indentation do not
/// count as differences.
#[derive(Default)]
struct TextTable {
    texts: Vec<Text>,
    by_words: HashMap<String, usize>,
}

struct Text {
    /// The text as first seen, with line endings normalised and trailing spaces removed.
    body: String,
    /// The crates that ship it, in order of first use, without repeats.
    users: Vec<String>,
}

impl TextTable {
    /// Adds `raw` for crate `user` and returns its 1-based number.
    fn add(&mut self, raw: &str, user: &str) -> usize {
        let words = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let index = *self.by_words.entry(words).or_insert_with(|| {
            let body = raw
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
                .trim_matches('\n')
                .to_owned();
            self.texts.push(Text {
                body,
                users: Vec::new(),
            });
            self.texts.len() - 1
        });
        if let Some(text) = self.texts.get_mut(index)
            && text.users.last().is_none_or(|last| last != user)
        {
            text.users.push(user.to_owned());
        }
        index + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choose(expression: &str) -> Option<Vec<String>> {
        Expr::parse(expression).unwrap().choose()
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with `choose`, which returns an Option"
    )]
    fn ids(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|id| (*id).to_owned()).collect())
    }

    #[test]
    fn an_or_uses_the_preferred_allowed_alternative() {
        assert_eq!(choose("MIT OR Apache-2.0"), ids(&["MIT"]));
        assert_eq!(choose("Apache-2.0 OR MIT"), ids(&["MIT"]));
        assert_eq!(choose("MIT/Apache-2.0"), ids(&["MIT"]));
        assert_eq!(choose("Unlicense OR MIT"), ids(&["MIT"]));
        assert_eq!(choose("Apache-2.0 OR GPL-2.0-only"), ids(&["Apache-2.0"]));
        assert_eq!(choose("CC0-1.0 OR Apache-2.0"), ids(&["Apache-2.0"]));
        assert_eq!(
            choose("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"),
            ids(&["MIT"])
        );
    }

    #[test]
    fn an_and_needs_every_part() {
        assert_eq!(
            choose("(MIT OR Apache-2.0) AND Unicode-3.0"),
            ids(&["MIT", "Unicode-3.0"])
        );
        // aws-lc-sys: the C library carries several licenses at once.
        assert_eq!(
            choose(
                "ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND \
                 (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)"
            ),
            ids(&["Apache-2.0", "BSD-3-Clause", "ISC", "MIT"])
        );
        assert_eq!(choose("MIT AND GPL-3.0-only"), None);
    }

    #[test]
    fn licenses_outside_the_policy_are_refused() {
        for expression in [
            "GPL-3.0-or-later",
            "LGPL-2.1-only",
            "MPL-2.0",
            "MIT-0",
            "Apache-2.0 WITH Classpath-exception-2.0",
        ] {
            assert_eq!(choose(expression), None, "{expression}");
        }
        assert_eq!(
            choose("Apache-2.0 WITH LLVM-exception"),
            ids(&["Apache-2.0"])
        );
    }

    #[test]
    fn ids_lists_every_license_named() {
        let expr = Expr::parse("(MIT OR Apache-2.0) AND Unicode-DFS-2016 AND MIT").unwrap();
        assert_eq!(expr.ids(), ["Apache-2.0", "MIT", "Unicode-DFS-2016"]);
    }

    #[test]
    fn malformed_expressions_are_errors() {
        for expression in ["", "(MIT", "MIT)", "MIT OR", "AND MIT", "MIT WITH"] {
            assert!(Expr::parse(expression).is_err(), "{expression:?}");
        }
    }

    fn metadata_json(packages: &[String]) -> Metadata {
        let json = format!(
            r#"{{"packages": [{}], "workspace_members": ["app"]}}"#,
            packages.join(",")
        );
        serde_json::from_str(&json).unwrap()
    }

    fn package(id: &str, name: &str, license: &str, dir: &Path) -> String {
        format!(
            r#"{{"id": "{id}", "name": "{name}", "version": "1.0.0", "license": "{license}",
                "license_file": null, "repository": null, "authors": ["A. Author"],
                "manifest_path": "{}"}}"#,
            dir.join("Cargo.toml").display()
        )
    }

    #[test]
    fn tree_lines_name_each_package_once() {
        let tree = "lycoris-app v0.1.0 (/src/crates/lycoris-app)\n\
                    serde_derive v1.0.229 (proc-macro)\n\
                    proc-macro2 v1.0.107\n\
                    proc-macro2 v1.0.107 (*)\n\
                    \n";
        let names: Vec<_> = shipped_names(tree).into_iter().collect();
        let pair = |n: &str, v: &str| (n.to_owned(), v.to_owned());
        assert_eq!(
            names,
            [
                pair("lycoris-app", "0.1.0"),
                pair("proc-macro2", "1.0.107"),
                pair("serde_derive", "1.0.229"),
            ]
        );
    }

    /// The project's own crates are left out whatever their license says: `GPL-3.0-or-later`
    /// is not one of [`ALLOWED`], and a workspace member under it must not fail the policy.
    #[test]
    fn only_listed_third_party_packages_are_shipped() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = metadata_json(&[
            package("app", BINARY_PACKAGE, "GPL-3.0-or-later", dir.path()),
            package("lib", "lib", "MIT", dir.path()),
            package("deep", "deep", "Apache-2.0", dir.path()),
            // Known to metadata (a dev-dependency somewhere) but not in the binary's tree.
            package("test", "test-only", "GPL-3.0-only", dir.path()),
        ]);
        let tree =
            format!("{BINARY_PACKAGE} v1.0.0 (/src)\nlib v1.0.0\ndeep v1.0.0\nlib v1.0.0 (*)\n");
        let crates = shipped_crates(&metadata, &shipped_names(&tree)).unwrap();
        let names: Vec<_> = crates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["deep", "lib"]);
    }

    #[test]
    fn a_shipped_crate_outside_the_policy_fails_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = metadata_json(&[
            package("app", BINARY_PACKAGE, "MIT", dir.path()),
            package("bad", "copyleft", "GPL-2.0-only", dir.path()),
        ]);
        let tree = shipped_names("copyleft v1.0.0\nunknown v2.0.0\n");
        let error = format!("{:#}", shipped_crates(&metadata, &tree).unwrap_err());
        assert!(error.contains("copyleft 1.0.0"), "{error}");
        assert!(
            error.contains("unknown 2.0.0: not in cargo metadata"),
            "{error}"
        );
    }

    #[test]
    fn listed_exceptions_are_accepted_only_with_their_exact_license() {
        let dir = tempfile::tempdir().unwrap();
        let (name, license, _) = EXCEPTIONS[0];
        let accepted: Package =
            serde_json::from_str(&package("x", name, license, dir.path())).unwrap();
        assert_eq!(
            shipped_crate(&accepted).unwrap().used,
            Expr::parse(license).unwrap().ids()
        );
        let changed: Package =
            serde_json::from_str(&package("x", name, "GPL-3.0-only", dir.path())).unwrap();
        assert!(shipped_crate(&changed).is_err());
    }

    #[test]
    fn license_files_skip_texts_of_licenses_not_used() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "COPYING",
            "LICENSE-MIT",
            "LICENSE-APACHE",
            "UNLICENSE",
            "README.md",
        ] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        std::fs::create_dir(dir.path().join("LICENSES")).unwrap();
        std::fs::write(dir.path().join("LICENSES/MIT.txt"), "mit").unwrap();
        let names = |used: &[&str]| -> Vec<String> {
            let used: Vec<String> = used.iter().map(|id| (*id).to_owned()).collect();
            license_files(dir.path(), &used)
                .unwrap()
                .iter()
                .map(|p| p.strip_prefix(dir.path()).unwrap().display().to_string())
                .collect()
        };
        assert_eq!(
            names(&["MIT"]),
            ["COPYING", "LICENSE-MIT", "LICENSES/MIT.txt"]
        );
        assert_eq!(names(&["Apache-2.0"]), ["COPYING", "LICENSE-APACHE"]);
    }

    /// The standard texts are the licenses themselves: a crate that ships no file gets the
    /// whole Apache License 2.0, not the project's own license or a stub.
    #[test]
    fn the_standard_texts_are_the_mit_and_apache_licenses() {
        let standard = standard_texts();
        let ids: Vec<&str> = standard.0.keys().copied().collect();
        assert_eq!(ids, ["Apache-2.0", "MIT"]);
        let apache = &standard.0["Apache-2.0"];
        assert!(apache.trim_start().starts_with("Apache License\n"));
        assert!(apache.contains("Version 2.0, January 2004"));
        assert!(apache.contains("9. Accepting Warranty or Additional Liability."));
        assert!(apache.trim_end().ends_with("END OF TERMS AND CONDITIONS"));
        assert!(standard.0["MIT"].starts_with("Permission is hereby granted, free of charge"));
    }

    fn shipped(name: &str, used: &str, files: Vec<PathBuf>) -> ShippedCrate {
        ShippedCrate {
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            expression: used.to_owned(),
            used: vec![used.to_owned()],
            repository: None,
            authors: vec!["A. Author".to_owned()],
            files,
            fonts: None,
        }
    }

    #[test]
    fn identical_texts_are_printed_once_and_missing_files_use_the_standard_text() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        // Same words, different wrapping and line endings: one text.
        std::fs::write(&a, "Apache License\r\nVersion 2.0\r\n").unwrap();
        std::fs::write(&b, "  Apache License Version\n  2.0\n").unwrap();
        let standard = StandardTexts(BTreeMap::from([("MIT", "standard mit".to_owned())]));
        let crates = [
            shipped("alpha", "Apache-2.0", vec![a]),
            shipped("beta", "Apache-2.0", vec![b]),
            shipped("gamma", "MIT", Vec::new()),
        ];
        let out = render(&crates, &[], &standard).unwrap();
        assert_eq!(out.matches("Apache License").count(), 1, "{out}");
        assert!(out.contains("[1] Used by: alpha, beta\n\nApache License\nVersion 2.0\n"));
        assert!(out.contains("[2] Used by: gamma\n\nstandard mit\n"));
        assert!(out.contains("Authors: A. Author\n  The crate ships no license file"));

        let orphan = [shipped("delta", "Zlib", Vec::new())];
        assert!(render(&orphan, &[], &standard).is_err());
    }

    /// A crate directory with `src/lib.rs` holding `lib` and the given extra files.
    fn crate_dir(lib: &str, extra: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), lib).unwrap();
        for (path, text) in extra {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn fonts_embedded_by_the_sources_are_found_and_test_fonts_are_not() {
        let dir = crate_dir(
            r#"static A: &[u8] = include_bytes!("../fonts/A-Regular.TTF");
               static B: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/b.woff2"));
               static C: &[u8] = include_bytes!("../data/table.bin");"#,
            &[
                (
                    "src/nested/m.rs",
                    r##"const D: &[u8] = include_bytes!("d.otf");
                       #[cfg(test)]
                       mod tests {
                           const SVG: &str = r#"<text>{</text>"#;
                           const BRACE: char = '}';
                           const F: &[u8] = include_bytes!("../../../assets/f.ttf");
                           fn f() { let _ = "}"; }
                       }
                       #[cfg(test)]
                       const G: &[u8] = include_bytes!("g.ttf");
                       const H: &[u8] = include_bytes!("h.ttf");"##,
                ),
                ("tests/t.rs", r#"const T: &[u8] = include_bytes!("t.ttf");"#),
                (
                    "examples/e.rs",
                    r#"const E: &[u8] = include_bytes!("e.ttc");"#,
                ),
            ],
        );
        assert_eq!(
            embedded_font_files(dir.path()).unwrap(),
            ["../fonts/A-Regular.TTF", "/b.woff2", "d.otf", "h.ttf"]
        );
    }

    #[test]
    fn embedded_fonts_need_a_recorded_license() {
        let embedding = r#"static F: &[u8] = include_bytes!("../fonts/F.ttf");"#;
        // Not listed: the run fails and names the font.
        let dir = crate_dir(embedding, &[]);
        let error = format!("{:#}", shipped_fonts("unlisted", dir.path()).unwrap_err());
        assert!(error.contains("../fonts/F.ttf"), "{error}");
        assert!(
            shipped_fonts("unlisted", crate_dir("", &[]).path())
                .unwrap()
                .is_none()
        );

        // Listed: its license files are read, and must exist.
        let listed = &EMBEDDED_FONTS[0];
        let files: Vec<(&str, &str)> = listed.files.iter().map(|f| (*f, "text")).collect();
        let dir = crate_dir(embedding, &files);
        let fonts = shipped_fonts(listed.krate, dir.path()).unwrap().unwrap();
        assert_eq!(fonts.license, "OFL-1.1");
        assert_eq!(fonts.files.len(), listed.files.len());
        let without_text = crate_dir(embedding, &[]);
        assert!(shipped_fonts(listed.krate, without_text.path()).is_err());
        // A listed crate that stopped embedding fonts is a stale entry.
        let stale = crate_dir("", &files);
        assert!(shipped_fonts(listed.krate, stale.path()).is_err());
    }

    #[test]
    fn embedded_fonts_print_their_license_texts_with_the_crate() {
        let dir = tempfile::tempdir().unwrap();
        let ofl = dir.path().join("OFL.txt");
        std::fs::write(&ofl, "SIL OPEN FONT LICENSE Version 1.1").unwrap();
        let mut math = shipped("math-fonts", "MIT", Vec::new());
        math.fonts = Some(ShippedFonts {
            what: "the math fonts",
            license: "OFL-1.1",
            files: vec![ofl],
        });
        let standard = StandardTexts(BTreeMap::from([("MIT", "standard mit".to_owned())]));
        let out = render(&[math], &[], &standard).unwrap();
        assert!(
            out.contains(
                "  Texts: [1]\n  Embedded fonts: the math fonts\n    License: OFL-1.1\n    \
                 Texts: [2]\n"
            ),
            "{out}"
        );
        assert!(out.contains("[2] Used by: math-fonts\n\nSIL OPEN FONT LICENSE Version 1.1"));
    }

    fn bundled(license: &'static str, file: &'static str) -> BundledImages {
        BundledImages {
            project: "Some Emoji v1",
            what: "assets/emoji/*.png, the reactions",
            license,
            repository: "https://example.com/emoji",
            file,
        }
    }

    /// Images from another project get their own part, their text shared with the crates
    /// under the same license; one under a license outside the policy, or without its
    /// license file, fails the run.
    #[test]
    fn bundled_images_are_listed_with_their_license_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("crate-license"),
            "Apache License\nVersion 2.0\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("LICENSE"), "Apache License Version 2.0\n").unwrap();
        let images = shipped_images(dir.path(), &[bundled("Apache-2.0", "LICENSE")]).unwrap();
        let standard = StandardTexts(BTreeMap::new());
        let crates = [shipped(
            "alpha",
            "Apache-2.0",
            vec![dir.path().join("crate-license")],
        )];

        let out = render(&crates, &images, &standard).unwrap();

        assert!(
            out.contains(
                "Bundled images (1)\n----------------------------------------\n\n\
                 Some Emoji v1\n  Files: assets/emoji/*.png, the reactions\n  \
                 License: Apache-2.0\n  Repository: https://example.com/emoji\n  Texts: [1]\n"
            ),
            "{out}"
        );
        assert!(out.contains("[1] Used by: alpha, Some Emoji v1\n"), "{out}");
        assert_eq!(out.matches("Apache License").count(), 1, "{out}");
        let without = render(&crates, &[], &standard).unwrap();
        assert!(!without.contains("Bundled images"));

        let refused = shipped_images(dir.path(), &[bundled("CC-BY-4.0", "LICENSE")]);
        assert!(format!("{:#}", refused.unwrap_err()).contains("not an allowed license"));
        let missing = shipped_images(dir.path(), &[bundled("Apache-2.0", "NOPE")]);
        assert!(format!("{:#}", missing.unwrap_err()).contains("is missing"));
    }

    /// The images the repository really bundles pass the policy and have their files.
    #[test]
    fn the_bundled_images_of_this_repository_are_licensed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let images = shipped_images(&root, BUNDLED_IMAGES).unwrap();
        assert_eq!(images.len(), BUNDLED_IMAGES.len());
    }
}
