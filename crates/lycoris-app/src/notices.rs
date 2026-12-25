//! Drawing notices and performing their actions.
//!
//! The notice centre (`lycoris-state`) decides what shows; this module draws it:
//!
//! - **Toasts** are drawn by the shell, one at a time, from `NoticeCenter::current_toast`
//!   (`toast`).
//! - **Banners** are drawn by the shell across the top of the sheet, on every screen: the
//!   [`Banners`] element lists the app-wide banners and the active repository's.
//! - **Inline messages** are drawn by the view that owns the control: [`inline`] returns
//!   the notices aimed at a target.
//!
//! A view that draws notices reads the notice centre while rendering, so GPUI redraws it
//! whenever a notice is posted or dismissed; no subscription is needed.
//!
//! Features post through [`post`].
//!
//! # Actions
//!
//! Every button runs [`perform`]. The app handles `CopyDetails`, `OpenLogs`, `Retry` and
//! `Open` itself. `Undo`, `SignIn` and `Custom` actions belong to features, which
//! [`register`] a handler for them in their `init`; an action with no handler only logs.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    App, ClickEvent, ClipboardItem, ElementId, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
};
use lycoris_state::{InlineTarget, NewNotice, Notice, NoticeAction, NoticeId, Severity};
use lycoris_store::RepoId;
use lycoris_ui::{Banner, Toast, Tone};

use crate::AppState;

/// The feature-specific actions a feature can handle.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HandlerKind {
    /// [`NoticeAction::Undo`]: the undo feature.
    Undo,
    /// [`NoticeAction::SignIn`]: the accounts feature.
    SignIn,
    /// [`NoticeAction::Custom`] with this name: the feature that posts it.
    Custom(SharedString),
}

impl HandlerKind {
    fn of(action: &NoticeAction) -> Option<HandlerKind> {
        match action {
            NoticeAction::Undo(_) => Some(HandlerKind::Undo),
            NoticeAction::SignIn(_) => Some(HandlerKind::SignIn),
            NoticeAction::Custom(name) => Some(HandlerKind::Custom(name.clone())),
            NoticeAction::CopyDetails
            | NoticeAction::OpenLogs
            | NoticeAction::Retry(_)
            | NoticeAction::Open(_) => None,
        }
    }
}

/// Runs a feature's notice action. Receives the notice and the action that was clicked.
pub type Handler = Rc<dyn Fn(&Notice, &NoticeAction, &mut Window, &mut App)>;

/// The registered handlers, by kind.
#[derive(Default)]
struct Handlers(HashMap<HandlerKind, Handler>);

impl Global for Handlers {}

/// Makes `handler` run the actions of `kind`, replacing an earlier handler for it.
pub fn register(
    kind: HandlerKind,
    handler: impl Fn(&Notice, &NoticeAction, &mut Window, &mut App) + 'static,
    cx: &mut App,
) {
    cx.default_global::<Handlers>()
        .0
        .insert(kind, Rc::new(handler));
}

/// Posts `notice` to the notice centre and returns its id. Shown by the shell (toasts and
/// banners) or by the view that owns its inline target.
pub fn post(notice: NewNotice, cx: &mut App) -> NoticeId {
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.post(notice, cx))
}

/// Runs `action`, a button of `notice`. Undo, Retry and Open also dismiss the notice: the
/// button did what the notice offered.
pub fn perform(notice: &Notice, action: &NoticeAction, window: &mut Window, cx: &mut App) {
    match action {
        NoticeAction::CopyDetails => {
            let text = notice.detail.as_ref().unwrap_or(&notice.title);
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            return;
        }
        NoticeAction::OpenLogs => {
            if let Some(paths) = AppState::global(cx).paths.as_ref() {
                cx.open_with_system(&paths.log_dir());
            } else {
                tracing::warn!("there is no log folder: no home directory");
            }
            return;
        }
        NoticeAction::Retry(task) => {
            let tasks = AppState::global(cx).tasks.clone();
            if !tasks.update(cx, |tasks, cx| tasks.retry(*task, cx)) {
                tracing::warn!(?task, "the task can no longer be retried");
            }
        }
        NoticeAction::Open(url) => {
            if crate::github_status::is_web(url) {
                crate::github_status::open_web(url, cx);
            } else {
                tracing::warn!(%url, "refusing to open a link that is not http or https");
                return;
            }
        }
        NoticeAction::Undo(_) | NoticeAction::SignIn(_) | NoticeAction::Custom(_) => {
            let handler = HandlerKind::of(action).and_then(|kind| {
                cx.try_global::<Handlers>()
                    .and_then(|handlers| handlers.0.get(&kind).cloned())
            });
            if let Some(handler) = handler {
                handler(notice, action, window, cx);
            } else {
                tracing::warn!(?action, "no handler is registered for this action");
            }
            if !matches!(action, NoticeAction::Undo(_)) {
                return;
            }
        }
    }
    dismiss(notice.id, cx);
}

/// Removes a notice from the notice centre.
fn dismiss(id: NoticeId, cx: &mut App) {
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(id, cx));
}

/// The button text for `action`.
pub fn action_label(action: &NoticeAction) -> SharedString {
    match action {
        NoticeAction::Undo(_) => "Undo".into(),
        NoticeAction::CopyDetails => "Copy details".into(),
        NoticeAction::OpenLogs => "Open logs".into(),
        NoticeAction::Retry(_) => "Retry".into(),
        NoticeAction::SignIn(_) => "Sign in".into(),
        NoticeAction::Open(_) => "Open in browser".into(),
        NoticeAction::Custom(name) => name.clone(),
    }
}

/// The tone a notice of `severity` is drawn in.
pub fn tone(severity: Severity) -> Tone {
    match severity {
        Severity::Info => Tone::Info,
        Severity::Success => Tone::Success,
        Severity::Warning => Tone::Warning,
        Severity::Error => Tone::Danger,
    }
}

/// What git prints when it has no name or no email to record a commit, a stash, a merge or
/// a tag with: its advice to run `git config` in a terminal, or its refusal of a name set
/// to nothing. The same texts the commit itself is recognised by in `lycoris-git`.
const NO_IDENTITY: [&str; 2] = ["Please tell me who you are", "empty ident name"];

/// What a failed write whose cause is a missing name or email adds to its title.
const SET_IDENTITY: &str = "set your name and email in Settings, under Git";

/// What the task centre says about such a write, in place of git's advice to run commands
/// in a terminal: where to set both, as the commit box says it.
pub(crate) const IDENTITY_NEEDED: &str = "git needs your name and email for this, and one of them is not set. Set both in \
     Settings, under Git, then try again.";

/// Whether `raw` (a failed write's message or output) is git stopping because it has no
/// name or no email to work with. Every write that records one fails this way, not only the
/// commit: a stash, a merge, an annotated tag, a rebase.
pub(crate) fn needs_identity(raw: &str) -> bool {
    NO_IDENTITY.iter().any(|needle| raw.contains(needle))
}

/// The sentence a notice is drawn with: its title, and for a failure that [`needs_identity`]
/// what to do about it ("Stash failed: set your name and email in Settings, under Git").
/// The notice keeps git's own words as its detail.
pub(crate) fn shown_title(title: &SharedString, detail: Option<&str>) -> SharedString {
    if detail.is_some_and(needs_identity) {
        format!("{title}: {SET_IDENTITY}").into()
    } else {
        title.clone()
    }
}

/// `notice` as a toast, with its first action as the toast's one button.
pub(crate) fn toast(notice: &Notice) -> Toast {
    let title = shown_title(&notice.title, notice.detail.as_deref());
    let toast = Toast::new(element_id("toast", notice.id), title).tone(tone(notice.severity));
    match notice.actions.first() {
        Some(action) => {
            let (notice, action) = (notice.clone(), action.clone());
            toast.action(action_label(&action), move |_, window, cx| {
                perform(&notice, &action, window, cx);
            })
        }
        None => toast,
    }
}

/// A stable element id for a notice drawn as `kind`.
pub(crate) fn element_id(kind: &str, id: NoticeId) -> ElementId {
    ElementId::Name(format!("{kind}-{id:?}").into())
}

/// The banners for the sheet: the app-wide ones and those of `scope`, oldest first, each
/// with its buttons and a dismiss button. Renders nothing when there are none.
/// The shell draws it across the top of the sheet, so a banner shows on every screen.
#[derive(IntoElement, Debug)]
pub struct Banners {
    scope: Option<RepoId>,
}

impl Banners {
    /// The banners for the repository `scope` (the active repository), or only the
    /// app-wide ones with `None`.
    pub fn new(scope: Option<RepoId>) -> Banners {
        Banners { scope }
    }
}

impl RenderOnce for Banners {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let banners: Vec<Notice> = AppState::global(cx)
            .notices
            .read(cx)
            .banners(self.scope)
            .cloned()
            .collect();
        div()
            .debug_selector(|| "banners".into())
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .children(banners.into_iter().map(banner))
    }
}

/// `notice` drawn as a banner: its primary button, then its secondary ones.
fn banner(notice: Notice) -> Banner {
    let id = notice.id;
    let notice = Rc::new(notice);
    let press = |action: &NoticeAction| {
        let (notice, action) = (notice.clone(), action.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            perform(&notice, &action, window, cx);
        }
    };
    let mut banner = Banner::new(
        element_id("banner", id),
        tone(notice.severity),
        shown_title(&notice.title, notice.detail.as_deref()),
    )
    .on_dismiss(move |_, _, cx| dismiss(id, cx));
    if let Some(action) = notice.primary_action() {
        banner = banner.primary_action(action_label(action), press(action));
    }
    for action in notice.secondary_actions() {
        banner = banner.action(action_label(action), press(action));
    }
    banner
}

/// The inline notices aimed at `target`, oldest first, for the view that owns that control
/// to draw beside it (a field error under its field).
pub fn inline(target: &InlineTarget, cx: &App) -> Vec<Notice> {
    AppState::global(cx)
        .notices
        .read(cx)
        .inline(target)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{IDENTITY_NEEDED, needs_identity, shown_title};
    use crate::github_status::is_web;

    /// The end of git's answer to a write without a name or an email, as the write queue
    /// reports it.
    const WHO_ARE_YOU: &str = "git stash push failed (128): Author identity unknown\n\n\
        *** Please tell me who you are.\n\nRun\n\n  git config --global user.name \"Your Name\"\n\n\
        fatal: unable to auto-detect email address";

    /// A stash, merge, tag or rebase without a git identity says where to set it instead
    /// of only "failed"; other failures keep their title.
    #[test]
    fn a_write_without_an_identity_says_where_to_set_it() {
        let title = gpui::SharedString::from("Stash failed");
        assert_eq!(
            shown_title(&title, Some(WHO_ARE_YOU)).as_ref(),
            "Stash failed: set your name and email in Settings, under Git"
        );
        assert!(needs_identity(
            "fatal: empty ident name (for <ada@example.com>) not allowed"
        ));
        assert_eq!(
            shown_title(&title, Some("fatal: not a git repository")),
            title
        );
        assert_eq!(shown_title(&title, None), title);
        assert!(IDENTITY_NEEDED.contains("Settings, under Git"));
    }

    /// A notice opens only `http` and `https` links (`github_status::is_web`).
    #[test]
    fn only_web_links_open() {
        assert!(is_web("https://github.com/o/r/pull/1"));
        assert!(is_web("HTTP://example.com"));
        assert!(!is_web("file:///etc/passwd"));
        assert!(!is_web("javascript:alert(1)"));
        assert!(!is_web("/home/user"));
        assert!(!is_web("ssh://git@github.com/o/r"));
    }
}
