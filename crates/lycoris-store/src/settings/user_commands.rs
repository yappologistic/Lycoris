//! `[[commands]]`: the commands the user added to the palette.
//!
//! Each entry stands on its own: one that cannot be used is left out and described by
//! [`UserCommands::problems`], and the others still load. What the file says is kept as it was
//! read, unusable entries included, so saving a setting never deletes or rewrites a command.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One usable `[[commands]]` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCommand {
    /// The title in the palette ("Run the tests"). No two commands share one.
    pub name: String,
    /// The command line, run by `/bin/sh`.
    pub run: String,
    /// Whether to ask before running it. Off by default.
    pub confirm: bool,
}

impl UserCommand {
    /// The longest name, in characters.
    pub const MAX_NAME_CHARS: usize = 60;
}

/// The `[[commands]]` of the settings file. Changed only by editing the file.
#[derive(Clone, Debug, PartialEq)]
pub struct UserCommands {
    /// The value as the file holds it.
    raw: toml::Value,
    usable: Vec<UserCommand>,
    problems: Vec<UserCommandProblem>,
}

/// Why one `[[commands]]` entry is not in the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCommandProblem {
    /// The entry: by name (`commands "Run the tests"`), or by its place in the file
    /// (`commands[1]`) when it has no usable name.
    pub entry: String,
    /// What is wrong with it.
    pub message: String,
}

impl UserCommands {
    /// The commands to offer, in file order.
    pub fn usable(&self) -> &[UserCommand] {
        &self.usable
    }

    /// The entries that are left out, in file order.
    pub fn problems(&self) -> &[UserCommandProblem] {
        &self.problems
    }

    /// Whether the file names no command at all, not even an unusable one.
    pub fn is_empty(&self) -> bool {
        self.raw.as_array().is_some_and(Vec::is_empty)
    }

    fn read(raw: toml::Value) -> UserCommands {
        let mut usable: Vec<UserCommand> = Vec::new();
        let mut problems = Vec::new();
        if let Some(entries) = raw.as_array() {
            for (index, entry) in entries.iter().enumerate() {
                match read_entry(entry, &usable) {
                    Ok(command) => usable.push(command),
                    Err(message) => problems.push(UserCommandProblem {
                        entry: entry_label(index, entry),
                        message,
                    }),
                }
            }
        } else {
            problems.push(UserCommandProblem {
                entry: "commands".to_owned(),
                message: "expected [[commands]] entries".to_owned(),
            });
        }
        UserCommands {
            raw,
            usable,
            problems,
        }
    }
}

impl Default for UserCommands {
    fn default() -> Self {
        UserCommands::read(toml::Value::Array(Vec::new()))
    }
}

impl Serialize for UserCommands {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for UserCommands {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        toml::Value::deserialize(deserializer).map(UserCommands::read)
    }
}

/// How a problem names `entry`.
fn entry_label(index: usize, entry: &toml::Value) -> String {
    match entry.get("name").and_then(toml::Value::as_str) {
        Some(name) if check_name(name).is_ok() => format!("commands \"{}\"", name.trim()),
        _ => format!("commands[{index}]"),
    }
}

/// Reads one entry; the error says what is wrong. A key this version does not know makes the
/// entry unusable: ignoring a misspelt `confirm` would run the command unasked.
fn read_entry(entry: &toml::Value, earlier: &[UserCommand]) -> Result<UserCommand, String> {
    let entry = entry
        .as_table()
        .ok_or("expected a table with name and run")?;
    if let Some(key) = entry
        .keys()
        .find(|key| !["name", "run", "confirm"].contains(&key.as_str()))
    {
        return Err(format!("unknown key `{key}`"));
    }
    let text = |key: &str| match entry.get(key) {
        Some(toml::Value::String(text)) if !text.trim().is_empty() => Ok(text.as_str()),
        Some(toml::Value::String(_)) => Err(format!("`{key}` is empty")),
        Some(_) => Err(format!("`{key}` must be text")),
        None => Err(format!("`{key}` is missing")),
    };
    let name = text("name")?.trim();
    check_name(name)?;
    if earlier.iter().any(|command| command.name == name) {
        return Err("another command has this name".to_owned());
    }
    let run = text("run")?;
    if run.contains('\0') {
        return Err("`run` holds a NUL character".to_owned());
    }
    let confirm = match entry.get("confirm") {
        None => false,
        Some(toml::Value::Boolean(confirm)) => *confirm,
        Some(_) => return Err("`confirm` must be true or false".to_owned()),
    };
    Ok(UserCommand {
        name: name.to_owned(),
        run: run.to_owned(),
        confirm,
    })
}

/// Whether `name` fits on one palette row.
fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        Err("`name` is empty".to_owned())
    } else if name.trim().chars().any(char::is_control) {
        Err("`name` must be one line".to_owned())
    } else if name.trim().chars().count() > UserCommand::MAX_NAME_CHARS {
        Err(format!(
            "`name` is longer than {} characters",
            UserCommand::MAX_NAME_CHARS
        ))
    } else {
        Ok(())
    }
}
