//! Key bindings: the embedded default keymap merged with the user's `keymap.toml`.
//!
//! Both files use the same TOML format, a list of `[[binding]]` tables:
//!
//! ```toml
//! [[binding]]
//! keys = "ctrl-shift-up"   # one keystroke, or a space-separated sequence
//! action = "sync::Push"    # a registered action's full name, or "none"
//! context = "Workspace"    # optional key context predicate
//! ```
//!
//! # Merge rules
//!
//! The defaults load first, then the user file. An action the user file binds loses all its
//! default bindings, so "rebinding" replaces rather than adds. `action = "none"` disables
//! whatever its keys would trigger in that context (GPUI's `NoAction`).
//!
//! # Errors
//!
//! A broken entry never stops the rest of the keymap from loading. Unknown actions,
//! unparsable keystrokes or contexts and malformed entries are skipped and returned as
//! [`KeymapIssue`]s. A user file that is not valid TOML is ignored as a whole. Each load
//! that finds issues shows them as one warning notice listing every skipped entry
//! ([`issues_notice`]), which also logs them; the next load replaces that notice, or
//! dismisses it once the file is fixed. Without a notice centre they are logged together as
//! one warning ([`log_issues`]).
//!
//! # Threading
//!
//! Parsing and resolving are pure and run on the UI thread (the files are a few kilobytes).
//! Reading the user file from disk happens on the background executor ([`reload_user_keymap`]).

use std::{fmt, path::PathBuf, rc::Rc};

use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    Action, App, AppContext as _, FocusHandle, Global, KeyBinding, KeyBindingContextPredicate,
    Keystroke, NoAction, SharedString, Task, Window, actions,
};
use lycoris_state::{
    ConfigChange, ConfigWatcher, NewNotice, NoticeAction, NoticeId, SettingsModel,
};
use serde::Deserialize;

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};

actions!(
    keymap,
    [
        /// Opens the user's `keymap.toml` file, creating it with a starter comment if missing.
        OpenKeymapFile,
    ]
);

/// The comment a new keymap file starts with.
const KEYMAP_TEMPLATE: &str = "\
# Lycoris key bindings. Entries here replace the defaults for the actions they bind.
#
# [[binding]]
# keys = \"ctrl-shift-s\"
# action = \"stashes::StashAll\"
# context = \"Workspace\"
#
# The command palette shows every command with its keys. An entry with
# action = \"none\" makes its keys do nothing.
";

/// The action name that disables a binding.
const NO_ACTION: &str = "none";

/// Which file an entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeymapSource {
    /// The default keymap compiled into the binary.
    Default,
    /// The user's `keymap.toml`.
    User,
}

impl fmt::Display for KeymapSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Default => "default keymap",
            Self::User => "keymap.toml",
        })
    }
}

/// One keymap problem: an entry that was skipped, or a file that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeymapIssue {
    /// The file the problem is in.
    pub source: KeymapSource,
    /// The 1-based position of the `[[binding]]` entry, or `None` for a whole-file problem.
    pub entry: Option<usize>,
    /// What is wrong, in plain words.
    pub message: String,
}

impl fmt::Display for KeymapIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entry {
            Some(entry) => write!(f, "{} binding {entry}: {}", self.source, self.message),
            None => write!(f, "{}: {}", self.source, self.message),
        }
    }
}

/// One `[[binding]]` table as written in a file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    keys: String,
    action: String,
    #[serde(default)]
    context: Option<String>,
}

/// The top level of a keymap file. Entries are kept as raw values so one malformed entry
/// is reported on its own instead of failing the whole file.
#[derive(Debug, Default, Deserialize)]
struct File {
    #[serde(default)]
    binding: Vec<toml::Value>,
}

/// A parsed entry whose action name and context resolved.
struct Resolved {
    action_name: String,
    binding: KeyBinding,
}

/// Builds the merged binding list from the default keymap text and the user's file text
/// (if there is one), and reports every entry that was skipped.
pub fn build_bindings(
    default_source: &str,
    user_source: Option<&str>,
    cx: &App,
) -> (Vec<KeyBinding>, Vec<KeymapIssue>) {
    let mut issues = Vec::new();
    let defaults = resolve_file(default_source, KeymapSource::Default, cx, &mut issues);
    let user = user_source.map_or_else(Vec::new, |source| {
        resolve_file(source, KeymapSource::User, cx, &mut issues)
    });

    let rebound: Vec<String> = user
        .iter()
        .map(|entry| entry.action_name.clone())
        .filter(|name| name != NO_ACTION)
        .collect();
    let bindings = defaults
        .into_iter()
        .filter(|entry| !rebound.contains(&entry.action_name))
        .chain(user)
        .map(|entry| entry.binding)
        .collect();
    (bindings, issues)
}

fn resolve_file(
    source: &str,
    origin: KeymapSource,
    cx: &App,
    issues: &mut Vec<KeymapIssue>,
) -> Vec<Resolved> {
    let file: File = match toml::from_str(source) {
        Ok(file) => file,
        Err(error) => {
            issues.push(KeymapIssue {
                source: origin,
                entry: None,
                message: format!("not valid TOML, ignored: {}", error.message()),
            });
            return Vec::new();
        }
    };
    file.binding
        .into_iter()
        .enumerate()
        .filter_map(|(index, value)| match resolve_entry(value, cx) {
            Ok(resolved) => Some(resolved),
            Err(message) => {
                issues.push(KeymapIssue {
                    source: origin,
                    entry: Some(index + 1),
                    message,
                });
                None
            }
        })
        .collect()
}

fn resolve_entry(value: toml::Value, cx: &App) -> Result<Resolved, String> {
    let entry: Entry = value
        .try_into()
        .map_err(|error: toml::de::Error| format!("malformed entry: {}", error.message()))?;
    let action: Box<dyn Action> = if entry.action == NO_ACTION {
        Box::new(NoAction)
    } else {
        cx.build_action(&entry.action, None)
            .map_err(|_| format!("unknown action {:?}", entry.action))?
    };
    let context = entry
        .context
        .as_deref()
        .map(|context| {
            KeyBindingContextPredicate::parse(context)
                .map(Rc::new)
                .map_err(|_| format!("invalid context {context:?}"))
        })
        .transpose()?;
    let binding = KeyBinding::load(&entry.keys, action, context, false, None, cx)
        .map_err(|_| format!("invalid keys {:?}", entry.keys))?;
    Ok(Resolved {
        action_name: entry.action,
        binding,
    })
}

/// Replaces every key binding in the app with the component defaults, the default keymap
/// and `user_source`, and returns what was skipped.
///
/// GPUI cannot remove single bindings, so this clears the keymap and binds everything again,
/// including the bindings `lycoris-ui` components register in code (they load first, so the
/// keymap files override them).
pub fn apply(user_source: Option<&str>, cx: &mut App) -> Vec<KeymapIssue> {
    let (bindings, issues) = build_bindings(lycoris_assets::default_keymap(), user_source, cx);
    cx.clear_key_bindings();
    lycoris_ui::bind_keys(cx);
    cx.bind_keys(bindings);
    issues
}

/// Logs keymap issues as one warning, so a broken file produces one log entry, not dozens.
pub fn log_issues(issues: &[KeymapIssue]) {
    if issues.is_empty() {
        return;
    }
    let list = issues
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    tracing::warn!(count = issues.len(), "skipped key bindings: {list}");
}

/// The warning notice for keymap `issues`: how many entries were skipped, each one named in
/// the details ("keymap.toml binding 3: unknown action ..."), with Copy details. `None`
/// when there are none.
pub fn issues_notice(issues: &[KeymapIssue]) -> Option<NewNotice> {
    let title = match issues.len() {
        0 => return None,
        1 => "1 keymap entry couldn't be loaded and was skipped".to_owned(),
        count => format!("{count} keymap entries couldn't be loaded and were skipped"),
    };
    let detail = issues
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    Some(
        NewNotice::warning(title)
            .detail(detail)
            .action(NoticeAction::CopyDetails),
    )
}

/// Shows `issues` as one warning notice in place of the one an earlier load posted
/// (`previous`, dismissed even when there is nothing new to show) and returns it. Logs them
/// instead when there is no notice centre.
fn report_issues(
    issues: &[KeymapIssue],
    previous: Option<NoticeId>,
    cx: &mut App,
) -> Option<NoticeId> {
    let Some(notices) = cx
        .try_global::<AppState>()
        .map(|state| state.notices.clone())
    else {
        log_issues(issues);
        return None;
    };
    let notice = issues_notice(issues);
    notices.update(cx, |notices, cx| {
        if let Some(previous) = previous {
            notices.dismiss(previous, cx);
        }
        // Posting logs the notice, details included.
        notice.map(|notice| notices.post(notice, cx))
    })
}

/// Where the user keymap lives and what was last loaded from it.
///
/// A GPUI global, installed by [`init`]. `loaded` is the file's text at the last valid apply
/// (`None` when the file did not exist), and `seen` is the text last read from disk (including
/// invalid TOML). Keeping both means a broken edit posts its notice once and never drops the
/// previously working bindings.
struct UserKeymap {
    path: Option<PathBuf>,
    loaded: Option<String>,
    seen: Option<String>,
    reading: Option<Task<()>>,
    /// The notice listing the last load's issues, while there were any.
    notice: Option<NoticeId>,
}

impl Global for UserKeymap {}

/// Keeps the config-directory watch alive for the rest of the session: the task owns the
/// inotify watcher and applies its changes.
struct ConfigWatchHandle {
    _task: Task<()>,
}

impl Global for ConfigWatchHandle {}

/// Loads the default keymap and the user's keymap file at `path` (read synchronously: this
/// runs once, before the first window opens), registers the "Open keymap file" palette command
/// and remembers the path for later reloads. `None` means there is no config directory; only
/// the defaults load.
pub fn init(path: Option<PathBuf>, cx: &mut App) {
    cx.on_action(|_: &OpenKeymapFile, cx| {
        if let Some(task) = open_keymap_file(cx) {
            task.detach();
        }
    });
    CommandRegistry::register(
        Command::new(OpenKeymapFile, "Open keymap file", Category::Settings)
            .synonyms(&["edit keymap", "keymap.toml", "key bindings", "shortcuts"])
            .available(Availability::When(Rc::new(|_, cx| {
                AppState::global(cx).paths.is_some()
            }))),
        cx,
    );
    let loaded = path.as_deref().and_then(read_user_file);
    let issues = apply(loaded.as_deref(), cx);
    let notice = report_issues(&issues, None, cx);
    cx.set_global(UserKeymap {
        path,
        loaded: loaded.clone(),
        seen: loaded,
        reading: None,
        notice,
    });
}

/// Creates `keymap.toml` with a starter comment if missing, then opens it in the configured
/// external editor.
pub fn open_keymap_file(cx: &mut App) -> Option<Task<()>> {
    let path = AppState::global(cx).paths.as_ref()?.keymap_file();
    let notices = AppState::global(cx).notices.clone();
    let create = {
        let path = path.clone();
        cx.background_spawn(async move {
            if path.exists() {
                return Ok(());
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, KEYMAP_TEMPLATE)
        })
    };
    Some(cx.spawn(async move |cx| match create.await {
        Ok(()) => cx.update(|cx| {
            crate::integrations::open_in_editor(&path, None, cx).detach();
        }),
        Err(error) => {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::error("Couldn't create the keymap file").caused_by(&error),
                    cx,
                );
            });
        }
    }))
}

/// Watches the user's config directory with one inotify watch (100 ms debounce) so hand edits
/// to `keymap.toml` and `settings.toml` apply live even without a focus change.
/// Focus-time reloads stay as a fallback when watching cannot start.
///
/// The watch is set up on the background executor (it may create the directory and asks the
/// kernel for the watch), so a launch does none of that on the UI thread before its first
/// frame; the task that then serves the changes owns the watcher for the rest of the run.
pub fn watch_config(cx: &mut App) {
    let Some(config_dir) = AppState::global(cx)
        .paths
        .as_ref()
        .map(|paths| paths.config.clone())
    else {
        return;
    };
    let started = cx.background_spawn(async move { ConfigWatcher::start(&config_dir) });
    let task = cx.spawn(async move |cx| match started.await {
        Ok((watcher, mut changes)) => {
            while let Some(change) = changes.next().await {
                cx.update(|cx| apply_config_change(change, cx));
            }
            drop(watcher);
        }
        Err(error) => {
            tracing::warn!(%error, "config directory watcher unavailable; reloading on focus only");
        }
    });
    cx.set_global(ConfigWatchHandle { _task: task });
}

/// Drains debounced [`ConfigChange`] events from `changes` and triggers the matching live
/// reload on the UI thread. No timer or polling: waits solely on the channel.
pub fn serve_config_changes(
    mut changes: UnboundedReceiver<ConfigChange>,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        while let Some(change) = changes.next().await {
            cx.update(|cx| apply_config_change(change, cx));
        }
    })
}

/// Applies one debounced [`ConfigChange`]: reloads `keymap.toml` and/or `settings.toml`.
pub fn apply_config_change(change: ConfigChange, cx: &mut App) {
    if change.keymap {
        reload_user_keymap(cx);
    }
    if change.settings {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, SettingsModel::reload);
    }
}

/// Reads the user keymap again on the background executor and, if its text changed since
/// the last load, applies it. Called by the config directory watcher and on window
/// focus as a fallback. Latest wins: a reload still reading is replaced.
///
/// A file that is not valid TOML never drops the previously working bindings: the old
/// bindings stay active and the warning notice is shown until the file is fixed.
pub fn reload_user_keymap(cx: &mut App) {
    let Some(path) = cx
        .try_global::<UserKeymap>()
        .and_then(|keymap| keymap.path.clone())
    else {
        return;
    };
    let read = cx.background_spawn(async move { read_user_file(&path) });
    let task = cx.spawn(async move |cx| {
        let text = read.await;
        cx.update(|cx| {
            let changed = cx
                .try_global::<UserKeymap>()
                .is_some_and(|keymap| keymap.seen != text);
            if !changed {
                return;
            }
            if let Some(source) = text.as_deref()
                && let Err(error) = toml::from_str::<File>(source)
            {
                tracing::warn!(
                    error = error.message(),
                    "keymap.toml is not valid TOML; keeping previous key bindings"
                );
                let issue = KeymapIssue {
                    source: KeymapSource::User,
                    entry: None,
                    message: format!("not valid TOML, ignored: {}", error.message()),
                };
                let previous = cx.global_mut::<UserKeymap>().notice.take();
                let notice = report_issues(&[issue], previous, cx);
                let keymap = cx.global_mut::<UserKeymap>();
                keymap.seen = text;
                keymap.notice = notice;
                return;
            }
            tracing::info!("keymap.toml changed; reloading key bindings");
            let issues = apply(text.as_deref(), cx);
            let previous = cx.global_mut::<UserKeymap>().notice.take();
            let notice = report_issues(&issues, previous, cx);
            let keymap = cx.global_mut::<UserKeymap>();
            keymap.loaded.clone_from(&text);
            keymap.seen = text;
            keymap.notice = notice;
        });
    });
    cx.global_mut::<UserKeymap>().reading = Some(task);
}

/// The user keymap's text, or `None` when it does not exist. Other read errors are logged
/// and treated as "no user keymap", so the defaults still work.
fn read_user_file(path: &std::path::Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read keymap.toml; using the defaults");
            None
        }
    }
}

/// The actions the user's `keymap.toml` binds, by full name. Their bindings all come from
/// that file (binding an action there replaces its defaults), so the shortcut sheet marks
/// them as the user's. Empty without a user keymap.
pub fn user_bound_actions(cx: &App) -> Vec<String> {
    let Some(text) = cx
        .try_global::<UserKeymap>()
        .and_then(|keymap| keymap.loaded.as_deref())
    else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    resolve_file(text, KeymapSource::User, cx, &mut issues)
        .into_iter()
        .map(|entry| entry.action_name)
        .filter(|name| name != NO_ACTION)
        .collect()
}

/// The binding to show for `action` in menus, hints and the palette: the first one the
/// keymap lists for it in the key contexts around `focus` (the focused element when
/// `None`). The default keymap lists an action's primary keys first (Ctrl+K before its
/// Ctrl+Shift+P alias), and a user file that binds the action replaces the defaults, so its
/// first entry wins. `None` when no binding applies there.
pub fn shown_binding(
    action: &dyn Action,
    focus: Option<&FocusHandle>,
    window: &Window,
    cx: &App,
) -> Option<KeyBinding> {
    let focused = window.focused(cx);
    let bindings = match focus.or(focused.as_ref()) {
        Some(focus) => window.bindings_for_action_in(action, focus),
        None => window.bindings_for_action(action),
    };
    bindings.into_iter().next()
}

/// The keycap labels for `binding`, one per key: `["Ctrl", "Shift", "↑"]`. A sequence
/// lists the keys of each keystroke in order.
pub fn keycap_labels(binding: &KeyBinding) -> Vec<SharedString> {
    binding
        .keystrokes()
        .iter()
        .flat_map(|keystroke| keystroke_labels(keystroke.inner()))
        .collect()
}

/// The keycap labels for `binding`, one list per keystroke: `[["Ctrl", "K"]]`, or
/// `[["G"], ["P"]]` for the sequence "g p".
pub fn keycap_chords(binding: &KeyBinding) -> Vec<Vec<SharedString>> {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke_labels(keystroke.inner()))
        .collect()
}

/// `binding` drawn as keycaps, a sequence's keystrokes set apart ([`keycap_chords`]).
pub fn keycaps(binding: &KeyBinding) -> lycoris_ui::Keycaps {
    lycoris_ui::Keycaps::sequence(keycap_chords(binding))
}

/// `binding` as menus and tooltips write it: the keys of a keystroke joined by "+", the
/// keystrokes of a sequence by a space ("Ctrl+Shift+G", "G P").
pub fn shortcut_text(binding: &KeyBinding) -> SharedString {
    keycap_chords(binding)
        .iter()
        .map(|keys| keys.join("+"))
        .collect::<Vec<_>>()
        .join(" ")
        .into()
}

fn keystroke_labels(keystroke: &Keystroke) -> Vec<SharedString> {
    let modifiers = keystroke.modifiers;
    [
        (modifiers.control, "Ctrl"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
        (modifiers.platform, "Super"),
        (modifiers.function, "Fn"),
    ]
    .into_iter()
    .filter_map(|(held, label)| held.then_some(SharedString::from(label)))
    .chain([key_label(&keystroke.key)])
    .collect()
}

/// How a key name reads on a keycap.
fn key_label(key: &str) -> SharedString {
    let named = match key {
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        "escape" => "Esc",
        "pageup" => "Page Up",
        "pagedown" => "Page Down",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "enter" => "Enter",
        "space" => "Space",
        "tab" => "Tab",
        "home" => "Home",
        "end" => "End",
        "insert" => "Insert",
        _ => {
            let mut chars = key.chars();
            return match chars.next() {
                Some(first) => {
                    SharedString::from(first.to_uppercase().chain(chars).collect::<String>())
                }
                None => SharedString::default(),
            };
        }
    };
    SharedString::from(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(keys: &str, expected: &[&str]) {
        let keystrokes: Vec<SharedString> = keys
            .split_whitespace()
            .flat_map(|source| {
                let keystroke = Keystroke::parse_with_os(source, gpui::OperatingSystem::Linux)
                    .unwrap_or_else(|error| panic!("{source}: {error}"));
                keystroke_labels(&keystroke)
            })
            .collect();
        assert_eq!(keystrokes, expected);
    }

    #[test]
    fn keycaps_read_like_the_design() {
        check("ctrl-k", &["Ctrl", "K"]);
        check("ctrl-shift-up", &["Ctrl", "Shift", "↑"]);
        check("ctrl-\\", &["Ctrl", "\\"]);
        check("ctrl--", &["Ctrl", "-"]);
        check("escape", &["Esc"]);
        check("f5", &["F5"]);
        check("g g", &["G", "G"]);
    }

    /// A sequence keeps its keystrokes apart, so it is drawn and written unlike a
    /// chord ("G P", two groups of keycaps; never "G+P").
    #[test]
    fn a_sequence_keeps_its_keystrokes_apart() {
        let binding = |keys: &'static str| KeyBinding::new(keys, NoAction, None);
        let chords = |keys: &'static str| -> Vec<Vec<String>> {
            keycap_chords(&binding(keys))
                .into_iter()
                .map(|chord| chord.into_iter().map(String::from).collect())
                .collect()
        };
        assert_eq!(chords("g p"), [["G"], ["P"]]);
        assert_eq!(chords("ctrl-shift-g"), [vec!["Ctrl", "Shift", "G"]]);
        assert_eq!(chords("ctrl-k ctrl-s"), [["Ctrl", "K"], ["Ctrl", "S"]]);
        assert_eq!(shortcut_text(&binding("g p")), "G P");
        assert_eq!(shortcut_text(&binding("ctrl-shift-g")), "Ctrl+Shift+G");
    }

    #[test]
    fn issues_name_the_file_and_entry() {
        let issue = KeymapIssue {
            source: KeymapSource::User,
            entry: Some(3),
            message: "unknown action \"nope::Nope\"".into(),
        };
        assert_eq!(
            issue.to_string(),
            "keymap.toml binding 3: unknown action \"nope::Nope\""
        );
    }
}
