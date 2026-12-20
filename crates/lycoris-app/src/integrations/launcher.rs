//! Finding installed programs and turning a request ("open this file at line 12") into one
//! process to start. Blocking: everything here runs on the background executor.
//!
//! Programs are looked up on the user's `PATH` by asking `/bin/sh` (`command -v`), so the
//! lookup sees exactly what a launch would; the git environment's `PATH`, when it sets one,
//! replaces it (tests point it at fixture scripts). Every launch runs the resolved absolute
//! path through `ToolCommand::spawn_detached`, with the user's environment and none of the
//! configuration Lycoris passes to its own git runs.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;
use lycoris_git::{GitError, Interrupt, ToolCommand};

use super::catalog::{
    self, EDITORS, KnownEditor, KnownTerminal, TERMINALS, editor_args, terminal_args,
};

/// Why an integration did not start.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// No editor is configured and none of the known ones is installed.
    #[error("no editor found")]
    NoEditor,
    /// No terminal is configured and none of the known ones is installed.
    #[error("no terminal found")]
    NoTerminal,
    /// The configured program is not installed (not on `PATH`).
    #[error("{name} isn't installed")]
    NotInstalled {
        /// The program or editor name, as the user knows it.
        name: String,
    },
    /// `xdg-open` is not installed, so nothing can open a file with its default application.
    #[error("xdg-open isn't installed")]
    NoOpener,
    /// `xdg-open` ran but could not open the file (no application for its type, or the
    /// application failed); `output` is what it printed.
    #[error("no application opened the file")]
    NoApplication {
        /// `xdg-open`'s standard error, trimmed.
        output: String,
    },
    /// Looking up or starting the program failed.
    #[error(transparent)]
    Process(#[from] GitError),
}

/// One process to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Launch {
    /// The program's absolute path.
    pub(crate) program: PathBuf,
    /// Its arguments.
    pub(crate) args: Vec<OsString>,
    /// Its working directory.
    pub(crate) dir: PathBuf,
}

impl Launch {
    /// Starts the process and returns without waiting for it.
    pub(crate) fn spawn(self) -> Result<(), GitError> {
        ToolCommand::new(&self.program)
            .args(&self.args)
            .current_dir(&self.dir)
            .spawn_detached()
    }
}

/// What a launch needs to know, read from the settings and the git environment on the UI
/// thread.
#[derive(Debug, Clone)]
pub(crate) struct Choices {
    /// `integrations.editor`: an editor id, a command template, or empty.
    pub(crate) editor: String,
    /// `integrations.terminal`: a terminal id, a command template, or empty.
    pub(crate) terminal: String,
    /// The `PATH` to search instead of the inherited one, when the git environment sets one.
    pub(crate) search_path: Option<OsString>,
}

/// Installed programs by name, as found on the search path.
#[derive(Debug, Default, Clone)]
pub(crate) struct Installed(HashMap<String, PathBuf>);

impl Installed {
    /// Looks up `names` on `search_path` (or the inherited `PATH`). Names that are not plain
    /// program names (empty, containing `/`, starting with `-`) are skipped.
    pub(crate) fn find<'a>(
        names: impl IntoIterator<Item = &'a str>,
        search_path: Option<&OsStr>,
    ) -> Result<Installed, GitError> {
        let names: Vec<&str> = names
            .into_iter()
            .filter(|name| !name.is_empty() && !name.contains('/') && !name.starts_with('-'))
            .collect();
        if names.is_empty() {
            return Ok(Installed::default());
        }
        // Prints `name<TAB>path` for each name found; `command -v` is POSIX.
        let script = concat!(
            r#"for name do found=$(command -v "$name") && "#,
            r#"printf '%s\t%s\n' "$name" "$found"; done; exit 0"#,
        );
        let mut command = ToolCommand::new("/bin/sh")
            .args(["-c", script, "sh"])
            .args(&names);
        if let Some(path) = search_path {
            command = command.var("PATH", path);
        }
        let output = command.run(&Interrupt::new())?.ensure_success()?;
        let found = output
            .stdout
            .lines()
            .filter_map(|line| {
                let (name, path) = line.to_str().ok()?.split_once('\t')?;
                // `command -v` also names shell builtins and functions; only files count.
                let path = Path::new(path);
                path.is_absolute()
                    .then(|| (name.to_owned(), path.to_owned()))
            })
            .collect();
        Ok(Installed(found))
    }

    /// Every program a launch with `choices` may use: the known editors and terminals, the
    /// file manager's D-Bus client, and the programs of custom templates.
    pub(crate) fn find_for(choices: &Choices) -> Result<Installed, GitError> {
        let custom = [choices.editor.as_str(), choices.terminal.as_str()]
            .into_iter()
            .filter_map(|setting| setting.split_whitespace().next());
        let known = EDITORS
            .iter()
            .flat_map(|editor| editor.programs)
            .chain(TERMINALS.iter().flat_map(|terminal| terminal.programs))
            .copied();
        Installed::find(
            known.chain(custom).chain([FILE_MANAGER_CLIENT]),
            choices.search_path.as_deref(),
        )
    }

    /// The path of `program`: itself when absolute, else where it was found.
    fn resolve(&self, program: &str) -> Option<PathBuf> {
        let path = Path::new(program);
        if path.is_absolute() {
            return path.is_file().then(|| path.to_owned());
        }
        self.0.get(program).cloned()
    }

    /// Whether any of `programs` is installed.
    pub(crate) fn any(&self, programs: &[&str]) -> bool {
        self.first(programs).is_some()
    }

    /// The first installed program of `programs`.
    fn first(&self, programs: &[&str]) -> Option<PathBuf> {
        programs.iter().find_map(|program| self.resolve(program))
    }
}

/// The program that asks the file manager to show a file over D-Bus.
pub(crate) const FILE_MANAGER_CLIENT: &str = "gdbus";

/// The process that opens `path` (at `line`) in the configured or first installed editor.
pub(crate) fn editor_launch(
    choices: &Choices,
    installed: &Installed,
    path: &Path,
    line: Option<u32>,
) -> Result<Launch, LaunchError> {
    let dir = folder_of(path);
    let setting = choices.editor.trim();
    if setting.is_empty() {
        let has_terminal = terminal_choice(choices, installed).is_ok();
        let editor = EDITORS
            .iter()
            .find(|editor| {
                (!editor.in_terminal || has_terminal) && installed.first(editor.programs).is_some()
            })
            .ok_or(LaunchError::NoEditor)?;
        return known_editor_launch(editor, choices, installed, path, line);
    }
    if let Some(editor) = catalog::known_editor(setting) {
        return known_editor_launch(editor, choices, installed, path, line);
    }
    let (program, args) =
        catalog::template_command(setting, path, &dir, line).ok_or(LaunchError::NoEditor)?;
    let program = installed
        .resolve(&program)
        .ok_or(LaunchError::NotInstalled { name: program })?;
    Ok(Launch { program, args, dir })
}

fn known_editor_launch(
    editor: &KnownEditor,
    choices: &Choices,
    installed: &Installed,
    path: &Path,
    line: Option<u32>,
) -> Result<Launch, LaunchError> {
    let program = installed
        .first(editor.programs)
        .ok_or_else(|| LaunchError::NotInstalled {
            name: editor.name.to_owned(),
        })?;
    let dir = folder_of(path);
    let args = editor_args(editor.line, path, line);
    if !editor.in_terminal {
        return Ok(Launch { program, args, dir });
    }
    // A terminal editor runs inside the terminal, started in the file's folder.
    let mut command = vec![program.into_os_string()];
    command.extend(args);
    terminal_launch_with(choices, installed, &dir, &command)
}

/// The process that opens the configured or first installed terminal in `dir`.
pub(crate) fn terminal_launch(
    choices: &Choices,
    installed: &Installed,
    dir: &Path,
) -> Result<Launch, LaunchError> {
    terminal_launch_with(choices, installed, dir, &[])
}

/// The terminal a launch uses: a known one, or a custom template.
enum TerminalChoice {
    Known(&'static KnownTerminal, PathBuf),
    Template(String),
}

fn terminal_choice(
    choices: &Choices,
    installed: &Installed,
) -> Result<TerminalChoice, LaunchError> {
    let setting = choices.terminal.trim();
    if setting.is_empty() {
        return TERMINALS
            .iter()
            .find_map(|terminal| {
                installed
                    .first(terminal.programs)
                    .map(|program| TerminalChoice::Known(terminal, program))
            })
            .ok_or(LaunchError::NoTerminal);
    }
    match catalog::known_terminal(setting) {
        Some(terminal) => installed
            .first(terminal.programs)
            .map(|program| TerminalChoice::Known(terminal, program))
            .ok_or_else(|| LaunchError::NotInstalled {
                name: terminal.name.to_owned(),
            }),
        None => Ok(TerminalChoice::Template(setting.to_owned())),
    }
}

fn terminal_launch_with(
    choices: &Choices,
    installed: &Installed,
    dir: &Path,
    command: &[OsString],
) -> Result<Launch, LaunchError> {
    match terminal_choice(choices, installed)? {
        TerminalChoice::Known(terminal, program) => Ok(Launch {
            program,
            args: terminal_args(terminal, dir, command),
            dir: dir.to_owned(),
        }),
        TerminalChoice::Template(template) => {
            // A custom terminal gets `{dir}` (and `{path}`, the same folder); a command to run
            // follows the template's own words.
            let (program, mut args) = catalog::template_command(&template, dir, dir, None)
                .ok_or(LaunchError::NoTerminal)?;
            args.extend(command.iter().cloned());
            let program = installed
                .resolve(&program)
                .ok_or(LaunchError::NotInstalled { name: program })?;
            Ok(Launch {
                program,
                args,
                dir: dir.to_owned(),
            })
        }
    }
}

/// The program that opens a file with the desktop's default application.
pub(crate) const DEFAULT_APP_OPENER: &str = "xdg-open";

/// File types the desktop shows rather than runs when they are opened: text
/// and data, images, audio, video and PDF, whose default applications run nothing the file
/// says. Every other type may be interpreted by its handler (scripts, launchers, Java and
/// Windows programs, web pages and SVG in a browser, office files with macros), so the user is
/// asked first. A file without an extension is asked about too: the opener guesses its type
/// from its contents.
#[rustfmt::skip]
const SHOWN_EXTENSIONS: [&str; 47] = [
    // Text and data.
    "txt", "md", "markdown", "rst", "adoc", "log", "csv", "tsv", "json", "yaml", "yml", "toml",
    "ini", "cfg", "conf", "diff", "patch",
    // Images (not SVG, which a browser may open with its scripts).
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif", "heic",
    // Audio.
    "mp3", "ogg", "oga", "opus", "flac", "wav", "m4a", "aac",
    // Video.
    "mp4", "mkv", "webm", "mov", "avi", "ogv", "m4v", "mpg", "mpeg", "wmv",
    // Documents.
    "pdf",
];

/// Whether handing `path` to the default application may run it as a program, or have its
/// handler interpret it, instead of only showing it: a regular file with an
/// execute bit (git keeps it), a script (`#!`), or anything not of the plain kinds in
/// [`SHOWN_EXTENSIONS`]. A repository's files are anyone's. Blocking: reads the file's first
/// two bytes.
pub(crate) fn runs_when_opened(path: &Path) -> bool {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;
    // `metadata` follows a link, as the opener will; anything but a regular file (a folder,
    // a pipe) is shown, never run, and a pipe must not be opened here.
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if metadata.permissions().mode() & 0o111 != 0 {
        return true;
    }
    let extension = path.extension().and_then(OsStr::to_str);
    if !extension.is_some_and(|extension| {
        SHOWN_EXTENSIONS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(extension))
    }) {
        return true;
    }
    let mut start = [0_u8; 2];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == *b"#!")
}

/// Opens `path` with the desktop's default application: runs `xdg-open <path>` (found on
/// `search_path`, else the inherited `PATH`) and waits for it, which returns as soon as the
/// opener has handed the file over. Blocking.
pub(crate) fn open_with_default_app(
    path: &Path,
    search_path: Option<&OsStr>,
) -> Result<(), LaunchError> {
    let installed = Installed::find([DEFAULT_APP_OPENER], search_path)?;
    let program = installed
        .resolve(DEFAULT_APP_OPENER)
        .ok_or(LaunchError::NoOpener)?;
    let output = ToolCommand::new(&program)
        .arg(path)
        .current_dir(&folder_of(path))
        .run(&Interrupt::new())?;
    if output.success() {
        Ok(())
    } else {
        Err(LaunchError::NoApplication {
            output: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// The process that asks the file manager to show `path` selected
/// (`org.freedesktop.FileManager1.ShowItems`), when the D-Bus client is installed.
pub(crate) fn file_manager_launch(installed: &Installed, path: &Path) -> Option<Launch> {
    let program = installed.resolve(FILE_MANAGER_CLIENT)?;
    let items = format!("['{}']", file_uri(path));
    Some(Launch {
        program,
        args: [
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            &items,
            "",
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
        dir: folder_of(path),
    })
}

/// `path` as a `file://` URI, percent-encoding everything but unreserved characters and `/`
/// (which also keeps quotes out of the `GVariant` string literal it goes into).
pub(crate) fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// The folder a launch for `path` runs in: the path itself for a folder, else its parent.
fn folder_of(path: &Path) -> PathBuf {
    if path.is_dir() {
        return path.to_owned();
    }
    path.parent()
        .map_or_else(|| path.to_owned(), Path::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the desktop may run is told from what it only shows.
    #[test]
    fn files_that_may_run_are_told_from_files_that_are_shown() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, contents: &str, mode: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        for (path, runs) in [
            (file("tool", "\x7fELF", 0o755), true),
            (file("notes.txt", "plain", 0o744), true),
            (file("Setup.EXE", "MZ", 0o644), true),
            (file("app.desktop", "[Desktop Entry]", 0o644), true),
            (file("build", "#!/bin/sh\n", 0o644), true),
            (file("report.pdf", "%PDF", 0o644), false),
            (file("photo.PNG", "png", 0o644), false),
            (file("notes.md", "# notes", 0o644), false),
            (file("data.csv", "a,b", 0o644), false),
            (file("song.ogg", "OggS", 0o644), false),
            (file("clip.mp4", "mp4", 0o644), false),
            // Whatever is not a plain kind may be interpreted by its handler.
            (file("page.html", "<script>", 0o644), true),
            (file("logo.svg", "<svg>", 0o644), true),
            (file("app.js", "x", 0o644), true),
            (file("setup.ps1", "x", 0o644), true),
            (file("launch.jnlp", "x", 0o644), true),
            (file("macros.docm", "x", 0o644), true),
            (file("app.flatpakref", "x", 0o644), true),
            (file("tiny", "#", 0o644), true),
            (file("empty", "", 0o600), true),
            (dir.path().to_owned(), false),
            (dir.path().join("missing.sh"), false),
        ] {
            assert_eq!(runs_when_opened(&path), runs, "{}", path.display());
        }
    }

    fn installed(programs: &[(&str, &str)]) -> Installed {
        Installed(
            programs
                .iter()
                .map(|(name, path)| ((*name).to_owned(), PathBuf::from(path)))
                .collect(),
        )
    }

    fn choices(editor: &str, terminal: &str) -> Choices {
        Choices {
            editor: editor.to_owned(),
            terminal: terminal.to_owned(),
            search_path: None,
        }
    }

    #[test]
    fn an_empty_setting_picks_the_first_installed_editor() {
        let found = installed(&[("code", "/bin/code"), ("subl", "/bin/subl")]);
        let launch =
            editor_launch(&choices("", ""), &found, Path::new("/r/a.rs"), Some(3)).unwrap();
        assert_eq!(launch.program, Path::new("/bin/code"));
        assert_eq!(launch.args, ["-g", "/r/a.rs:3"]);
        assert_eq!(launch.dir, Path::new("/r"));

        let none = editor_launch(
            &choices("", ""),
            &Installed::default(),
            Path::new("/r"),
            None,
        );
        assert!(matches!(none, Err(LaunchError::NoEditor)));
    }

    #[test]
    fn terminal_editors_need_a_terminal_and_run_inside_it() {
        let only_nvim = installed(&[("nvim", "/bin/nvim")]);
        let without = editor_launch(&choices("", ""), &only_nvim, Path::new("/r/a"), None);
        assert!(matches!(without, Err(LaunchError::NoEditor)), "{without:?}");

        let with_terminal = installed(&[("nvim", "/bin/nvim"), ("foot", "/bin/foot")]);
        let launch =
            editor_launch(&choices("", ""), &with_terminal, Path::new("/r/a"), Some(9)).unwrap();
        assert_eq!(launch.program, Path::new("/bin/foot"));
        assert_eq!(
            launch.args,
            ["--working-directory=/r", "/bin/nvim", "+9", "/r/a"]
        );
    }

    #[test]
    fn a_named_editor_must_be_installed() {
        let found = installed(&[("code", "/bin/code")]);
        let missing = editor_launch(&choices("zed", ""), &found, Path::new("/r/a"), None);
        assert!(
            matches!(&missing, Err(LaunchError::NotInstalled { name }) if name == "Zed"),
            "{missing:?}"
        );
        let zed = installed(&[("zeditor", "/bin/zeditor")]);
        let launch = editor_launch(&choices("zed", ""), &zed, Path::new("/r/a"), Some(2)).unwrap();
        assert_eq!(
            launch.program,
            Path::new("/bin/zeditor"),
            "the second program name"
        );
        assert_eq!(launch.args, ["/r/a:2"]);
    }

    #[test]
    fn templates_run_their_program() {
        let found = installed(&[("myed", "/opt/myed")]);
        let launch = editor_launch(
            &choices("myed --goto {path}:{line}", ""),
            &found,
            Path::new("/r/a"),
            Some(4),
        )
        .unwrap();
        assert_eq!(launch.program, Path::new("/opt/myed"));
        assert_eq!(launch.args, ["--goto", "/r/a:4"]);

        let terminal = terminal_launch(&choices("", "myterm -d {dir}"), &found, Path::new("/r"));
        assert!(
            matches!(&terminal, Err(LaunchError::NotInstalled { name }) if name == "myterm"),
            "{terminal:?}"
        );
    }

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/home/a b/it's/ü.txt")),
            "file:///home/a%20b/it%27s/%C3%BC.txt"
        );
    }
}
