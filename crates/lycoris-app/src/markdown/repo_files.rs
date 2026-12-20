//! Images a repository's own Markdown files point at by path (`![logo](docs/logo.png)`,
//! `<img src="./assets/icon.svg" width="80">`, a `<picture>`'s `srcset`), read from the
//! clone at the commit the file was read from.
//!
//! github.com shows a README's relative images from the same commit and folder as the
//! README itself; the Code screen does the same without asking anything of the network:
//! [`RepositoryFiles`] names the clone, the commit and the Markdown file's folder, and
//! [`RepositoryFiles::resolve`] turns what the text wrote into a path in that commit,
//! following github.com's rules:
//!
//! - a path is relative to the Markdown file's folder (`./a.png`, `a.png`, `../a.png`);
//! - a path that starts with `/` is relative to the repository's root;
//! - a query or fragment (`?raw=true`, `#gh-dark-mode-only`) is not part of the path, and
//!   `%XX` escapes are decoded (`my%20logo.png`);
//! - anything with a protocol (`data:`, `file:`), a `//host` address, or a path that climbs
//!   above the root resolves to nothing and keeps its alt text.
//!
//! Links follow the same rules ([`RepositoryFiles::open_link`]): `[guide](docs/guide.md)`,
//! `[docs](docs/)` or `[top](../)` open that file or folder in the Code screen at the same
//! commit, as github.com opens them at the same ref, and a `#L12` (or `#L12-L20`) after a
//! file's path opens it at that line. A link that is only a fragment (`#install`) is the
//! view's to scroll to; anything with a protocol or a host stays a web link.
//!
//! The bytes go through the media pipeline (`images::provide`): the same signature checks,
//! size limits and memory budget as any other image, read at most
//! [`MAX_IMAGE_BYTES`](lycoris_github::MAX_IMAGE_BYTES) of the blob, off the UI thread, and
//! only once the image's place is painted on screen.
//!
//! # Threading
//!
//! [`RepositoryFiles::read`] blocks (an object read); call it from the background executor.

use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use lycoris_git::{FileSource, Oid, Repository};
use lycoris_github::MAX_IMAGE_BYTES;

use super::sources::percent_decoded;
use crate::browse::OpenCode;

/// Where the relative image paths of one Markdown file of a clone resolve: the clone, the
/// commit the file was read from and the folder that holds it. Cheap to clone.
#[derive(Clone)]
pub struct RepositoryFiles {
    repository: Arc<Repository>,
    commit: Oid,
    /// The Markdown file's folder, relative to the root, without a trailing `/` (empty for
    /// the root).
    folder: String,
}

impl std::fmt::Debug for RepositoryFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryFiles")
            .field("work_dir", &self.repository.work_dir())
            .field("commit", &self.commit)
            .field("folder", &self.folder)
            .finish()
    }
}

impl PartialEq for RepositoryFiles {
    fn eq(&self, other: &Self) -> bool {
        self.repository.work_dir() == other.repository.work_dir()
            && self.commit == other.commit
            && self.folder == other.folder
    }
}

impl Eq for RepositoryFiles {}

impl RepositoryFiles {
    /// The images of the Markdown file at `file` (relative to the root, as git names it) in
    /// `commit` of `repository`.
    pub fn new(repository: Arc<Repository>, commit: Oid, file: &[u8]) -> Self {
        Self {
            repository,
            commit,
            folder: folder_of(&file.to_str_lossy()),
        }
    }

    /// The path in the commit that the image written as `written` names (module docs), or
    /// `None` when it names no file of the repository.
    pub(crate) fn resolve(&self, written: &str) -> Option<String> {
        resolve(&self.folder, written)
    }

    /// What a click on a link written as `written` opens: the file or folder it names in
    /// this commit (the root for `/`), at the line of a `#L12` fragment (module docs). `None`
    /// for a web address, a fragment alone, or a path above the root.
    pub(crate) fn open_link(&self, written: &str) -> Option<OpenCode> {
        let written = written.trim();
        let (path, fragment) = match written.split_once('#') {
            Some((path, fragment)) => (path, Some(fragment)),
            None => (written, None),
        };
        let (path, _) = place(&self.folder, path.split('?').next().unwrap_or_default())?;
        Some(OpenCode {
            repo_path: self.repository.work_dir().to_owned(),
            rev: Some(self.commit.to_string()),
            path: BString::from(path),
            line: fragment.and_then(line_of),
        })
    }

    /// The key the media pipeline keeps the file at `path` under: the clone, the commit and
    /// the path, so the same file of two clones or two commits is two images.
    pub(crate) fn key(&self, path: &str) -> String {
        format!(
            "repository-file:{}:{}:{path}",
            self.repository.work_dir().display(),
            self.commit
        )
    }

    /// The bytes of the file at `path` in the commit, or `None` when it is missing, not a
    /// file, or larger than the pipeline takes. Blocks: call it on the background executor.
    pub(crate) fn read(&self, path: &str) -> Option<Vec<u8>> {
        let file = self
            .repository
            .read_file_within(
                FileSource::Commit(self.commit),
                BString::from(path).as_bstr(),
                MAX_IMAGE_BYTES,
            )
            .ok()?;
        file.bytes
    }
}

/// The folder of the file at `file` (relative to the root), without a trailing `/`.
fn folder_of(file: &str) -> String {
    file.rsplit_once('/')
        .map_or(String::new(), |(folder, _)| folder.to_owned())
}

/// The path, relative to the repository's root, of the file that `written` names when
/// written in a Markdown file in `folder` (module docs), or `None` (a folder too).
fn resolve(folder: &str, written: &str) -> Option<String> {
    let written = written.trim();
    let path = written.split(['?', '#']).next().unwrap_or_default();
    place(folder, path)
        .filter(|(path, folder)| !path.is_empty() && !folder)
        .map(|(path, _)| path)
}

/// The path, relative to the repository's root, of the file or folder that `path` (without
/// query or fragment) names when written in a Markdown file in `folder` (`""` for the root),
/// and whether it was written as a folder (a trailing `/`); `None` for an address with a
/// protocol or host, or a path above the root.
fn place(folder: &str, path: &str) -> Option<(String, bool)> {
    let path = path.trim();
    if path.is_empty() || path.starts_with("//") || has_protocol(path) || path.contains('\\') {
        return None;
    }
    let path = percent_decoded(path);
    let (start, rest) = match path.strip_prefix('/') {
        Some(rest) => ("", rest),
        None => (folder, path.as_str()),
    };
    let mut parts: Vec<&str> = start.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some((parts.join("/"), rest.ends_with('/')))
}

/// The line a file link's fragment names: `L12`, or the first line of `L12-L20`.
fn line_of(fragment: &str) -> Option<u32> {
    let digits = fragment.strip_prefix('L')?;
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok().filter(|line| *line > 0)
}

/// Whether `path` starts with a protocol (`data:`, `file:`, `C:`): a `:` with no `/`
/// before it, as GitHub's sanitizer reads one.
fn has_protocol(path: &str) -> bool {
    path.split_once(':')
        .is_some_and(|(protocol, _)| !protocol.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_against_the_files_folder_as_github_resolves_them() {
        for (folder, written, path) in [
            // The T3 Code README's own images.
            (
                "",
                "./assets/prod/t3-black-web-icon-192x192.png",
                "assets/prod/t3-black-web-icon-192x192.png",
            ),
            ("", "./.github/readme/hero.webp", ".github/readme/hero.webp"),
            ("", "docs/logo.svg", "docs/logo.svg"),
            ("docs", "img/a.png", "docs/img/a.png"),
            ("docs/guide", "../shot.png", "docs/shot.png"),
            ("docs/guide", "./../../logo.png", "logo.png"),
            ("docs", "/assets/logo.png", "assets/logo.png"),
            (".github", "../.github/banner.png", ".github/banner.png"),
            ("", "docs/a.png?raw=true", "docs/a.png"),
            ("", "logo.svg#gh-dark-mode-only", "logo.svg"),
            ("", "my%20logo.png", "my logo.png"),
            ("", "  spaced.png  ", "spaced.png"),
            ("", "a//b/./c.png", "a/b/c.png"),
        ] {
            assert_eq!(
                resolve(folder, written).as_deref(),
                Some(path),
                "{written} in {folder:?}"
            );
        }
    }

    #[test]
    fn what_names_no_file_of_the_repository_resolves_to_nothing() {
        for (folder, written) in [
            ("", ""),
            ("", "#section"),
            ("", "?raw=true"),
            ("", "../outside.png"),
            ("docs", "../../outside.png"),
            ("", "data:image/png;base64,AAAA"),
            ("", "file:///etc/passwd"),
            ("", "javascript:alert(1)"),
            ("", "//example.com/a.png"),
            ("", "https://example.com/a.png"),
            ("", "C:\\images\\a.png"),
            ("", "docs/"),
            ("", "/"),
        ] {
            assert_eq!(resolve(folder, written), None, "{written:?} in {folder:?}");
        }
    }

    #[test]
    fn links_name_files_and_folders_as_github_opens_them() {
        for (folder, written, path) in [
            ("", "docs/guide.md", Some(("docs/guide.md", false))),
            ("docs", "guide.md", Some(("docs/guide.md", false))),
            ("docs", "./", Some(("docs", true))),
            ("docs", "..", Some(("", false))),
            ("docs/a", "../../", Some(("", true))),
            ("", "/", Some(("", false))),
            ("", "src/", Some(("src", true))),
            ("docs", "/src/lib.rs", Some(("src/lib.rs", false))),
            ("", "my%20notes.md", Some(("my notes.md", false))),
            ("", "../outside.md", None),
            ("", "https://example.com/a.md", None),
            ("", "mailto:a@example.com", None),
            ("", "//example.com/a.md", None),
            ("", "", None),
        ] {
            assert_eq!(
                place(folder, written)
                    .as_ref()
                    .map(|(path, folder)| (path.as_str(), *folder)),
                path,
                "{written} in {folder:?}"
            );
        }
        for (fragment, line) in [
            ("L12", Some(12)),
            ("L12-L20", Some(12)),
            ("L0", None),
            ("install", None),
            ("L", None),
        ] {
            assert_eq!(line_of(fragment), line, "{fragment}");
        }
    }

    /// A link opens only what the commit holds: no spelling of `..` climbs out of the
    /// repository, however deep the file or however the dots are escaped.
    #[test]
    fn a_link_cannot_climb_above_the_repository_root() {
        for (folder, written) in [
            ("", ".."),
            ("", "../"),
            ("", "./../README.md"),
            ("docs", "../../README.md"),
            ("docs/guide", "../../../etc/passwd"),
            ("docs", "a/../../../x.md"),
            ("docs", "/../x.md"),
            ("docs", "%2e%2e/%2e%2e/x.md"),
            ("docs", "..%2F..%2Fx.md"),
            ("docs", "../..//x.md#L3"),
        ] {
            let path = written.split('#').next().unwrap_or_default();
            assert_eq!(place(folder, path), None, "{written:?} in {folder:?}");
            assert_eq!(resolve(folder, written), None, "{written:?} in {folder:?}");
        }
        // Climbing back down after reaching the root is still inside.
        assert_eq!(
            place("docs", "../docs/../src/lib.rs"),
            Some(("src/lib.rs".to_owned(), false))
        );
    }

    #[test]
    fn the_folder_is_the_markdown_files_parent() {
        assert_eq!(folder_of("README.md"), "");
        assert_eq!(folder_of("docs/guide/README.md"), "docs/guide");
        assert_eq!(
            resolve(&folder_of(".github/README.md"), "../assets/a.png").as_deref(),
            Some("assets/a.png")
        );
    }
}
