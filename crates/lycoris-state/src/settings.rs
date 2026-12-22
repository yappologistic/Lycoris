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
//! - A file that cannot be used at all (not valid TOML, unreadable) is never written, moved or
//!   replaced: the settings in use stay (the defaults at start), and one banner says what is
//!   wrong until the file is fixed. Changes made in the app meanwhile stay in memory; once
//!   the file can be read again they are added to what the user wrote there and saved.
//! - A failed save keeps the new value in memory (the app goes on with it) and posts one
//!   error toast; a later change tries again.
//! - Load warnings are logged; those that changed a value (a bad or clamped value) also become
//!   one warning banner listing them. The banner goes away once the file has no problem left.
//!
//! # Threading
//!
//! The first load happens before the event loop ([`SettingsModel::load`]), like the window's
//! own setup. Every later file access (save, [`SettingsModel::reload`]) runs on the
//! background executor.

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_store::{
    AppearanceSettings, DiffSettings, Paths, Settings, SettingsWarning, StoreError,
};

use crate::notices::{NewNotice, NoticeAction, NoticeCenter, NoticeId, Placement};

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
    /// While the file cannot be used: the settings the app had when it last agreed with the
    /// file, so that later changes can be told from them. Nothing is saved while it is set.
    held_back: Option<Settings>,
    /// The settings last read from the file or saved to it.
    in_file: Settings,
    /// The problem the banner about the file describes, and the banner: it is posted once per
    /// problem, not on every reload (the window gaining focus reloads).
    problem: Option<(String, NoticeId)>,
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
        let read = match &paths {
            Some(paths) => lycoris_store::read_settings(paths),
            None => Ok((Settings::default(), Vec::new())),
        };
        let mut model = SettingsModel {
            paths,
            settings: Settings::default(),
            notices,
            saving: None,
            save_again: false,
            reloading: None,
            held_back: None,
            in_file: Settings::default(),
            problem: None,
            changes: 0,
        };
        match read {
            Ok((settings, warnings)) => {
                model.in_file = settings.clone();
                model.settings = settings;
                model.note_load_warnings(&warnings, cx);
            }
            Err(problem) => model.note_unusable_file(&problem, "The defaults are in use", cx),
        }
        model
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
                    Ok(read) => read,
                    Err(problem) => {
                        model.note_unusable_file(&problem, CURRENT_STAY, cx);
                        return;
                    }
                };
                if let Some(base) = model.held_back.take() {
                    model.note_load_warnings(&warnings, cx);
                    model.take_up_fixed_file(settings, &base, cx);
                    return;
                }
                // A change made since the read started, saved or not, is newer than what was
                // read; it wins. An unchanged file needs nothing, not even its warnings again.
                if model.changes != changes || model.saving.is_some() {
                    return;
                }
                model.note_load_warnings(&warnings, cx);
                model.in_file = settings.clone();
                if settings != model.settings {
                    model.settings = settings;
                    cx.notify();
                }
            });
        }));
    }

    /// Goes on from `file`, what the settings file holds now that it can be used again, adding
    /// the changes made in the app since `base` and saving them.
    fn take_up_fixed_file(&mut self, file: Settings, base: &Settings, cx: &mut Context<'_, Self>) {
        let merged =
            lycoris_store::carry_changes(&file, base, &self.settings).unwrap_or_else(|error| {
                tracing::warn!(%error, "the changes made meanwhile are lost");
                file.clone()
            });
        let changed = merged != file;
        self.in_file = file;
        if merged != self.settings {
            self.settings = merged;
            cx.notify();
        }
        if changed {
            self.changes += 1;
            self.save(cx);
        }
    }

    /// Notes that the file cannot be used and posts the banner saying so, once per problem.
    /// The settings in use stay (`in_use` says which they are), and changes are held back from
    /// the file until it is fixed.
    fn note_unusable_file(
        &mut self,
        problem: &SettingsWarning,
        in_use: &str,
        cx: &mut Context<'_, Self>,
    ) {
        if self.held_back.is_none() {
            self.held_back = Some(self.in_file.clone());
        }
        let message = match problem {
            SettingsWarning::InvalidFile { message } => {
                format!("settings.toml is not valid TOML: {message}")
            }
            SettingsWarning::Unreadable { message } => {
                format!("settings.toml could not be read: {message}")
            }
            other => other.to_string(),
        };
        if self
            .problem
            .as_ref()
            .is_some_and(|(shown, _)| *shown == message)
        {
            return;
        }
        tracing::warn!(%problem, "settings.toml cannot be used");
        let detail = format!(
            "{message}\n{in_use} until the file is fixed. Lycoris leaves the file as it is and \
             saves what you change here once it is fixed."
        );
        self.show_problem(
            Some((message, "settings.toml could not be used", detail)),
            cx,
        );
    }

    /// Logs every load warning and shows one banner listing the ones that changed what the app
    /// uses (a value that could not be read or was clamped), or removes the banner when there
    /// are none. Unknown keys and a newer file version are only logged: the file still works.
    fn note_load_warnings(&mut self, warnings: &[SettingsWarning], cx: &mut Context<'_, Self>) {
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
        let problem = (!problems.is_empty()).then(|| {
            let detail = problems.join("\n");
            (
                detail.clone(),
                "Some settings in settings.toml could not be used",
                detail,
            )
        });
        self.show_problem(problem, cx);
    }

    /// Makes the banner about the file say `problem` (what identifies it, the title and the
    /// detail), or removes it. The same problem again leaves the banner alone, also when the
    /// user closed it.
    fn show_problem(
        &mut self,
        problem: Option<(String, &'static str, String)>,
        cx: &mut Context<'_, Self>,
    ) {
        let shown = self.problem.as_ref().map(|(shown, _)| shown);
        if shown == problem.as_ref().map(|(key, _, _)| key) {
            return;
        }
        let earlier = self.problem.take();
        self.problem = self.notices.update(cx, |notices, cx| {
            if let Some((_, id)) = earlier {
                notices.dismiss(id, cx);
            }
            problem.map(|(key, title, detail)| {
                let notice = NewNotice::warning(title)
                    .detail(detail)
                    .action(NoticeAction::CopyDetails)
                    .placement(Placement::Banner);
                (key, notices.post(notice, cx))
            })
        });
    }

    /// Writes the current settings, or queues one more write if a save is running. While the
    /// file cannot be used it is read again instead: when it was fixed meanwhile, the changes
    /// are saved into it.
    fn save(&mut self, cx: &mut Context<'_, Self>) {
        if self.saving.is_some() {
            self.save_again = true;
            return;
        }
        if self.held_back.is_some() {
            self.reload(cx);
            return;
        }
        let Some(paths) = self.paths.clone() else {
            tracing::debug!("no config directory; settings are not saved");
            return;
        };
        let settings = self.settings.clone();
        let write = cx.background_spawn(async move {
            lycoris_store::save_settings(&paths, &settings).map(|()| settings)
        });
        self.saving = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |model, cx| {
                model.saving = None;
                match result {
                    Ok(saved) => model.in_file = saved,
                    Err(StoreError::InvalidSettings { message, .. }) => {
                        let problem = SettingsWarning::InvalidFile { message };
                        model.note_unusable_file(&problem, CURRENT_STAY, cx);
                    }
                    Err(error) => {
                        model.notices.update(cx, |notices, cx| {
                            notices.post(
                                NewNotice::error("Couldn't save settings")
                                    .caused_by(&error)
                                    .action(NoticeAction::CopyDetails),
                                cx,
                            );
                        });
                    }
                }
                if std::mem::take(&mut model.save_again) {
                    model.save(cx);
                }
            });
        }));
    }
}

/// Which settings are in use while the file cannot be used, for the banner about it.
const CURRENT_STAY: &str = "The current settings stay";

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
