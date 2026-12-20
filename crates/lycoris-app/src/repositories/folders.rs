//! Where new repositories go: the clone folder (`git.clone_folder`, default `~/Desktop`),
//! remembered as the last folder a clone or a new repository went into.
//!
//! A path typed into the clone or create dialog expands a leading `~` and is taken relative to
//! the clone folder, never to the process's working directory ([`destination`]).
//!
//! The home directory comes from the git environment every repository opens with when that
//! environment sets `HOME` (tests use a fixture home), else from the operating system, so a
//! test never resolves `~` to the real home.

use std::path::{Path, PathBuf};

use gpui::App;

use crate::AppState;

/// The user's home directory, when there is one.
pub(crate) fn home_dir(cx: &App) -> Option<PathBuf> {
    let workspace = AppState::global(cx).workspace.read(cx);
    match workspace.services().options.env.var("HOME") {
        Some(Some(home)) => Some(PathBuf::from(home)),
        _ => std::env::home_dir(),
    }
}

/// The folder clones and new repositories are offered in.
pub(crate) fn clone_folder(cx: &App) -> PathBuf {
    let state = AppState::global(cx);
    let settings = state.settings.read(cx).settings();
    match home_dir(cx) {
        Some(home) => settings.git.clone_folder_path(&home),
        None => PathBuf::from(&settings.git.clone_folder),
    }
}

/// Remembers `folder` as the clone folder, written with a leading `~/` when it is inside the
/// home directory so the setting stays readable and portable.
pub(crate) fn remember_clone_folder(folder: &Path, cx: &mut App) {
    let value = home_dir(cx).map_or_else(
        || folder.to_string_lossy().into_owned(),
        |home| shown_path(folder, &home),
    );
    let settings = AppState::global(cx).settings.clone();
    if settings.read(cx).settings().git.clone_folder == value {
        return;
    }
    settings.update(cx, |settings, cx| {
        settings.update(|settings| settings.git.clone_folder = value, cx);
    });
}

/// `path` as the user reads it: `~/…` inside `home`, unchanged elsewhere.
pub(crate) fn shown_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Where a new repository goes for `text` typed into a dialog's path field: see
/// [`typed_path`], relative to the clone folder.
pub(crate) fn destination(text: &str, cx: &App) -> PathBuf {
    typed_path(text, home_dir(cx).as_deref(), &clone_folder(cx))
}

/// `text` typed into a path field of a dialog about the folder `base`: a leading `~` is the
/// home directory and a relative path is taken relative to `base` (a worktree's new place,
/// relative to where it is now).
pub(crate) fn destination_in(text: &str, base: &Path, cx: &App) -> PathBuf {
    typed_path(text, home_dir(cx).as_deref(), base)
}

/// `text` typed into a path field, with a leading `~` expanded to `home` and a relative path
/// taken relative to `base`.
fn typed_path(text: &str, home: Option<&Path>, base: &Path) -> PathBuf {
    let text = text.trim();
    let path = match (text.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_owned(),
        (Some(rest), Some(home)) if rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    };
    if path.is_relative() {
        base.join(path)
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_inside_home_are_shown_with_a_tilde() {
        let home = Path::new("/home/ada");
        assert_eq!(
            shown_path(Path::new("/home/ada/Desktop/x"), home),
            "~/Desktop/x"
        );
        assert_eq!(shown_path(Path::new("/home/ada"), home), "~");
        assert_eq!(shown_path(Path::new("/srv/code"), home), "/srv/code");
        // A sibling whose name starts like the home folder is not inside it.
        assert_eq!(shown_path(Path::new("/home/adam/x"), home), "/home/adam/x");
    }

    #[test]
    fn typed_tildes_expand_to_home() {
        let (home, base) = (Path::new("/home/ada"), Path::new("/srv/code"));
        assert_eq!(
            typed_path(" ~/Desktop ", Some(home), base),
            Path::new("/home/ada/Desktop")
        );
        assert_eq!(typed_path("~", Some(home), base), Path::new("/home/ada"));
        assert_eq!(typed_path("/abs", Some(home), base), Path::new("/abs"));
    }

    #[test]
    fn typed_relative_paths_go_into_the_base_folder() {
        let (home, base) = (Path::new("/home/ada"), Path::new("/srv/code"));
        assert_eq!(
            typed_path("lycoris", Some(home), base),
            Path::new("/srv/code/lycoris")
        );
        assert_eq!(
            typed_path("work/notes", Some(home), base),
            Path::new("/srv/code/work/notes")
        );
        // Only `~` and `~/` name the home folder; without a home there is nothing to expand.
        assert_eq!(
            typed_path("~other/x", Some(home), base),
            Path::new("/srv/code/~other/x")
        );
        assert_eq!(typed_path("~/x", None, base), Path::new("/srv/code/~/x"));
    }
}
