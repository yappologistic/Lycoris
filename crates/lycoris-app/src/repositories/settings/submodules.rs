//! The Submodules tab: each submodule with the commit the repository records, the
//! commit checked out, and how the two compare.
//!
//! The list is the one [`SubmoduleMonitor`](crate::repositories::submodules::SubmoduleMonitor)
//! keeps, so the tab draws at once; opening the sheet asks for a fresh read, which fills in
//! when it ends. Every command is a job on the repository's queue.
//!
//! # A quiet row
//!
//! A row is two lines: the path with its status, then the commit ids and the URL. It shows
//! at most one button, the one its state calls for ([`SubmoduleRow::primary`]): "Initialize"
//! for a submodule that is not checked out, "Update" for one that is behind the recorded
//! commit. Everything else is in the row's "more" menu ([`SubmoduleRow::menu`]), so ten
//! submodules that are up to date draw no button at all.
//!
//! A submodule the user moved on purpose (see the monitor's docs) is "On another commit",
//! not "Out of date", and gets no button; its menu names what the command would do:
//! "Check out recorded commit".

use bstr::{BStr, BString, ByteSlice as _};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point,
    Render, SharedString, Styled as _, Subscription, Task, Window, div,
};
use lycoris_assets::IconName;
use lycoris_git::{Submodule, SubmoduleState};
use lycoris_state::RepositoryModel;
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, IconButton, IconButtonSize, Menu, MenuEntry, StateTone, StatusDot,
    StyledExt as _, popover_at,
};

use super::note;
use crate::repositories::submodules::{self, SubmoduleMonitor};

/// How many characters of a commit id a row shows.
const SHORT_ID: usize = 8;

/// One submodule as the tab draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmoduleRow {
    /// Its path in the working tree.
    pub path: BString,
    /// The URL in `.gitmodules`.
    pub url: String,
    /// The recorded commit, shortened; "conflicted" while the repository has a conflict on it.
    pub recorded: String,
    /// The checked-out commit, shortened; `None` when it is not initialized.
    pub checked_out: Option<String>,
    /// How the two compare.
    pub state: SubmoduleState,
    /// The checked-out commit is an ancestor of the recorded one: an update only moves the
    /// submodule forward. `false` for one the user moved elsewhere.
    pub behind: bool,
}

/// A command on one submodule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmoduleCommand {
    /// Register it, clone it and check out the recorded commit (`git submodule update
    /// --init`).
    Initialize,
    /// Register it in the configuration without cloning (`git submodule init`).
    Register,
    /// Check out the recorded commit (`git submodule update --init`).
    Update,
    /// [`Self::Update`] for a submodule that is not behind: the same command, named by what
    /// it does to a submodule the user moved.
    CheckOutRecorded,
    /// Copy the URL from `.gitmodules` into the configuration (`git submodule sync`).
    SyncUrl,
    /// Add it to the repository list and show it.
    OpenAsRepository,
}

impl SubmoduleCommand {
    /// The command as its button or menu entry names it.
    pub fn label(self) -> &'static str {
        match self {
            SubmoduleCommand::Initialize => "Initialize",
            SubmoduleCommand::Register => "Register without cloning",
            SubmoduleCommand::Update => "Update",
            SubmoduleCommand::CheckOutRecorded => "Check out recorded commit",
            SubmoduleCommand::SyncUrl => "Sync URL",
            SubmoduleCommand::OpenAsRepository => "Open as repository",
        }
    }
}

impl SubmoduleRow {
    fn of(submodule: &Submodule, behind: bool) -> SubmoduleRow {
        SubmoduleRow {
            path: submodule.path.clone(),
            url: submodule.url.to_str_lossy().into_owned(),
            recorded: submodule
                .recorded
                .map_or_else(|| "conflicted".to_owned(), |oid| oid.short(SHORT_ID)),
            checked_out: submodule.checked_out.map(|oid| oid.short(SHORT_ID)),
            state: submodule.state,
            behind,
        }
    }

    /// The row's status in words. "Out of date" is only said of a submodule an update moves
    /// forward; one the user moved is "On another commit".
    pub fn status(&self) -> &'static str {
        match self.state {
            SubmoduleState::NotInitialized => "Not initialized",
            SubmoduleState::UpToDate => "Up to date",
            SubmoduleState::OutOfDate if self.behind => "Out of date",
            SubmoduleState::OutOfDate => "On another commit",
            SubmoduleState::Conflicted => "Conflicted",
        }
    }

    fn tone(&self) -> StateTone {
        match self.state {
            SubmoduleState::UpToDate => StateTone::Success,
            SubmoduleState::OutOfDate if self.behind => StateTone::Warning,
            SubmoduleState::NotInitialized | SubmoduleState::OutOfDate => StateTone::Neutral,
            SubmoduleState::Conflicted => StateTone::Danger,
        }
    }

    /// The one command the row shows as a button: what its state calls for, or `None` when
    /// nothing needs doing (up to date), nothing here can do it (conflicted), or the user
    /// moved the submodule on purpose.
    pub fn primary(&self) -> Option<SubmoduleCommand> {
        match self.state {
            SubmoduleState::NotInitialized => Some(SubmoduleCommand::Initialize),
            SubmoduleState::OutOfDate if self.behind => Some(SubmoduleCommand::Update),
            SubmoduleState::UpToDate | SubmoduleState::OutOfDate | SubmoduleState::Conflicted => {
                None
            }
        }
    }

    /// The commands in the row's "more" menu, in order.
    pub fn menu(&self) -> Vec<SubmoduleCommand> {
        let mut commands = Vec::with_capacity(3);
        match self.state {
            SubmoduleState::NotInitialized => commands.push(SubmoduleCommand::Register),
            SubmoduleState::UpToDate => commands.push(SubmoduleCommand::Update),
            SubmoduleState::OutOfDate if self.behind => commands.push(SubmoduleCommand::Update),
            SubmoduleState::OutOfDate => commands.push(SubmoduleCommand::CheckOutRecorded),
            // The repository's conflict is resolved first; there is no commit to check out.
            SubmoduleState::Conflicted => {}
        }
        commands.push(SubmoduleCommand::SyncUrl);
        if self.checked_out.is_some() {
            commands.push(SubmoduleCommand::OpenAsRepository);
        }
        commands
    }
}

/// The Submodules tab.
pub struct SubmodulesTab {
    model: Entity<RepositoryModel>,
    repo: RepoId,
    monitor: Option<Entity<SubmoduleMonitor>>,
    /// The job a command started; the rows' buttons are disabled until it ends.
    running: Option<Task<()>>,
    /// The open "more" menu and where it is drawn.
    menu: Option<(Point<Pixels>, Entity<Menu>)>,
    _monitor: Option<Subscription>,
}

impl std::fmt::Debug for SubmodulesTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmodulesTab")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl SubmodulesTab {
    pub(super) fn new(model: Entity<RepositoryModel>, cx: &mut Context<'_, Self>) -> Self {
        let repo = model.read(cx).id;
        let monitor = submodules::monitor(cx);
        let subscription = monitor
            .as_ref()
            .map(|monitor| cx.observe(monitor, |_, _, cx| cx.notify()));
        if let Some(monitor) = &monitor {
            monitor.update(cx, |monitor, cx| monitor.check(repo, cx));
        }
        SubmodulesTab {
            model,
            repo,
            monitor,
            running: None,
            menu: None,
            _monitor: subscription,
        }
    }

    /// The submodules, once read; `None` before the repository's first read ended.
    pub fn rows(&self, cx: &App) -> Option<Vec<SubmoduleRow>> {
        let monitor = self.monitor.as_ref()?.read(cx);
        monitor.submodules(self.repo).map(|submodules| {
            submodules
                .iter()
                .map(|submodule| {
                    let behind = monitor.is_behind(self.repo, submodule.path.as_bstr());
                    SubmoduleRow::of(submodule, behind)
                })
                .collect()
        })
    }

    /// Whether a row's "more" menu is open.
    pub fn is_menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Runs `command` on the submodule at `path`.
    pub fn run_command(
        &mut self,
        command: SubmoduleCommand,
        path: &BStr,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let path = BString::from(path);
        match command {
            SubmoduleCommand::Initialize
            | SubmoduleCommand::Update
            | SubmoduleCommand::CheckOutRecorded => self.update(&path, cx),
            SubmoduleCommand::Register => self.init(&path, cx),
            SubmoduleCommand::SyncUrl => self.sync(&path, cx),
            SubmoduleCommand::OpenAsRepository => self.open_as_repository(&path, window, cx),
        }
    }

    /// Opens the "more" menu of `row` at `position` (window coordinates).
    pub fn open_menu(
        &mut self,
        row: &SubmoduleRow,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let tab = cx.entity().downgrade();
        let (commands, path) = (row.menu(), row.path.clone());
        let menu = Menu::build(window, cx, |mut menu| {
            for command in commands {
                let (tab, path) = (tab.clone(), path.clone());
                menu = menu.entry(MenuEntry::new(command.label(), move |window, cx| {
                    // A sheet that is gone has no submodule to act on.
                    let _ = tab.update(cx, |tab, cx| {
                        tab.run_command(command, path.as_bstr(), window, cx);
                    });
                }));
            }
            menu
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// Whether a job started here is still running.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    fn run(&mut self, job: Task<()>, cx: &mut Context<'_, Self>) {
        self.running = Some(cx.spawn(async move |this, cx| {
            job.await;
            this.update(cx, |this, cx| {
                this.running = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Registers the submodule at `path` (`git submodule init`).
    pub fn init(&mut self, path: &BString, cx: &mut Context<'_, Self>) {
        let job = submodules::init_task(self.repo, path.clone(), cx);
        self.run(job, cx);
    }

    /// Checks out the recorded commit in the submodule at `path`, cloning it when it is not
    /// there (`git submodule update --init`).
    pub fn update(&mut self, path: &BString, cx: &mut Context<'_, Self>) {
        let job = submodules::update_task(self.repo, Some(path.clone()), cx);
        self.run(job, cx);
    }

    /// Copies the submodule's URL from `.gitmodules` into the configuration.
    pub fn sync(&mut self, path: &BString, cx: &mut Context<'_, Self>) {
        let job = submodules::sync_task(self.repo, path.clone(), cx);
        self.run(job, cx);
    }

    /// Adds the checked-out submodule at `path` to the repository list and shows it.
    pub fn open_as_repository(
        &mut self,
        path: &BString,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let folder = self.model.read(cx).path().join(path.to_path_lossy());
        crate::shell::close_dialog(window, cx);
        crate::worktrees::switch_to(&folder, cx);
    }

    fn row(
        &self,
        index: usize,
        last: bool,
        row: &SubmoduleRow,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let busy = self.running.is_some();
        // Words in the UI font, only the ids in the code font.
        let commit = |word: &'static str, id: &str| {
            div()
                .flex()
                .flex_none()
                .items_baseline()
                .gap_1()
                .child(div().type_style(typography.sm()).child(word))
                .child(div().type_style(typography.code_sm()).child(id.to_owned()))
        };
        let commits = match &row.checked_out {
            Some(checked_out) if *checked_out == row.recorded => vec![commit("at", checked_out)],
            Some(checked_out) => vec![
                commit("recorded", &row.recorded),
                commit("checked out", checked_out),
            ],
            None => vec![commit("recorded", &row.recorded)],
        };
        let primary = row.primary().map(|command| {
            let path = row.path.clone();
            Button::new(
                SharedString::from(format!("submodule-primary-{index}")),
                command.label(),
            )
            .size(ButtonSize::Sm)
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_command(command, path.as_bstr(), window, cx);
            }))
        });
        let more = {
            let row = row.clone();
            IconButton::new(
                SharedString::from(format!("submodule-more-{index}")),
                IconName::Ellipsis,
            )
            .size(IconButtonSize::Sm)
            .tooltip("More submodule commands", None)
            .disabled(busy)
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    this.open_menu(&row, event.position(), window, cx);
                },
            ))
        };
        div()
            .debug_selector(move || format!("submodule-row-{index}"))
            .flex()
            .flex_col()
            .gap_1()
            .py_2()
            .when(!last, |row| {
                row.border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(StatusDot::new(row.tone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(row.path.to_str_lossy().into_owned()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(row.status()),
                    )
                    .children(primary.map(|button| {
                        div()
                            .debug_selector(move || format!("submodule-primary-{index}"))
                            .flex_none()
                            .child(button)
                    }))
                    .child(more),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_3()
                    .text_color(colors.text_tertiary)
                    .children(commits)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.sm())
                            .child(row.url.clone()),
                    ),
            )
    }
}

impl Render for SubmodulesTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let body = match self.rows(cx) {
            None => note("Reading submodules\u{2026}", cx).into_any_element(),
            Some(rows) if rows.is_empty() => {
                note("This repository has no submodules.", cx).into_any_element()
            }
            Some(rows) => {
                let count = rows.len();
                let rows: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .map(|(index, row)| self.row(index, index + 1 == count, row, cx))
                    .collect();
                div().flex().flex_col().children(rows).into_any_element()
            }
        };
        div()
            .debug_selector(|| "repository-submodules".into())
            .flex()
            .flex_col()
            .child(body)
            .children(
                self.menu
                    .as_ref()
                    .map(|(position, menu)| popover_at(*position, menu.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: SubmoduleState, behind: bool) -> SubmoduleRow {
        SubmoduleRow {
            path: "deps/lib".into(),
            url: "https://example.com/lib.git".to_owned(),
            recorded: "1111111".to_owned(),
            checked_out: (state != SubmoduleState::NotInitialized).then(|| "2222222".to_owned()),
            state,
            behind,
        }
    }

    #[test]
    fn a_row_shows_a_button_only_when_its_state_calls_for_one() {
        use SubmoduleCommand::{Initialize, Update};
        assert_eq!(row(SubmoduleState::UpToDate, false).primary(), None);
        assert_eq!(row(SubmoduleState::Conflicted, false).primary(), None);
        assert_eq!(
            row(SubmoduleState::NotInitialized, false).primary(),
            Some(Initialize)
        );
        assert_eq!(row(SubmoduleState::OutOfDate, true).primary(), Some(Update));
        // Moved on purpose: no button offers to move it back.
        assert_eq!(row(SubmoduleState::OutOfDate, false).primary(), None);
    }

    #[test]
    fn a_moved_submodule_is_not_called_out_of_date_and_its_menu_names_the_checkout() {
        use SubmoduleCommand::{CheckOutRecorded, OpenAsRepository, Register, SyncUrl, Update};
        let moved = row(SubmoduleState::OutOfDate, false);
        assert_eq!(moved.status(), "On another commit");
        assert_eq!(moved.menu(), [CheckOutRecorded, SyncUrl, OpenAsRepository]);

        let behind = row(SubmoduleState::OutOfDate, true);
        assert_eq!(behind.status(), "Out of date");
        assert_eq!(behind.menu(), [Update, SyncUrl, OpenAsRepository]);

        // Nothing is checked out: nothing to open.
        assert_eq!(
            row(SubmoduleState::NotInitialized, false).menu(),
            [Register, SyncUrl]
        );
        assert_eq!(
            row(SubmoduleState::Conflicted, false).menu(),
            [SyncUrl, OpenAsRepository]
        );
    }
}
