//! A `PATH` for tests that must control which programs git finds: with a stand-in for
//! `git-lfs`, or provably without one.
//!
//! [`ToolPath`] is a temporary directory of symlinks to the real `git`, `sh` and the few
//! standard tools hooks and filters use, looked up once on the test process's own `PATH`.
//! Nothing else is reachable through it, so a `git-lfs` installed on the developer's machine
//! cannot leak into a test that says it is missing, and a machine without one (most of them)
//! can still test what happens when it is there.
//!
//! # The stand-in
//!
//! [`ToolPath::with_fake_git_lfs`] adds a small shell script named `git-lfs` that implements
//! only what the app relies on, with the real tool's observable effects:
//!
//! | Command | Effect |
//! |---|---|
//! | `version` | prints a version line, exits 0 |
//! | `install --local` | writes a `pre-push` hook that calls `git lfs pre-push`, sets `filter.lfs.{clean,smudge,required}` in the repository's own config; refuses (exit 2, "Hook already exists: pre-push") when another `pre-push` hook is there |
//! | `clean -- <path>` | replaces stdin with an LFS pointer (spec v1: `version`, `oid sha256:`, `size`) |
//! | `smudge -- <path>` | passes stdin through |
//! | `pre-push` | accepts every push |
//!
//! It is not a test of git-lfs: tests assert what Lycoris does around it (what it runs, what
//! it writes, what git then stores).

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// The programs a [`ToolPath`] links from the real `PATH` (those that exist).
const PROGRAMS: &[&str] = &[
    "git",
    "sh",
    "cat",
    "chmod",
    "cut",
    "grep",
    "mkdir",
    "printf",
    "rm",
    "sed",
    "sha256sum",
    "tr",
    "wc",
];

/// The stand-in `git-lfs` (module docs).
const FAKE_GIT_LFS: &str = r#"#!/bin/sh
# Test stand-in for git-lfs: the parts of its command line the app relies on.
set -e
case "$1" in
version)
    echo "git-lfs/3.7.0 (test stand-in)"
    ;;
install)
    if [ "$2" != "--local" ]; then
        echo "git-lfs stand-in: only 'install --local' is supported" >&2
        exit 2
    fi
    hooks=$(git rev-parse --git-path hooks)
    if [ -e "$hooks/pre-push" ] && ! grep -q "git lfs" "$hooks/pre-push"; then
        printf 'Hook already exists: pre-push\n\n' >&2
        cat "$hooks/pre-push" >&2
        printf '\nTo resolve this, either:\n  1: run `git lfs update --manual` for instructions on how to merge hooks.\n  2: run `git lfs update --force` to overwrite your hook.\n' >&2
        exit 2
    fi
    mkdir -p "$hooks"
    printf '#!/bin/sh\ncommand -v git-lfs >/dev/null 2>&1 || { printf >&2 "git-lfs was not found on your path.\\n"; exit 2; }\ngit lfs pre-push "$@"\n' > "$hooks/pre-push"
    chmod +x "$hooks/pre-push"
    git config --local filter.lfs.clean "git-lfs clean -- %f"
    git config --local filter.lfs.smudge "git-lfs smudge -- %f"
    git config --local filter.lfs.required true
    echo "Updated Git hooks."
    echo "Git LFS initialized."
    ;;
clean)
    # $3 is the path; its size comes from the file so stdin is read once.
    oid=$(sha256sum | cut -d' ' -f1)
    size=$(wc -c < "$3" | tr -d ' ')
    printf 'version https://git-lfs.github.com/spec/v1\noid sha256:%s\nsize %s\n' "$oid" "$size"
    ;;
smudge)
    cat
    ;;
pre-push)
    cat > /dev/null
    ;;
*)
    echo "git-lfs stand-in: unsupported command '$1'" >&2
    exit 2
    ;;
esac
"#;

/// A directory to use as the whole `PATH` of a test's git commands (module docs). Removed
/// when dropped.
#[derive(Debug)]
pub struct ToolPath {
    dir: tempfile::TempDir,
}

impl ToolPath {
    /// git and the standard tools, and no `git-lfs`.
    pub fn without_git_lfs() -> ToolPath {
        let dir = tempfile::tempdir().expect("cannot create a tool directory");
        for program in PROGRAMS {
            if let Some(real) = find_on_path(program) {
                std::os::unix::fs::symlink(&real, dir.path().join(program))
                    .unwrap_or_else(|error| panic!("cannot link {}: {error}", real.display()));
            }
        }
        assert!(
            dir.path().join("git").exists(),
            "git must be on PATH to run the tests"
        );
        ToolPath { dir }
    }

    /// git, the standard tools and the stand-in `git-lfs`.
    pub fn with_fake_git_lfs() -> ToolPath {
        let tools = ToolPath::without_git_lfs();
        let script = tools.dir.path().join("git-lfs");
        std::fs::write(&script, FAKE_GIT_LFS).expect("cannot write the git-lfs stand-in");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("cannot make the git-lfs stand-in executable");
        tools
    }

    /// The directory itself.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The value for `PATH`: this directory alone.
    pub fn path_var(&self) -> OsString {
        self.dir.path().as_os_str().to_owned()
    }
}

/// The first executable named `program` on the test process's `PATH`.
fn find_on_path(program: &str) -> Option<PathBuf> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the fixture must find the real programs it links, wherever this machine keeps them"
    )]
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}
