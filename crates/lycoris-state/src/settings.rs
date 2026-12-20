//! [`SettingsModel`]: the loaded `settings.toml` as a GPUI entity.
//!
//! Views read [`SettingsModel::settings`] and observe the entity (`cx.observe`), so theme,
//! fonts and sizes apply live. Changes go through [`SettingsModel::update`], which keeps
//! every number in its allowed range, notifies observers at once, and writes the file on a
//! background task. The write edits the user's file in place (`lycoris_store::save_settings`
//! keeps comments, key order and formatting).
//!
//! # Invariants
//!
//! - Saves run one at a time, in order, and the last one always writes the latest value:
//!   changes made while a save runs are written by one more save right after it, never by a
//!   second writer racing the first.
//! - A reload never undoes a change: when the settings changed in the app after the reload
//!   started reading, what it read is older than the value shown and is dropped.
//! - A reload of a file that cannot be used at all (not valid TOML, unreadable) changes
//!   nothing: the settings in use stay, the file stays where it is (the user is most likely
//!   still editing it), and one banner says what is wrong until the file is fixed.
//! - A failed save keeps the new value in memory (the app goes on with it) and posts one
//!   error toast; a later change tries again.
//! - Load warnings are logged; those that changed a value (a bad or clamped value, a broken
//!   file moved aside) also become one warning banner listing them.
//!
//! # Threading
//!
//! The first load happens before the event loop ([`SettingsModel::load`]), like the window's
//! own setup. Every later file access (save, [`SettingsModel::reload`]) runs on the
//! background executor.

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_store::{AppearanceSettings, DiffSettings, Paths, Settings, SettingsWarning};

use crate::notices::{NewNotice, NoticeAction, NoticeCenter, Placement};

/// The app's settings, saved to `settings.toml` whenever they change.
pub struct SettingsModel {
    /// `None` when there is no config directory: settings work for the session but are not
    /// saved.
    paths: Option<Paths>,
    settings: Settings,
    notices: Entity<NoticeCenter>,
    /// The running save, if any.
    saving: Option<Task<()>>,
    /// A change arrived while a save was running; save again when it finishes.
    save_again: bool,
    /// The running reload, if any (latest wins).
    reloading: Option<Task<()>>,
    /// Why the file could not be used at the last reload, while it stays so: the banner is
    /// posted once per problem, not on every reload (the window gaining focus reloads).
    unusable_file: Option<String>,
    /// Counts the changes made through [`SettingsModel::update`], so a reload can tell that
    /// the value changed while it was reading the file.
    changes: u64,
}

impl std::fmt::Debug for SettingsModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsModel")
            .field("paths", &self.paths)
            .field("settings", &self.settings)
            .field("saving", &self.saving.is_some())
            .finish_non_exhaustive()
    }
}

impl SettingsModel {
    /// Reads the settings file (defaults when `paths` is `None` or the file is missing) and
    /// builds the model, posting any load warnings. Blocking file I/O: call it during
    /// startup, before the event loop runs, or from a test.
    pub fn load(
        paths: Option<Paths>,
        notices: Entity<NoticeCenter>,
        cx: &mut Context<'_, Self>,
    ) -> SettingsModel {
        let (settings, warnings) = match &paths {
            Some(paths) => lycoris_store::load_settings(paths),
            None => (Settings::default(), Vec::new()),
        };
        post_load_warnings(&warnings, &notices, cx);
        SettingsModel {
            paths,
            settings,
            notices,
            saving: None,
            save_again: false,
            reloading: None,
            unusable_file: None,
            changes: 0,
        }
    }

    /// The current settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Whether a save is running or waiting to run.
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Changes the settings with `change`. Numbers are clamped into their ranges; when
    /// anything differs, observers are notified and the file is saved in the background.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<'_, Self>) {
        let mut next = self.settings.clone();
        change(&mut next);
        clamp(&mut next);
        if next == self.settings {
            return;
        }
        self.settings = next;
        self.changes += 1;
        cx.notify();
        self.save(cx);
    }

    /// Re-reads the file in the background and applies what changed there (the user edited
    /// it by hand). The app calls this when the window gains focus. When the file changed,
    /// its warnings are posted as on startup.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        let changes = self.changes;
        let read = cx.background_spawn(async move { lycoris_store::read_settings(&paths) });
        self.reloading = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            // The model may be gone (the app is closing); then there is nothing to apply.
            let _ = this.update(cx, |model, cx| {
                model.reloading = None;
                let (settings, warnings) = match read {
                    Ok(read) => {
                        model.unusable_file = None;
                        read
                    }
                    Err(problem) => {
                        model.note_unusable_file(&problem, cx);
                        return;
                    }
                };
                // A change made since the read started, saved or not, is newer than what was
                // read; it wins. An unchanged file needs nothing, not even its warnings again.
                if model.changes != changes || model.saving.is_some() || settings == model.settings
                {
                    return;
                }
                post_load_warnings(&warnings, &model.notices, cx);
                model.settings = settings;
                cx.notify();
            });
        }));
    }

    /// Posts the banner for a file a reload could not use, once per problem. The settings in
    /// use stay.
    fn note_unusable_file(&mut self, problem: &SettingsWarning, cx: &mut Context<'_, Self>) {
        let message = match problem {
            SettingsWarning::InvalidFile { message, .. } => {
                format!("settings.toml is not valid TOML: {message}")
            }
            SettingsWarning::Unreadable { message } => {
                format!("settings.toml could not be read: {message}")
            }
            other => other.to_string(),
        };
        if self.unusable_file.as_ref() == Some(&message) {
            return;
        }
        tracing::warn!(%problem, "settings.toml changed but cannot be used");
        self.notices.update(cx, |notices, cx| {
            notices.post(
                NewNotice::warning("settings.toml could not be used")
                    .detail(format!(
                        "{message}\nThe current settings stay until the file is fixed."
                    ))
                    .action(NoticeAction::CopyDetails)
                    .placement(Placement::Banner),
                cx,
            );
        });
        self.unusable_file = Some(message);
    }

    /// Writes the current settings, or queues one more write if a save is running.
    fn save(&mut self, cx: &mut Context<'_, Self>) {
        if self.saving.is_some() {
            self.save_again = true;
            return;
        }
        let Some(paths) = self.paths.clone() else {
            tracing::debug!("no config directory; settings are not saved");
            return;
        };
        let settings = self.settings.clone();
        let write =
            cx.background_spawn(async move { lycoris_store::save_settings(&paths, &settings) });
        self.saving = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |model, cx| {
                model.saving = None;
                if let Err(error) = result {
                    model.notices.update(cx, |notices, cx| {
                        notices.post(
                            NewNotice::error("Couldn't save settings")
                                .caused_by(&error)
                                .action(NoticeAction::CopyDetails),
                            cx,
                        );
                    });
                }
                if std::mem::take(&mut model.save_again) {
                    model.save(cx);
                }
            });
        }));
    }
}

/// Keeps sizes and widths inside their ranges, the same ranges loading enforces.
fn clamp(settings: &mut Settings) {
    let appearance = &mut settings.appearance;
    let defaults = AppearanceSettings::default();
    appearance.ui_size = clamp_size(
        appearance.ui_size,
        &AppearanceSettings::UI_SIZE_RANGE,
        defaults.ui_size,
    );
    appearance.code_size = clamp_size(
        appearance.code_size,
        &AppearanceSettings::CODE_SIZE_RANGE,
        defaults.code_size,
    );
    let range = DiffSettings::TAB_WIDTH_RANGE;
    settings.diff.tab_width = settings.diff.tab_width.clamp(*range.start(), *range.end());
}

fn clamp_size(value: f32, range: &std::ops::RangeInclusive<f32>, default: f32) -> f32 {
    if value.is_nan() {
        default
    } else {
        value.clamp(*range.start(), *range.end())
    }
}

/// Logs every load warning and posts one banner listing the ones that changed what the app
/// uses (a value that could not be read or was clamped, a file that could not be read).
/// Unknown keys and a newer file version are only logged: the file still works.
fn post_load_warnings<T>(
    warnings: &[SettingsWarning],
    notices: &Entity<NoticeCenter>,
    cx: &mut Context<'_, T>,
) {
    let mut problems = Vec::new();
    for warning in warnings {
        tracing::warn!(%warning, "settings.toml");
        if !matches!(
            warning,
            SettingsWarning::UnknownKey { .. } | SettingsWarning::NewerVersion { .. }
        ) {
            problems.push(warning.to_string());
        }
    }
    if problems.is_empty() {
        return;
    }
    notices.update(cx, |notices, cx| {
        notices.post(
            NewNotice::warning("Some settings in settings.toml could not be used")
                .detail(problems.join("\n"))
                .action(NoticeAction::CopyDetails)
                .placement(Placement::Banner),
            cx,
        );
    });
}
