//! Loading and saving `settings.toml`.
//!
//! Loading never fails: problems become [`SettingsWarning`]s and the affected values take
//! their defaults, so the app always starts. The rules, from mild to severe:
//!
//! - an unknown key is kept as is (and written back on save) and reported, except a key an
//!   earlier version wrote and this one retired ([`RETIRED_KEYS`]), which is forgotten
//!   quietly and leaves the file on the next save;
//! - a value of the wrong type or an unknown enum string is dropped, the key takes its
//!   default, and the rest of the file still applies;
//! - a number outside its range is clamped;
//! - a file that cannot be used at all (not valid TOML, unreadable) stays exactly where and
//!   as it is, symbolic link or not: at start all defaults load ([`load_settings`]), a reload
//!   ([`read_settings`]) reports it so the caller keeps its settings, and a save refuses to
//!   write ([`StoreError::InvalidSettings`]). Once the user has fixed it, [`carry_changes`]
//!   adds what was changed in the app meanwhile.
//!
//! Saving keeps the user's file: it is parsed with `toml_edit` and only the values that
//! differ from the settings being saved are rewritten in place, so comments, key order,
//! spacing and quoting survive (see [`save_settings`]). With no file yet, the save writes
//! the full documented file. Every write is atomic (see `atomic::write_atomic`).

use std::fmt;
use std::fs;
use std::io;

use serde::Deserialize as _;
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::atomic::write_atomic;
use crate::settings::{AppearanceSettings, DiffSettings, SETTINGS_VERSION, Settings};
use crate::{Paths, StoreError};

/// Keys earlier versions wrote and this version removed on purpose, as dotted paths. They are
/// not a newer version's settings to keep, so loading forgets them without a warning, and the
/// next save removes them from the file (a key the settings no longer hold is removed).
///
/// None today: `appearance.density`, retired in 0.2.0, is a setting again, and the value an
/// older file carries is read.
pub const RETIRED_KEYS: &[&str] = &[];

/// Something about the settings file the user should hear about. The settings still loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsWarning {
    /// A key this version does not know; it is kept in the file.
    UnknownKey {
        /// Dotted path, such as `appearance.cursor`.
        key: String,
    },
    /// A value that could not be read; the key uses its default.
    InvalidValue {
        /// Dotted path, such as `appearance.theme`.
        key: String,
        /// What was wrong, from the parser.
        message: String,
    },
    /// A `[[commands]]` entry that cannot be used; it is left out and the others still load.
    UnusableCommand {
        /// The entry, by name or by its place in the file.
        entry: String,
        /// What is wrong with it.
        message: String,
    },
    /// A number outside its allowed range was moved to the nearest bound.
    Clamped {
        /// Dotted path, such as `appearance.ui_size`.
        key: &'static str,
        /// The value in the file.
        found: f64,
        /// The value used.
        used: f64,
    },
    /// The file was written by a newer version; keys it added are kept but unused.
    NewerVersion {
        /// The `version` in the file.
        found: u32,
    },
    /// The file is not valid TOML. It is left as it is.
    InvalidFile {
        /// The parser's description of the problem.
        message: String,
    },
    /// The file exists but could not be read.
    Unreadable {
        /// The OS error.
        message: String,
    },
}

impl fmt::Display for SettingsWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsWarning::UnknownKey { key } => write!(f, "unknown setting `{key}` kept as is"),
            SettingsWarning::InvalidValue { key, message } => {
                write!(f, "invalid value for `{key}`, using the default: {message}")
            }
            SettingsWarning::UnusableCommand { entry, message } => {
                write!(f, "{entry} is left out: {message}")
            }
            SettingsWarning::Clamped { key, found, used } => {
                write!(f, "`{key}` = {found} is out of range, using {used}")
            }
            SettingsWarning::NewerVersion { found } => write!(
                f,
                "settings file version {found} is newer than {SETTINGS_VERSION}; newer keys are kept but unused"
            ),
            SettingsWarning::InvalidFile { message } => {
                write!(f, "settings file is not valid TOML: {message}")
            }
            SettingsWarning::Unreadable { message } => {
                write!(f, "settings file could not be read: {message}")
            }
        }
    }
}

/// Reads `paths.settings_file()` at start. A missing file gives the defaults with no
/// warnings; the file is not created here. A file that cannot be used at all gives the defaults
/// and one warning, and is not touched (see the module docs).
pub fn load_settings(paths: &Paths) -> (Settings, Vec<SettingsWarning>) {
    match read_settings(paths) {
        Ok(loaded) => loaded,
        Err(problem) => (Settings::default(), vec![problem]),
    }
}

/// Reads `paths.settings_file()` and changes nothing on disk, for a reload while the app
/// runs. A missing file gives the defaults, as in [`load_settings`]. A file that cannot be
/// used at all, [`SettingsWarning::InvalidFile`] or
/// [`SettingsWarning::Unreadable`], is the error: the caller keeps the settings it has,
/// since the user is most likely still editing the file.
pub fn read_settings(paths: &Paths) -> Result<(Settings, Vec<SettingsWarning>), SettingsWarning> {
    let path = paths.settings_file();
    let mut warnings = Vec::new();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Settings::default(), warnings));
        }
        Err(error) => {
            return Err(SettingsWarning::Unreadable {
                message: error.to_string(),
            });
        }
    };
    let table = text
        .parse::<toml::Table>()
        .map_err(|error| SettingsWarning::InvalidFile {
            message: error.message().to_owned(),
        })?;

    let mut settings = deserialize_lenient(table, &mut warnings);
    forget_retired(&mut settings);
    if settings.version > SETTINGS_VERSION {
        warnings.push(SettingsWarning::NewerVersion {
            found: settings.version,
        });
    }
    warnings.extend(
        settings
            .unknown_keys()
            .into_iter()
            .map(|key| SettingsWarning::UnknownKey { key }),
    );
    warnings.extend(settings.commands.problems().iter().map(|problem| {
        SettingsWarning::UnusableCommand {
            entry: problem.entry.clone(),
            message: problem.message.clone(),
        }
    }));
    clamp_ranges(&mut settings, &mut warnings);
    Ok((settings, warnings))
}

/// Drops every [`RETIRED_KEYS`] entry from the unknown keys kept for its section.
fn forget_retired(settings: &mut Settings) {
    for key in RETIRED_KEYS {
        let (section, name) = key.rsplit_once('.').unwrap_or(("", key));
        let unknown = match section {
            "" => &mut settings.unknown,
            "appearance" => &mut settings.appearance.unknown,
            "git" => &mut settings.git.unknown,
            "behaviour" => &mut settings.behaviour.unknown,
            "diff" => &mut settings.diff.unknown,
            "integrations" => &mut settings.integrations.unknown,
            "github" => &mut settings.github.unknown,
            "notifications" => &mut settings.notifications.unknown,
            _ => {
                debug_assert!(false, "retired key {key} names no section");
                continue;
            }
        };
        unknown.remove(name);
    }
}

/// Writes `settings` to `paths.settings_file()` atomically, creating the config directory if
/// needed. Unknown keys read by [`load_settings`] are written back.
///
/// When the file exists, it is edited rather than replaced: a key whose value already
/// equals the setting keeps its exact text, a changed value is rewritten in place (keeping
/// the comments and spacing around it), a key missing from the file is added only when its
/// value differs from the default (a short hand-written file stays short), and a key the
/// settings no longer hold is removed. Loading the result always gives back `settings`.
/// With no file, the full documented file is written. A file that is not valid TOML is the
/// user's to fix: nothing is written and the error is [`StoreError::InvalidSettings`].
pub fn save_settings(paths: &Paths, settings: &Settings) -> Result<(), StoreError> {
    let path = paths.settings_file();
    let text = match fs::read_to_string(&path) {
        Ok(existing) => match existing.parse::<DocumentMut>() {
            Ok(mut document) => {
                let new = toml::Table::try_from(settings).map_err(StoreError::SerializeSettings)?;
                let defaults = toml::Table::try_from(Settings::default())
                    .map_err(StoreError::SerializeSettings)?;
                merge_table(document.as_table_mut(), &new, Some(&defaults));
                document.to_string()
            }
            Err(error) => {
                return Err(StoreError::InvalidSettings {
                    path,
                    message: error.message().to_owned(),
                });
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => full_file(settings)?,
        Err(source) => {
            return Err(StoreError::Io {
                action: "read",
                path,
                source,
            });
        }
    };
    write_atomic(&path, text.as_bytes())
}

/// `file` with the changes made in the app on top: every value that differs between `base` (the
/// settings the app had when it lost touch with the file) and `mine` (the ones it has now) is
/// taken from `mine`, every other one from `file`. For a file that could not be used for a
/// while: what the user wrote into it and what they changed in the app both survive. Lists
/// are one value.
pub fn carry_changes(
    file: &Settings,
    base: &Settings,
    mine: &Settings,
) -> Result<Settings, StoreError> {
    let table = |settings| toml::Table::try_from(settings).map_err(StoreError::SerializeSettings);
    let mut merged = table(file)?;
    carry_table(&mut merged, &table(base)?, &table(mine)?);
    // Every value came from valid settings, so there is nothing to warn about.
    Ok(deserialize_lenient(merged, &mut Vec::new()))
}

/// [`carry_changes`] for one table.
fn carry_table(file: &mut toml::Table, base: &toml::Table, mine: &toml::Table) {
    for key in base.keys().filter(|key| !mine.contains_key(*key)) {
        file.remove(key);
    }
    for (key, value) in mine {
        let before = base.get(key);
        if before == Some(value) {
            continue;
        }
        match (file.get_mut(key), before, value) {
            (
                Some(toml::Value::Table(file)),
                Some(toml::Value::Table(before)),
                toml::Value::Table(value),
            ) => carry_table(file, before, value),
            _ => {
                file.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The complete documented settings file for `settings`, every key in declaration order.
fn full_file(settings: &Settings) -> Result<String, StoreError> {
    toml::to_string_pretty(settings).map_err(StoreError::SerializeSettings)
}

/// Makes `table` (from the user's file) hold `new`, touching as little text as possible.
///
/// `defaults` is the same table in [`Settings::default`]: a key missing from the file reads
/// as its default, so it is added only when `new` differs from that. Unknown keys have no
/// default and are always written.
fn merge_table(table: &mut dyn TableLike, new: &toml::Table, defaults: Option<&toml::Table>) {
    let stale: Vec<String> = table
        .iter()
        .map(|(key, _)| key.to_owned())
        .filter(|key| !new.contains_key(key))
        .collect();
    for key in stale {
        table.remove(&key);
    }

    for (key, value) in new {
        let default = defaults.and_then(|defaults| defaults.get(key));
        if let Some(item) = table.get_mut(key) {
            merge_item(item, value, default);
            continue;
        }
        if default == Some(value) {
            continue;
        }
        let item = match value {
            toml::Value::Table(section) => {
                // A section that differs from its defaults only in some keys gets just those.
                let mut created = Table::new();
                created.set_implicit(true);
                merge_table(
                    &mut created,
                    section,
                    default.and_then(toml::Value::as_table),
                );
                Item::Table(created)
            }
            other => new_item(other),
        };
        table.insert(key, item);
    }
}

/// Makes `item` hold `new`, keeping its text when the value is already equal and its
/// surrounding comments and spacing when only the value changes.
fn merge_item(item: &mut Item, new: &toml::Value, default: Option<&toml::Value>) {
    match (item, new) {
        (item, toml::Value::Table(section)) if item.is_table_like() => {
            if let Some(table) = item.as_table_like_mut() {
                merge_table(table, section, default.and_then(toml::Value::as_table));
            }
        }
        // An empty list is no array of tables: with no entry left, `[[…]]` would write
        // nothing, and loading would bring the default entries back. It
        // falls through to the last arm and is written as `key = []`.
        (Item::ArrayOfTables(array), toml::Value::Array(values))
            if !values.is_empty() && values.iter().all(toml::Value::is_table) =>
        {
            // Entries default like the first default entry (`[[github.hosts]]` is the only
            // array of tables, and its entries all share `GitHubHost::default()`).
            let entry_default = default
                .and_then(toml::Value::as_array)
                .and_then(|entries| entries.first())
                .and_then(toml::Value::as_table);
            merge_array_of_tables(array, values, entry_default);
        }
        (Item::Value(value), new) if !new.is_table() => {
            if !same_value(value, new) {
                let decor = value.decor().clone();
                *value = new_value(new);
                *value.decor_mut() = decor;
            }
        }
        // The kind of value changed (a section where the file has a plain value, ...).
        (item, new) => *item = new_item(new),
    }
}

/// Merges entry by entry; entries past the end of `values` are removed, new ones appended.
fn merge_array_of_tables(
    array: &mut ArrayOfTables,
    values: &[toml::Value],
    entry_default: Option<&toml::Table>,
) {
    while array.len() > values.len() {
        array.remove(array.len() - 1);
    }
    for (index, value) in values.iter().enumerate() {
        let Some(entry) = value.as_table() else {
            continue;
        };
        match array.get_mut(index) {
            Some(table) => merge_table(table, entry, entry_default),
            None => array.push(new_table(entry)),
        }
    }
}

/// Whether the file's `old` value already reads as `new`. An integer equals the float of
/// the same value (`ui_size = 13` is 13.0), so it is not rewritten as `13.0`.
#[expect(
    clippy::float_cmp,
    reason = "a value is rewritten unless it reads back exactly; a margin would hide real changes"
)]
fn same_value(old: &Value, new: &toml::Value) -> bool {
    match (old, new) {
        (Value::String(old), toml::Value::String(new)) => old.value() == new,
        (Value::Integer(old), toml::Value::Integer(new)) => old.value() == new,
        (Value::Float(old), toml::Value::Float(new)) => {
            old.value() == new || old.value().to_bits() == new.to_bits()
        }
        (Value::Integer(old), toml::Value::Float(new)) => {
            i32::try_from(*old.value()).is_ok_and(|old| f64::from(old) == *new)
        }
        (Value::Boolean(old), toml::Value::Boolean(new)) => old.value() == new,
        (Value::Datetime(old), toml::Value::Datetime(new)) => old.value() == new,
        (Value::Array(old), toml::Value::Array(new)) => {
            old.len() == new.len() && old.iter().zip(new).all(|(old, new)| same_value(old, new))
        }
        (Value::InlineTable(old), toml::Value::Table(new)) => {
            old.len() == new.len()
                && new
                    .iter()
                    .all(|(key, new)| old.get(key).is_some_and(|old| same_value(old, new)))
        }
        _ => false,
    }
}

/// `value` as a new item: sections become `[table]`s, arrays of tables `[[array]]`s.
fn new_item(value: &toml::Value) -> Item {
    match value {
        toml::Value::Table(table) => Item::Table(new_table(table)),
        toml::Value::Array(values)
            if !values.is_empty() && values.iter().all(toml::Value::is_table) =>
        {
            let mut array = ArrayOfTables::new();
            for entry in values.iter().filter_map(toml::Value::as_table) {
                array.push(new_table(entry));
            }
            Item::ArrayOfTables(array)
        }
        other => Item::Value(new_value(other)),
    }
}

/// `table` as a new `[table]` with every key.
fn new_table(table: &toml::Table) -> Table {
    let mut created = Table::new();
    created.set_implicit(true);
    for (key, value) in table {
        created.insert(key, new_item(value));
    }
    created
}

/// `value` as an inline value with default formatting.
fn new_value(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::from(text.as_str()),
        toml::Value::Integer(number) => Value::from(*number),
        toml::Value::Float(number) => Value::from(*number),
        toml::Value::Boolean(flag) => Value::from(*flag),
        toml::Value::Datetime(datetime) => Value::from(*datetime),
        toml::Value::Array(values) => Value::Array(values.iter().map(new_value).collect()),
        toml::Value::Table(table) => Value::InlineTable(
            table
                .iter()
                .map(|(key, value)| (key.as_str(), new_value(value)))
                .collect::<InlineTable>(),
        ),
    }
}

/// Deserializes `table`, dropping only the values that do not fit.
///
/// Every field has a default, so a table holding a single key deserializes exactly when that
/// key's value is valid. When the whole table fails, each top-level key (and each key inside
/// a failing section) is probed alone; the failing ones are removed and reported.
fn deserialize_lenient(mut table: toml::Table, warnings: &mut Vec<SettingsWarning>) -> Settings {
    if let Ok(settings) = Settings::deserialize(table.clone()) {
        return settings;
    }

    let mut invalid: Vec<(String, Option<String>, String)> = Vec::new();
    for (key, value) in &table {
        let Err(error) = probe(toml::Table::from_iter([(key.clone(), value.clone())])) else {
            continue;
        };
        match value {
            toml::Value::Table(section) => {
                for (inner_key, inner_value) in section {
                    let inner = toml::Table::from_iter([(inner_key.clone(), inner_value.clone())]);
                    let outer = toml::Table::from_iter([(key.clone(), toml::Value::Table(inner))]);
                    if let Err(error) = probe(outer) {
                        invalid.push((key.clone(), Some(inner_key.clone()), error));
                    }
                }
            }
            _ => invalid.push((key.clone(), None, error)),
        }
    }

    for (key, inner_key, message) in invalid {
        let path = if let Some(inner_key) = inner_key {
            if let Some(toml::Value::Table(section)) = table.get_mut(&key) {
                section.remove(&inner_key);
            }
            format!("{key}.{inner_key}")
        } else {
            table.remove(&key);
            key
        };
        warnings.push(SettingsWarning::InvalidValue { key: path, message });
    }

    match Settings::deserialize(table) {
        Ok(settings) => settings,
        Err(error) => {
            // Unreachable while every invalid leaf is removed above; defaults keep the app
            // usable should a future field type defeat the probing.
            debug_assert!(
                false,
                "settings still invalid after removing bad keys: {error}"
            );
            warnings.push(SettingsWarning::InvalidValue {
                key: "settings".to_owned(),
                message: error.message().to_owned(),
            });
            Settings::default()
        }
    }
}

/// Deserializes a one-key table, returning the parser's message on failure.
fn probe(table: toml::Table) -> Result<(), String> {
    Settings::deserialize(table)
        .map(drop)
        .map_err(|error| error.message().to_owned())
}

/// Moves sizes and widths into their allowed ranges.
fn clamp_ranges(settings: &mut Settings, warnings: &mut Vec<SettingsWarning>) {
    let appearance = &mut settings.appearance;
    clamp_f32(
        &mut appearance.ui_size,
        &AppearanceSettings::UI_SIZE_RANGE,
        AppearanceSettings::default().ui_size,
        "appearance.ui_size",
        warnings,
    );
    clamp_f32(
        &mut appearance.code_size,
        &AppearanceSettings::CODE_SIZE_RANGE,
        AppearanceSettings::default().code_size,
        "appearance.code_size",
        warnings,
    );

    let range = DiffSettings::TAB_WIDTH_RANGE;
    let tab_width = settings.diff.tab_width;
    let clamped = tab_width.clamp(*range.start(), *range.end());
    if clamped != tab_width {
        warnings.push(SettingsWarning::Clamped {
            key: "diff.tab_width",
            found: f64::from(tab_width),
            used: f64::from(clamped),
        });
        settings.diff.tab_width = clamped;
    }
}

/// Clamps `value` into `range`; NaN (which TOML can express) takes `default`.
fn clamp_f32(
    value: &mut f32,
    range: &std::ops::RangeInclusive<f32>,
    default: f32,
    key: &'static str,
    warnings: &mut Vec<SettingsWarning>,
) {
    let used = if value.is_nan() {
        default
    } else {
        value.clamp(*range.start(), *range.end())
    };
    if used.to_bits() != value.to_bits() {
        warnings.push(SettingsWarning::Clamped {
            key,
            found: f64::from(*value),
            used: f64::from(used),
        });
        *value = used;
    }
}
