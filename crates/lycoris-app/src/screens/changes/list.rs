//! The file list of the Changes screen: its header (stage-all checkbox, count, filter and
//! tree toggles), the filter row, the virtualised rows, keyboard navigation and selection,
//! and the file context menu. Beside the `.gitignore` entries,
//! "Ignore only for me" writes the file's (or folder's) rule to `.git/info/exclude` instead. A double-click on a file opens
//! it in the editor, as the menu's "Open in editor" does (not a deleted file, not a folder).

use std::path::Path;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, ParentElement as _, ScrollStrategy, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, ButtonSize, CheckState, Checkbox, FileChange, IconButton, IconButtonSize, ListRow,
    Menu, MenuEntry, PopoverAnchor, PopoverPlacement, RowSelection, ScrollbarOverlay, StatusLetter,
    StyledExt as _, popover_at, row_menu_anchor,
};

use lycoris_ui::menu_actions::{SelectFirst, SelectLast, SelectNext, SelectPrevious};

use super::actions::{ExtendNext, ExtendPrevious, SelectAll, ToggleStage};
use super::rows::{FileRow, FolderRow, Row, RowKey, Section, StatusFilter};
use super::{Changes, staging};
use crate::diff_pane::shortcut_text;
use crate::panes::ContextMenu;

/// The `.gitignore` pattern for one file: anchored at the root, with the characters
/// `gitignore` reads as wildcards (`*`, `?`, `[`, `\`) escaped and a trailing space kept, so
/// the pattern matches this path and nothing else (`notes[1].md` would otherwise match
/// `notes1.md`). The leading `/` means `!` and `#` never start the line.
pub(super) fn file_pattern(path: &BStr) -> BString {
    let mut pattern = BString::from("/");
    for &byte in path.iter() {
        if matches!(byte, b'*' | b'?' | b'[' | b'\\') {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    // git drops trailing spaces from a pattern unless the last one is escaped.
    if pattern.ends_with(b" ") {
        let last = pattern.len() - 1;
        pattern.insert(last, b'\\');
    }
    pattern
}

/// The pattern for a folder: anchored, with the trailing `/` that matches only directories.
pub(super) fn folder_pattern(path: &BStr) -> BString {
    let mut pattern = file_pattern(path.strip_suffix(b"/").unwrap_or(path).as_bstr());
    pattern.push(b'/');
    pattern
}

/// The pattern for every file with `path`'s extension, if it has one.
pub(super) fn extension_pattern(path: &BStr) -> Option<BString> {
    let name = path.rsplit_str("/").next()?;
    let dot = name.rfind_byte(b'.').filter(|&dot| dot > 0)?;
    let mut pattern = BString::from("*");
    pattern.extend_from_slice(name.get(dot..)?);
    Some(pattern)
}

impl Changes {
    // Selection and the cursor.

    fn file_keys(&self) -> Vec<RowKey> {
        self.derived
            .list
            .file_rows()
            .map(|row| row.key.clone())
            .collect()
    }

    /// Moves the cursor to `key`, selecting only it (or extending from the anchor).
    pub(super) fn select(&mut self, key: RowKey, extend: bool, cx: &mut Context<'_, Self>) {
        if extend {
            let keys = self.file_keys();
            let anchor = self.anchor.clone().or_else(|| self.cursor.clone());
            let from = anchor
                .as_ref()
                .and_then(|anchor| keys.iter().position(|k| k == anchor));
            let to = keys.iter().position(|k| *k == key);
            if let (Some(from), Some(to)) = (from, to)
                && let Some(range) = keys.get(from.min(to)..=from.max(to))
            {
                self.selection = range.iter().cloned().collect();
            }
            self.anchor = anchor;
        } else {
            self.selection.clear();
            self.selection.insert(key.clone());
            self.anchor = Some(key.clone());
        }
        self.cursor = Some(key);
        self.reveal_cursor();
        self.sync_diff(cx);
        cx.notify();
    }

    fn toggle_selected(&mut self, key: RowKey, cx: &mut Context<'_, Self>) {
        if !self.selection.remove(&key) {
            self.selection.insert(key.clone());
        }
        self.anchor = Some(key.clone());
        self.cursor = Some(key);
        self.sync_diff(cx);
        cx.notify();
    }

    fn reveal_cursor(&self) {
        if let Some(index) = self
            .cursor
            .as_ref()
            .and_then(|cursor| self.derived.list.position(cursor))
        {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    /// Moves the cursor one file down or up.
    fn step(&mut self, forward: bool, extend: bool, cx: &mut Context<'_, Self>) {
        let keys = self.file_keys();
        if keys.is_empty() {
            return;
        }
        let current = self
            .cursor
            .as_ref()
            .and_then(|cursor| keys.iter().position(|key| key == cursor));
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(index), true) => (index + 1).min(keys.len().saturating_sub(1)),
            (Some(index), false) => index.saturating_sub(1),
        };
        if let Some(key) = keys.get(next) {
            self.select(key.clone(), extend, cx);
        }
    }

    /// Next or previous file from the diff (Ctrl+Alt+↓/↑).
    pub(super) fn step_file(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        self.step(forward, false, cx);
    }

    fn select_edge(&mut self, last: bool, cx: &mut Context<'_, Self>) {
        let keys = self.file_keys();
        let key = if last { keys.last() } else { keys.first() };
        if let Some(key) = key.cloned() {
            self.select(key, false, cx);
        }
    }

    fn select_all(&mut self, cx: &mut Context<'_, Self>) {
        self.selection = self.file_keys().into_iter().collect();
        cx.notify();
    }

    /// Space: stages or unstages the selection, then moves to the file after it.
    fn toggle_stage(&mut self, cx: &mut Context<'_, Self>) {
        let rows = self.targets();
        let Some(last) = rows.last().map(|row| row.key.clone()) else {
            return;
        };
        self.toggle_rows(&rows, cx);
        let keys = self.file_keys();
        if let Some(index) = keys.iter().position(|key| *key == last)
            && let Some(next) = keys.get(index + 1)
        {
            self.select(next.clone(), false, cx);
        }
    }

    fn click_row(
        &mut self,
        key: RowKey,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A right click also ends in a click; it opens the row menu instead, which must keep
        // the focus it takes.
        if !event.standard_click() {
            return;
        }
        let modifiers: Modifiers = event.modifiers();
        window.focus(&self.list_focus, cx);
        if modifiers.secondary(cx) {
            self.toggle_selected(key, cx);
            return;
        }
        // The second click of a double-click opens the file (the first one selected it).
        let open = event.click_count() == 2 && !modifiers.shift;
        self.select(key.clone(), modifiers.shift, cx);
        if open {
            self.open_row_in_editor(&key, cx);
        }
    }

    /// Opens the file of row `key` in the editor, as its menu's "Open in editor" does. A
    /// deleted file has nothing to open, and a collapsed untracked folder is not a file.
    fn open_row_in_editor(&self, key: &RowKey, cx: &mut Context<'_, Self>) {
        let row = self.derived.list.file_rows().find(|row| row.key == *key);
        let Some(row) =
            row.filter(|row| row.change != FileChange::Deleted && row.directory_files.is_none())
        else {
            return;
        };
        let work_dir = self.model(cx).and_then(|model| {
            let model = model.read(cx);
            model.repository().map(|r| r.work_dir().to_owned())
        });
        if let Some(dir) = work_dir {
            open_in_editor(&dir.join(&*row.key.path.to_str_lossy()), cx);
        }
    }

    /// The checkbox of a row: the whole selection when the row is part of it.
    fn check_row(&mut self, row: &FileRow, cx: &mut Context<'_, Self>) {
        let rows = if self.selection.contains(&row.key) && self.selection.len() > 1 {
            self.targets()
        } else {
            vec![row.clone()]
        };
        self.toggle_rows(&rows, cx);
    }

    fn check_folder(&mut self, folder: &FolderRow, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let unstage = folder.section == Section::Staged
            || (folder.section == Section::All && folder.check == CheckState::Checked);
        let paths = vec![folder.path.clone()];
        let task = if unstage {
            staging::unstage(&model, paths, cx)
        } else {
            staging::stage(&model, paths, cx)
        };
        task.detach();
    }

    /// The header checkbox: stages everything, or unstages everything when all is staged.
    fn check_all(&mut self, cx: &mut Context<'_, Self>) {
        if self.header_check() == CheckState::Checked {
            self.unstage_all(cx);
        } else {
            self.stage_all(cx);
        }
    }

    fn header_check(&self) -> CheckState {
        let list = &self.derived.list;
        let fully = list
            .file_rows()
            .filter(|row| row.key.section == Section::All)
            .all(|row| row.check == CheckState::Checked);
        if list.files > 0 && list.staged == list.files && fully {
            CheckState::Checked
        } else if list.staged == 0 {
            CheckState::Unchecked
        } else {
            CheckState::Mixed
        }
    }

    // The context menu.

    fn open_row_menu(
        &mut self,
        row: &FileRow,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.selection.contains(&row.key) {
            self.cursor = Some(row.key.clone());
        } else {
            self.select(row.key.clone(), false, cx);
        }
        let rows = self.targets();
        let changes = cx.weak_entity();
        let work_dir = self.model(cx).and_then(|model| {
            model
                .read(cx)
                .repository()
                .map(|repo| repo.work_dir().to_owned())
        });
        let all_staged = rows.iter().all(|row| match row.key.section {
            Section::Staged => true,
            Section::Unstaged => false,
            Section::All => row.check == CheckState::Checked,
        });
        let single = rows.first().filter(|_| rows.len() == 1).cloned();
        let count = rows.len();
        let stage_label = match (all_staged, count) {
            (true, 1) => "Unstage".to_owned(),
            (true, n) => format!("Unstage {n} files"),
            (false, 1) => "Stage".to_owned(),
            (false, n) => format!("Stage {n} files"),
        };
        let discard_label = if count == 1 {
            "Discard changes".to_owned()
        } else {
            format!("Discard changes in {count} files")
        };
        let space = shortcut_text(&ToggleStage, &self.list_focus, window, cx);
        let stash_model = self.model(cx);
        let any_staged = self.derived.list.staged > 0;
        let menu = Menu::build(window, cx, |menu| {
            let on = |f: fn(&mut Changes, &[FileRow], &mut Context<'_, Changes>)| {
                let changes = changes.clone();
                let rows = rows.clone();
                move |_: &mut Window, cx: &mut gpui::App| {
                    changes.update(cx, |changes, cx| f(changes, &rows, cx)).ok();
                }
            };
            let mut stage = MenuEntry::new(stage_label, on(Changes::toggle_rows));
            if let Some(space) = space {
                stage = stage.shortcut(space);
            }
            let mut menu = menu
                .entry(stage)
                .entry(MenuEntry::new(discard_label, on(Changes::discard_rows)).destructive())
                .separator();
            if let Some(row) = &single {
                let ignore = |pattern: BString| {
                    let changes = changes.clone();
                    move |_: &mut Window, cx: &mut gpui::App| {
                        changes
                            .update(cx, |changes, cx| changes.ignore(pattern.clone(), cx))
                            .ok();
                    }
                };
                let path = row.key.path.as_bstr();
                if row.directory_files.is_none() {
                    menu = menu.entry(MenuEntry::new("Ignore file", ignore(file_pattern(path))));
                    if let Some(pattern) = extension_pattern(path) {
                        let label = format!("Ignore all {} files", pattern.to_str_lossy());
                        menu = menu.entry(MenuEntry::new(label, ignore(pattern)));
                    }
                }
                let folder = if row.directory_files.is_some() {
                    Some(path.to_owned())
                } else {
                    path.rfind_byte(b'/')
                        .and_then(|slash| path.get(..slash))
                        .map(BString::from)
                };
                if let Some(folder) = folder {
                    let label = format!("Ignore folder {}/", folder.to_str_lossy());
                    menu = menu.entry(MenuEntry::new(
                        label,
                        ignore(folder_pattern(folder.as_bstr())),
                    ));
                }
                let only_mine = if row.directory_files.is_some() {
                    folder_pattern(path)
                } else {
                    file_pattern(path)
                };
                let only_mine_changes = changes.clone();
                menu = menu.entry(MenuEntry::new("Ignore only for me", move |_, cx| {
                    only_mine_changes
                        .update(cx, |changes, cx| {
                            changes.exclude_locally(only_mine.clone(), cx);
                        })
                        .ok();
                }));
                menu = menu.separator();
                let relative = row.key.path.to_str_lossy().into_owned();
                let absolute = work_dir.as_ref().map(|dir| dir.join(&relative));
                if let Some(absolute) = absolute.clone() {
                    let text = absolute.to_string_lossy().into_owned();
                    menu = menu.entry(MenuEntry::new(crate::diff_pane::COPY_PATH, move |_, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                    }));
                }
                menu = menu.entry(MenuEntry::new(
                    crate::diff_pane::COPY_RELATIVE_PATH,
                    move |_, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(relative.clone()));
                    },
                ));
                if let Some(absolute) = absolute {
                    let reveal = absolute.clone();
                    let editor = absolute.clone();
                    menu = menu
                        .separator()
                        .entry(MenuEntry::new("Reveal in file manager", move |_, cx| {
                            reveal_in_file_manager(&reveal, cx);
                        }))
                        .entry(MenuEntry::new("Open in editor", move |_, cx| {
                            open_in_editor(&editor, cx);
                        }));
                    // A deleted file has nothing on disk to open.
                    if row.change != FileChange::Deleted && row.directory_files.is_none() {
                        menu = menu.entry(MenuEntry::new("Open with default app", move |_, cx| {
                            crate::integrations::open_with_default_app(&absolute, cx).detach();
                        }));
                    }
                }
                // The file as one of its commits left it (a file added
                // since `HEAD` has none), and applying a patch file. Above the blame and history
                // group, so the entries counted from the menu's end keep their places.
                menu = menu.separator();
                if row.directory_files.is_none()
                    && !matches!(row.change, FileChange::Added | FileChange::Untracked)
                    && let Some(model) = stash_model.clone()
                {
                    let restored = row.key.path.clone();
                    menu = menu.entry(MenuEntry::new(
                        crate::patches::RESTORE_FROM_COMMIT,
                        move |_, cx| {
                            crate::patches::restore_picker::open(
                                model.clone(),
                                restored.clone(),
                                cx,
                            );
                        },
                    ));
                }
                menu = menu.entry(MenuEntry::new(crate::patches::APPLY_PATCH, |window, cx| {
                    window.dispatch_action(Box::new(crate::patches::ApplyPatch), cx);
                }));
                // The file's history and blame at `HEAD`. A file git does not track
                // yet has neither.
                if row.directory_files.is_none() && row.change != FileChange::Untracked {
                    let history = row.key.path.clone();
                    let blamed = row.key.path.clone();
                    menu = menu
                        .separator()
                        .entry(MenuEntry::new("File history", move |_, cx| {
                            crate::file_history::open(history.clone(), None, cx);
                        }))
                        .entry(MenuEntry::new("Blame", move |_, cx| {
                            crate::blame::open(blamed.clone(), None, None, cx);
                        }));
                }
            }
            // Stash only the selected files, or only what is staged. Last in
            // the menu, so the entries above keep their places.
            if let Some(model) = stash_model.clone() {
                let paths: Vec<BString> = rows.iter().flat_map(FileRow::paths).collect();
                let stash_label = if count == 1 {
                    "Stash file".to_owned()
                } else {
                    format!("Stash {count} files")
                };
                let staged_model = model.clone();
                if single.is_some() {
                    menu = menu.separator();
                }
                menu = menu
                    .entry(MenuEntry::new(stash_label, move |_, cx| {
                        crate::screens::stashes::stash_selected_files(
                            &model,
                            paths.clone(),
                            count,
                            cx,
                        );
                    }))
                    .entry(
                        MenuEntry::new("Stash staged changes", move |_, cx| {
                            crate::screens::stashes::stash_staged(&staged_model, cx);
                        })
                        .disabled(!any_staged),
                    );
            }
            menu
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((position, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu in the list: the cursor row's context menu (the first file's when
    /// there is no cursor), below the row as if it had been right-clicked.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let rows = &self.derived.list.rows;
        let is_target = |row: &Row| match (row, &self.cursor) {
            (Row::File(file), Some(cursor)) => file.key == *cursor,
            (Row::File(_), None) => true,
            _ => false,
        };
        let Some((index, Row::File(file))) =
            rows.iter().enumerate().find(|(_, row)| is_target(row))
        else {
            return;
        };
        let file = file.clone();
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        let Some(position) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET)
        else {
            return;
        };
        self.open_row_menu(&file, position, window, cx);
    }

    fn open_status_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let changes = cx.weak_entity();
        let current = self.options.status;
        let menu = Menu::build(window, cx, |mut menu| {
            let choose = |status: Option<StatusFilter>| {
                let changes = changes.clone();
                move |_: &mut Window, cx: &mut gpui::App| {
                    changes
                        .update(cx, |changes, cx| {
                            changes.options.status = status;
                            changes.rederive(cx);
                        })
                        .ok();
                }
            };
            menu = menu.entry(MenuEntry::new("All files", choose(None)).checked(current.is_none()));
            for status in StatusFilter::ALL {
                menu = menu.entry(
                    MenuEntry::new(status.label(), choose(Some(status)))
                        .checked(current == Some(status)),
                );
            }
            menu.highlight_checked()
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.status_menu = None;
            cx.notify();
        })
        .detach();
        self.status_menu = Some(menu);
        cx.notify();
    }

    // Rendering.

    pub(super) fn render_list_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let list = &self.derived.list;
        let label = match list.files {
            1 => "1 changed file".to_owned(),
            n => format!("{} changed files", crate::numbers::count_of(n, cx)),
        };
        let changes = cx.weak_entity();
        let filter_shortcut = shortcut_text(&super::Filter, &self.focus_handle, window, cx);
        div()
            .h(cx.theme().panel_header_height())
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .pl(cx.theme().row_text_inset())
            .pr_2()
            .border_b(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(
                Checkbox::new("stage-all", self.header_check())
                    .disabled(list.files == 0)
                    .on_change(move |_, _, cx| {
                        changes.update(cx, Changes::check_all).ok();
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(theme.typography.md_medium())
                    .text_color(theme.colors.text_primary)
                    .child(label),
            )
            .child(
                IconButton::new("filter-files", IconName::Funnel)
                    .size(IconButtonSize::Md)
                    .toggled(self.filter_open || self.options.is_filtering())
                    .tooltip("Filter", filter_shortcut)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.filter_open {
                            this.close_filter(window, cx);
                        } else {
                            this.open_filter(window, cx);
                        }
                    })),
            )
            .child(
                IconButton::new("tree-files", IconName::ListTree)
                    .size(IconButtonSize::Md)
                    .toggled(self.options.tree)
                    .tooltip(
                        if self.options.tree {
                            "Show as list"
                        } else {
                            "Show as tree"
                        },
                        None,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_tree(cx))),
            )
            .into_any_element()
    }

    pub(super) fn render_filter_row(&mut self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let label: SharedString = self
            .options
            .status
            .map_or("All files", StatusFilter::label)
            .into();
        let trigger = Button::new("status-filter", label)
            .ghost()
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_status_menu(window, cx);
            }));
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(div().flex_1().min_w_0().child(self.filter.clone()))
            .child(
                PopoverAnchor::new(trigger)
                    .placement(PopoverPlacement::BelowEnd)
                    .popover(self.status_menu.clone()),
            )
            .into_any_element()
    }

    pub(super) fn render_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let focused = self.list_focus.contains_focused(window, cx);
        let count = self.derived.list.rows.len();
        let changes = cx.entity();
        let list = uniform_list("changes-list", count, move |range, _, cx| {
            changes.update(cx, |changes, cx| {
                range
                    .map(|index| changes.render_row(index, focused, cx))
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        let scroll = self.scroll.0.borrow().base_handle.clone();
        let menu = self
            .row_menu
            .as_ref()
            .map(|(position, menu)| popover_at(*position, menu.clone()));
        let hidden = self.derived.list.hidden_staged;
        let theme = cx.theme();
        div()
            .id("changes-list-area")
            .key_context("ChangesList")
            .track_focus(&self.list_focus)
            .relative()
            .flex_1()
            .min_h_0()
            .py_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.list_focus, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, false, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select_edge(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.select_edge(true, cx)))
            .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.step(true, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| this.step(false, true, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &ToggleStage, _, cx| this.toggle_stage(cx)))
            .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                this.open_row_menu_from_keyboard(window, cx);
            }))
            .child(list)
            .child(ScrollbarOverlay::new("changes-list-scrollbar", scroll).persistent())
            .children(menu)
            .when(hidden > 0 && count == 0, |area| {
                area.child(
                    div()
                        .px_4()
                        .py_2()
                        .type_style(theme.typography.sm())
                        .text_color(theme.colors.text_tertiary)
                        .child("No files match the filter"),
                )
            })
            .into_any_element()
    }

    fn render_row(
        &mut self,
        index: usize,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(row) = self.derived.list.rows.get(index).cloned() else {
            return div().into_any_element();
        };
        let row = match row {
            Row::Header { section, count } => Self::render_section_header(section, count, cx),
            Row::Folder(folder) => Self::render_folder(index, &folder, cx),
            Row::File(file) => self.render_file(index, &file, focused, cx),
        };
        // Rows sit inset from the column's edges, so the rounded selection reads as a row.
        div().px_2().child(row).into_any_element()
    }

    fn render_section_header(
        section: Section,
        count: usize,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let label = match section {
            Section::Staged => "Staged",
            Section::Unstaged => "Unstaged",
            Section::All => "Changes",
        };
        // Inset like a row's content (the caller adds the row inset), so the label starts
        // at the file names' edge and the count ends at the status letters' edge.
        div()
            .h(cx.theme().list_row_height())
            .flex()
            .items_center()
            .justify_between()
            .px(cx.theme().row_padding())
            .type_style(theme.typography.sm_medium())
            .text_color(theme.colors.text_tertiary)
            .child(label)
            .child(
                div()
                    .font_features(Typography::tabular_features())
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    /// The indent of a tree row, with a guide line per level.
    fn indent(depth: usize, cx: &Context<'_, Self>) -> impl IntoElement {
        let guide = cx.theme().colors.border_subtle;
        div()
            .flex()
            .h(cx.theme().list_row_height())
            .children((0..depth).map(move |_| {
                div()
                    .w(metrics::TREE_INDENT)
                    .h_full()
                    .border_l(metrics::HAIRLINE)
                    .border_color(guide)
            }))
    }

    fn render_folder(index: usize, folder: &FolderRow, cx: &mut Context<'_, Self>) -> AnyElement {
        let changes = cx.weak_entity();
        let checked = folder.clone();
        ListRow::new(("changes-folder", index))
            .leading(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Self::indent(folder.depth, cx))
                    .child(
                        Checkbox::new(("folder-check", index), folder.check).on_change(
                            move |_, _, cx| {
                                changes
                                    .update(cx, |changes, cx| changes.check_folder(&checked, cx))
                                    .ok();
                            },
                        ),
                    ),
            )
            .icon(IconName::Folder)
            .label(folder.name.clone())
            .secondary(folder.files.to_string())
            .into_any_element()
    }

    fn render_file(
        &self,
        index: usize,
        row: &FileRow,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let selected = self.selection.contains(&row.key);
        let selection = match (selected, focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let is_cursor = self.cursor.as_ref() == Some(&row.key) && focused;
        let changes = cx.weak_entity();
        let checked = row.clone();
        let label = match row.directory_files {
            Some(files) => format!("{} ({})", row.name, staging::files(files)),
            None => row.name.to_string(),
        };
        let key = row.key.clone();
        let menu_row = row.clone();
        let selector = match row.key.section {
            Section::All => format!("changes-row-{}", row.key.path.to_str_lossy()),
            Section::Staged => format!("changes-staged-{}", row.key.path.to_str_lossy()),
            Section::Unstaged => format!("changes-unstaged-{}", row.key.path.to_str_lossy()),
        };
        div()
            .debug_selector(move || selector)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // The list takes focus first, so the menu gives it back when it closes;
                    // the event stops here, or the list would take it again from the menu.
                    window.focus(&this.list_focus, cx);
                    this.open_row_menu(&menu_row, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                ListRow::new(("changes-file", index))
                    .leading(
                        div()
                            .flex()
                            .items_center()
                            .child(Self::indent(row.depth, cx))
                            .child(Checkbox::new(("file-check", index), row.check).on_change(
                                move |_, _, cx| {
                                    changes
                                        .update(cx, |changes, cx| changes.check_row(&checked, cx))
                                        .ok();
                                },
                            )),
                    )
                    .label(label)
                    .secondary(row.dir.clone())
                    .trailing(StatusLetter::new(row.change))
                    .selection(selection)
                    .cursor(is_cursor)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_row(key.clone(), event, window, cx);
                    })),
            )
            .into_any_element()
    }
}

/// Opens `path` in the configured editor; a failure is the integration's to report.
fn open_in_editor(path: &Path, cx: &mut gpui::App) {
    crate::integrations::open_in_editor(path, None, cx).detach();
}

/// Shows `path` in the file manager.
fn reveal_in_file_manager(path: &Path, cx: &mut gpui::App) {
    crate::integrations::reveal_in_file_manager(path, cx).detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_patterns_are_anchored_at_the_root() {
        assert_eq!(file_pattern(b"src/main.rs".as_bstr()), "/src/main.rs");
        assert_eq!(folder_pattern(b"build".as_bstr()), "/build/");
        assert_eq!(folder_pattern(b"build/".as_bstr()), "/build/");
        assert_eq!(
            extension_pattern(b"logs/today.log".as_bstr()),
            Some(BString::from("*.log"))
        );
        assert_eq!(
            file_pattern(b"docs/notes[1]*?.md".as_bstr()),
            "/docs/notes\\[1]\\*\\?.md"
        );
        assert_eq!(file_pattern(b"a\\b".as_bstr()), "/a\\\\b");
        assert_eq!(file_pattern(b"todo ".as_bstr()), "/todo\\ ");
        assert_eq!(extension_pattern(b".env".as_bstr()), None);
        assert_eq!(extension_pattern(b"Makefile".as_bstr()), None);
    }
}
