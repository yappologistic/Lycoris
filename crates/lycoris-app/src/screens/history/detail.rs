//! The commit detail: the right pane of the History screen.
//!
//! - **Message**: the summary (`type.xl`), always shown, and the body (`text.secondary`, at
//!   most 620 px wide) without its `Co-authored-by` trailers, which the metadata lists. A
//!   body taller than six lines is clamped to them with a "Show more" button; expanded,
//!   "Show less" collapses it again. The message never takes more than 40% of the detail's
//!   height: past that the body scrolls on its own under the summary, so a long message can't
//!   push the diff off screen and a short window still shows the title. Every commit opens
//!   collapsed: the expansion is dropped on selection change, so moving through the list
//!   always shows the diff first. The body is parsed once per commit, not per render.
//! - **Metadata**: a grid of author and time, the committer when it is someone else,
//!   co-authors from `Co-authored-by` trailers, the SHA with a copy button, the signature's
//!   verdict once verified ([`super::signature`]; asked for when the commit opens), and the
//!   parents, which select that commit in the list when clicked.
//! - **Files**: a 40 px sub-header ("5 files +62 −31" and the diffstat bar, drawn by the
//!   [`DiffStat`] the pull request header uses too), the changed files on the left and
//!   the selected file's read-only diff in the shared [`DiffPane`]. They keep the rest of
//!   the height and never get shorter than `DETAIL_FILES_MIN_HEIGHT`. The file list is
//!   virtualized (a commit can touch tens of thousands of files) and gives up width to the
//!   diff in a narrow detail, down to a floor that still fits a dozen-character file name.
//!   A row shows the file name first and shortens its directory in the middle, so files of
//!   the same name in different folders stay apart; a name too long even for the floor
//!   loses its middle too, keeping its start and its extension. A right click on a row, or
//!   Shift+F10 in the list, opens the file's menu ([`super::menu::file_menu`]).
//! - **Message editor**: reword and squash replace the header with an editor holding the
//!   message to use; Ctrl+Enter confirms and Esc cancels ([`DetailEvent`]).
//! - **Several commits as one change** ([`Between`]): a selection of two or more
//!   commits shows what they change together, the diff from the oldest one's first parent to
//!   the newest, under the header "4 commits · +120 −30" in place of a message. When the
//!   selection is not one straight line of history (it holds a merge, or rows of different
//!   branches), a note says the diff shows everything between its two ends and lists the
//!   commits that diff holds besides the selected ones. The compare view shows a
//!   comparison's files the same way.
//!
//! The commit, its file list and its line counts are read off the UI thread, each task kept
//! in a field; selecting another commit drops the reads of the previous one. The file list
//! comes from the commit's two trees without building any patch
//! (`RepositoryModel::commit_files`), so it is up at once even for a commit touching tens of
//! thousands of files; the selected file's patch is built next (the [`DiffPane`] asks for
//! that one path, never the whole commit's), and the line counts follow from a third,
//! slower read (`RepositoryModel::commit_line_counts`) once that diff has loaded, so on a
//! machine with few cores they never compete with it.
//!
//! Moving from one commit to the next leaves the commit on screen until the next one's
//! details and file list have both been read ([`Incoming`]), so stepping through the history
//! replaces one page with another and never flashes an empty one between them. A read that
//! takes longer than [`motion::LOADING_DELAY`] gives way to the loading state.

use std::ops::Range;
use std::sync::Arc;

use bstr::{BStr, ByteSlice as _};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    ScrollHandle, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, UniformListScrollHandle, Window, canvas, div, point,
    prelude::FluentBuilder as _, relative, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_diff::FileStatus;
use lycoris_git::{ChangedFile, CommitDetail, FileLineCounts, LineCounts, Oid, Signature};
use lycoris_state::RepositoryModel;
use lycoris_theme::{ActiveTheme as _, metrics, motion};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, DiffStat, DiffStatSize, EmptyState, FileChange,
    HoverFill as _, IconButton, IconButtonSize, ListRow, PathLabel, Placeholder, RowSelection,
    ScrollbarOverlay, Spinner, StatusLetter, StyledExt as _, TextArea, TextAreaEvent, Tooltip,
    files_text, menu_actions,
};

mod page;

use super::avatar::Avatars;
use super::{signature, time};
use crate::inline_text::CommitText;
use crate::markdown::{LinkContext, MarkdownView, Rendered};
use crate::{DiffFile, DiffPane, DiffPaneEvent, DiffSource};

/// How many lines of the body show before "Show more": enough for a typical explanation
/// to read whole, few enough that the diff stays in view.
const BODY_COLLAPSED_LINES: f32 = 6.;

/// The share of the detail's height the message (summary and body) may take. Past it the
/// message scrolls on its own and the files and diff keep the rest.
const MESSAGE_MAX_SHARE: f32 = 0.4;

/// What the detail asks of the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetailEvent {
    /// A parent SHA was clicked: select that commit.
    ParentClicked(Oid),
    /// The message editor was confirmed with this message.
    MessageConfirmed(String),
    /// The message editor was closed without a change.
    EditCancelled,
}

/// Which quick action the message editor is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditKind {
    /// A new message for one commit.
    Reword,
    /// The message of the commit that `count` commits squash into.
    Squash {
        /// How many commits become one.
        count: usize,
    },
}

/// The share of a narrow detail's width the file list may take; past
/// `HISTORY_FILE_LIST_WIDTH` it stops growing, so a wide detail gives the rest to the diff.
const FILE_LIST_SHARE: f32 = 0.38;

/// The narrowest the file list gets, as a share of `HISTORY_FILE_LIST_WIDTH`: at the smallest
/// window a row still shows a whole file name of a dozen characters.
const FILE_LIST_FLOOR: f32 = 0.8;

/// The commit's changed files and, once counted, its line counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommitFiles {
    /// The files in git's path order, as the commit's tree diff names them.
    pub(crate) files: Arc<Vec<ChangedFile>>,
    /// Lines added and removed over the whole commit; `None` until the second, slower read
    /// lands (or when it failed: the list stays useful without it).
    pub(crate) lines: Option<(u64, u64)>,
}

/// Two points of history shown as one change: a selection of several commits, or the files
/// of a comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Between {
    /// The old side when it is known without a read; `None` for the first parent of `oldest`
    /// (the empty tree when it has none).
    pub(crate) from: Option<Oid>,
    /// The oldest commit of the change.
    pub(crate) oldest: Oid,
    /// The new side: the newest commit.
    pub(crate) to: Oid,
    /// What the header says before the line counts: "4 commits".
    pub(crate) heading: SharedString,
    /// The selected commits when they are not one straight line of history: the detail then
    /// says so and lists what else the diff holds. `None` for a straight line.
    pub(crate) crooked: Option<Arc<[Oid]>>,
}

impl Between {
    /// The change `rows` (a selection, newest first) make together; `None` for fewer than
    /// two.
    pub(crate) fn of_rows(rows: &[&super::log::Row], cx: &App) -> Option<Self> {
        let (newest, oldest) = (rows.first()?, rows.last()?);
        if rows.len() < 2 {
            return None;
        }
        // A straight line: no merge among them, and each one's parent is the next.
        let straight = rows.iter().all(|row| row.commit.parents.len() <= 1)
            && rows.windows(2).all(|pair| match pair {
                [newer, older] => newer.commit.parents.first() == Some(&older.commit.oid),
                _ => true,
            });
        let selected: Arc<[Oid]> = rows.iter().map(|row| row.commit.oid).collect();
        Some(Between {
            from: oldest.commit.parents.first().copied(),
            oldest: oldest.commit.oid,
            to: newest.commit.oid,
            heading: format!("{} commits", crate::numbers::count_of(rows.len(), cx)).into(),
            crooked: (!straight).then_some(selected),
        })
    }
}

/// How many of the commits a crooked selection's diff also holds are listed by name.
const EXTRA_COMMITS_LISTED: usize = 8;

/// What a crooked selection's diff holds besides the selected commits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Extras {
    /// The first of them: id and summary.
    listed: Vec<(Oid, SharedString)>,
    /// How many more there are.
    more: usize,
}

/// A commit body as the detail shows it, built once when the commit (or the repository it
/// links against) changes rather than in every render.
#[derive(Clone)]
struct ShownBody {
    oid: Oid,
    link: Option<LinkContext>,
    /// `None` for a body that is empty once its trailers are left out.
    content: Option<BodyContent>,
}

/// The body's drawable form: linked against a GitHub repository, or plain text.
#[derive(Clone)]
enum BodyContent {
    Linked(Rendered),
    Plain(SharedString),
}

/// A part read in the background.
#[derive(Clone, Debug)]
enum Part<T> {
    Loading,
    Loaded(T),
    Failed(SharedString),
}

/// The message editor.
struct Editor {
    kind: EditKind,
    area: Entity<TextArea>,
    _events: Subscription,
}

/// The commit detail's view.
pub(crate) struct DetailPane {
    focus_handle: FocusHandle,
    model: Option<Entity<RepositoryModel>>,
    oid: Option<Oid>,
    /// The change shown in place of one commit ([`Between`]); `oid` is then the commit under
    /// the list's cursor, which the message editor is for.
    between: Option<Between>,
    /// The old side of `between`, once known.
    between_from: Option<Oid>,
    /// What a crooked `between` holds besides the selected commits, once read.
    extras: Option<Extras>,
    extras_task: Option<Task<()>>,
    /// Counts what was shown: a read that lands for an earlier showing is dropped.
    showing: u64,
    /// The commit being read while the last one is still shown.
    incoming: Option<Incoming>,
    detail: Part<Arc<CommitDetail>>,
    files: Part<CommitFiles>,
    /// The index in `files` of the file whose diff is shown.
    selected_file: Option<usize>,
    /// The open menu of a file row ([`super::menu::file_menu`]) and where it is anchored.
    file_menu: Option<(gpui::Point<Pixels>, Entity<lycoris_ui::Menu>)>,
    /// Looks for the file in the working tree before its menu opens; latest wins.
    file_menu_task: Option<Task<()>>,
    diff_pane: Entity<DiffPane>,
    detail_task: Option<Task<()>>,
    files_task: Option<Task<()>>,
    /// Reads the line counts once the list is up; dropping it interrupts the read.
    lines_task: Option<Task<()>>,
    /// The commit whose line counts wait for the diff pane's first load to end, so the
    /// count never competes with the diff the user is waiting for.
    lines_after_diff: Option<(Entity<RepositoryModel>, Oid)>,
    /// The same wait for the line counts of `between`.
    lines_between_after_diff: bool,
    /// Scrolls the virtualized file list, keeping the selected file in view.
    files_scroll: UniformListScrollHandle,
    /// The shown commit's body, parsed once ([`ShownBody`]).
    body: Option<ShownBody>,
    /// The shown commit's co-authors, read from its trailers once.
    /// The `Co-authored-by` names and emails.
    co_authors: Arc<Vec<(String, String)>>,
    /// The people's pictures ([`Avatars`]).
    avatars: Avatars,
    /// The request for the shown commit's signature; dropping it interrupts the verifier
    /// unless the list shares the read.
    signature_task: Option<Task<()>>,
    /// Draws again when the model notifies (a signature verdict landed).
    model_watch: Option<Subscription>,
    editor: Option<Editor>,
    /// Whether the body shows whole rather than clamped to [`BODY_COLLAPSED_LINES`].
    body_expanded: bool,
    /// Tracks the body only to measure it, and only while it is clamped: a maximum scroll
    /// offset above zero means the body is taller than its clamp, so "Show more" is offered.
    /// Untracked while expanded, it keeps the clamped measurement for "Show less" to return
    /// to. It is never scrolled.
    body_measure: ScrollHandle,
    /// The summary's and the toggle's bounds as last drawn, never scrolled: in a short window
    /// the message keeps at least their height (the body gives way), so the rows under it
    /// never run into them.
    summary_measure: ScrollHandle,
    toggle_measure: ScrollHandle,
    /// Scrolls the message when it is taller than its share of the detail.
    message_scroll: ScrollHandle,
    /// The commit page's extras: pull request, checks, branches ([`page`]).
    page: page::PageExtras,
    _diff_events: Subscription,
}

/// The next commit to show, while it is read (module docs).
struct Incoming {
    oid: Oid,
    detail: Part<Arc<CommitDetail>>,
    files: Part<CommitFiles>,
    detail_task: Option<Task<()>>,
    files_task: Option<Task<()>>,
    /// Shows it as it is once the page before it has waited long enough to notice.
    patience: Task<()>,
}

impl EventEmitter<DetailEvent> for DetailPane {}

impl std::fmt::Debug for DetailPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetailPane")
            .field("oid", &self.oid)
            .field("selected_file", &self.selected_file)
            .finish_non_exhaustive()
    }
}

impl DetailPane {
    /// An empty detail.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let diff_pane = cx.new(|cx| DiffPane::new(window, cx));
        let diff_events = cx.subscribe(&diff_pane, |this, _, event, cx| match event {
            DiffPaneEvent::NextFile => this.move_file(1, cx),
            DiffPaneEvent::PreviousFile => this.move_file(-1, cx),
            DiffPaneEvent::Loaded => {
                if let Some((model, oid)) = this.lines_after_diff.take()
                    && this.oid == Some(oid)
                {
                    this.read_line_counts(&model, oid, cx);
                }
                if this.lines_between_after_diff {
                    this.lines_between_after_diff = false;
                    this.read_lines_between(cx);
                }
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            model: None,
            oid: None,
            between: None,
            between_from: None,
            extras: None,
            extras_task: None,
            showing: 0,
            incoming: None,
            lines_between_after_diff: false,
            detail: Part::Loading,
            files: Part::Loading,
            selected_file: None,
            file_menu: None,
            file_menu_task: None,
            diff_pane,
            detail_task: None,
            files_task: None,
            lines_task: None,
            lines_after_diff: None,
            files_scroll: UniformListScrollHandle::new(),
            body: None,
            co_authors: Arc::default(),
            avatars: Avatars::default(),
            signature_task: None,
            model_watch: None,
            editor: None,
            body_expanded: false,
            body_measure: ScrollHandle::new(),
            summary_measure: ScrollHandle::new(),
            toggle_measure: ScrollHandle::new(),
            message_scroll: ScrollHandle::new(),
            page: page::PageExtras::default(),
            _diff_events: diff_events,
        }
    }

    /// The commit shown.
    pub(crate) fn oid(&self) -> Option<Oid> {
        self.oid
    }

    /// The commit chosen to be shown next, while it is read.
    pub(crate) fn incoming(&self) -> Option<Oid> {
        self.incoming.as_ref().map(|next| next.oid)
    }

    /// What the commit page's "Branches" row reads, once asked for and read.
    pub(crate) fn branches_text(&self) -> Option<String> {
        self.page.branches_text()
    }

    /// The commit's details, once read.
    pub(crate) fn detail(&self) -> Option<&CommitDetail> {
        match &self.detail {
            Part::Loaded(detail) => Some(detail),
            Part::Loading | Part::Failed(_) => None,
        }
    }

    /// The commit's files, once read.
    pub(crate) fn files(&self) -> Option<&CommitFiles> {
        match &self.files {
            Part::Loaded(files) => Some(files),
            Part::Loading | Part::Failed(_) => None,
        }
    }

    /// Whether the commit's line counts are being read or have been.
    pub(crate) fn lines_asked(&self) -> bool {
        self.lines_task.is_some()
    }

    /// The file whose diff is shown.
    pub(crate) fn selected_file(&self) -> Option<&BStr> {
        self.selected_changed_file().map(ChangedFile::path)
    }

    fn selected_changed_file(&self) -> Option<&ChangedFile> {
        match &self.files {
            Part::Loaded(files) => files.files.get(self.selected_file?),
            Part::Loading | Part::Failed(_) => None,
        }
    }

    /// The diff pane.
    pub(crate) fn diff_pane(&self) -> &Entity<DiffPane> {
        &self.diff_pane
    }

    /// Whether the message editor is open.
    pub(crate) fn is_editing(&self) -> bool {
        self.editor.is_some()
    }

    /// Whether the commit's body shows whole ("Show less") rather than clamped.
    pub(crate) fn is_body_expanded(&self) -> bool {
        self.body_expanded
    }

    /// Shows `oid` of `model`, or nothing.
    pub(crate) fn show(
        &mut self,
        model: Option<Entity<RepositoryModel>>,
        oid: Option<Oid>,
        cx: &mut Context<'_, Self>,
    ) {
        let same_model =
            self.model.as_ref().map(Entity::entity_id) == model.as_ref().map(Entity::entity_id);
        if same_model && self.between.is_none() {
            if self.oid == oid {
                // Back on the commit still shown before the next one arrived.
                self.incoming = None;
                return;
            }
            if let (Some(model), Some(oid)) = (&model, oid) {
                if self.incoming.as_ref().is_some_and(|next| next.oid == oid) {
                    return;
                }
                if self.can_wait_for_the_next() {
                    let model = model.clone();
                    self.read_ahead(&model, oid, cx);
                    return;
                }
            }
        }
        self.reset(model, oid, same_model, cx);
        self.diff_pane.update(cx, DiffPane::clear);
        if let (Some(model), Some(oid)) = (self.model.clone(), oid) {
            self.read(&model, oid, cx);
            self.signature_task =
                Some(model.update(cx, |model, cx| model.read_signatures(vec![oid], cx)));
            self.start_rest(cx);
        }
        cx.notify();
    }

    /// Whether what is shown is whole, so it can stay while the next commit is read.
    fn can_wait_for_the_next(&self) -> bool {
        self.editor.is_none()
            && matches!(self.detail, Part::Loaded(_))
            && matches!(self.files, Part::Loaded(_))
    }

    /// Reads `oid` while the commit shown stays ([`Incoming`]).
    fn read_ahead(
        &mut self,
        model: &Entity<RepositoryModel>,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) {
        // The wait goes on from the commit passed over, whose reads stop here: with an arrow
        // key held down, the page shown would otherwise stay for as long as the key does.
        let patience = self.incoming.take().map_or_else(
            || {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(motion::LOADING_DELAY).await;
                    let _ = this.update(cx, Self::show_incoming);
                })
            },
            |passed| passed.patience,
        );
        self.incoming = Some(Incoming {
            oid,
            detail: Part::Loading,
            files: Part::Loading,
            detail_task: None,
            files_task: None,
            patience,
        });
        self.read(model, oid, cx);
    }

    /// Replaces the commit shown with the incoming one: with what has been read of it, and
    /// its loading state for the rest.
    fn show_incoming(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(next), Some(model)) = (self.incoming.take(), self.model.clone()) else {
            return;
        };
        self.reset(Some(model.clone()), Some(next.oid), true, cx);
        self.detail_task = next.detail_task;
        self.files_task = next.files_task;
        self.signature_task =
            Some(model.update(cx, |model, cx| model.read_signatures(vec![next.oid], cx)));
        self.start_rest(cx);
        if !matches!(next.detail, Part::Loading) {
            self.take_detail(next.detail, cx);
        }
        match next.files {
            // The diff pane replaces the last commit's diff when the new one is read.
            files @ Part::Loaded(_) => self.take_files(files, &model, next.oid, cx),
            files => {
                self.files = files;
                self.diff_pane.update(cx, DiffPane::clear);
            }
        }
        cx.notify();
    }

    /// Shows `between` of `model` as one change; `cursor` is the commit under the list's
    /// cursor (the one the message editor is for), if there is a list.
    pub(crate) fn show_between(
        &mut self,
        model: &Entity<RepositoryModel>,
        between: Between,
        cursor: Option<Oid>,
        cx: &mut Context<'_, Self>,
    ) {
        let same_model = self.model.as_ref().map(Entity::entity_id) == Some(model.entity_id());
        if same_model && self.between.as_ref() == Some(&between) {
            if self.oid != cursor {
                self.oid = cursor;
                cx.notify();
            }
            return;
        }
        self.reset(Some(model.clone()), cursor, same_model, cx);
        self.diff_pane.update(cx, DiffPane::clear);
        self.between = Some(between.clone());
        self.read_between(model, between, cx);
        cx.notify();
    }

    /// The change shown in place of one commit.
    pub(crate) fn between(&self) -> Option<&Between> {
        self.between.as_ref()
    }

    /// What the header of a change of several commits says: "4 commits · +120 −30" once its
    /// lines are counted.
    pub(crate) fn between_header(&self, cx: &App) -> Option<String> {
        let between = self.between.as_ref()?;
        let lines = match &self.files {
            Part::Loaded(files) => files.lines,
            Part::Loading | Part::Failed(_) => None,
        };
        Some(match lines {
            Some((added, removed)) => format!(
                "{} · +{} \u{2212}{}",
                between.heading,
                crate::numbers::count_of(usize::try_from(added).unwrap_or(usize::MAX), cx),
                crate::numbers::count_of(usize::try_from(removed).unwrap_or(usize::MAX), cx),
            ),
            None => between.heading.to_string(),
        })
    }

    /// The commits a crooked selection's diff holds besides the selected ones, once read
    /// (tests).
    pub(crate) fn extra_commits(&self) -> Option<Vec<Oid>> {
        let extras = self.extras.as_ref()?;
        Some(extras.listed.iter().map(|(oid, _)| *oid).collect())
    }

    /// Forgets what is shown and takes `model` and `oid`. The diff pane is left to the caller.
    fn reset(
        &mut self,
        model: Option<Entity<RepositoryModel>>,
        oid: Option<Oid>,
        same_model: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if !same_model {
            let watch = model
                .as_ref()
                .map(|model| cx.observe(model, |_, _, cx| cx.notify()));
            // The previous model's watch is dropped with it.
            drop(std::mem::replace(&mut self.model_watch, watch));
        }
        self.model = model;
        self.oid = oid;
        self.incoming = None;
        self.showing += 1;
        self.between = None;
        self.between_from = None;
        self.extras = None;
        self.extras_task = None;
        self.lines_between_after_diff = false;
        self.editor = None;
        self.collapse_body();
        // A fresh handle keeps the last commit's measurement from offering "Show more".
        self.body_measure = ScrollHandle::new();
        self.selected_file = None;
        self.file_menu = None;
        self.detail = Part::Loading;
        self.files = Part::Loading;
        self.body = None;
        self.co_authors = Arc::default();
        self.detail_task = None;
        self.files_task = None;
        self.lines_task = None;
        self.lines_after_diff = None;
        self.files_scroll = UniformListScrollHandle::new();
        self.signature_task = None;
        // A menu still on its way was asked for on the page that goes.
        self.file_menu_task = None;
        self.page.reset(oid);
    }

    /// Reads the files of `between`, then (for a crooked selection) what else its diff holds.
    /// The line counts follow the first file's diff, as for one commit.
    fn read_between(
        &mut self,
        model: &Entity<RepositoryModel>,
        between: Between,
        cx: &mut Context<'_, Self>,
    ) {
        let showing = self.showing;
        let (oldest, to) = (between.oldest, between.to);
        let base = match between.from {
            Some(from) => Task::ready(Ok(from)),
            None => model.update(cx, |model, cx| model.diff_base(oldest, cx)),
        };
        let model = model.clone();
        self.files_task = Some(cx.spawn(async move |this, cx| {
            let from = match base.await {
                Ok(from) => from,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.showing == showing {
                            this.files = Part::Failed(error.to_string().into());
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let files = model
                .update(cx, |model, cx| model.range_files(from, to, cx))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.showing != showing {
                    return;
                }
                this.between_from = Some(from);
                match files {
                    Ok(files) => {
                        this.selected_file = (!files.is_empty()).then_some(0);
                        let shows_a_diff = this.selected_file.is_some();
                        this.files = Part::Loaded(CommitFiles { files, lines: None });
                        this.show_file(cx);
                        if shows_a_diff {
                            this.lines_between_after_diff = true;
                        } else {
                            this.read_lines_between(cx);
                        }
                    }
                    Err(error) => this.files = Part::Failed(error.to_string().into()),
                }
                if let Some(selected) = between.crooked.clone() {
                    this.read_extras(from, to, selected, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Counts the lines of the change shown, once its file list is up and its first diff has
    /// loaded.
    fn read_lines_between(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(between), Some(from)) =
            (self.model.clone(), self.between.as_ref(), self.between_from)
        else {
            return;
        };
        let (showing, to) = (self.showing, between.to);
        let counts = model.update(cx, |model, cx| model.range_line_counts(from, to, cx));
        self.lines_task = Some(cx.spawn(async move |this, cx| {
            let counts = counts.await;
            let _ = this.update(cx, |this, cx| {
                if this.showing != showing {
                    return;
                }
                match (counts, &mut this.files) {
                    (Ok(counts), Part::Loaded(files)) => {
                        files.lines = Some(total_lines(&counts));
                        cx.notify();
                    }
                    (Err(error), _) => {
                        tracing::debug!(%error, "counting the lines of several commits failed");
                    }
                    (Ok(_), Part::Loading | Part::Failed(_)) => {}
                }
            });
        }));
    }

    /// Reads the commits between `from` and `to` that are not among `selected`: what a
    /// crooked selection's diff holds besides the commits the user picked.
    fn read_extras(
        &mut self,
        from: Oid,
        to: Oid,
        selected: Arc<[Oid]>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.model.clone() else {
            return;
        };
        let showing = self.showing;
        let compared = model.update(cx, |model, cx| model.compare(from, to, cx));
        self.extras_task = Some(cx.spawn(async move |this, cx| {
            let compared = match compared.await {
                Ok(compared) => compared,
                Err(error) => {
                    tracing::debug!(%error, "reading what several commits span failed");
                    return;
                }
            };
            // What the new side has that the old one lacks is what the diff holds.
            let side = &compared.behind;
            let mut extras = Extras {
                listed: Vec::new(),
                more: side.more,
            };
            for commit in &side.commits {
                if selected.contains(&commit.oid) {
                    continue;
                }
                if extras.listed.len() < EXTRA_COMMITS_LISTED {
                    let summary = commit.summary.to_str_lossy().into_owned();
                    extras.listed.push((commit.oid, summary.into()));
                } else {
                    extras.more += 1;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.showing == showing {
                    this.extras = Some(extras);
                    cx.notify();
                }
            });
        }));
    }

    /// Shows the whole body, or clamps it again.
    fn toggle_body(&mut self, cx: &mut Context<'_, Self>) {
        if self.body_expanded {
            self.collapse_body();
        } else {
            self.body_expanded = true;
        }
        cx.notify();
    }

    /// Clamps the body and scrolls the message back to its top.
    fn collapse_body(&mut self) {
        self.body_expanded = false;
        self.message_scroll
            .set_offset(point(Pixels::ZERO, Pixels::ZERO));
    }

    /// Opens the message editor, empty and focused at once, so keys typed right after F2 or
    /// S land in it rather than in the list; [`Self::fill_message`] puts in the message once
    /// it has been read.
    pub(crate) fn edit_message(
        &mut self,
        kind: EditKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // The editor is for the commit selected, not for the one it replaces.
        self.show_incoming(cx);
        let area = cx.new(|cx| TextArea::new(cx).placeholder("Commit message").rows(4, 14));
        let events = cx.subscribe(&area, |this, area, event: &TextAreaEvent, cx| match event {
            TextAreaEvent::Confirmed => {
                let message = area.read(cx).text().to_owned();
                this.confirm(message, cx);
            }
            TextAreaEvent::Cancelled => this.cancel_edit(cx),
            TextAreaEvent::Changed => {}
        });
        area.focus_handle(cx).focus(window, cx);
        self.editor = Some(Editor {
            kind,
            area,
            _events: events,
        });
        cx.notify();
    }

    /// Puts `message`, read for the open editor, into it, selected as a name is on F2, so
    /// typing replaces it and an arrow key starts editing it. Text the user typed into the
    /// still empty editor stays instead: it replaces the message, as after Ctrl+A.
    pub(crate) fn fill_message(&mut self, message: &str, cx: &mut Context<'_, Self>) {
        if let Some(editor) = &self.editor {
            editor.area.update(cx, |area, cx| {
                if area.text().is_empty() {
                    area.set_text(message, cx);
                    area.select_all(cx);
                }
            });
        }
    }

    /// Focuses the file list (or the "No file changes" note in its place). Without a
    /// commit there is nothing to focus, and the keyboard stays where it is.
    pub(crate) fn focus_files(&self, window: &mut Window, cx: &mut App) {
        if self.oid.is_some() || self.between.is_some() {
            self.focus_handle.focus(window, cx);
        }
    }

    fn confirm(&mut self, message: String, cx: &mut Context<'_, Self>) {
        if message.trim().is_empty() {
            if let Some(editor) = &self.editor {
                editor.area.update(cx, |area, cx| {
                    area.set_error(Some("The message can't be empty".into()), cx);
                });
            }
            return;
        }
        self.editor = None;
        cx.emit(DetailEvent::MessageConfirmed(message));
        cx.notify();
    }

    /// Closes the message editor without a change.
    pub(crate) fn cancel_edit(&mut self, cx: &mut Context<'_, Self>) {
        self.editor = None;
        cx.emit(DetailEvent::EditCancelled);
        cx.notify();
    }

    fn read(&mut self, model: &Entity<RepositoryModel>, oid: Oid, cx: &mut Context<'_, Self>) {
        if let Some(repository) = model.read(cx).repository().cloned() {
            let read = cx.background_spawn(async move { repository.commit(oid) });
            let task = cx.spawn(async move |this, cx| {
                let detail = match read.await {
                    Ok(detail) => Part::Loaded(Arc::new(detail)),
                    Err(error) => Part::Failed(error.to_string().into()),
                };
                let _ = this.update(cx, |this, cx| {
                    if let Some(next) = this.incoming.as_mut().filter(|next| next.oid == oid) {
                        next.detail = detail;
                        this.show_incoming_if_read(cx);
                    } else if this.oid == Some(oid) {
                        this.take_detail(detail, cx);
                    }
                });
            });
            match &mut self.incoming {
                Some(next) => next.detail_task = Some(task),
                None => self.detail_task = Some(task),
            }
        } else {
            let failed = Part::Failed("The repository isn't open".into());
            match &mut self.incoming {
                Some(next) => next.detail = failed,
                None => self.detail = failed,
            }
        }
        let files = model.update(cx, |model, cx| model.commit_files(oid, cx));
        let model = model.clone();
        let task = cx.spawn(async move |this, cx| {
            let files = match files.await {
                Ok(files) => Part::Loaded(CommitFiles { files, lines: None }),
                Err(error) => Part::Failed(error.to_string().into()),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(next) = this.incoming.as_mut().filter(|next| next.oid == oid) {
                    next.files = files;
                    this.show_incoming_if_read(cx);
                } else if this.oid == Some(oid) {
                    this.take_files(files, &model, oid, cx);
                }
            });
        });
        match &mut self.incoming {
            Some(next) => next.files_task = Some(task),
            None => self.files_task = Some(task),
        }
    }

    /// Shows the incoming commit once both of its reads have ended.
    fn show_incoming_if_read(&mut self, cx: &mut Context<'_, Self>) {
        let read = self.incoming.as_ref().is_some_and(|next| {
            !matches!(next.detail, Part::Loading) && !matches!(next.files, Part::Loading)
        });
        if read {
            self.show_incoming(cx);
        }
    }

    fn take_detail(&mut self, detail: Part<Arc<CommitDetail>>, cx: &mut Context<'_, Self>) {
        if let Part::Loaded(detail) = &detail {
            self.co_authors = Arc::new(co_authors(&detail.message));
        }
        self.detail = detail;
        self.look_up_pulls(cx);
        cx.notify();
    }

    /// Takes the file list and shows its first file's diff.
    fn take_files(
        &mut self,
        files: Part<CommitFiles>,
        model: &Entity<RepositoryModel>,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) {
        self.files = files;
        if let Part::Loaded(files) = &self.files {
            self.selected_file = (!files.files.is_empty()).then_some(0);
            let shows_a_diff = self.selected_file.is_some();
            self.show_file(cx);
            if shows_a_diff {
                self.lines_after_diff = Some((model.clone(), oid));
            } else {
                self.read_line_counts(model, oid, cx);
            }
        }
        cx.notify();
    }

    /// Reads the commit's line counts after its file list is up and the first file's diff has
    /// loaded (`lines_after_diff`): they need every changed blob and only feed the summary,
    /// so they hold back neither the list nor the diff. A failed count leaves the list
    /// without totals.
    fn read_line_counts(
        &mut self,
        model: &Entity<RepositoryModel>,
        oid: Oid,
        cx: &mut Context<'_, Self>,
    ) {
        let counts = model.update(cx, |model, cx| model.commit_line_counts(oid, cx));
        self.lines_task = Some(cx.spawn(async move |this, cx| {
            let counts = counts.await;
            let _ = this.update(cx, |this, cx| {
                if this.oid != Some(oid) {
                    return;
                }
                match (counts, &mut this.files) {
                    (Ok(counts), Part::Loaded(files)) => {
                        files.lines = Some(total_lines(&counts));
                        cx.notify();
                    }
                    (Err(error), _) => {
                        tracing::debug!(%error, %oid, "counting the commit's lines failed");
                    }
                    (Ok(_), Part::Loading | Part::Failed(_)) => {}
                }
            });
        }));
    }

    /// Shows the selected file's diff: that one path of the commit (and its old path for a
    /// rename, so git pairs the two), never the whole commit's patch.
    fn show_file(&mut self, cx: &mut Context<'_, Self>) {
        let source = match (&self.between, self.between_from) {
            (Some(between), Some(from)) => Some(DiffSource::Range {
                from,
                to: between.to,
            }),
            (Some(_), None) => None,
            (None, _) => self.oid.map(DiffSource::Commit),
        };
        let file = source
            .zip(self.selected_changed_file())
            .map(|(source, file)| {
                let mut shown = DiffFile::new(source, file.path());
                if matches!(file.status, FileStatus::Renamed | FileStatus::Copied) {
                    shown.old_path.clone_from(&file.old_path);
                }
                shown
            });
        match (self.model.clone(), file) {
            (Some(model), Some(file)) => {
                self.diff_pane
                    .update(cx, |pane, cx| pane.show(&model, file, cx));
            }
            _ => self.diff_pane.update(cx, DiffPane::clear),
        }
    }

    fn select_file(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.selected_file == Some(index) {
            return;
        }
        self.selected_file = Some(index);
        self.files_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.show_file(cx);
        cx.notify();
    }

    /// Opens the menu of file `index` at `position` (a right click, or Shift+F10 through
    /// [`Self::open_file_menu_from_keyboard`]), selecting the file first so the menu and
    /// the diff beside it are about the same file. The file is looked for in the working tree
    /// off the UI thread first, so the menu opens a moment later and offers to open the file
    /// only when it is there.
    fn open_file_menu(
        &mut self,
        index: usize,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // The new side of a range, or the one commit shown.
        let commit = self.between.as_ref().map(|between| between.to).or(self.oid);
        let file = match &self.files {
            Part::Loaded(files) => files.files.get(index),
            Part::Loading | Part::Failed(_) => None,
        };
        let (Some(model), Some(commit), Some(file)) = (self.model.clone(), commit, file) else {
            return;
        };
        let path = file.path().to_owned();
        let deleted = file.status == FileStatus::Deleted;
        let on_disk = model
            .read(cx)
            .repository()
            .map(|repository| repository.work_dir().join(&*path.to_str_lossy()));
        // The list takes focus first, so the menu gives it back when it closes.
        self.focus_handle.focus(window, cx);
        self.select_file(index, cx);
        let look = cx.background_spawn(async move { on_disk.is_some_and(|file| file.exists()) });
        self.file_menu_task = Some(cx.spawn_in(window, async move |this, cx| {
            let on_disk = look.await;
            this.update_in(cx, |this, window, cx| {
                this.file_menu_task = None;
                let facts = super::menu::FileMenuFacts {
                    model,
                    path,
                    commit,
                    deleted,
                    on_disk,
                };
                let menu = super::menu::file_menu(facts, window, cx);
                cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
                    this.file_menu = None;
                    cx.notify();
                })
                .detach();
                this.file_menu = Some((position, menu));
                cx.notify();
            })
            .ok();
        }));
    }

    /// The label of the open file menu's highlighted entry; `None` while no menu is open or
    /// nothing in it is highlighted.
    pub(crate) fn file_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.file_menu.as_ref()?.1.read(cx).highlighted_label()
    }

    /// Shift+F10 in the file list: the selected file's menu, anchored under its row.
    fn open_file_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(index) = self.selected_file else {
            return;
        };
        self.files_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        if let Some(position) =
            lycoris_ui::row_menu_anchor(&self.files_scroll, index, metrics::KEYBOARD_MENU_INSET)
        {
            self.open_file_menu(index, position, window, cx);
        }
    }

    fn move_file(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let Part::Loaded(files) = &self.files else {
            return;
        };
        let next = match self.selected_file {
            Some(index) => index.checked_add_signed(step),
            None => Some(0),
        };
        if let Some(index) = next.filter(|&index| index < files.files.len()) {
            self.select_file(index, cx);
        }
    }

    /// The shown commit's body, built for `link` the first time it is drawn.
    fn shown_body(
        &mut self,
        detail: &CommitDetail,
        link: Option<LinkContext>,
    ) -> Option<BodyContent> {
        let fresh = self
            .body
            .as_ref()
            .is_some_and(|body| body.oid == detail.oid && body.link == link);
        if !fresh {
            let text = body_without_trailers(&detail.body.to_str_lossy());
            let content = (!text.is_empty()).then(|| match &link {
                Some(link) => BodyContent::Linked(Rendered::commit_message(&text, link)),
                None => BodyContent::Plain(text.into()),
            });
            self.body = Some(ShownBody {
                oid: detail.oid,
                link,
                content,
            });
        }
        self.body.as_ref().and_then(|body| body.content.clone())
    }

    /// The summary and the body, clamped or whole, with "Show more" or "Show less" under
    /// them when the body is taller than its clamp. At most [`MESSAGE_MAX_SHARE`] of the
    /// detail's height, past which the body scrolls between the summary and the toggle; the
    /// body shrinks first when the detail is too short for everything, and the summary always
    /// stays.
    fn render_message(
        &self,
        detail: &CommitDetail,
        body: Option<BodyContent>,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let body_style = typography.md();
        let clamp = body_style.line_height * BODY_COLLAPSED_LINES;
        let expanded = self.body_expanded;
        // Measured when last drawn clamped; the watcher asks for another frame when this
        // frame's layout disagrees.
        let clamped = self.body_measure.max_offset().y > Pixels::ZERO;
        let toggle = (expanded || clamped).then(|| {
            div().flex().ml_neg_2().child(
                Button::new(
                    "commit-body-toggle",
                    if expanded { "Show less" } else { "Show more" },
                )
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_body(cx))),
            )
        });
        let body = body.map(|body| {
            let content = match body {
                BodyContent::Linked(rendered) => {
                    MarkdownView::new("commit-body-text", rendered).into_any_element()
                }
                BodyContent::Plain(text) => {
                    CommitText::new(text, body_style, colors.text_secondary).into_any_element()
                }
            };
            div()
                .id("commit-body")
                .debug_selector(|| "commit-body".into())
                .max_w(metrics::DETAIL_TEXT_MAX_WIDTH)
                .when(!expanded, |body| {
                    body.track_scroll(&self.body_measure)
                        .max_h(clamp)
                        .overflow_hidden()
                })
                .type_style(body_style)
                .text_color(colors.text_secondary)
                .child(content)
        });
        let watcher = (body.is_some() && !expanded).then(|| self.clamp_watcher(clamped, cx));
        let has_body = body.is_some();
        let has_toggle = toggle.is_some();
        let floor = self.message_floor(has_toggle);
        // The summary stays put; the body scrolls under it, and the toggle stays under the
        // scrolling text, so "Show less" is always in reach. In a short window the body gives
        // way, down to nothing, but not the summary and the toggle (`floor`).
        div()
            .flex()
            .flex_col()
            .min_h(floor)
            .max_h(relative(MESSAGE_MAX_SHARE))
            .child(
                div()
                    .id("commit-summary")
                    .debug_selector(|| "commit-summary".into())
                    .track_scroll(&self.summary_measure)
                    .flex_none()
                    .px_5()
                    .pt_4()
                    .type_style(typography.xl())
                    .text_color(colors.text_primary)
                    .child(CommitText::new(
                        detail.summary.to_str_lossy().into_owned(),
                        typography.xl(),
                        colors.text_primary,
                    )),
            )
            .when(has_body, |message| {
                message.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .child(
                            div()
                                .id("commit-message")
                                .debug_selector(|| "commit-message".into())
                                .track_scroll(&self.message_scroll)
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .min_h_0()
                                .px_5()
                                .pt_2()
                                .children(body)
                                .children(watcher),
                        )
                        .child(ScrollbarOverlay::new(
                            "commit-message-scrollbar",
                            self.message_scroll.clone(),
                        )),
                )
            })
            .when_some(toggle, |message, toggle| {
                message.child(
                    div()
                        .id("commit-body-toggle-row")
                        .track_scroll(&self.toggle_measure)
                        .flex_none()
                        .px_5()
                        .pt_2()
                        .child(toggle),
                )
            })
            .child(self.floor_watcher(floor, has_toggle, cx))
    }

    /// The least height of the message: its summary and, when shown, the toggle, as last
    /// drawn.
    fn message_floor(&self, has_toggle: bool) -> Pixels {
        let toggle = if has_toggle {
            self.toggle_measure.bounds().size.height
        } else {
            Pixels::ZERO
        };
        self.summary_measure.bounds().size.height + toggle
    }

    /// An empty element that, once the summary and the toggle have been laid out this frame,
    /// asks for another frame when they no longer measure `floor`, the least height this frame
    /// gave the message: the first frame of a commit, the toggle's arrival, or a rewrap.
    fn floor_watcher(
        &self,
        floor: Pixels,
        has_toggle: bool,
        cx: &Context<'_, Self>,
    ) -> impl IntoElement {
        let summary = self.summary_measure.clone();
        let toggle = self.toggle_measure.clone();
        let view = cx.entity_id();
        canvas(
            move |_: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                let toggle = if has_toggle {
                    toggle.bounds().size.height
                } else {
                    Pixels::ZERO
                };
                if summary.bounds().size.height + toggle != floor {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    }

    /// An empty element that, once the clamped body has been laid out this frame, asks for
    /// another frame when whether it overflows its clamp no longer matches `clamped`, the
    /// answer this frame was drawn with: the first frame of a commit, or a width change that
    /// rewraps the body. Mount it after the body so it is laid out after it.
    fn clamp_watcher(&self, clamped: bool, cx: &Context<'_, Self>) -> impl IntoElement {
        let measure = self.body_measure.clone();
        let view = cx.entity_id();
        canvas(
            move |_: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                if (measure.max_offset().y > Pixels::ZERO) != clamped {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    }

    /// The words for `oid`'s signature and whether they are being rechecked, once verified;
    /// `None` while unread or for an unsigned commit.
    fn signature(&self, oid: Oid, cx: &App) -> Option<(String, bool)> {
        let model = self.model.as_ref()?.read(cx);
        signature::detail_text(model.signature_status(oid)?)
    }

    /// The author, committer, co-authors, SHA, signature and parents under the message.
    fn render_metadata(
        detail: &CommitDetail,
        co_authors: &[(String, String)],
        avatars: &Avatars,
        signature: Option<(String, bool)>,
        link: Option<String>,
        extras: gpui::AnyElement,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let author = &detail.author;
        let committer = &detail.committer;
        let committed_by_other = committer.name != author.name || committer.email != author.email;
        let sha = detail.oid.to_string();
        let images = super::avatar::images(cx);
        let picture = |name: &str, email: &[u8]| {
            let avatar = Avatar::new(name.to_owned()).size(AvatarSize::Xs);
            match avatars.url(email) {
                Some(url) => avatar.image(url).image_cache(&images),
                None => avatar,
            }
        };
        let person = |id: &'static str, signature: &Signature| {
            let name = signature.name.to_str_lossy().into_owned();
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .tooltip(Tooltip::builder(
                    format!("{name} <{}>", signature.email.to_str_lossy()),
                    None,
                ))
                .child(picture(&name, &signature.email))
                .child(div().text_color(colors.text_primary).truncate().child(name))
                .child(
                    div()
                        .id((id, 1usize))
                        .text_color(colors.text_tertiary)
                        .tooltip(Tooltip::builder(
                            time::stamp(signature.time, signature.offset_seconds),
                            None,
                        ))
                        .child(time::detail_time(signature.time)),
                )
        };
        let meta_row = |label: &'static str, value: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .min_h(metrics::DETAIL_META_ROW_HEIGHT)
                .child(
                    div()
                        .flex_none()
                        .w(metrics::DETAIL_LABEL_WIDTH)
                        .text_color(colors.text_tertiary)
                        .child(label),
                )
                .child(div().flex().flex_1().min_w_0().items_center().child(value))
        };
        let parents = detail.parents.iter().enumerate().map(|(index, &parent)| {
            div()
                .id(("parent", index))
                .debug_selector(move || format!("parent-{index}"))
                .px_1()
                .rounded(metrics::RADIUS_SM)
                .font_family(typography.code_family.clone())
                .text_color(colors.accent_text)
                .cursor_pointer()
                .hover_fill(colors.hover_panel)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(DetailEvent::ParentClicked(parent));
                }))
                .child(super::short(parent))
        });
        // 16 px under the message, as the gap and top padding of one header used to give. In a
        // short window these rows give way along with the message's body and scroll.
        div()
            .id("commit-metadata")
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .type_style(typography.sm())
                    .child(meta_row(
                        "Author",
                        person("author", author).into_any_element(),
                    ))
                    .when(committed_by_other, |grid| {
                        grid.child(meta_row(
                            "Committer",
                            person("committer", committer).into_any_element(),
                        ))
                    })
                    .when(!co_authors.is_empty(), |grid| {
                        grid.child(meta_row(
                            "Co-authors",
                            div()
                                .debug_selector(|| "co-authors".into())
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .overflow_hidden()
                                .text_color(colors.text_primary)
                                .children(co_authors.iter().enumerate().map(
                                    |(index, (name, email))| {
                                        let last = index + 1 == co_authors.len();
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .gap_2()
                                            .child(picture(name, email.as_bytes()))
                                            .child(if last {
                                                name.clone()
                                            } else {
                                                format!("{name},")
                                            })
                                    },
                                ))
                                .into_any_element(),
                        ))
                    })
                    .child(meta_row(
                        "Commit",
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .debug_selector(|| "commit-sha".into())
                                    .font_family(typography.code_family.clone())
                                    .text_color(colors.text_primary)
                                    .child(super::short(detail.oid)),
                            )
                            .child(
                                IconButton::new("copy-sha", IconName::Copy)
                                    .size(IconButtonSize::Sm)
                                    .icon_size(metrics::ICON_XS)
                                    .tooltip("Copy SHA", None)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            sha.clone(),
                                        ));
                                    }),
                            )
                            .when_some(link, |line, link| {
                                line.child(
                                    IconButton::new("copy-link", IconName::Link)
                                        .size(IconButtonSize::Sm)
                                        .icon_size(metrics::ICON_XS)
                                        .tooltip("Copy link", None)
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                link.clone(),
                                            ));
                                        }),
                                )
                            })
                            .into_any_element(),
                    ))
                    .when_some(signature, |grid, (text, rechecking)| {
                        grid.child(meta_row(
                            "Signature",
                            div()
                                .debug_selector(|| "commit-signature".into())
                                .flex()
                                .gap_1()
                                .min_w_0()
                                .text_color(colors.text_secondary)
                                .child(div().truncate().child(text))
                                .when(rechecking, |line| {
                                    line.child(
                                        div()
                                            .flex_none()
                                            .text_color(colors.text_tertiary)
                                            .child("· rechecking"),
                                    )
                                })
                                .into_any_element(),
                        ))
                    })
                    .when(!detail.parents.is_empty(), |grid| {
                        grid.child(meta_row(
                            if detail.parents.len() > 1 {
                                "Parents"
                            } else {
                                "Parent"
                            },
                            // The first link's text lines up with the values above; its padding hangs out.
                            div()
                                .flex()
                                .gap_1()
                                .ml_neg_1()
                                .children(parents)
                                .into_any_element(),
                        ))
                    })
                    .child(extras),
            )
    }

    /// The header of several commits shown as one change: how many and their line counts,
    /// and for a crooked selection the note and what else the diff holds.
    fn render_between(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let header = self.between_header(cx).unwrap_or_default();
        let crooked = self
            .between
            .as_ref()
            .is_some_and(|between| between.crooked.is_some());
        let extras = self.extras.clone().filter(|_| crooked);
        div()
            .debug_selector(|| "combined-diff-header".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_5()
            .py_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(header),
            )
            .when(crooked, |header| {
                header.child(
                    div()
                        .debug_selector(|| "combined-diff-note".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(
                            "These commits aren't a straight line of history; the diff shows \
                             everything between the oldest and the newest",
                        ),
                )
            })
            .when_some(extras, |header, extras| {
                let more = extras.more;
                header.child(
                    div()
                        .debug_selector(|| "combined-diff-extras".into())
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .type_style(typography.sm())
                        .when(!extras.listed.is_empty(), |list| {
                            list.child(
                                div()
                                    .text_color(colors.text_tertiary)
                                    .child("Also in the diff:"),
                            )
                        })
                        .children(extras.listed.into_iter().map(|(oid, summary)| {
                            div()
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(typography.code_family.clone())
                                        .text_color(colors.text_secondary)
                                        .child(super::short(oid)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(colors.text_primary)
                                        .child(summary),
                                )
                        }))
                        .when(more > 0, |list| {
                            list.child(
                                div().text_color(colors.text_tertiary).child(format!(
                                    "and {} more",
                                    crate::numbers::count_of(more, cx)
                                )),
                            )
                        }),
                )
            })
    }

    fn render_editor(editor: &Editor, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (title, confirm) = match editor.kind {
            EditKind::Reword => ("Reword commit".to_owned(), "Reword"),
            EditKind::Squash { count } => (format!("Squash {count} commits into one"), "Squash"),
        };
        let area = editor.area.clone();
        div()
            .debug_selector(|| "message-editor".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_5()
            .py_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(title),
            )
            .child(
                div()
                    .max_w(metrics::DETAIL_TEXT_MAX_WIDTH)
                    .child(editor.area.clone()),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("edit-confirm", confirm)
                            .primary()
                            .tooltip(confirm, Some("Ctrl+Enter".into()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let message = area.read(cx).text().to_owned();
                                this.confirm(message, cx);
                            })),
                    )
                    .child(
                        Button::new("edit-cancel", "Cancel")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                    ),
            )
    }

    /// The visible rows of the file list, for `uniform_list`.
    fn render_file_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<gpui::Div> {
        let Part::Loaded(files) = &self.files else {
            return Vec::new();
        };
        let focused = self.focus_handle.contains_focused(window, cx);
        let files = Arc::clone(&files.files);
        range
            .filter_map(|index| {
                let file = files.get(index)?;
                let path = file.path().to_str_lossy();
                let (directory, name) = PathLabel::split(&path);
                let selection = match (self.selected_file == Some(index), focused) {
                    (false, _) => RowSelection::None,
                    (true, true) => RowSelection::Focused,
                    (true, false) => RowSelection::Unfocused,
                };
                let row = div().on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        this.open_file_menu(index, event.position, window, cx);
                        // The event stops here, or the list would take the focus back
                        // from the menu.
                        cx.stop_propagation();
                    }),
                );
                Some(
                    row.child(
                        ListRow::new(("commit-file", index))
                            .label(name.to_owned())
                            .label_middle()
                            .secondary(directory.trim_end_matches('/').to_owned())
                            .secondary_middle()
                            .when(self.selected_file == Some(index), |row| {
                                row.debug_selector(|| "commit-file-selected".into())
                            })
                            .trailing(StatusLetter::new(file_change(file.status)))
                            .selection(selection)
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, window, cx| {
                                    // A right click also ends in a click; it opened the row's menu,
                                    // which must keep the focus it took.
                                    if !event.standard_click() {
                                        return;
                                    }
                                    this.focus_handle.focus(window, cx);
                                    this.select_file(index, cx);
                                },
                            )),
                    ),
                )
            })
            .collect()
    }

    fn render_files(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let (summary, rows): (Option<gpui::AnyElement>, Option<gpui::AnyElement>) =
            match &self.files {
                Part::Loaded(files) => {
                    let count = files.files.len();
                    // The same stat the pull request header shows for a whole pull request; until
                    // the lines are counted, the number of files alone.
                    let summary = match files.lines {
                        Some((added, removed)) => div()
                            .debug_selector(move || {
                                format!("files-summary {count} +{added} −{removed}")
                            })
                            .child(
                                DiffStat::new(added, removed)
                                    .files(Some(count as u64))
                                    .bar()
                                    .size(DiffStatSize::Medium),
                            )
                            .into_any_element(),
                        None => div()
                            .debug_selector(move || format!("files-summary {count}"))
                            .type_style(theme.typography.md())
                            .child(files_text(count as u64, cx))
                            .into_any_element(),
                    };
                    let summary = div()
                        .debug_selector(|| "files-summary".into())
                        .text_color(colors.text_primary)
                        .child(summary)
                        .into_any_element();
                    let list = uniform_list(
                        "commit-file-rows",
                        count,
                        cx.processor(|this, range: Range<usize>, window, cx| {
                            this.render_file_rows(range, window, cx)
                        }),
                    )
                    .track_scroll(&self.files_scroll)
                    .size_full()
                    .p_2();
                    (Some(summary), Some(list.into_any_element()))
                }
                Part::Failed(error) => (
                    None,
                    Some(
                        div()
                            .p_2()
                            .text_color(colors.danger)
                            .child(error.clone())
                            .into_any_element(),
                    ),
                ),
                Part::Loading => (None, Some(Spinner::new("commit-files").into_any_element())),
            };
        let empty = matches!(&self.files, Part::Loaded(files) if files.files.is_empty());
        div()
            .debug_selector(|| "commit-files-area".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(metrics::DETAIL_FILES_MIN_HEIGHT)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(metrics::DETAIL_SUBHEADER_HEIGHT)
                    .px_4()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .children(summary),
            )
            .child(if empty {
                // The note holds the focus the file list would, so Esc still goes back.
                div()
                    .key_context("HistoryFiles")
                    .flex()
                    .flex_1()
                    .size_full()
                    .child(
                        Placeholder::new(
                            "commit-files-empty",
                            EmptyState::new("No file changes").description(
                                if self.between.is_some() {
                                    "Nothing differs in the files between the two ends."
                                } else {
                                    "This commit changes nothing in the files, only the history."
                                },
                            ),
                        )
                        .track_focus(&self.focus_handle),
                    )
                    .into_any_element()
            } else {
                let base = self.files_scroll.0.borrow().base_handle.clone();
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        // A narrow detail gives the diff most of its width: the list takes a
                        // share of it, up to its usual width.
                        div()
                            .key_context("Menu")
                            .relative()
                            .flex_none()
                            .w(relative(FILE_LIST_SHARE))
                            .min_w(metrics::HISTORY_FILE_LIST_WIDTH * FILE_LIST_FLOOR)
                            .max_w(metrics::HISTORY_FILE_LIST_WIDTH)
                            .h_full()
                            .border_r(metrics::HAIRLINE)
                            .border_color(colors.border_subtle)
                            .child(
                                div()
                                    .id("commit-files")
                                    .key_context("HistoryFiles")
                                    .track_focus(&self.focus_handle)
                                    .on_action(cx.listener(
                                        |this, _: &menu_actions::SelectNext, _, cx| {
                                            this.move_file(1, cx);
                                        },
                                    ))
                                    .on_action(cx.listener(
                                        |this, _: &menu_actions::SelectPrevious, _, cx| {
                                            this.move_file(-1, cx);
                                        },
                                    ))
                                    .on_action(cx.listener(
                                        |this, _: &crate::panes::ContextMenu, window, cx| {
                                            this.open_file_menu_from_keyboard(window, cx);
                                        },
                                    ))
                                    .size_full()
                                    .children(rows),
                            )
                            .children(self.file_menu.as_ref().map(|(position, menu)| {
                                lycoris_ui::popover_at(*position, menu.clone())
                            }))
                            .child(ScrollbarOverlay::new("commit-files-scrollbar", base)),
                    )
                    .child(div().flex_1().min_w_0().child(self.diff_pane.clone()))
                    .into_any_element()
            })
    }
}

/// How the file list marks a change.
pub(super) fn file_change(status: FileStatus) -> FileChange {
    match status {
        FileStatus::Added => FileChange::Added,
        FileStatus::Deleted => FileChange::Deleted,
        FileStatus::Modified => FileChange::Modified,
        FileStatus::Renamed => FileChange::Renamed,
        FileStatus::Copied => FileChange::Copied,
    }
}

/// The lines a commit added and removed, summed over its files' counts (a binary file
/// counts none, as git's own summary).
fn total_lines(counts: &[FileLineCounts]) -> (u64, u64) {
    counts
        .iter()
        .fold((0, 0), |(added, removed), file| match file.counts {
            LineCounts::Text {
                added: more,
                removed: fewer,
            } => (added + more, removed + fewer),
            LineCounts::Binary => (added, removed),
        })
}

/// `body` without its `Co-authored-by` trailers, which the detail lists as co-authors (as
/// GitHub folds them into the commit's people), and without the blank lines they leave at its
/// end. Other trailers (`Signed-off-by`) stay: nothing else shows them.
fn body_without_trailers(body: &str) -> String {
    let kept: Vec<&str> = body
        .lines()
        .filter(|line| co_author(line).is_none())
        .collect();
    kept.join("\n").trim_end().to_owned()
}

/// The names and emails in a message's `Co-authored-by` trailers, in order.
pub(crate) fn co_authors(message: &[u8]) -> Vec<(String, String)> {
    message
        .lines()
        .filter_map(|line| co_author(&line.to_str_lossy()))
        .collect()
}

/// The name and email in `line` when it is a `Co-authored-by` trailer (any case), else
/// `None`; the email is empty when the trailer has none.
fn co_author(line: &str) -> Option<(String, String)> {
    const TRAILER: &str = "co-authored-by:";
    let line = line.trim();
    let head = line.get(..TRAILER.len())?;
    if !head.eq_ignore_ascii_case(TRAILER) {
        return None;
    }
    let value = line.get(TRAILER.len()..)?.trim();
    let (name, rest) = value.split_once('<').unwrap_or((value, ""));
    let name = name.trim();
    let email = rest.split('>').next().unwrap_or_default().trim();
    (!name.is_empty()).then(|| (name.to_owned(), email.to_owned()))
}

impl Focusable for DetailPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DetailPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let snapshot = self
            .model
            .as_ref()
            .and_then(|model| model.read(cx).snapshot())
            .cloned();
        self.avatars.update(
            snapshot.as_ref().map(|snapshot| &snapshot.remotes),
            snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.current_upstream()),
            metrics::AVATAR_XS,
            window.scale_factor(),
        );
        let body = if self.oid.is_none() && self.between.is_none() {
            div().flex_1().into_any_element()
        } else {
            let header: Vec<gpui::AnyElement> = match (&self.editor, &self.detail) {
                (Some(editor), _) => vec![Self::render_editor(editor, cx).into_any_element()],
                (None, _) if self.between.is_some() => {
                    vec![self.render_between(cx).into_any_element()]
                }
                (None, Part::Loaded(detail)) => {
                    let detail = Arc::clone(detail);
                    // As GitHub shows a commit: plain text with its lines kept and its
                    // references, hashes and URLs linked, against the repository's GitHub
                    // remote when it has one.
                    let link = crate::screens::active_github_repository(cx)
                        .map(|repo| LinkContext::from(&repo));
                    let body = self.shown_body(&detail, link);
                    let co_authors = Arc::clone(&self.co_authors);
                    let commit_link = snapshot
                        .as_ref()
                        .and_then(|snapshot| lycoris_state::github_remote(&snapshot.remotes))
                        .map(|repo| page::commit_link(&repo, detail.oid));
                    let extras = self.render_page_extras(&detail, cx);
                    vec![
                        self.render_message(&detail, body, cx).into_any_element(),
                        Self::render_metadata(
                            &detail,
                            &co_authors,
                            &self.avatars,
                            self.signature(detail.oid, cx),
                            commit_link,
                            extras,
                            cx,
                        )
                        .into_any_element(),
                    ]
                }
                (None, Part::Failed(error)) => vec![
                    div()
                        .p_5()
                        .text_color(colors.danger)
                        .child(error.clone())
                        .into_any_element(),
                ],
                (None, Part::Loading) => Vec::new(),
            };
            div()
                .flex()
                .flex_col()
                .size_full()
                .children(header)
                .child(self.render_files(cx))
                .into_any_element()
        };
        div()
            .id("commit-detail")
            .debug_selector(|| "commit-detail".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(colors.bg_panel)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn co_authors_come_from_trailers_in_any_case() {
        let message = b"Add parser\n\nBody text.\n\nCo-authored-by: Ada Lovelace <ada@example.invalid>\nco-authored-by: Bob <bob@example.invalid>\nSigned-off-by: Carol <c@example.invalid>\n";
        assert_eq!(
            co_authors(message),
            vec![
                ("Ada Lovelace".to_owned(), "ada@example.invalid".to_owned()),
                ("Bob".to_owned(), "bob@example.invalid".to_owned())
            ]
        );
        assert_eq!(co_authors(b"No trailers here"), Vec::new());
    }

    #[test]
    fn the_body_leaves_out_the_co_authors_the_metadata_lists() {
        assert_eq!(
            body_without_trailers(
                "Body text.\n\nCo-authored-by: Ada <ada@example.invalid>\nSigned-off-by: Carol <c@example.invalid>\n"
            ),
            "Body text.\n\nSigned-off-by: Carol <c@example.invalid>"
        );
        assert_eq!(
            body_without_trailers("\nco-authored-by: Ada <ada@example.invalid>\n"),
            "",
            "a body of trailers alone is no body"
        );
    }
}
