//! The last row of a shallow clone's history: "History is shallow." with
//! "Fetch more" (`git fetch --deepen=500`) and "Fetch all" (`git fetch --unshallow`, after a
//! one-line confirmation, since nobody knows its size before it arrives).
//!
//! The row shows under the commits once the walk has listed everything the clone has (the
//! walk stops at the shallow boundary) and no search is set. Whether the clone is shallow is
//! read once per walk (`.git/shallow`, no git process), when the refs change. Both fetches are
//! network jobs in the task centre, which reports progress and failures and offers Cancel.
//! The model refreshes after the job (the refs generation moves), so the list walks again and
//! reads whether the clone is still shallow on its own (`CommitList::sync`).
//!
//! # Threading
//!
//! UI thread; the check and the fetches run where the repository model runs them.

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Task, Window, div,
};
use lycoris_git::GitError;
use lycoris_state::{RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, ButtonSize, StyledExt as _};

use super::CommitList;
use crate::git_jobs;
use crate::operations::dialog::ConfirmDialog;

/// How many commits "Fetch more" asks for.
pub(crate) const DEEPEN_BY: u32 = 500;

/// The row's state, kept by the list.
#[derive(Debug, Default)]
pub(super) struct ShallowRow {
    /// Whether the open clone is shallow, as last read.
    shallow: bool,
    /// The read of whether it is.
    check: Option<Task<()>>,
    /// Waits for the fetch started from the row to end. The job itself belongs to the task
    /// centre: dropping this does not cancel it.
    fetch: Option<Task<()>>,
}

/// The remote a fetch of more history goes to: the current branch's upstream's, else
/// `origin`, else the first one.
fn history_remote(snapshot: &RepoSnapshot) -> Option<String> {
    let remotes = &snapshot.remotes;
    let upstream = snapshot.current_upstream().and_then(|upstream| {
        remotes.iter().find(|remote| {
            upstream.name.starts_with(&remote.name)
                && upstream.name.get(remote.name.len()) == Some(&b'/')
        })
    });
    upstream
        .or_else(|| remotes.iter().find(|remote| remote.name == "origin"))
        .or_else(|| remotes.first())
        .map(|remote| remote.name.to_str_lossy().into_owned())
}

impl CommitList {
    /// Reads whether `model`'s clone is shallow and draws again when that changed.
    pub(super) fn check_shallow(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        let read = model.update(cx, |model, cx| model.history_is_shallow(cx));
        self.shallow.check = Some(cx.spawn(async move |this, cx| {
            let shallow = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.shallow.shallow != shallow {
                    this.shallow.shallow = shallow;
                    cx.notify();
                }
            });
        }));
    }

    /// Whether the row shows: a shallow clone, everything it has is listed, no search set.
    pub(crate) fn shows_shallow_row(&self, cx: &App) -> bool {
        self.shallow.shallow
            && self.fully_loaded()
            && !self.is_loading()
            && self.search_footer(cx).is_none()
    }

    /// Fetches [`DEEPEN_BY`] more commits, or the whole history with `all`, as a network
    /// job.
    fn fetch_history(&mut self, all: bool, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let Some(remote) = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| history_remote(snapshot))
        else {
            return;
        };
        let (access, runtime) = crate::sync::controller::network_access(cx);
        let label = if all {
            format!("Fetching the whole history from {remote}")
        } else {
            format!("Fetching more history from {remote}")
        };
        let job = git_jobs::network_job(label, access, runtime, move |job, net| {
            let repository = job.repository();
            if all {
                repository.unshallow(&remote, net, |_| {}, job.interrupt())
            } else {
                repository.deepen(&remote, DEEPEN_BY, net, |_| {}, job.interrupt())
            }
        });
        let done = model.update(cx, |model, cx| model.enqueue::<_, GitError>(job, cx));
        self.shallow.fetch = Some(cx.spawn(async move |this, cx| {
            // The task centre reports a failure with git's output.
            let _ = done.await;
            let _ = this.update(cx, |this, cx| {
                this.shallow.fetch = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The row under the commits of a shallow clone, when it shows.
    pub(super) fn render_shallow_row(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if !self.shows_shallow_row(cx) {
            return None;
        }
        let theme = cx.theme();
        let fetching = self.shallow.fetch.is_some();
        let list = cx.entity().downgrade();
        Some(
            div()
                .debug_selector(|| "history-shallow".into())
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .h(theme.panel_header_height())
                .px_4()
                .border_t(metrics::HAIRLINE)
                .border_color(theme.colors.border_subtle)
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_secondary)
                .child(div().flex_1().min_w_0().truncate().child(if fetching {
                    "Fetching history\u{2026}"
                } else {
                    "History is shallow."
                }))
                .child(
                    Button::new("history-fetch-more", "Fetch more")
                        .size(ButtonSize::Sm)
                        .disabled(fetching)
                        .on_click(cx.listener(|this, _, _, cx| this.fetch_history(false, cx))),
                )
                .child(
                    Button::new("history-fetch-all", "Fetch all")
                        .ghost()
                        .size(ButtonSize::Sm)
                        .disabled(fetching)
                        .on_click(move |_, window: &mut Window, cx: &mut App| {
                            let list = list.clone();
                            ConfirmDialog::open(
                                "Fetch the whole history?",
                                "Its size is unknown until it arrives; a large project can take \
                                 a while.",
                                "Fetch all",
                                move |_, cx| {
                                    let _ =
                                        list.update(cx, |list, cx| list.fetch_history(true, cx));
                                },
                                window,
                                cx,
                            );
                        }),
                )
                .into_any_element(),
        )
    }
}
