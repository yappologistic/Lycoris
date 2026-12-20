//! The editors and terminals Lycoris knows how to launch, and how each takes a file, a line
//! and a working directory. Pure data and argument building, so it is tested
//! without starting anything.
//!
//! The settings (`integrations.editor`, `integrations.terminal`) hold one of the ids below, a
//! command template, or nothing ("use the first one installed"). A template is split on
//! whitespace; `{path}`, `{line}` and `{dir}` are replaced, and the path is appended when the
//! template does not mention it.

use std::ffi::OsString;
use std::path::Path;

/// How an editor is told which line to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineStyle {
    /// `path:line` (Zed, Sublime Text, Helix, Micro).
    Colon,
    /// `-g path:line` (VS Code, `VSCodium`).
    GotoFlag,
    /// `+line path` (Neovim, Vim, GNOME Text Editor).
    PlusLine,
    /// `<flag> line path` (JetBrains IDEs `--line`, Kate `-l`).
    Flag(&'static str),
}

/// An editor Lycoris can find and launch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KnownEditor {
    /// The settings value naming it.
    pub(crate) id: &'static str,
    /// Its name in messages and Settings.
    pub(crate) name: &'static str,
    /// The programs that start it, in order of preference.
    pub(crate) programs: &'static [&'static str],
    /// How it takes a line number.
    pub(crate) line: LineStyle,
    /// Whether it runs inside a terminal (Neovim, Helix) rather than opening its own window.
    pub(crate) in_terminal: bool,
}

/// How a terminal is told its working directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkdirStyle {
    /// `<flag> <dir>` as two arguments.
    Separate(&'static str),
    /// `<flag>=<dir>` as one argument.
    Joined(&'static str),
    /// No flag: the process starts in the directory.
    CurrentDir,
}

/// A terminal Lycoris can find and launch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KnownTerminal {
    /// The settings value naming it.
    pub(crate) id: &'static str,
    /// Its name in messages and Settings.
    pub(crate) name: &'static str,
    /// The programs that start it, in order of preference.
    pub(crate) programs: &'static [&'static str],
    /// Arguments before the working directory (a subcommand such as `WezTerm`'s `start`).
    pub(crate) leading: &'static [&'static str],
    /// How it takes the working directory.
    pub(crate) workdir: WorkdirStyle,
    /// What comes before a command it should run (a terminal editor).
    pub(crate) exec: &'static [&'static str],
}

/// The known editors, most likely first: the first one installed is used when the setting is
/// empty. Editors that run inside a terminal come last.
pub(crate) const EDITORS: &[KnownEditor] = &[
    editor("zed", "Zed", &["zed", "zeditor"], LineStyle::Colon),
    editor("code", "Visual Studio Code", &["code"], LineStyle::GotoFlag),
    editor("codium", "VSCodium", &["codium"], LineStyle::GotoFlag),
    editor("sublime", "Sublime Text", &["subl"], LineStyle::Colon),
    editor(
        "rustrover",
        "RustRover",
        &["rustrover"],
        LineStyle::Flag("--line"),
    ),
    editor(
        "idea",
        "IntelliJ IDEA",
        &["idea"],
        LineStyle::Flag("--line"),
    ),
    editor("clion", "CLion", &["clion"], LineStyle::Flag("--line")),
    editor("goland", "GoLand", &["goland"], LineStyle::Flag("--line")),
    editor(
        "pycharm",
        "PyCharm",
        &["pycharm"],
        LineStyle::Flag("--line"),
    ),
    editor(
        "webstorm",
        "WebStorm",
        &["webstorm"],
        LineStyle::Flag("--line"),
    ),
    editor("kate", "Kate", &["kate"], LineStyle::Flag("-l")),
    editor(
        "gnome-text-editor",
        "Text Editor",
        &["gnome-text-editor"],
        LineStyle::PlusLine,
    ),
    terminal_editor("nvim", "Neovim", &["nvim"], LineStyle::PlusLine),
    terminal_editor("helix", "Helix", &["hx", "helix"], LineStyle::Colon),
    terminal_editor("micro", "Micro", &["micro"], LineStyle::Colon),
    terminal_editor("vim", "Vim", &["vim"], LineStyle::PlusLine),
];

/// The known terminals, most likely first. Each entry's flags were checked against the
/// terminal's own source or manual at its latest release (December 2026): Ptyxis 50.1,
/// Console 51.0, GNOME Terminal 3.60, Konsole 26.08.3, Ghostty 1.4.0, kitty 0.51.1, `WezTerm`
/// (current main), Alacritty 0.17.0, xterm patch 413. A command to run always comes last
/// (`-e` swallows the rest of the line in Konsole, Ghostty, Alacritty and xterm).
pub(crate) const TERMINALS: &[KnownTerminal] = &[
    terminal(
        "ptyxis",
        "Ptyxis",
        &["ptyxis"],
        &["--new-window"],
        WorkdirStyle::Separate("--working-directory"),
        &["--"],
    ),
    terminal(
        "console",
        "Console",
        &["kgx"],
        &[],
        WorkdirStyle::Separate("--working-directory"),
        &["--"],
    ),
    terminal(
        "gnome-terminal",
        "GNOME Terminal",
        &["gnome-terminal"],
        &[],
        WorkdirStyle::Joined("--working-directory"),
        &["--"],
    ),
    terminal(
        "konsole",
        "Konsole",
        &["konsole"],
        &[],
        WorkdirStyle::Separate("--workdir"),
        &["-e"],
    ),
    // `gtk-single-instance=true` in the user's config would hand the window to the running
    // instance, which ignores the directory; flags on the command line override the config.
    terminal(
        "ghostty",
        "Ghostty",
        &["ghostty"],
        &["--gtk-single-instance=false"],
        WorkdirStyle::Joined("--working-directory"),
        &["-e"],
    ),
    terminal(
        "kitty",
        "kitty",
        &["kitty"],
        &[],
        WorkdirStyle::Separate("--directory"),
        &["--"],
    ),
    terminal(
        "wezterm",
        "WezTerm",
        &["wezterm"],
        &["start"],
        WorkdirStyle::Separate("--cwd"),
        &["--"],
    ),
    terminal(
        "alacritty",
        "Alacritty",
        &["alacritty"],
        &[],
        WorkdirStyle::Separate("--working-directory"),
        &["-e"],
    ),
    terminal(
        "foot",
        "foot",
        &["foot"],
        &[],
        WorkdirStyle::Joined("--working-directory"),
        &[],
    ),
    terminal(
        "xterm",
        "XTerm",
        &["xterm"],
        &[],
        WorkdirStyle::CurrentDir,
        &["-e"],
    ),
];

const fn editor(
    id: &'static str,
    name: &'static str,
    programs: &'static [&'static str],
    line: LineStyle,
) -> KnownEditor {
    KnownEditor {
        id,
        name,
        programs,
        line,
        in_terminal: false,
    }
}

const fn terminal_editor(
    id: &'static str,
    name: &'static str,
    programs: &'static [&'static str],
    line: LineStyle,
) -> KnownEditor {
    KnownEditor {
        id,
        name,
        programs,
        line,
        in_terminal: true,
    }
}

const fn terminal(
    id: &'static str,
    name: &'static str,
    programs: &'static [&'static str],
    leading: &'static [&'static str],
    workdir: WorkdirStyle,
    exec: &'static [&'static str],
) -> KnownTerminal {
    KnownTerminal {
        id,
        name,
        programs,
        leading,
        workdir,
        exec,
    }
}

/// The known editor a setting names, if it names one.
pub(crate) fn known_editor(id: &str) -> Option<&'static KnownEditor> {
    EDITORS.iter().find(|editor| editor.id == id)
}

/// The known terminal a setting names, if it names one.
pub(crate) fn known_terminal(id: &str) -> Option<&'static KnownTerminal> {
    TERMINALS.iter().find(|terminal| terminal.id == id)
}

/// The arguments that open `path` (at `line`, when given) in an editor taking lines `style`.
pub(crate) fn editor_args(style: LineStyle, path: &Path, line: Option<u32>) -> Vec<OsString> {
    let Some(line) = line else {
        return vec![path.into()];
    };
    let at_line = || {
        let mut joined = OsString::from(path);
        joined.push(format!(":{line}"));
        joined
    };
    match style {
        LineStyle::Colon => vec![at_line()],
        LineStyle::GotoFlag => vec!["-g".into(), at_line()],
        LineStyle::PlusLine => vec![format!("+{line}").into(), path.into()],
        LineStyle::Flag(flag) => vec![flag.into(), line.to_string().into(), path.into()],
    }
}

/// The arguments that start `terminal` in `dir`, followed by `command` when it should run one.
pub(crate) fn terminal_args(
    terminal: &KnownTerminal,
    dir: &Path,
    command: &[OsString],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = terminal.leading.iter().map(OsString::from).collect();
    match terminal.workdir {
        WorkdirStyle::Separate(flag) => {
            args.push(flag.into());
            args.push(dir.into());
        }
        WorkdirStyle::Joined(flag) => {
            let mut joined = OsString::from(flag);
            joined.push("=");
            joined.push(dir);
            args.push(joined);
        }
        WorkdirStyle::CurrentDir => {}
    }
    if !command.is_empty() {
        args.extend(terminal.exec.iter().map(OsString::from));
        args.extend(command.iter().cloned());
    }
    args
}

/// A custom command from a setting, split into its program and arguments with the
/// placeholders filled: `{path}` (appended when absent), `{line}` (1 without a line) and
/// `{dir}` (the file's folder, or the path itself for a folder). `None` for an empty template.
pub(crate) fn template_command(
    template: &str,
    path: &Path,
    dir: &Path,
    line: Option<u32>,
) -> Option<(String, Vec<OsString>)> {
    let mut words = template.split_whitespace();
    let program = words.next()?.to_owned();
    let line = line.unwrap_or(1).to_string();
    let mut mentions_path = false;
    let mut args = words
        .map(|word| {
            mentions_path |= word.contains("{path}");
            fill(word, path, dir, &line)
        })
        .collect::<Vec<_>>();
    if !mentions_path {
        args.push(path.into());
    }
    Some((program, args))
}

/// `word` with every placeholder replaced. Paths are spliced in as `OsString`s so names that
/// are not UTF-8 survive.
fn fill(word: &str, path: &Path, dir: &Path, line: &str) -> OsString {
    let mut out = OsString::new();
    let mut rest = word;
    while let Some(start) = rest.find('{') {
        out.push(&rest[..start]);
        let tail = &rest[start..];
        if let Some(after) = tail.strip_prefix("{path}") {
            out.push(path);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{dir}") {
            out.push(dir);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{line}") {
            out.push(line);
            rest = after;
        } else {
            out.push("{");
            rest = &tail[1..];
        }
    }
    out.push(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn each_line_style_points_the_editor_at_the_line() {
        let path = Path::new("/r/src/main.rs");
        let check = |style, want: &[&str]| {
            assert_eq!(
                strings(&editor_args(style, path, Some(12))),
                want,
                "{style:?}"
            );
        };
        check(LineStyle::Colon, &["/r/src/main.rs:12"]);
        check(LineStyle::GotoFlag, &["-g", "/r/src/main.rs:12"]);
        check(LineStyle::PlusLine, &["+12", "/r/src/main.rs"]);
        check(
            LineStyle::Flag("--line"),
            &["--line", "12", "/r/src/main.rs"],
        );
        // Without a line every editor takes just the path.
        for style in [LineStyle::Colon, LineStyle::GotoFlag, LineStyle::Flag("-l")] {
            assert_eq!(strings(&editor_args(style, path, None)), ["/r/src/main.rs"]);
        }
    }

    #[test]
    fn terminals_get_their_directory_and_command_in_their_own_syntax() {
        let dir = Path::new("/r");
        let nvim: Vec<OsString> = vec!["nvim".into(), "+3".into(), "/r/a".into()];
        let args = |id| strings(&terminal_args(known_terminal(id).unwrap(), dir, &[]));
        assert_eq!(
            args("ptyxis"),
            ["--new-window", "--working-directory", "/r"]
        );
        assert_eq!(args("foot"), ["--working-directory=/r"]);
        assert_eq!(args("wezterm"), ["start", "--cwd", "/r"]);
        assert_eq!(args("xterm"), Vec::<String>::new());
        assert_eq!(
            strings(&terminal_args(
                known_terminal("alacritty").unwrap(),
                dir,
                &nvim
            )),
            ["--working-directory", "/r", "-e", "nvim", "+3", "/r/a"]
        );
        assert_eq!(
            strings(&terminal_args(known_terminal("kitty").unwrap(), dir, &nvim)),
            ["--directory", "/r", "--", "nvim", "+3", "/r/a"]
        );
        assert_eq!(
            args("ghostty"),
            ["--gtk-single-instance=false", "--working-directory=/r"]
        );
    }

    #[test]
    fn templates_fill_placeholders_and_append_the_path_when_missing() {
        let path = Path::new("/r/a b.rs");
        let dir = Path::new("/r");
        let (program, args) =
            template_command("ed --at {path}:{line}", path, dir, Some(7)).unwrap();
        assert_eq!(program, "ed");
        assert_eq!(strings(&args), ["--at", "/r/a b.rs:7"]);

        let (_, args) = template_command("ed -C {dir}", path, dir, None).unwrap();
        assert_eq!(strings(&args), ["-C", "/r", "/r/a b.rs"], "path appended");

        let (_, args) = template_command("ed {line} {unknown}", path, dir, None).unwrap();
        assert_eq!(strings(&args), ["1", "{unknown}", "/r/a b.rs"]);

        assert!(template_command("   ", path, dir, None).is_none());
    }

    #[test]
    fn ids_are_unique() {
        let mut editors: Vec<_> = EDITORS.iter().map(|editor| editor.id).collect();
        editors.sort_unstable();
        editors.dedup();
        assert_eq!(editors.len(), EDITORS.len());
        let mut terminals: Vec<_> = TERMINALS.iter().map(|terminal| terminal.id).collect();
        terminals.sort_unstable();
        terminals.dedup();
        assert_eq!(terminals.len(), TERMINALS.len());
    }
}
