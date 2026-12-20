//! The notice centre: every user-facing outcome (an error, a warning, an undo offer, a
//! background completion) becomes a [`Notice`] here, and the app renders it as a toast, a
//! banner or an inline message.
//!
//! Callers describe a notice with [`NewNotice`] and [`NoticeCenter::post`] it. The centre
//! gives it an id, logs it, and keeps it until it is dismissed or, for toasts, until it
//! expires.
//!
//! # Rules
//!
//! - **One notice per problem.** Posting a notice that matches one still showing (same
//!   severity, title, placement, scope, actions and undo entry; a Retry button may name another
//!   task) does not add a second: the existing one counts the repeat ([`Notice::repeats`]),
//!   takes the newer detail (raw output often differs in paths or timestamps) and actions (Retry
//!   re-runs the latest failure), and a toast's timer restarts. A failing background
//!   poll therefore never stacks banners.
//! - **Every occurrence is logged** at `info`, `warn` or `error` by severity, with the full
//!   source chain when the notice came from an error ([`NewNotice::caused_by`]).
//! - **Buttons:** a notice offers at most one primary button (the next step it asks for,
//!   "Continue merge") and at most [`MAX_SECONDARY_ACTIONS`] secondary ones, in the order
//!   shown, primary first. A toast draws only its first button.
//! - **Toasts show one at a time**, oldest first: [`NoticeCenter::current_toast`]
//!   is the one to draw. Its timer starts when it becomes current and runs 5 s, or 8 s when it
//!   offers an action (undo, open, retry); hovering pauses it
//!   ([`NoticeCenter::set_toast_hovered`]). Banners and inline notices stay until dismissed.
//!
//! # Threading
//!
//! A GPUI entity, updated on the UI thread. Expiry uses the executor's timer, so tests drive
//! it with `advance_clock`.

use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use gpui::{Context, EventEmitter, SharedString, Task};
use lycoris_store::{AccountKey, OplogId, RepoId};

use crate::TaskId;

/// How long a toast without an action stays.
pub const TOAST_DURATION: Duration = Duration::from_secs(5);
/// How long a toast with an action (Undo, Open, Retry, ...) stays.
pub const ACTION_TOAST_DURATION: Duration = Duration::from_secs(8);
/// The most secondary buttons a notice carries, besides its primary one ("Continue
/// rebase", then "Skip commit" and "Abort rebase").
pub const MAX_SECONDARY_ACTIONS: usize = 2;

/// Identifies a posted notice. Ids are never reused within a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NoticeId(u64);

/// How serious a notice is; sets its icon, colour and log level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    /// Neutral information or a completion ("Cloned lycoris").
    Info,
    /// Something finished well and the user may want to act on it ("Created #12").
    Success,
    /// Something needs attention but nothing failed ("Offline", "No keyring found").
    Warning,
    /// Something failed.
    Error,
}

/// Where a notice appears.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Placement {
    /// A transient toast at the bottom of the sheet: undo offers and background completions.
    Toast,
    /// A persistent banner at the top of the affected panel: signed out, offline, push
    /// rejected, an operation in progress.
    Banner,
    /// A message next to the control that caused it, such as a field error.
    Inline(InlineTarget),
}

/// The control an inline notice belongs to, named by the view that owns it
/// (`"publish.name"`, `"sign_in.token"`). The view shows the notices aimed at its targets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InlineTarget(pub SharedString);

/// A button on a notice. The app performs it; the notice centre only carries it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NoticeAction {
    /// Undo the recorded operation.
    Undo(OplogId),
    /// Copy [`Notice::detail`] (the raw git or HTTP output) to the clipboard.
    CopyDetails,
    /// Open the log folder.
    OpenLogs,
    /// Run the failed task again (`TaskCenter::retry`).
    Retry(TaskId),
    /// Sign in to this account again.
    SignIn(AccountKey),
    /// Open this URL in the browser (`http` and `https` only, checked by the app).
    Open(SharedString),
    /// A feature-specific action, named by the feature that handles it.
    Custom(SharedString),
}

/// A notice as it is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    /// Its id, assigned by [`NoticeCenter::post`].
    pub id: NoticeId,
    /// How serious it is.
    pub severity: Severity,
    /// The plain-words sentence the user reads first ("Couldn't push to origin").
    pub title: SharedString,
    /// The raw output behind "Details" and "Copy details", when there is any.
    pub detail: Option<SharedString>,
    /// Buttons, in the order shown: the primary one first when [`Notice::primary`] is set,
    /// then up to [`MAX_SECONDARY_ACTIONS`] secondary ones.
    pub actions: Vec<NoticeAction>,
    /// Whether the first of [`Notice::actions`] is the primary button.
    pub primary: bool,
    /// Toast, banner or inline.
    pub placement: Placement,
    /// The operation an Undo button reverts, if the notice offers one.
    pub undo: Option<OplogId>,
    /// The repository the notice is about; `None` for app-wide notices.
    pub scope: Option<RepoId>,
    /// How many times this problem was posted while the notice was showing (1 the first
    /// time).
    pub repeats: u32,
}

impl Notice {
    /// Whether `new` reports the same problem, so posting it only counts a repeat. The
    /// detail is left out: the same failure's raw output varies (temporary paths, times).
    fn is_same_as(&self, new: &NewNotice) -> bool {
        // A failed job retried and failing again offers Retry for its new task: still the same
        // problem.
        let same_action = |a: &NoticeAction, b: &NoticeAction| match (a, b) {
            (NoticeAction::Retry(_), NoticeAction::Retry(_)) => true,
            _ => a == b,
        };
        self.severity == new.severity
            && self.title == new.title
            && self.primary == new.primary
            && self.actions.len() == new.actions.len()
            && self
                .actions
                .iter()
                .zip(&new.actions)
                .all(|(a, b)| same_action(a, b))
            && self.placement == new.placement
            && self.undo == new.undo
            && self.scope == new.scope
    }

    /// Whether the notice offers a button, which keeps a toast up longer.
    fn has_action(&self) -> bool {
        !self.actions.is_empty() || self.undo.is_some()
    }

    /// The primary button, drawn filled: the next step the notice asks for.
    pub fn primary_action(&self) -> Option<&NoticeAction> {
        self.actions.first().filter(|_| self.primary)
    }

    /// The secondary buttons, in the order shown.
    pub fn secondary_actions(&self) -> &[NoticeAction] {
        self.actions
            .get(usize::from(self.primary)..)
            .unwrap_or_default()
    }
}

/// A notice to post. Build it with a severity constructor and the builder methods:
///
/// ```
/// # use lycoris_state::{NewNotice, NoticeAction, Placement};
/// let notice = NewNotice::warning("Merging main into topic: all conflicts resolved")
///     .primary(NoticeAction::Custom("Continue merge".into()))
///     .action(NoticeAction::Custom("Abort merge".into()))
///     .placement(Placement::Banner);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct NewNotice {
    severity: Severity,
    title: SharedString,
    detail: Option<SharedString>,
    actions: Vec<NoticeAction>,
    primary: bool,
    placement: Placement,
    undo: Option<OplogId>,
    scope: Option<RepoId>,
    /// The error's source chain, one cause per line, for the log.
    chain: Option<String>,
}

impl NewNotice {
    /// A notice of `severity` titled `title`, shown as a toast unless placed otherwise.
    pub fn new(severity: Severity, title: impl Into<SharedString>) -> NewNotice {
        NewNotice {
            severity,
            title: title.into(),
            detail: None,
            actions: Vec::new(),
            primary: false,
            placement: Placement::Toast,
            undo: None,
            scope: None,
            chain: None,
        }
    }

    /// An [`Severity::Info`] notice.
    pub fn info(title: impl Into<SharedString>) -> NewNotice {
        NewNotice::new(Severity::Info, title)
    }

    /// A [`Severity::Success`] notice.
    pub fn success(title: impl Into<SharedString>) -> NewNotice {
        NewNotice::new(Severity::Success, title)
    }

    /// A [`Severity::Warning`] notice.
    pub fn warning(title: impl Into<SharedString>) -> NewNotice {
        NewNotice::new(Severity::Warning, title)
    }

    /// An [`Severity::Error`] notice.
    pub fn error(title: impl Into<SharedString>) -> NewNotice {
        NewNotice::new(Severity::Error, title)
    }

    /// Sets the raw output shown behind "Details".
    #[must_use]
    pub fn detail(mut self, detail: impl Into<SharedString>) -> NewNotice {
        self.detail = Some(detail.into());
        self
    }

    /// Records the error behind the notice: its source chain is logged with every
    /// occurrence, and becomes the detail when none was set.
    #[must_use]
    pub fn caused_by(mut self, error: &(dyn Error + 'static)) -> NewNotice {
        let chain = source_chain(error);
        if self.detail.is_none() {
            self.detail = Some(chain.clone().into());
        }
        self.chain = Some(chain);
        self
    }

    /// Adds a secondary button after those added before. A notice carries at most
    /// [`MAX_SECONDARY_ACTIONS`]; more are a bug and are left out.
    #[must_use]
    pub fn action(mut self, action: NoticeAction) -> NewNotice {
        let secondary = self.actions.len() - usize::from(self.primary);
        if secondary < MAX_SECONDARY_ACTIONS {
            self.actions.push(action);
        } else {
            debug_assert!(
                false,
                "a notice has at most {MAX_SECONDARY_ACTIONS} secondary buttons"
            );
            tracing::warn!(?action, title = %self.title, "too many notice buttons; left out");
        }
        self
    }

    /// Sets the primary button, drawn first and filled: the next step the notice asks for
    /// ("Continue merge"). Replaces an earlier primary button.
    #[must_use]
    pub fn primary(mut self, action: NoticeAction) -> NewNotice {
        match self.actions.first_mut() {
            Some(primary) if self.primary => *primary = action,
            _ => {
                self.actions.insert(0, action);
                self.primary = true;
            }
        }
        self
    }

    /// Chooses where the notice appears (a toast by default).
    #[must_use]
    pub fn placement(mut self, placement: Placement) -> NewNotice {
        self.placement = placement;
        self
    }

    /// Offers Undo for this oplog entry (adds the [`NoticeAction::Undo`] button too, as the
    /// first secondary button).
    #[must_use]
    pub fn undo(mut self, entry: OplogId) -> NewNotice {
        self.undo = Some(entry);
        if !self.actions.contains(&NoticeAction::Undo(entry)) {
            self.actions
                .insert(usize::from(self.primary), NoticeAction::Undo(entry));
        }
        self
    }

    /// Ties the notice to a repository, so it shows only while that repository is active.
    #[must_use]
    pub fn scope(mut self, repo: RepoId) -> NewNotice {
        self.scope = Some(repo);
        self
    }
}

/// `error` and each of its sources, one per line, outermost first.
pub(crate) fn source_chain(error: &(dyn Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        // Writing to a String cannot fail.
        let _ = write!(chain, "\ncaused by: {cause}");
        source = cause.source();
    }
    chain
}

/// What changed in the notice centre, for views that animate notices in and out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeEvent {
    /// A new notice was posted.
    Posted(NoticeId),
    /// A matching notice was posted again; the existing one counts the repeat.
    Repeated(NoticeId),
    /// A notice was dismissed or expired.
    Dismissed(NoticeId),
}

/// The active notices of the app. One entity per app; views and models hold its handle.
pub struct NoticeCenter {
    next_id: u64,
    /// Active notices, oldest first.
    notices: Vec<Notice>,
    /// The expiry timer of the current toast, with its id. Dropping the task cancels it.
    toast_timer: Option<(NoticeId, Task<()>)>,
    /// The toast the pointer is over; its timer is paused.
    hovered_toast: Option<NoticeId>,
}

impl EventEmitter<NoticeEvent> for NoticeCenter {}

impl std::fmt::Debug for NoticeCenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoticeCenter")
            .field("notices", &self.notices)
            .field("hovered_toast", &self.hovered_toast)
            .finish_non_exhaustive()
    }
}

impl Default for NoticeCenter {
    fn default() -> Self {
        NoticeCenter::new()
    }
}

impl NoticeCenter {
    /// An empty notice centre. Create it once with `cx.new(|_| NoticeCenter::new())`.
    pub fn new() -> NoticeCenter {
        NoticeCenter {
            next_id: 1,
            notices: Vec::new(),
            toast_timer: None,
            hovered_toast: None,
        }
    }

    /// Shows `notice`, or counts a repeat of a matching one still showing, and logs it.
    /// Returns the id of the notice that shows it.
    pub fn post(&mut self, notice: NewNotice, cx: &mut Context<'_, Self>) -> NoticeId {
        log_notice(&notice);
        if let Some(existing) = self
            .notices
            .iter_mut()
            .find(|existing| existing.is_same_as(&notice))
        {
            existing.repeats = existing.repeats.saturating_add(1);
            existing.detail = notice.detail;
            // Retry re-runs the latest failure.
            existing.actions = notice.actions;
            let id = existing.id;
            if self
                .toast_timer
                .as_ref()
                .is_some_and(|(current, _)| *current == id)
            {
                // A repeated toast gets its full time again.
                self.toast_timer = None;
            }
            self.schedule_toast(cx);
            cx.emit(NoticeEvent::Repeated(id));
            cx.notify();
            return id;
        }

        let id = NoticeId(self.next_id);
        self.next_id += 1;
        self.notices.push(Notice {
            id,
            severity: notice.severity,
            title: notice.title,
            detail: notice.detail,
            actions: notice.actions,
            primary: notice.primary,
            placement: notice.placement,
            undo: notice.undo,
            scope: notice.scope,
            repeats: 1,
        });
        self.schedule_toast(cx);
        cx.emit(NoticeEvent::Posted(id));
        cx.notify();
        id
    }

    /// Removes a notice. Returns whether it was showing.
    pub fn dismiss(&mut self, id: NoticeId, cx: &mut Context<'_, Self>) -> bool {
        self.dismiss_where(|notice| notice.id == id, cx) > 0
    }

    /// Removes every notice `predicate` selects (all "Signed out" banners of an account once
    /// it signs in again, say). Returns how many were removed.
    pub fn dismiss_where(
        &mut self,
        predicate: impl Fn(&Notice) -> bool,
        cx: &mut Context<'_, Self>,
    ) -> usize {
        let mut removed = Vec::new();
        self.notices.retain(|notice| {
            let remove = predicate(notice);
            if remove {
                removed.push(notice.id);
            }
            !remove
        });
        for id in &removed {
            if self.hovered_toast == Some(*id) {
                self.hovered_toast = None;
            }
            if self
                .toast_timer
                .as_ref()
                .is_some_and(|(current, _)| current == id)
            {
                self.toast_timer = None;
            }
            cx.emit(NoticeEvent::Dismissed(*id));
        }
        if !removed.is_empty() {
            self.schedule_toast(cx);
            cx.notify();
        }
        removed.len()
    }

    /// Every active notice, oldest first.
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// The notice with this id, if it is still showing.
    pub fn get(&self, id: NoticeId) -> Option<&Notice> {
        self.notices.iter().find(|notice| notice.id == id)
    }

    /// The toast to draw now: the oldest active one. Others wait their turn.
    pub fn current_toast(&self) -> Option<&Notice> {
        self.notices
            .iter()
            .find(|notice| notice.placement == Placement::Toast)
    }

    /// Banners to draw for `scope` (the active repository): app-wide banners and the
    /// repository's own, oldest first.
    pub fn banners(&self, scope: Option<RepoId>) -> impl Iterator<Item = &Notice> {
        self.notices.iter().filter(move |notice| {
            notice.placement == Placement::Banner
                && (notice.scope.is_none() || notice.scope == scope)
        })
    }

    /// Inline notices aimed at `target`, oldest first.
    pub fn inline<'a>(&'a self, target: &'a InlineTarget) -> impl Iterator<Item = &'a Notice> {
        self.notices
            .iter()
            .filter(move |notice| matches!(&notice.placement, Placement::Inline(t) if t == target))
    }

    /// Pauses the current toast's timer while the pointer is over it; leaving restarts it
    /// with its full duration.
    pub fn set_toast_hovered(&mut self, id: NoticeId, hovered: bool, cx: &mut Context<'_, Self>) {
        if hovered {
            self.hovered_toast = Some(id);
            if self
                .toast_timer
                .as_ref()
                .is_some_and(|(current, _)| *current == id)
            {
                self.toast_timer = None;
            }
        } else if self.hovered_toast == Some(id) {
            self.hovered_toast = None;
            self.schedule_toast(cx);
        }
    }

    /// Starts the expiry timer of the current toast unless it already runs or is paused.
    fn schedule_toast(&mut self, cx: &mut Context<'_, Self>) {
        let Some(toast) = self.current_toast() else {
            self.toast_timer = None;
            return;
        };
        let id = toast.id;
        if self.hovered_toast == Some(id)
            || self
                .toast_timer
                .as_ref()
                .is_some_and(|(current, _)| *current == id)
        {
            return;
        }
        let duration = if toast.has_action() {
            ACTION_TOAST_DURATION
        } else {
            TOAST_DURATION
        };
        let timer = cx.background_executor().timer(duration);
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            // The centre may be gone by now; then there is nothing left to expire.
            let _ = this.update(cx, |center, cx| {
                center.toast_timer = None;
                center.dismiss(id, cx);
            });
        });
        self.toast_timer = Some((id, task));
    }
}

/// Logs one occurrence of a notice at the level its severity calls for.
fn log_notice(notice: &NewNotice) {
    let title = notice.title.as_ref();
    let scope = notice.scope.map(RepoId::get);
    let detail = notice.chain.as_deref().or(notice.detail.as_deref());
    match notice.severity {
        Severity::Error => tracing::error!(scope, detail, "{title}"),
        Severity::Warning => tracing::warn!(scope, detail, "{title}"),
        Severity::Info | Severity::Success => tracing::info!(scope, "{title}"),
    }
}
