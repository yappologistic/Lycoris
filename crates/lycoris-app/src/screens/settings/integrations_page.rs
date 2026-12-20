//! The "Editor and terminal" page: a picker for each program, filled from the
//! catalog of known programs and what is installed (`integrations::{editors, terminals}`),
//! with a custom command for anything else.
//!
//! The picker lists "Automatic" (an empty setting: the first installed program, named in
//! the label), the installed programs in order of preference, the configured program when it
//! is no longer installed (marked so), and "Custom command". A setting that names no known
//! program is a custom command; choosing "Custom command" shows the command field under the
//! picker, where `{path}`, `{line}` and `{dir}` stand for what is opened.

use gpui::{App, Entity, SharedString};
use lycoris_store::Settings;
use lycoris_theme::metrics;
use lycoris_ui::{Select, TextInput};

use super::SettingsScreen;
use super::pages::{text_field, update};
use super::rows::{Item, Row};
use crate::AppState;
use crate::integrations::Program;

/// Which program a picker chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProgramKind {
    /// `integrations.editor`.
    Editor,
    /// `integrations.terminal`.
    Terminal,
}

impl ProgramKind {
    fn value(self, settings: &Settings) -> &str {
        match self {
            ProgramKind::Editor => &settings.integrations.editor,
            ProgramKind::Terminal => &settings.integrations.terminal,
        }
    }

    fn save(self, settings: &mut Settings, value: String) {
        match self {
            ProgramKind::Editor => settings.integrations.editor = value,
            ProgramKind::Terminal => settings.integrations.terminal = value,
        }
    }
}

/// The detected programs and whether the user is writing a custom command for each kind.
#[derive(Debug, Default)]
pub(super) struct Programs {
    /// Every known editor, marked installed or not; empty until detected.
    pub(super) editors: Vec<Program>,
    /// Every known terminal, likewise.
    pub(super) terminals: Vec<Program>,
    /// "Custom command" was chosen for the editor and the command field shows, even while
    /// the command is still empty.
    pub(super) custom_editor: bool,
    /// Likewise for the terminal.
    pub(super) custom_terminal: bool,
}

impl Programs {
    fn of(&self, kind: ProgramKind) -> (&[Program], bool) {
        match kind {
            ProgramKind::Editor => (&self.editors, self.custom_editor),
            ProgramKind::Terminal => (&self.terminals, self.custom_terminal),
        }
    }
}

/// One entry of a picker.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Choice {
    /// An empty setting: the first installed program, named when there is one.
    Automatic(Option<&'static str>),
    /// A known program by its setting value, with its name and whether it is installed.
    Program {
        id: &'static str,
        name: &'static str,
        installed: bool,
    },
    /// A command template.
    Custom,
}

impl Choice {
    fn label(&self) -> SharedString {
        match self {
            Choice::Automatic(Some(first)) => format!("Automatic ({first})").into(),
            Choice::Automatic(None) => "Automatic".into(),
            Choice::Program {
                name,
                installed: true,
                ..
            } => (*name).into(),
            Choice::Program { name, .. } => format!("{name} (not installed)").into(),
            Choice::Custom => "Custom command".into(),
        }
    }
}

/// The picker's entries for `programs` with the setting at `value`: Automatic, the installed
/// programs, the configured one if it is not installed, and Custom.
fn choices(programs: &[Program], value: &str) -> Vec<Choice> {
    let first = programs
        .iter()
        .find(|program| program.installed)
        .map(|program| program.name);
    let listed = programs
        .iter()
        .filter(|program| program.installed || program.id == value)
        .map(|program| Choice::Program {
            id: program.id,
            name: program.name,
            installed: program.installed,
        });
    std::iter::once(Choice::Automatic(first))
        .chain(listed)
        .chain(std::iter::once(Choice::Custom))
        .collect()
}

/// The entry that shows `value`: Automatic when empty (unless a custom command is being
/// written), the program it names, else Custom.
fn selected(choices: &[Choice], value: &str, writing_custom: bool) -> usize {
    let custom = choices.len().saturating_sub(1);
    if value.is_empty() {
        return if writing_custom { custom } else { 0 };
    }
    choices
        .iter()
        .position(|choice| matches!(choice, Choice::Program { id, .. } if *id == value))
        .unwrap_or(custom)
}

/// Whether `text` is the setting value of one of the programs `ids`.
fn programs_named(ids: &[&'static str], text: &str) -> bool {
    ids.contains(&text.trim())
}

/// The page's items.
/// `view` is the screen being drawn and `screen` its entity, for the pickers' handlers.
pub(super) fn items(view: &SettingsScreen, screen: &Entity<SettingsScreen>, cx: &App) -> Vec<Item> {
    let mut items = vec![Item::Section("Programs")];
    for kind in [ProgramKind::Editor, ProgramKind::Terminal] {
        items.extend(picker(view, screen, kind, cx));
    }
    items
}

/// The rows of one picker: the picker, and the command field while it is on Custom.
fn picker(
    view: &SettingsScreen,
    screen: &Entity<SettingsScreen>,
    kind: ProgramKind,
    cx: &App,
) -> Vec<Item> {
    let settings = AppState::global(cx).settings.read(cx).settings();
    let value = kind.value(settings).to_owned();
    let (programs, writing_custom) = view.programs.of(kind);
    let choices = choices(programs, &value);
    let index = selected(&choices, &value, writing_custom);
    let custom = matches!(choices.get(index), Some(Choice::Custom));
    let (id, select_id, label, hint, keywords, field, input): (
        _,
        _,
        _,
        _,
        _,
        _,
        &Entity<TextInput>,
    ) = match kind {
        ProgramKind::Editor => (
            "integrations-editor",
            "integrations-editor-select",
            "Editor",
            "Files and folders open here, at the line when the editor supports it",
            "external editor open ide vscode zed neovim",
            "integrations-editor-command",
            &view.editor,
        ),
        ProgramKind::Terminal => (
            "integrations-terminal",
            "integrations-terminal-select",
            "Terminal",
            "Opens in the repository's folder",
            "terminal shell console",
            "integrations-terminal-command",
            &view.terminal,
        ),
    };
    let screen = screen.downgrade();
    let picked = choices.clone();
    let picked_ids: Vec<&'static str> = programs.iter().map(|program| program.id).collect();
    let select = choices
        .iter()
        .fold(
            Select::new(select_id)
                .width(metrics::SETTINGS_CONTROL_WIDTH)
                .selected(Some(index)),
            |select, choice| select.option(choice.label()),
        )
        .on_select(move |index, window, cx| {
            let Some(choice) = picked.get(index).cloned() else {
                return;
            };
            let writing_custom = choice == Choice::Custom;
            screen
                .update(cx, |screen, cx| {
                    match kind {
                        ProgramKind::Editor => screen.programs.custom_editor = writing_custom,
                        ProgramKind::Terminal => screen.programs.custom_terminal = writing_custom,
                    }
                    if writing_custom {
                        let input = match kind {
                            ProgramKind::Editor => screen.editor.clone(),
                            ProgramKind::Terminal => screen.terminal.clone(),
                        };
                        // A program's name is not a command to start from.
                        input.update(cx, |input, cx| {
                            if programs_named(&picked_ids, input.text()) {
                                input.set_text("", cx);
                            }
                        });
                        gpui::Focusable::focus_handle(input.read(cx), cx).focus(window, cx);
                    }
                    cx.notify();
                })
                .ok();
            match choice {
                Choice::Automatic(_) => update(cx, |settings| kind.save(settings, String::new())),
                Choice::Program { id, .. } => {
                    update(cx, |settings| kind.save(settings, id.to_owned()));
                }
                // A program's name is no command: the setting empties until one is typed,
                // and the command field saves what is typed.
                Choice::Custom => update(cx, |settings| {
                    if programs_named(&picked_ids, kind.value(settings)) {
                        kind.save(settings, String::new());
                    }
                }),
            }
        });
    let mut rows = vec![
        Row::new(id, label, select)
            .hint(hint)
            .keywords(keywords)
            .into(),
    ];
    if custom {
        let command_hint = match kind {
            ProgramKind::Editor => "{path} is the file or folder, {line} the line",
            ProgramKind::Terminal => "{dir} is the folder to open in",
        };
        rows.push(
            Row::new(field, "Command", text_field(input))
                .hint(command_hint)
                .keywords(keywords)
                .into(),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(id: &'static str, installed: bool) -> Program {
        Program {
            id,
            name: id,
            installed,
            runs_in_terminal: false,
        }
    }

    fn catalog() -> Vec<Program> {
        vec![
            program("zed", false),
            program("code", true),
            program("helix", false),
            program("kate", true),
        ]
    }

    #[test]
    fn the_picker_lists_installed_programs_between_automatic_and_custom() {
        let listed: Vec<String> = choices(&catalog(), "")
            .iter()
            .map(|choice| choice.label().to_string())
            .collect();
        assert_eq!(
            listed,
            ["Automatic (code)", "code", "kate", "Custom command"],
            "automatic names the first installed program"
        );
    }

    #[test]
    fn a_configured_program_that_is_not_installed_stays_listed() {
        let choices = choices(&catalog(), "helix");
        assert_eq!(choices[2].label(), "helix (not installed)");
        assert_eq!(selected(&choices, "helix", false), 2);
    }

    #[test]
    fn the_setting_picks_its_entry() {
        let choices = choices(&catalog(), "");
        assert_eq!(selected(&choices, "", false), 0, "empty is automatic");
        assert_eq!(selected(&choices, "kate", false), 2);
        assert_eq!(
            selected(&choices, "my-editor --wait {path}", false),
            3,
            "anything else is a custom command"
        );
        assert_eq!(
            selected(&choices, "", true),
            3,
            "custom stays chosen while its command is still empty"
        );
    }

    #[test]
    fn nothing_installed_leaves_automatic_unnamed() {
        let none = vec![program("zed", false)];
        assert_eq!(choices(&none, "")[0].label(), "Automatic");
    }
}
