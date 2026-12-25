//! The Commits tab: the pull request's commits, oldest first, grouped by the day
//! they were committed under small headers. Each row has the author's avatar, the headline,
//! what the commit changes ("+46 −15", the [`DiffStat`] the header and History use), the CI
//! dot, the short id and a button that copies the full one; clicking a row opens the
//! commit's diff in the Files tab ([`CommitsEvent::Open`]). A right-click offers
//! Copy SHA, Copy link and Open on GitHub.
//!
//! **Keyboard.** The list takes focus: ↑/↓ move the highlighted commit, Enter opens it in
//! the Files tab and Ctrl+C copies its full SHA ([`CopySha`]). The commits the Files tab's
//! picker shows are tinted ([`CommitsTab::set_picked`]), so the two tabs agree.
//!
//! The list is a [`PullCommitsScope`]: read when the tab is first shown, then again when
//! the pull request's head moves. GitHub lists at most 250 commits; only the rows in view
//! are built and drawn (a measured list: day headers and commits differ in height), and the
//! list of rows is rebuilt only when the scope's value changes.

use std::sync::Arc;

use chrono::{DateTime, Datelike as _, Utc};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div, list,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{PushedCommit, RollupState};
use lycoris_state::{PullCommitsScope, ScopeEvent, ScopeProblem, ScopeSync};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::github::{CiDot, CiState};
use lycoris_ui::menu_actions::{Confirm, SelectNext, SelectPrevious};
use lycoris_ui::{
    Avatar, AvatarSize, DiffStat, HoverFill as _, IconButton, IconButtonSize, Menu, MenuEntry,
    ScrollbarOverlay, StyledExt as _, Tooltip, popover_at,
};

use crate::clock::Age;
use crate::conversation::rows::short_oid;
use crate::github_status;
use crate::inline_text::CommitText;
use crate::{AppState, conversation};

/// Rows drawn beyond the viewport, above and below.
const OVERDRAW_ROWS: f32 = 10.;

actions!(
    pull_requests,
    [
        /// Copies the full SHA of the commit highlighted in the Commits tab (Ctrl+C).
        CopySha,
    ]
);

/// What the Commits tab asks its detail to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommitsEvent {
    /// Show this commit's diff in the Files tab.
    Open(String),
}

/// One row of the list.
#[derive(Clone, Debug)]
enum Entry {
    /// "Commits on Dec 1, 2026".
    Day(SharedString),
    /// The commit at this index of the scope's value.
    Commit(usize),
    /// The space under the last commit.
    End,
}

/// The Commits tab of one pull request.
pub(super) struct CommitsTab {
    repo: RemoteRepo,
    focus: FocusHandle,
    sync: Entity<ScopeSync<PullCommitsScope>>,
    /// The highlighted commit (an index of the scope's value), for the keyboard.
    highlighted: Option<usize>,
    /// The commits the Files tab shows, tinted.
    picked: Option<super::files::CommitRange>,
    list: ListState,
    /// The commits the rows were built from, with the scope's generation then.
    commits: Option<(u64, Arc<Vec<PushedCommit>>)>,
    entries: Vec<Entry>,
    /// The right-clicked commit's menu and where it opened.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    _changes: Subscription,
}

impl std::fmt::Debug for CommitsTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitsTab")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl CommitsTab {
    /// The tab of pull request `number` of `repo`; nothing is read until it is shown.
    pub(super) fn new(repo: RemoteRepo, number: u64, cx: &mut Context<'_, Self>) -> Self {
        let context = AppState::global(cx).github.clone();
        let scope = PullCommitsScope {
            repo: repo.clone(),
            number,
        };
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        let changes = cx.subscribe(&sync, |_, _, event: &ScopeEvent, cx| {
            if matches!(event, ScopeEvent::Changed) {
                cx.notify();
            }
        });
        // A new density, font or size changes every row's height: measure them all again.
        crate::settings::on_row_metrics_change(cx, |tab: &mut Self, cx| {
            crate::settings::forget_row_heights(&tab.list);
            cx.notify();
        });
        Self {
            repo,
            focus: cx.focus_handle(),
            sync,
            highlighted: None,
            picked: None,
            list: ListState::new(0, ListAlignment::Top, metrics::ROW_HEIGHT * OVERDRAW_ROWS),
            commits: None,
            entries: Vec::new(),
            row_menu: None,
            _changes: changes,
        }
    }

    /// The tab became visible (`true`) or hidden.
    pub(super) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Reads the commits again (F5, the head moved), once they have been read: until the tab
    /// or the Files tab's picker first asks, there is nothing to read again.
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, |sync, cx| {
            if super::read_so_far(sync) {
                sync.refresh(cx);
            }
        });
    }

    /// The commits' scope, which the Files tab's picker shares.
    pub(super) fn sync(&self) -> Entity<ScopeSync<PullCommitsScope>> {
        self.sync.clone()
    }

    /// Tints the commits `range` covers (the Files tab's pick); `All` tints none.
    pub(super) fn set_picked(
        &mut self,
        range: &super::files::CommitRange,
        cx: &mut Context<'_, Self>,
    ) {
        let picked = (*range != super::files::CommitRange::All).then(|| range.clone());
        if self.picked != picked {
            self.picked = picked;
            cx.notify();
        }
    }

    /// The highlighted commit's full id.
    pub(crate) fn highlighted_oid(&self) -> Option<String> {
        let (_, commits) = self.commits.as_ref()?;
        commits
            .get(self.highlighted?)
            .map(|commit| commit.oid.clone())
    }

    /// Moves the highlight `by` commits, scrolling it into view.
    fn move_highlight(&mut self, by: isize, cx: &mut Context<'_, Self>) {
        let Some((_, commits)) = self.commits.as_ref() else {
            return;
        };
        let last = commits.len().saturating_sub(1);
        let next = match self.highlighted {
            Some(at) => at.saturating_add_signed(by).min(last),
            None => 0,
        };
        if commits.is_empty() {
            return;
        }
        self.highlighted = Some(next);
        if let Some(row) = self
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Commit(index) if *index == next))
        {
            self.list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// Ctrl+C: copies the highlighted commit's full SHA.
    fn copy_sha(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(oid) = self.highlighted_oid() {
            cx.write_to_clipboard(ClipboardItem::new_string(oid));
        }
    }

    /// Enter or a click: opens the commit's diff in the Files tab.
    fn open(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let oid = self
            .commits
            .as_ref()
            .and_then(|(_, commits)| commits.get(index))
            .map(|commit| commit.oid.clone());
        if let Some(oid) = oid {
            self.highlighted = Some(index);
            cx.emit(CommitsEvent::Open(oid));
        }
    }

    /// The page of commit `oid` on the host.
    fn commit_url(&self, oid: &str) -> String {
        format!(
            "https://{}/{}/{}/commit/{oid}",
            self.repo.host, self.repo.owner, self.repo.name
        )
    }

    /// Opens the menu of commit `oid` at `at`: Copy SHA, Copy link, Open on GitHub.
    fn open_row_menu(
        &mut self,
        oid: String,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let url = self.commit_url(&oid);
        let menu = Menu::build(window, cx, move |menu| {
            let copy = |text: String| {
                move |_: &mut Window, cx: &mut App| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }
            };
            let open = url.clone();
            menu.entry(MenuEntry::new("Copy SHA", copy(oid)))
                .entry(MenuEntry::new("Copy link", copy(url)))
                .separator()
                .entry(MenuEntry::new(
                    "Open on GitHub",
                    move |_: &mut Window, cx: &mut App| github_status::open_web(&open, cx),
                ))
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((at, menu));
        cx.notify();
    }

    fn commit_row(
        &self,
        index: usize,
        commit: &PushedCommit,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let menu_oid = commit.oid.clone();
        let highlighted = self.highlighted == Some(index);
        let picked = self.picked.as_ref().is_some_and(|range| {
            self.commits
                .as_ref()
                .is_some_and(|(_, commits)| super::files::range_includes(range, commits, index))
        });
        let copy_oid = commit.oid.clone();
        let author = commit
            .author
            .as_ref()
            .map(|actor| actor.login.clone())
            .or_else(|| commit.author_name.clone())
            .unwrap_or_else(|| "unknown".to_owned());
        let avatar = Avatar::new(author.clone()).size(AvatarSize::Sm);
        let avatar = match &commit.author {
            Some(actor) if !actor.avatar_url.is_empty() => {
                avatar.image(SharedString::from(actor.avatar_url.clone()))
            }
            _ => avatar,
        };
        div()
            .id(("pull-commit", index))
            .debug_selector(move || {
                format!(
                    "pull-commit-{index}{}{}",
                    if highlighted { " highlighted" } else { "" },
                    if picked { " picked" } else { "" }
                )
            })
            .flex()
            .items_center()
            .gap_3()
            .h(cx.theme().two_line_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .hover_fill(colors.hover_panel)
            .when(picked, |row| row.bg(colors.accent_subtle))
            .when(highlighted, |row| row.bg(colors.sel_panel))
            .tooltip(Tooltip::builder("Show changes", None))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.open(index, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.open_row_menu(menu_oid.clone(), event.position, window, cx);
                }),
            )
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .type_style(typography.md())
                            .child(CommitText::new(
                                commit.headline.clone(),
                                typography.md(),
                                colors.text_primary,
                            )),
                    )
                    .child(
                        div()
                            .truncate()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .flex()
                            .gap_1()
                            .child(format!("{author} committed"))
                            .child(Age::sentence("commit-age", commit.committed_at)),
                    ),
            )
            .when_some(commit.diffstat, |row, stat| {
                row.child(
                    div()
                        .debug_selector(move || format!("pull-commit-diffstat-{index}"))
                        .child(DiffStat::new(stat.additions, stat.deletions)),
                )
            })
            .when_some(commit.checks, |row, checks| {
                row.child(CiDot::new(ci_state(checks)))
            })
            .child(
                div()
                    .flex_none()
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .text_color(colors.text_secondary)
                    .child(short_oid(&commit.oid)),
            )
            .child(
                IconButton::new(("pull-commit-copy", index), IconName::Copy)
                    .size(IconButtonSize::Sm)
                    .icon_size(metrics::ICON_XS)
                    .tooltip("Copy full SHA", None)
                    .on_click(move |_, _, cx| {
                        // The row opens the commit on a click; this one only copies.
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_oid.clone()));
                    }),
            )
            .into_any_element()
    }

    fn render_problem(&self, problem: &ScopeProblem, cx: &mut Context<'_, Self>) -> AnyElement {
        let text = match problem {
            ScopeProblem::NoAccess => "This account can't see these commits.".to_owned(),
            ScopeProblem::NoAccount | ScopeProblem::SignedOut => {
                format!("Sign in to {} to see these commits.", self.repo.host)
            }
            other => github_status::message(other),
        };
        let this = cx.entity().downgrade();
        github_status::problem_state_with(
            "pull-commits-problem",
            "pull-commits-retry",
            problem,
            text,
            move |_, cx| {
                // Gone with the pull request: nothing left to ask for.
                this.update(cx, Self::refresh).ok();
            },
        )
    }
}

/// The day header of commits committed on `at`: "Commits on Mar 3, 2025".
pub(super) fn day_header(at: DateTime<Utc>) -> String {
    format!("Commits on {} {}, {}", at.format("%b"), at.day(), at.year())
}

fn ci_state(state: RollupState) -> CiState {
    match state {
        RollupState::Success => CiState::Passing,
        RollupState::Failure => CiState::Failing,
        RollupState::Pending => CiState::Pending,
    }
}

impl CommitsTab {
    /// Rebuilds the rows when the scope's value changed since they were built.
    fn sync_rows(&mut self, generation: u64, commits: Arc<Vec<PushedCommit>>) {
        if self
            .commits
            .as_ref()
            .is_some_and(|(built, _)| *built == generation)
        {
            return;
        }
        let mut entries = Vec::with_capacity(commits.len() + commits.len() / 4 + 1);
        let mut day = None;
        for (index, commit) in commits.iter().enumerate() {
            let header = day_header(commit.committed_at);
            if day.as_ref() != Some(&header) {
                entries.push(Entry::Day(SharedString::from(header.clone())));
                day = Some(header);
            }
            entries.push(Entry::Commit(index));
        }
        entries.push(Entry::End);
        // A new answer (a check that finished, a pushed commit) replaces the rows from the
        // first one that differs, so what is on the screen stays there.
        let old = self.commits.take().map(|(_, commits)| commits);
        let same = |old_entry: &Entry, new_entry: &Entry| match (old_entry, new_entry) {
            (Entry::Day(old), Entry::Day(new)) => old == new,
            (Entry::Commit(before), Entry::Commit(now)) => {
                let before = old.as_ref().and_then(|commits| commits.get(*before));
                before.is_some_and(|before| {
                    commits.get(*now).is_some_and(|now| before.oid == now.oid)
                })
            }
            (Entry::End, Entry::End) => true,
            _ => false,
        };
        let common = self
            .entries
            .iter()
            .zip(&entries)
            .take_while(|(old, new)| same(old, new))
            .count();
        if common == 0 {
            self.list.reset(entries.len());
        } else {
            self.list
                .splice(common..self.entries.len(), entries.len() - common);
        }
        self.entries = entries;
        self.commits = Some((generation, commits));
    }

    /// Row `index` of the list, in the header's page column so rows line up with the title
    /// and span to the checks summary at any width, as the Conversation tab's timeline and
    /// metadata column do; the row fills reach 8 px into the page padding.
    fn render_entry(&self, index: usize, cx: &mut Context<'_, Self>) -> AnyElement {
        let inner = match self.entries.get(index) {
            Some(Entry::Day(header)) => {
                let colors = cx.theme().colors;
                let typography = cx.theme().typography.clone();
                div()
                    .flex()
                    .items_end()
                    .h(cx.theme().list_row_height())
                    .mt_3()
                    .pb_1()
                    .px_2()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_tertiary)
                    .child(header.clone())
                    .into_any_element()
            }
            Some(Entry::Commit(commit)) => {
                let commits = self.commits.as_ref().map(|(_, commits)| commits.clone());
                match commits.as_ref().and_then(|commits| commits.get(*commit)) {
                    Some(found) => self.commit_row(*commit, found, cx),
                    None => div().into_any_element(),
                }
            }
            Some(Entry::End) => div().pb_6().into_any_element(),
            None => div().into_any_element(),
        };
        conversation::page_column()
            .child(div().flex().flex_col().mx_neg_2().child(inner))
            .into_any_element()
    }
}

impl EventEmitter<CommitsEvent> for CommitsTab {}

impl Focusable for CommitsTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CommitsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let sync = self.sync.read(cx);
        let problem = sync.problem().cloned();
        let generation = sync.generation();
        let Some(commits) = sync.value_arc() else {
            return match problem {
                Some(problem) => self.render_problem(&problem, cx),
                None => github_status::skeleton(
                    "pull-commits-loading",
                    github_status::SkeletonColumn::Page,
                    cx,
                ),
            };
        };
        if commits.is_empty() {
            return github_status::empty("pull-commits-empty", "No commits.", None, None);
        }
        self.sync_rows(generation, commits);
        div()
            .relative()
            .size_full()
            .key_context("PullCommits")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CopySha, _, cx| this.copy_sha(cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_highlight(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_highlight(-1, cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if let Some(index) = this.highlighted {
                    this.open(index, cx);
                }
            }))
            .child(
                div()
                    .id("pull-commits")
                    .debug_selector(|| "pull-commits".into())
                    .size_full()
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, index: usize, _, cx| this.render_entry(index, cx)),
                        )
                        .size_full(),
                    ),
            )
            .child(ScrollbarOverlay::for_list(
                "pull-commits-scrollbar",
                self.list.clone(),
            ))
            .children(
                self.row_menu
                    .as_ref()
                    .map(|(at, menu)| popover_at(*at, menu.clone())),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::day_header;

    #[test]
    fn commits_are_grouped_under_their_day() {
        let at = chrono::Utc.with_ymd_and_hms(2025, 3, 3, 23, 59, 0).unwrap();
        assert_eq!(day_header(at), "Commits on Mar 3, 2025");
    }
}
