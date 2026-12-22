//! `cargo xtask install [--prefix <dir>] [--uninstall]`: installs Lycoris for one user.
//!
//! The installed tree is the install-prefix layout that [`entries`] defines, the same one
//! `cargo xtask dist` packs into its tarball:
//!
//! ```text
//! bin/lycoris
//! share/applications/dev.lycoris.Lycoris.desktop
//! share/icons/hicolor/<size>/apps/dev.lycoris.Lycoris.png   (every size in assets/icons/hicolor)
//! share/icons/hicolor/scalable/apps/dev.lycoris.Lycoris.svg
//! share/icons/hicolor/symbolic/apps/dev.lycoris.Lycoris-symbolic.svg
//! share/metainfo/dev.lycoris.Lycoris.metainfo.xml
//! share/licenses/lycoris/   (the project's LICENSE, THIRD-PARTY-NOTICES, font, icon and colour theme licenses)
//! ```
//!
//! The prefix defaults to `~/.local`. Installing records every file and every directory it
//! created in a manifest (`share/lycoris/install-manifest`), and `--uninstall` removes exactly
//! those: files it never wrote, and directories that existed before, are left alone. Both
//! directions then refresh the desktop-file and icon caches when the tools are installed
//! (absence is not an error).

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, bail, ensure};

/// The application ID: the desktop file, icon and metainfo names. Equal to `APP_ID` in
/// `lycoris-app` (a test checks).
pub(crate) const APP_ID: &str = "dev.lycoris.Lycoris";

/// The project's own license (the GNU GPL, version 3), relative to the workspace root; it is
/// installed under the same name. Distributing the binary without it would break the license.
const PROJECT_LICENSE: &str = "LICENSE";

/// The manifest of an installation, relative to the prefix.
const MANIFEST: &str = "share/lycoris/install-manifest";

/// One file of the installed tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Where the file comes from.
    pub(crate) source: PathBuf,
    /// Where it goes, relative to the prefix.
    pub(crate) dest: PathBuf,
    /// Installed with mode 0755 rather than 0644.
    pub(crate) executable: bool,
}

/// The installed tree for the binary at `binary`, with sources in the repository at `root`.
/// Sorted by destination.
pub(crate) fn entries(root: &Path, binary: &Path) -> anyhow::Result<Vec<Entry>> {
    let data = |source: PathBuf, dest: String| Entry {
        source,
        dest: PathBuf::from(dest),
        executable: false,
    };
    let assets = root.join("assets");
    let mut entries = vec![
        Entry {
            source: binary.to_path_buf(),
            dest: PathBuf::from("bin/lycoris"),
            executable: true,
        },
        data(
            assets.join(format!("linux/{APP_ID}.desktop")),
            format!("share/applications/{APP_ID}.desktop"),
        ),
        data(
            assets.join(format!("linux/{APP_ID}.metainfo.xml")),
            format!("share/metainfo/{APP_ID}.metainfo.xml"),
        ),
    ];
    let licenses = [
        (root.join(PROJECT_LICENSE), PROJECT_LICENSE),
        (
            root.join(crate::licenses::NOTICES),
            crate::licenses::NOTICES,
        ),
        (assets.join("fonts/Inter-OFL.txt"), "Inter-OFL.txt"),
        (
            assets.join("fonts/JetBrainsMono-OFL.txt"),
            "JetBrainsMono-OFL.txt",
        ),
        (assets.join("icons/ui/LICENSE"), "Lucide-LICENSE.txt"),
        (assets.join("themes/THEME-NOTICES"), "THEME-NOTICES.txt"),
    ];
    for (source, name) in licenses {
        entries.push(data(source, format!("share/licenses/lycoris/{name}")));
    }
    let hicolor = assets.join("icons/hicolor");
    for icon in files_under(&hicolor)? {
        let relative = icon.strip_prefix(&hicolor)?.display().to_string();
        entries.push(data(icon, format!("share/icons/hicolor/{relative}")));
    }
    for entry in &entries {
        ensure!(
            entry.source.is_file(),
            "{} is missing (needed for {})",
            entry.source.display(),
            entry.dest.display()
        );
    }
    entries.sort_by(|a, b| a.dest.cmp(&b.dest));
    Ok(entries)
}

/// Every file below `dir`, recursively.
pub(crate) fn files_under(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// Runs the command with the arguments after `install`.
pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let mut prefix = None;
    let mut uninstall = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--prefix" => {
                prefix = Some(PathBuf::from(
                    args.next().context("--prefix needs a directory")?,
                ));
            }
            "--uninstall" => uninstall = true,
            other => bail!(
                "unknown argument `{other}`; usage: cargo xtask install [--prefix <dir>] [--uninstall]"
            ),
        }
    }
    let prefix = match prefix {
        Some(prefix) => prefix,
        None => {
            PathBuf::from(env("HOME").context("HOME is not set; pass --prefix")?).join(".local")
        }
    };
    ensure!(prefix.is_absolute(), "the prefix must be an absolute path");

    if uninstall {
        let removed = uninstall_tree(&prefix)?;
        println!("install: removed {removed} files from {}", prefix.display());
    } else {
        let binary = crate::dist::build_release(root)?;
        let installed = install_tree(&entries(root, &binary)?, &prefix)?;
        println!(
            "install: installed {installed} files into {}",
            prefix.display()
        );
        let bin = prefix.join("bin");
        let on_path =
            env("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir == bin));
        if !on_path {
            println!(
                "install: {} is not on PATH; add it so the desktop entry can start `lycoris`",
                bin.display()
            );
        }
    }
    refresh_caches(&prefix);
    Ok(())
}

/// Copies `entries` under `prefix` and writes the manifest. Returns the number of files.
///
/// Each file is written beside its destination and renamed over it, so replacing a running
/// binary works and an interrupted install never leaves a half-written file. An existing
/// installation's manifest is merged, so reinstalling still uninstalls everything.
pub(crate) fn install_tree(entries: &[Entry], prefix: &Path) -> anyhow::Result<usize> {
    std::fs::create_dir_all(prefix).with_context(|| format!("creating {}", prefix.display()))?;
    let mut manifest = Manifest::read(prefix)?.unwrap_or_default();
    for entry in entries {
        let bytes = std::fs::read(&entry.source)
            .with_context(|| format!("reading {}", entry.source.display()))?;
        let mode = if entry.executable { 0o755 } else { 0o644 };
        write_file(prefix, &entry.dest, &bytes, mode, &mut manifest)?;
    }
    // The manifest records its own directory but not itself: uninstalling removes it last.
    let manifest_path = prefix.join(MANIFEST);
    let manifest_dir = manifest_path.parent().context("manifest has no parent")?;
    create_dirs(prefix, manifest_dir, &mut manifest)?;
    let text = manifest.render();
    write_file(
        prefix,
        Path::new(MANIFEST),
        text.as_bytes(),
        0o644,
        &mut manifest,
    )?;
    Ok(entries.len())
}

/// Writes `bytes` to `prefix/dest` with `mode` through a temporary file in the same
/// directory and a rename, recording the file and any directories created.
fn write_file(
    prefix: &Path,
    dest: &Path,
    bytes: &[u8],
    mode: u32,
    manifest: &mut Manifest,
) -> anyhow::Result<()> {
    let target = prefix.join(dest);
    let parent = target.parent().context("destination has no parent")?;
    create_dirs(prefix, parent, manifest)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let partial = parent.join(format!(".{name}.partial"));
    let mut file = std::fs::File::create(&partial)
        .with_context(|| format!("creating {}", partial.display()))?;
    file.write_all(bytes)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    drop(file);
    std::fs::rename(&partial, &target)
        .with_context(|| format!("installing {}", target.display()))?;
    manifest.files.insert(dest.to_path_buf());
    Ok(())
}

/// Removes what the manifest under `prefix` lists: its files, then the directories the
/// installation created, deepest first and only when empty. Returns the number of files
/// removed.
pub(crate) fn uninstall_tree(prefix: &Path) -> anyhow::Result<usize> {
    let manifest = Manifest::read(prefix)?.with_context(|| {
        format!(
            "no Lycoris installation in {} (no {MANIFEST})",
            prefix.display()
        )
    })?;
    let mut removed = 0;
    for file in &manifest.files {
        match std::fs::remove_file(prefix.join(file)) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", file.display()));
            }
        }
    }
    std::fs::remove_file(prefix.join(MANIFEST)).context("removing the manifest")?;
    for dir in manifest.dirs.iter().rev() {
        // A directory that is not empty holds files someone else put there: keep it.
        let _ = std::fs::remove_dir(prefix.join(dir));
    }
    Ok(removed)
}

/// Creates `dir` (below `prefix`) and its missing parents, recording each one created.
fn create_dirs(prefix: &Path, dir: &Path, manifest: &mut Manifest) -> anyhow::Result<()> {
    let relative = dir.strip_prefix(prefix)?;
    let mut current = prefix.to_path_buf();
    let mut relative_so_far = PathBuf::new();
    for part in relative.components() {
        current.push(part);
        relative_so_far.push(part);
        if !current.is_dir() {
            std::fs::create_dir(&current)
                .with_context(|| format!("creating {}", current.display()))?;
            manifest.dirs.insert(relative_so_far.clone());
        }
    }
    Ok(())
}

/// What an installation wrote, relative to the prefix: one `file <path>` or `dir <path>` line
/// each. Sorted sets, so a parent directory always precedes its children.
#[derive(Debug, Default)]
struct Manifest {
    files: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
}

impl Manifest {
    fn read(prefix: &Path) -> anyhow::Result<Option<Manifest>> {
        let path = prefix.join(MANIFEST);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        let mut manifest = Manifest::default();
        for line in text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let (kind, relative) = line.split_once(' ').context("malformed manifest line")?;
            let relative = PathBuf::from(relative);
            // Never act outside the prefix, whatever the file says.
            ensure!(
                relative.is_relative()
                    && relative
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                "manifest path `{}` leaves the prefix",
                relative.display()
            );
            match kind {
                "file" => manifest.files.insert(relative),
                "dir" => manifest.dirs.insert(relative),
                other => bail!("unknown manifest entry `{other}`"),
            };
        }
        Ok(Some(manifest))
    }

    fn render(&self) -> String {
        let mut text = String::from("# Written by `cargo xtask install`; read by `--uninstall`.\n");
        // Writing to a String cannot fail.
        for dir in &self.dirs {
            let _ = writeln!(text, "dir {}", dir.display());
        }
        for file in &self.files {
            let _ = writeln!(text, "file {}", file.display());
        }
        text
    }
}

/// Tells the desktop about new or removed files: rebuilds the desktop-file MIME cache and the
/// hicolor icon cache when their tools exist, and touches the hicolor directory, whose
/// modification time icon caches check (Icon Theme Specification 0.13, section 8).
fn refresh_caches(prefix: &Path) {
    let applications = prefix.join("share/applications");
    let hicolor = prefix.join("share/icons/hicolor");
    if hicolor.is_dir()
        && let Ok(dir) = std::fs::File::open(&hicolor)
    {
        let _ = dir.set_modified(std::time::SystemTime::now());
    }
    let tools: [(&str, &Path, Vec<&std::ffi::OsStr>); 2] = [
        (
            "update-desktop-database",
            &applications,
            vec![applications.as_os_str()],
        ),
        // `-t`: a user prefix has no index.theme; `-f`: rebuild even if the cache looks fresh.
        (
            "gtk-update-icon-cache",
            &hicolor,
            vec!["-f".as_ref(), "-t".as_ref(), hicolor.as_os_str()],
        ),
    ];
    for (tool, dir, args) in tools {
        // An uninstall may have removed the directory along with the last file in it.
        if !dir.is_dir() {
            continue;
        }
        if !in_path(tool) {
            println!("install: {tool} not found; skipped");
            continue;
        }
        match crate::command(tool).args(&args).status() {
            Ok(status) if status.success() => {}
            Ok(status) => println!("install: {tool} exited with {status}"),
            Err(error) => println!("install: {tool} failed: {error}"),
        }
    }
}

/// An environment variable of the xtask process (`HOME`, `PATH`, `CARGO_TARGET_DIR`).
#[expect(
    clippy::disallowed_methods,
    reason = "xtask is a command-line tool: its environment is its configuration"
)]
pub(crate) fn env(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name)
}

/// Whether an executable called `name` is on `PATH`.
pub(crate) fn in_path(name: &str) -> bool {
    env("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            dir.join(name)
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tree under `dir`: relative paths of files, with their mode bits.
    fn tree(dir: &Path) -> Vec<(String, u32)> {
        let mut files: Vec<_> = files_under(dir)
            .unwrap()
            .into_iter()
            .map(|path| {
                let mode = path.metadata().unwrap().permissions().mode() & 0o777;
                (path.strip_prefix(dir).unwrap().display().to_string(), mode)
            })
            .collect();
        files.sort();
        files
    }

    fn repository_entries(dir: &Path) -> Vec<Entry> {
        let binary = dir.join("lycoris");
        std::fs::write(&binary, b"\x7fELF binary").unwrap();
        entries(&crate::workspace_root(), &binary).unwrap()
    }

    #[test]
    fn the_tree_has_the_documented_layout() {
        let scratch = tempfile::tempdir().unwrap();
        let entries = repository_entries(scratch.path());
        let dests: Vec<String> = entries
            .iter()
            .map(|e| e.dest.display().to_string())
            .collect();
        for expected in [
            "bin/lycoris",
            "share/applications/dev.lycoris.Lycoris.desktop",
            "share/icons/hicolor/48x48/apps/dev.lycoris.Lycoris.png",
            "share/icons/hicolor/scalable/apps/dev.lycoris.Lycoris.svg",
            "share/icons/hicolor/symbolic/apps/dev.lycoris.Lycoris-symbolic.svg",
            "share/metainfo/dev.lycoris.Lycoris.metainfo.xml",
            "share/licenses/lycoris/LICENSE",
            "share/licenses/lycoris/THIRD-PARTY-NOTICES",
            "share/licenses/lycoris/Inter-OFL.txt",
            "share/licenses/lycoris/JetBrainsMono-OFL.txt",
            "share/licenses/lycoris/Lucide-LICENSE.txt",
            "share/licenses/lycoris/THEME-NOTICES.txt",
        ] {
            assert!(
                dests.iter().any(|d| d == expected),
                "{expected} missing from {dests:#?}"
            );
        }
        // Every PNG size in the repository is installed, and nothing else lands in hicolor.
        let sizes = std::fs::read_dir(crate::workspace_root().join("assets/icons/hicolor"))
            .unwrap()
            .count();
        let icons = dests
            .iter()
            .filter(|d| d.starts_with("share/icons/hicolor/"))
            .count();
        assert_eq!(icons, sizes, "one icon per hicolor directory");
        assert!(dests.iter().all(|d| !d.contains("..")));
    }

    /// The license is stated in three places that must agree: the installed `LICENSE` file
    /// (the GNU GPL, version 3), the workspace manifest and the `AppStream` metadata.
    #[test]
    fn the_installed_license_is_the_one_the_manifest_and_the_metainfo_name() {
        let root = crate::workspace_root();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();

        let license = read(PROJECT_LICENSE);
        assert!(
            license.starts_with("GNU GENERAL PUBLIC LICENSE\nVersion 3, 29 June 2007\n"),
            "{PROJECT_LICENSE} is not the GNU GPL, version 3"
        );
        assert!(license.contains("END OF TERMS AND CONDITIONS"));

        let manifest = read("Cargo.toml");
        let stated: Vec<&str> = manifest
            .lines()
            .filter(|line| line.starts_with("license = "))
            .collect();
        assert_eq!(stated, [r#"license = "GPL-3.0-or-later""#]);

        let metainfo = read(&format!("assets/linux/{APP_ID}.metainfo.xml"));
        assert!(
            metainfo.contains("<project_license>GPL-3.0-or-later</project_license>"),
            "the metainfo names another project license"
        );
    }

    #[test]
    fn install_copies_the_tree_and_uninstall_removes_exactly_it() {
        let scratch = tempfile::tempdir().unwrap();
        let entries = repository_entries(scratch.path());
        let prefix = scratch.path().join("prefix");
        // Someone else's files and directories, which must survive the uninstall.
        std::fs::create_dir_all(prefix.join("share/applications")).unwrap();
        std::fs::write(prefix.join("share/applications/other.desktop"), "x").unwrap();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();

        assert_eq!(install_tree(&entries, &prefix).unwrap(), entries.len());

        let mut expected: Vec<(String, u32)> = entries
            .iter()
            .map(|e| {
                (
                    e.dest.display().to_string(),
                    if e.executable { 0o755 } else { 0o644 },
                )
            })
            .collect();
        expected.push(("share/applications/other.desktop".into(), 0o644));
        expected.push((MANIFEST.into(), 0o644));
        expected.sort();
        assert_eq!(tree(&prefix), expected);
        for entry in &entries {
            assert_eq!(
                std::fs::read(prefix.join(&entry.dest)).unwrap(),
                std::fs::read(&entry.source).unwrap(),
                "{}",
                entry.dest.display()
            );
        }

        // Reinstalling over the same prefix is fine and still uninstalls cleanly.
        install_tree(&entries, &prefix).unwrap();
        assert_eq!(uninstall_tree(&prefix).unwrap(), entries.len());
        assert_eq!(
            tree(&prefix),
            [("share/applications/other.desktop".to_owned(), 0o644)]
        );
        assert!(
            prefix.join("bin").is_dir(),
            "a directory that existed before stays"
        );
        assert!(
            !prefix.join("share/icons").exists(),
            "directories the install created go"
        );
        assert!(!prefix.join("share/lycoris").exists());
    }

    #[test]
    fn uninstall_without_an_installation_fails_and_touches_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(scratch.path().join("bin")).unwrap();
        std::fs::write(scratch.path().join("bin/lycoris"), "not ours to remove").unwrap();
        assert!(uninstall_tree(scratch.path()).is_err());
        assert!(scratch.path().join("bin/lycoris").is_file());
    }

    #[test]
    fn a_manifest_cannot_point_outside_the_prefix() {
        let scratch = tempfile::tempdir().unwrap();
        let prefix = scratch.path().join("prefix");
        std::fs::create_dir_all(prefix.join("share/lycoris")).unwrap();
        std::fs::write(scratch.path().join("victim"), "keep").unwrap();
        std::fs::write(prefix.join(MANIFEST), "file ../victim\n").unwrap();
        assert!(uninstall_tree(&prefix).is_err());
        assert!(scratch.path().join("victim").is_file());
    }
}
