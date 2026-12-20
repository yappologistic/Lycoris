//! Detecting the installed git and enforcing the minimum version.

use std::fmt;
use std::path::Path;

use super::{GitCommand, GitEnv, Interrupt};
use crate::GitError;

/// A git version, compared numerically (`2.41.0 < 2.43.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitVersion {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version (0 when git prints only two components).
    pub patch: u32,
}

impl GitVersion {
    /// A version from its components.
    pub const fn new(major: u32, minor: u32, patch: u32) -> GitVersion {
        GitVersion {
            major,
            minor,
            patch,
        }
    }

    /// Parses the output of `git version` (`git version 2.56.1`, `git version 2.39.5 (Apple
    /// Git-154)`, `git version 2.47.0.rc1`, `git version 2.45.2.windows.1`).
    pub fn parse(output: &str) -> Option<GitVersion> {
        let version = output.trim().strip_prefix("git version ")?;
        let mut parts = version
            .split(|ch: char| ch == '.' || ch.is_whitespace())
            .map(str::parse::<u32>);
        let major = parts.next()?.ok()?;
        let minor = parts.next()?.ok()?;
        // A missing or non-numeric third component (`rc1`) counts as patch 0.
        let patch = parts.next().and_then(Result::ok).unwrap_or(0);
        Some(GitVersion::new(major, minor, patch))
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The oldest git Lycoris supports: `fetch --porcelain`, `%(ahead-behind:)` and the
/// `password_expiry_utc` credential attribute arrived in 2.41.
pub const MIN_GIT: GitVersion = GitVersion::new(2, 41, 0);

/// Runs `git version` and checks it against [`MIN_GIT`].
///
/// Returns [`GitError::GitNotFound`] when no git is on `PATH` and [`GitError::GitTooOld`] for
/// an older version, so the first-run screen can explain either.
pub fn git_version(env: &GitEnv) -> Result<GitVersion, GitError> {
    let output = GitCommand::new(Path::new("/"))
        .arg("version")
        .env(env)
        .run(&Interrupt::new())
        .map_err(|error| match error {
            GitError::Spawn { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                GitError::GitNotFound
            }
            other => other,
        })?
        .ensure_success()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let found = GitVersion::parse(&text).ok_or_else(|| GitError::Parse {
        command: output.command.clone(),
        detail: format!("unrecognised version string {:?}", text.trim()),
    })?;
    check_version(found)
}

fn check_version(found: GitVersion) -> Result<GitVersion, GitError> {
    if found < MIN_GIT {
        return Err(GitError::GitTooOld {
            found,
            required: MIN_GIT,
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_distribution_version_strings() {
        let cases = [
            ("git version 2.56.1\n", Some(GitVersion::new(2, 56, 1))),
            (
                "git version 2.39.5 (Apple Git-154)",
                Some(GitVersion::new(2, 39, 5)),
            ),
            ("git version 2.47.0.rc1", Some(GitVersion::new(2, 47, 0))),
            (
                "git version 2.45.2.windows.1",
                Some(GitVersion::new(2, 45, 2)),
            ),
            ("git version 3.0", Some(GitVersion::new(3, 0, 0))),
            ("hub version 2.14.2", None),
            ("git version x.y", None),
        ];
        for (text, expected) in cases {
            assert_eq!(GitVersion::parse(text), expected, "{text}");
        }
    }

    #[test]
    fn versions_below_the_minimum_are_refused() {
        assert!(matches!(
            check_version(GitVersion::new(2, 40, 9)),
            Err(GitError::GitTooOld { found, required }) if found == GitVersion::new(2, 40, 9) && required == MIN_GIT
        ));
        assert_eq!(check_version(MIN_GIT).ok(), Some(MIN_GIT));
        assert_eq!(
            check_version(GitVersion::new(3, 0, 0)).ok(),
            Some(GitVersion::new(3, 0, 0))
        );
    }
}
