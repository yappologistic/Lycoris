//! `cargo xtask dist`: builds the release binary and packs the installable tarball.
//!
//! Output: `target/dist/lycoris-<version>-x86_64-linux.tar.gz`, holding one directory named
//! like the archive whose contents are the install-prefix tree of [`crate::install::entries`]
//! (`bin/lycoris`, `share/applications/…`, `share/icons/hicolor/…`, `share/metainfo/…`,
//! `share/licenses/lycoris/…`). Unpacking it into a prefix with `--strip-components=1`
//! installs Lycoris; `cargo xtask install` copies the same tree.
//!
//! Before packing, the desktop entry and the `AppStream` metainfo are checked with
//! `desktop-file-validate` and `appstreamcli validate --no-net` when those tools are
//! installed (they are skipped with a message otherwise), and `THIRD-PARTY-NOTICES` must be
//! current. The archive is reproducible: entries are sorted, owned by root and dated from
//! the last commit.
//!
//! The release build honours the usual cargo environment (`CARGO_BUILD_JOBS`,
//! `CARGO_TARGET_DIR`) and the niceness it is started with.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;

use crate::install::{APP_ID, Entry};

/// The platform suffix of the archive name.
const PLATFORM: &str = "x86_64-linux";

/// Runs the command.
pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    ensure!(args.is_empty(), "usage: cargo xtask dist");
    crate::licenses::run(root, &["--check".to_owned()])?;
    validate_metadata(root)?;
    let version = package_version(root)?;
    let binary = build_release(root)?;
    let entries = crate::install::entries(root, &binary)?;
    let out_dir = target_dir(root).join("dist");
    let archive = pack(&entries, &out_dir, &archive_name(&version), root)?;
    let size = std::fs::metadata(&binary)?.len();
    println!(
        "dist: {} (binary {}.{:02} MB)",
        archive.display(),
        size / 1_000_000,
        size % 1_000_000 / 10_000
    );
    Ok(())
}

/// The archive's name without its extension, and the name of the directory in it.
pub(crate) fn archive_name(version: &str) -> String {
    format!("lycoris-{version}-{PLATFORM}")
}

/// Builds `lycoris` with the release profile from the locked dependencies and returns the
/// executable's path, as cargo reports it.
pub(crate) fn build_release(root: &Path) -> anyhow::Result<PathBuf> {
    let output = crate::command("cargo")
        .current_dir(root)
        .args([
            "build",
            "--release",
            "--locked",
            "--package",
            "lycoris-app",
            "--bin",
            "lycoris",
        ])
        .args(["--message-format", "json-render-diagnostics"])
        .stderr(std::process::Stdio::inherit())
        .output()
        .context("running cargo build")?;
    ensure!(output.status.success(), "the release build failed");
    executable_from_messages(&String::from_utf8_lossy(&output.stdout))
        .context("cargo did not report the lycoris executable")
}

/// The `executable` of the `lycoris` binary target among cargo's JSON messages.
fn executable_from_messages(messages: &str) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Message {
        reason: String,
        target: Option<Target>,
        executable: Option<PathBuf>,
    }
    #[derive(Deserialize)]
    struct Target {
        name: String,
    }
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Message>(line).ok())
        .filter(|m| m.reason == "compiler-artifact")
        .filter(|m| m.target.as_ref().is_some_and(|t| t.name == "lycoris"))
        .find_map(|m| m.executable)
}

/// The cargo target directory: `CARGO_TARGET_DIR` or `<root>/target`.
fn target_dir(root: &Path) -> PathBuf {
    crate::install::env("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

/// The workspace version (`[workspace.package] version` in the root manifest).
pub(crate) fn package_version(root: &Path) -> anyhow::Result<String> {
    let text = std::fs::read_to_string(root.join("Cargo.toml")).context("reading Cargo.toml")?;
    let manifest: toml::Table = text.parse().context("parsing Cargo.toml")?;
    manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .context("no [workspace.package] version")
}

/// The version of the newest `<release>` in the metainfo file (releases are listed newest
/// first, as `AppStream` requires).
pub(crate) fn newest_release(metainfo: &str) -> Option<&str> {
    let start = metainfo.find("<release ")?;
    let rest = metainfo.get(start..)?;
    let value = rest.get(rest.find("version=\"")? + "version=\"".len()..)?;
    value.get(..value.find('"')?)
}

/// Runs the freedesktop validators that are installed over the desktop entry and the
/// metainfo, and checks that the metainfo's newest release is the package version.
pub(crate) fn validate_metadata(root: &Path) -> anyhow::Result<()> {
    let linux = root.join("assets/linux");
    let desktop = linux.join(format!("{APP_ID}.desktop"));
    let metainfo = linux.join(format!("{APP_ID}.metainfo.xml"));
    let version = package_version(root)?;
    let text = std::fs::read_to_string(&metainfo).context("reading the metainfo")?;
    ensure!(
        newest_release(&text) == Some(version.as_str()),
        "the newest <release> in {} must be the package version {version}",
        metainfo.display()
    );
    let checks: [(&str, Vec<&std::ffi::OsStr>); 2] = [
        ("desktop-file-validate", vec![desktop.as_os_str()]),
        (
            "appstreamcli",
            vec![
                "validate".as_ref(),
                "--no-net".as_ref(),
                // The homepage URL waits for publication;
                // drop this override when the metainfo gains its `<url>`.
                "--override=url-homepage-missing=info".as_ref(),
                metainfo.as_os_str(),
            ],
        ),
    ];
    for (tool, args) in checks {
        if !crate::install::in_path(tool) {
            println!("dist: {tool} not installed; skipped its check");
            continue;
        }
        let output = crate::command(tool)
            .args(&args)
            .output()
            .with_context(|| format!("running {tool}"))?;
        if !output.status.success() {
            bail!(
                "{tool} rejected the metadata:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    Ok(())
}

/// Copies `entries` into `out_dir/<name>/` and packs that directory as
/// `out_dir/<name>.tar.gz`, replacing earlier output of the same name. Returns the archive.
pub(crate) fn pack(
    entries: &[Entry],
    out_dir: &Path,
    name: &str,
    root: &Path,
) -> anyhow::Result<PathBuf> {
    let staging = out_dir.join(name);
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .with_context(|| format!("clearing {}", staging.display()))?;
    }
    crate::install::install_tree(entries, &staging)?;
    // The installer's manifest describes an installation, not the archive.
    let manifest = staging.join("share/lycoris");
    std::fs::remove_dir_all(&manifest).context("removing the install manifest")?;

    let archive = out_dir.join(format!("{name}.tar.gz"));
    let mut tar = crate::command("tar");
    tar.current_dir(out_dir)
        .args(["--sort=name", "--owner=0", "--group=0", "--numeric-owner"])
        .args(["--use-compress-program", "gzip -9n"]);
    if let Some(time) = last_commit_time(root) {
        tar.arg(format!("--mtime=@{time}"));
    }
    let status = tar
        .arg("-cf")
        .arg(&archive)
        .arg(name)
        .status()
        .context("running tar")?;
    ensure!(status.success(), "tar failed");
    std::fs::remove_dir_all(&staging).context("removing the staging directory")?;
    Ok(archive)
}

/// The committer time of `HEAD` as a Unix timestamp, if `root` is a git checkout.
fn last_commit_time(root: &Path) -> Option<String> {
    let output = crate::command("git")
        .current_dir(root)
        .args(["log", "-1", "--format=%ct"])
        .output()
        .ok()?;
    let time = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !time.is_empty()).then_some(time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_archive_holds_the_install_tree_under_one_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let binary = scratch.path().join("lycoris");
        std::fs::write(&binary, b"\x7fELF binary").unwrap();
        let root = crate::workspace_root();
        let entries = crate::install::entries(&root, &binary).unwrap();
        let out = scratch.path().join("dist");
        std::fs::create_dir(&out).unwrap();

        let archive = pack(&entries, &out, "lycoris-1.2.3-x86_64-linux", &root).unwrap();
        assert_eq!(archive, out.join("lycoris-1.2.3-x86_64-linux.tar.gz"));
        assert!(
            !out.join("lycoris-1.2.3-x86_64-linux").exists(),
            "staging is cleaned up"
        );

        let listing = crate::command("tar")
            .arg("-tvzf")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(listing.status.success());
        let listing = String::from_utf8(listing.stdout).unwrap();
        let mut files: Vec<String> = listing
            .lines()
            .filter(|line| line.starts_with('-'))
            .map(|line| line.split_whitespace().last().unwrap().to_owned())
            .collect();
        files.sort();
        let mut expected: Vec<String> = entries
            .iter()
            .map(|e| format!("lycoris-1.2.3-x86_64-linux/{}", e.dest.display()))
            .collect();
        expected.sort();
        assert_eq!(files, expected);
        assert!(
            listing.contains("-rwxr-xr-x 0/0"),
            "the binary is executable and root-owned"
        );
        assert!(!listing.contains("install-manifest"));
    }

    #[test]
    fn cargo_messages_name_the_executable() {
        let messages = concat!(
            r#"{"reason":"compiler-artifact","target":{"name":"lycoris_app"},"executable":null}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"name":"lycoris"},"executable":"/t/release/lycoris"}"#,
            "\n",
            r#"{"reason":"build-finished","success":true}"#,
        );
        assert_eq!(
            executable_from_messages(messages),
            Some(PathBuf::from("/t/release/lycoris"))
        );
        assert_eq!(executable_from_messages(""), None);
    }

    #[test]
    fn newest_release_reads_the_first_release() {
        let xml = r#"<releases>
            <release version="0.2.0" date="2027-01-01"/>
            <release version="0.1.0" date="2026-12-04"/>
        </releases>"#;
        assert_eq!(newest_release(xml), Some("0.2.0"));
        assert_eq!(newest_release("<releases/>"), None);
    }

    /// The desktop entry and the metainfo pass the freedesktop validators (when installed)
    /// and name the same release as the package.
    #[test]
    fn linux_metadata_is_valid() {
        validate_metadata(&crate::workspace_root()).unwrap();
    }

    /// The names in the desktop integration files match the application's own ID, which the
    /// window reports as its Wayland `app_id` and X11 `WM_CLASS`.
    #[test]
    fn desktop_files_use_the_application_id() {
        let root = crate::workspace_root();
        let app = std::fs::read_to_string(root.join("crates/lycoris-app/src/lib.rs")).unwrap();
        assert!(app.contains(&format!("pub const APP_ID: &str = \"{APP_ID}\";")));

        let desktop =
            std::fs::read_to_string(root.join(format!("assets/linux/{APP_ID}.desktop"))).unwrap();
        for line in [
            format!("Icon={APP_ID}"),
            format!("StartupWMClass={APP_ID}"),
            "Exec=lycoris".to_owned(),
        ] {
            assert!(
                desktop.lines().any(|l| l == line),
                "desktop entry lacks `{line}`"
            );
        }
        let metainfo =
            std::fs::read_to_string(root.join(format!("assets/linux/{APP_ID}.metainfo.xml")))
                .unwrap();
        for tag in [
            format!("<id>{APP_ID}</id>"),
            format!("<launchable type=\"desktop-id\">{APP_ID}.desktop</launchable>"),
            "<binary>lycoris</binary>".to_owned(),
        ] {
            assert!(metainfo.contains(&tag), "metainfo lacks `{tag}`");
        }
    }
}
