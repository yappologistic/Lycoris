//! Settings → Advanced: clearing the active repository's undo history (after asking), the
//! GitHub cache (its size on disk, and "Clear"), the GitHub changes a previous run left unsent
//! (Retry, Discard), opening the logs folder and the keymap file. The page ends in one quiet
//! line with the app's version ([`VERSION_LINE`]), for a problem report.
//!
//! A change Lycoris was sending when it quit may have reached GitHub, and its row says so. Retry
//! sends such a change again only when a second copy is harmless or can be checked first
//! (`GitHubWrites::retry`); otherwise it asks first ("Send again?") and sends it with
//! `GitHubWrites::retry_anyway` once the user agrees.
//!
//! Clearing the cache deletes every cached row and job log and compacts the file
//! ([`lycoris_store::CacheDb::clear`]); GitHub screens fetch again in full the next time they
//! revalidate, because the stored validators went with the rows. Unsent writes live in the data
//! database, which clearing never touches.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Task, div, prelude::FluentBuilder as _,
};
use lycoris_state::{GitHubWrites, NewNotice, WriteEntry, WriteState};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, StyledExt as _};

use super::SettingsScreen;
use super::rows::{Item, Row};
use crate::AppState;
use crate::operations::dialog::ConfirmDialog;

/// The line at the foot of the page: which Lycoris this is.
pub(crate) const VERSION_LINE: &str = concat!("Lycoris ", env!("CARGO_PKG_VERSION"));

/// The GitHub cache's size on disk, measured in the background when the screen opens, when
/// the Advanced page is shown and after clearing.
#[derive(Debug, Default)]
pub(crate) struct CacheSize {
    /// The last measurement, in bytes; `None` until the first one lands.
    bytes: Option<u64>,
    measuring: Option<Task<()>>,
}

impl SettingsScreen {
    /// The GitHub cache's size on disk as last measured, in bytes; `None` until measured.
    pub fn cache_size(&self) -> Option<u64> {
        self.cache_size.bytes
    }

    /// Measures the GitHub cache again; the row updates when the answer lands.
    pub(crate) fn measure_cache(&mut self, cx: &mut Context<'_, Self>) {
        let cache = AppState::global(cx).cache.clone();
        let size = cx.background_spawn(async move { cache.size() });
        self.cache_size.measuring = Some(cx.spawn(async move |this, cx| {
            let bytes = size.await;
            this.update(cx, |this, cx| {
                this.cache_size.bytes = Some(bytes);
                this.cache_size.measuring = None;
                cx.notify();
            })
            .ok();
        }));
    }
}

/// A cache size for people, in the unit that keeps it short: `0 KB`, `640 KB`, `12.4 MB`,
/// `1.2 GB` (powers of 1,024).
fn size_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    #[expect(
        clippy::cast_precision_loss,
        reason = "one decimal of a size is all that is shown"
    )]
    let tenths = |unit: u64| bytes as f64 / unit as f64;
    if bytes < MB {
        format!("{} KB", bytes.div_ceil(KB))
    } else if bytes < GB {
        format!("{:.1} MB", tenths(MB))
    } else {
        format!("{:.1} GB", tenths(GB))
    }
}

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

/// The page's items. `this` is the screen being drawn, `screen` its handle for the buttons.
pub(crate) fn items(this: &SettingsScreen, screen: &Entity<SettingsScreen>, cx: &App) -> Vec<Item> {
    let state = AppState::global(cx);
    let repository = state
        .workspace
        .read(cx)
        .active(cx)
        .map(|model| model.read(cx).name().to_string());
    let has_paths = state.paths.is_some();
    let mut items = vec![Item::Section("Data")];
    if let Some(repository) = repository {
        let screen = screen.clone();
        items.push(
            Row::new(
                "advanced-undo",
                "Undo history",
                // Asks first: the recorded states can hold the only copy of discarded work,
                // and clearing them cannot be undone.
                Button::new("advanced-clear-undo", "Clear").on_click({
                    let repository = repository.clone();
                    move |_, window, cx| {
                        let screen = screen.clone();
                        ConfirmDialog::open(
                            "Clear the undo history?",
                            format!(
                                "Nothing done in {repository} so far can be undone afterwards, \
                                 including changes you discarded."
                            ),
                            "Clear",
                            move |_, cx| screen.update(cx, SettingsScreen::clear_undo_history),
                            window,
                            cx,
                        );
                    }
                }),
            )
            .hint(format!(
                "Forget what can be undone in {repository}; the recorded states are deleted"
            ))
            .keywords("undo oplog history clear reset")
            .into(),
        );
    }
    let cache_screen = screen.clone();
    let size = this
        .cache_size
        .bytes
        .map_or_else(|| "Measuring…".to_owned(), size_label);
    items.push(
        Row::new(
            "advanced-cache",
            "GitHub cache",
            Button::new("advanced-clear-cache", "Clear").on_click(move |_, _, cx| {
                cache_screen.update(cx, SettingsScreen::clear_cache);
            }),
        )
        .hint(format!(
            "{size} on disk; pull requests, issues, runs and logs are fetched again"
        ))
        .keywords("cache clear github offline size disk")
        .into(),
    );
    let writes = state.github.writes.read(cx).entries();
    if !writes.is_empty() {
        items.push(Item::Section("GitHub changes not sent"));
        items.extend(
            writes
                .iter()
                .enumerate()
                .map(|(position, entry)| Item::Block {
                    keywords: "github writes changes pending not sent retry discard queue",
                    element: write_row(position, entry, &state.github.writes, cx),
                }),
        );
    }
    if has_paths {
        items.push(Item::Section("Files"));
        items.push(
            Row::new(
                "advanced-logs",
                "Logs",
                Button::new("advanced-open-logs", "Open folder").on_click(|_, _, cx| {
                    if let Some(paths) = AppState::global(cx).paths.clone() {
                        cx.open_with_system(&paths.log_dir());
                    }
                }),
            )
            .hint("Useful when reporting a problem")
            .keywords("log logs debug folder")
            .into(),
        );
        let keymap_screen = screen.clone();
        items.push(
            Row::new(
                "advanced-keymap",
                "Key bindings",
                Button::new("advanced-open-keymap", "Open file").on_click(move |_, _, cx| {
                    keymap_screen.update(cx, SettingsScreen::open_keymap_file);
                }),
            )
            .hint("keymap.toml; changes apply when Lycoris gets focus again")
            .keywords("keymap shortcuts keyboard bindings")
            .into(),
        );
    }
    items.push(Item::Block {
        keywords: "version about lycoris release build",
        element: version_line(cx),
    });
    items
}

/// [`VERSION_LINE`], small and quiet, under the page's last row.
fn version_line(cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .debug_selector(|| "advanced-version".into())
        .pt_4()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_tertiary)
        .child(VERSION_LINE)
        .into_any_element()
}

/// One unsent write: what it changes, why it is listed, and Retry and Discard. A write
/// being sent has neither; a queued one can still be discarded. Retry on a change that may
/// already be on GitHub, and that cannot be checked there, asks before sending it again.
fn write_row(
    position: usize,
    entry: &WriteEntry,
    writes: &Entity<GitHubWrites>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let id = entry.id;
    let account = format!("{} on {}", entry.account.login, entry.account.host);
    let status = match entry.state {
        WriteState::NotSent if entry.can_retry && entry.may_have_been_sent => {
            "May have been sent: Lycoris quit while it was on its way"
        }
        WriteState::NotSent if entry.can_retry => "Not sent: Lycoris quit before sending it",
        WriteState::NotSent => "Not sent, and this version can't read it to send again",
        WriteState::Queued => "Waiting to send",
        WriteState::Sending => "Sending",
    };
    let retry = (entry.state == WriteState::NotSent && entry.can_retry).then(|| {
        let writes = writes.clone();
        let confirm = entry.retry_needs_confirmation();
        let label = entry.label.clone();
        Button::new(
            SharedString::from(format!("advanced-write-retry-{position}")),
            "Retry",
        )
        .on_click(move |_, window, cx| {
            if !confirm {
                writes.update(cx, |writes, cx| writes.retry(id, cx));
                return;
            }
            let writes = writes.clone();
            ConfirmDialog::open(
                "Send again?",
                format!(
                    "\u{201c}{label}\u{201d} may have reached GitHub before Lycoris quit. \
                     Sending it again could make the change twice."
                ),
                "Send again",
                move |_, cx| {
                    writes.update(cx, |writes, cx| writes.retry_anyway(id, cx));
                },
                window,
                cx,
            );
        })
    });
    let discard = matches!(entry.state, WriteState::NotSent | WriteState::Queued).then(|| {
        let writes = writes.clone();
        Button::new(
            SharedString::from(format!("advanced-write-discard-{position}")),
            "Discard",
        )
        .ghost()
        .on_click(move |_, _, cx| {
            writes.update(cx, |writes, cx| writes.discard(id, cx));
        })
    });
    div()
        .id(("advanced-write", position))
        .debug_selector(move || format!("advanced-write-{position}"))
        .flex()
        .items_center()
        .gap_4()
        .min_h(metrics::SETTINGS_ROW_MIN_HEIGHT)
        .py_2()
        .when(position > 0, |row| {
            row.border_t(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
        })
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .type_style(typography.md())
                        .text_color(colors.text_primary)
                        .child(entry.label.clone()),
                )
                // The state and the account as separate spans, never "a · b".
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_4()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(status)
                        .child(account),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .children(discard)
                .children(retry),
        )
        .into_any_element()
}

/// Deletes everything the GitHub cache holds (rows, validators, job logs) in the background,
/// then measures it again. Unsent writes stay: they are in the data database.
pub(crate) fn clear_cache(cx: &mut Context<'_, SettingsScreen>) -> Task<()> {
    let state = AppState::global(cx);
    let cache = state.cache.clone();
    let notices = state.notices.clone();
    // What is kept in memory beside the database (scopes read ahead, recent job logs) goes
    // too, so nothing cleared from disk comes back from memory.
    lycoris_state::clear_github_memory(None, cx);
    let clear = cx.background_spawn(async move { cache.clear() });
    cx.spawn(async move |this, cx| {
        let notice = match clear.await {
            Ok(()) => NewNotice::success("Cleared the GitHub cache"),
            Err(error) => NewNotice::error("Couldn't clear the GitHub cache").caused_by(&error),
        };
        notices.update(cx, |notices, cx| {
            notices.post(notice, cx);
        });
        this.update(cx, SettingsScreen::measure_cache).ok();
    })
}

/// Creates the keymap file with a short explanation when it does not exist, then opens it
/// with the desktop's default application.
pub(crate) fn open_keymap_file(cx: &mut App) -> Option<Task<()>> {
    let path: PathBuf = AppState::global(cx).paths.as_ref()?.keymap_file();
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
        Ok(()) => cx.update(|cx| cx.open_with_system(&path)),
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

#[cfg(test)]
mod tests {
    use super::size_label;

    #[test]
    fn sizes_read_in_the_shortest_unit() {
        assert_eq!(size_label(0), "0 KB");
        assert_eq!(size_label(1), "1 KB");
        assert_eq!(size_label(640 * 1024), "640 KB");
        assert_eq!(size_label(13_002_342), "12.4 MB");
        assert_eq!(size_label(1_288_490_189), "1.2 GB");
    }
}
