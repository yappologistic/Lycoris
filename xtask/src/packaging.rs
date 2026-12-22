//! The distribution packages under `packaging/`: prepared here, published by hand.
//!
//! - `packaging/arch/lycoris/PKGBUILD` builds a release's source archive;
//! - `packaging/arch/lycoris-bin/PKGBUILD` unpacks the archive of `cargo xtask dist`.
//!
//! What they repeat from elsewhere must not drift: `cargo xtask tidy` compares their version
//! with the workspace's ([`check_version`]), and the tests here run each file's own
//! `package()` and compare what it installs with [`crate::install::entries`].

use std::path::Path;

use anyhow::Context as _;

/// The package files, relative to the workspace root.
const PKGBUILDS: &[&str] = &[
    "packaging/arch/lycoris/PKGBUILD",
    "packaging/arch/lycoris-bin/PKGBUILD",
];

/// Adds a problem for each package file under `root` that is not at the workspace's version.
pub(crate) fn check(root: &Path, problems: &mut Vec<String>) -> anyhow::Result<()> {
    let version = crate::dist::package_version(root)?;
    for shown in PKGBUILDS {
        let text = std::fs::read_to_string(root.join(shown))
            .with_context(|| format!("reading {shown}"))?;
        check_version(shown, &text, &version, problems);
    }
    Ok(())
}

fn check_version(shown: &str, text: &str, version: &str, problems: &mut Vec<String>) {
    let packaged = text.lines().find_map(|line| line.strip_prefix("pkgver="));
    if packaged != Some(version) {
        problems.push(format!(
            "{shown}: pkgver is {}, but the workspace's version is {version}; set it, and \
             pkgrel to 1",
            packaged.unwrap_or("missing")
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_package_at_another_version_is_reported() {
        let problems = |text: &str| {
            let mut problems = Vec::new();
            check_version("PKGBUILD", text, "1.2.0", &mut problems);
            problems
        };
        assert_eq!(problems("pkgname=x\npkgver=1.2.0\n"), Vec::<String>::new());
        assert!(problems("pkgver=1.1.0\n")[0].contains("pkgver is 1.1.0"));
        assert!(problems("pkgname=x\n")[0].contains("missing"));
    }

    /// The program needs the same things however it was built.
    #[test]
    fn both_packages_name_the_same_dependencies() {
        let list = |shown: &str, name: &str| {
            let text = std::fs::read_to_string(crate::workspace_root().join(shown)).unwrap();
            let (_, rest) = text.split_once(&format!("\n{name}=(\n")).unwrap();
            rest.split_once("\n)\n").unwrap().0.to_owned()
        };
        for name in ["depends", "optdepends"] {
            assert_eq!(list(PKGBUILDS[0], name), list(PKGBUILDS[1], name), "{name}");
        }
    }

    /// Path below `/usr`, contents and mode of each installed file.
    type Installed = Vec<(PathBuf, Vec<u8>, u32)>;

    /// What `package()` of the package file `shown` installs from `sources`.
    fn package(shown: &str, sources: &Path) -> Installed {
        let staging = tempfile::tempdir().unwrap();
        let script = "set -eu; source \"$1\"; srcdir=$2 pkgdir=$3; cd \"$srcdir\"; package";
        let output = crate::command("bash")
            .args(["--noprofile", "--norc", "-c", script, "bash"])
            .arg(crate::workspace_root().join(shown))
            .args([sources, staging.path()])
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{shown}: {errors}");
        let usr = staging.path().join("usr");
        let mut files: Installed = crate::install::files_under(&usr)
            .unwrap()
            .into_iter()
            .map(|path| {
                let mode = path.metadata().unwrap().permissions().mode() & 0o777;
                let contents = std::fs::read(&path).unwrap();
                (path.strip_prefix(&usr).unwrap().to_owned(), contents, mode)
            })
            .collect();
        files.sort();
        assert_eq!(
            std::fs::read_dir(staging.path()).unwrap().count(),
            1,
            "{shown} installs only below /usr"
        );
        files
    }

    /// What `cargo xtask install` puts below its prefix, with `binary` as the program.
    fn expected(binary: &Path) -> Installed {
        crate::install::entries(&crate::workspace_root(), binary)
            .unwrap()
            .into_iter()
            .map(|entry| {
                let mode = if entry.executable { 0o755 } else { 0o644 };
                (entry.dest, std::fs::read(entry.source).unwrap(), mode)
            })
            .collect()
    }

    /// Compares without printing the contents of a binary or an icon.
    fn assert_same(shown: &str, installed: &Installed, expected: &Installed) {
        let names = |files: &Installed| -> Vec<(PathBuf, u32)> {
            files
                .iter()
                .map(|(path, _, mode)| (path.clone(), *mode))
                .collect()
        };
        assert_eq!(names(installed), names(expected), "{shown}");
        for (left, right) in installed.iter().zip(expected) {
            assert!(left.1 == right.1, "{shown}: {} differs", left.0.display());
        }
    }

    #[test]
    fn the_source_package_installs_what_xtask_install_does() {
        let root = crate::workspace_root();
        let version = crate::dist::package_version(&root).unwrap();
        let sources = tempfile::tempdir().unwrap();
        let tree = sources.path().join(format!("Lycoris-{version}"));
        let binary = tree.join("target/release/lycoris");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"\x7fELF binary").unwrap();
        for name in ["assets", "LICENSE", "THIRD-PARTY-NOTICES"] {
            symlink(root.join(name), tree.join(name)).unwrap();
        }
        let shown = PKGBUILDS[0];
        assert_same(shown, &package(shown, sources.path()), &expected(&binary));
    }

    #[test]
    fn the_prebuilt_package_installs_what_xtask_install_does() {
        let root = crate::workspace_root();
        let version = crate::dist::package_version(&root).unwrap();
        let sources = tempfile::tempdir().unwrap();
        let binary = sources.path().join("lycoris");
        std::fs::write(&binary, b"\x7fELF binary").unwrap();
        // The archive `cargo xtask dist` makes, unpacked as makepkg does.
        let entries = crate::install::entries(&root, &binary).unwrap();
        let name = crate::dist::archive_name(&version);
        let archive = crate::dist::pack(&entries, sources.path(), &name, &root).unwrap();
        let unpacked = crate::command("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(sources.path())
            .status()
            .unwrap();
        assert!(unpacked.success());
        let shown = PKGBUILDS[1];
        assert_same(shown, &package(shown, sources.path()), &expected(&binary));
    }
}
