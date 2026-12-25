//! Checking out a remote branch when a local branch of the same name exists.
//!
//! git refuses to create `x` from `origin/x` when `x` exists, so the switch asks instead:
//!
//! - **Switch to x and fast-forward**, offered only when `x` is behind `origin/x` and nothing
//!   else (just "Switch to x" when they are equal);
//! - **Reset x to origin/x**: moves `x` there (undoable; `x` must not be checked out);
//! - **Create x-2**: a new branch from `origin/x`, tracking it.
//!
//! Moving `x` (fast-forward or reset) is one recorded job and the switch another, so Ctrl+Z
//! first switches back and then puts `x` back. The reset's notice offers no Undo button: the
//! switch after it is the newest operation, which a toast's Undo would refuse.

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{BranchKind, CaptureScope, CheckoutTarget, Oid, OpKind, RefError, Unmerged};
use lycoris_state::{Job, NewNotice, RepoSnapshot, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::ops::ref_error_text;
use super::switch;
use crate::Shell;
use crate::navigation::in_main_window;
use crate::notices;
use crate::shell::{close_dialog, close_if_shown};

/// A remote branch whose name a local branch already has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SameName {
    /// The local branch (`x`).
    pub(crate) local: String,
    /// Its tip.
    pub(crate) local_tip: Oid,
    /// Whether it is checked out.
    pub(crate) current: bool,
    /// The remote-tracking branch (`origin/x`).
    pub(crate) tracking: String,
    /// Its tip.
    pub(crate) remote_tip: Oid,
    /// A free name for a new branch (`x-2`).
    pub(crate) new_name: String,
}

/// The collision a checkout of `remote`/`branch` would hit, when local `branch` exists.
pub(crate) fn collision(snapshot: &RepoSnapshot, remote: &str, branch: &str) -> Option<SameName> {
    let local = snapshot
        .branches
        .iter()
        .find(|candidate| candidate.kind == BranchKind::Local && candidate.name == branch)?;
    let tracking = format!("{remote}/{branch}");
    let remote_branch = snapshot.branches.iter().find(|candidate| {
        candidate.kind == BranchKind::Remote && candidate.name == tracking.as_str()
    })?;
    let taken = |name: &str| {
        snapshot
            .branches
            .iter()
            .any(|candidate| candidate.kind == BranchKind::Local && candidate.name == name)
    };
    let mut suffix = 2;
    let mut new_name = format!("{branch}-{suffix}");
    while taken(&new_name) {
        suffix += 1;
        new_name = format!("{branch}-{suffix}");
    }
    Some(SameName {
        local: local.name.to_str_lossy().into_owned(),
        local_tip: local.oid,
        current: local.is_head,
        tracking,
        remote_tip: remote_branch.oid,
        new_name,
    })
}

/// Asks what to do about `same` in a dialog.
pub(crate) fn ask(model: &Entity<RepositoryModel>, same: SameName, cx: &mut App) {
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            SameNameDialog::new(model, same, window, cx)
        });
    });
}

/// Whether `x` can fast-forward to `origin/x`: unknown until the merge base is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Forward {
    Unknown,
    /// They point at the same commit.
    Equal,
    /// `x` is an ancestor of `origin/x`.
    Behind,
    /// `x` has commits `origin/x` lacks.
    Diverged,
}

/// "x already exists": fast-forward, reset or create another.
pub struct SameNameDialog {
    model: Entity<RepositoryModel>,
    same: SameName,
    forward: Forward,
    focus: FocusHandle,
    error: Option<SharedString>,
    task: Option<Task<()>>,
}

impl std::fmt::Debug for SameNameDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SameNameDialog")
            .field("same", &self.same)
            .field("forward", &self.forward)
            .finish_non_exhaustive()
    }
}

impl SameNameDialog {
    fn new(
        model: Entity<RepositoryModel>,
        same: SameName,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let forward = if same.local_tip == same.remote_tip {
            Forward::Equal
        } else {
            Forward::Unknown
        };
        let mut dialog = SameNameDialog {
            model,
            same,
            forward,
            focus,
            error: None,
            task: None,
        };
        if forward == Forward::Unknown {
            dialog.read_forward(cx);
        }
        dialog
    }

    fn read_forward(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            return;
        };
        let (local, remote) = (self.same.local_tip, self.same.remote_tip);
        self.task = Some(cx.spawn(async move |this, cx| {
            let base = cx
                .background_spawn(async move { repository.merge_base(local, remote) })
                .await;
            this.update(cx, |this, cx| {
                this.task = None;
                this.forward = match base {
                    Ok(Some(base)) if base == local => Forward::Behind,
                    _ => Forward::Diverged,
                };
                cx.notify();
            })
            .ok();
        }));
    }

    /// Switches to `x`, first moving it to `origin/x` when it is behind.
    pub fn fast_forward(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.forward {
            Forward::Equal => {
                close_dialog(window, cx);
                switch::switch(&self.model, self.local_target(), cx);
            }
            Forward::Behind if !self.same.current => {
                self.move_local(false, window, cx);
            }
            Forward::Behind | Forward::Unknown | Forward::Diverged => {}
        }
    }

    /// Moves `x` to `origin/x` (undoable) and switches to it.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.same.current {
            self.move_local(true, window, cx);
        }
    }

    /// Creates `x-2` from `origin/x`, tracking it, and switches to it.
    pub fn create_new(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (name, tip, upstream) = (
            self.same.new_name.clone(),
            self.same.remote_tip,
            self.same.tracking.clone(),
        );
        let scope = CaptureScope::new().with_branch(name.as_str());
        let job = {
            let name = name.clone();
            Job::local(format!("Creating branch {name}"), move |job| {
                let repository = job.repository();
                repository.create_branch(&name, Some(tip))?;
                repository.set_upstream(&name, Some(&upstream))?;
                Ok::<(), RefError>(())
            })
            .destructive(OpKind::BranchCreate, scope)
            .quiet()
        };
        self.run(job, CheckoutTarget::Branch(name.into()), None, window, cx);
    }

    /// Points `x` at `origin/x` (tracking it) in one recorded job, then switches to it.
    fn move_local(&mut self, announce: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (name, tip, upstream) = (
            self.same.local.clone(),
            self.same.remote_tip,
            self.same.tracking.clone(),
        );
        let label = format!("Resetting {name} to {upstream}");
        let notice = announce.then(|| format!("Reset {name} to {upstream}"));
        let scope = CaptureScope::new().with_branch(name.as_str());
        let job = Job::local(label, move |job| {
            let repository = job.repository();
            repository.delete_branch(&name, Unmerged::Delete)?;
            repository.create_branch(&name, Some(tip))?;
            repository.set_upstream(&name, Some(&upstream))?;
            Ok::<(), RefError>(())
        })
        .destructive(OpKind::Reset, scope)
        .quiet();
        self.run(job, self.local_target(), notice, window, cx);
    }

    fn run(
        &mut self,
        job: Job<(), RefError>,
        then: CheckoutTarget,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.task.is_some() {
            return;
        }
        self.error = None;
        let model = self.model.clone();
        let repo = model.read(cx).id;
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        let window_handle = window.window_handle();
        let dialog = cx.entity_id();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| match result {
                Ok(_) => {
                    close_if_shown(dialog, window, cx);
                    switch::switch(&model, then, cx);
                    if let Some(title) = notice {
                        notices::post(NewNotice::success(title).scope(repo), cx);
                    }
                }
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.task = None;
                        this.error = Some(ref_error_text(&error, "branch"));
                        cx.notify();
                    })
                    .ok();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn local_target(&self) -> CheckoutTarget {
        CheckoutTarget::Branch(self.same.local.as_str().into())
    }
}

impl Focusable for SameNameDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SameNameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let same = &self.same;
        let busy = self.task.is_some() && self.forward != Forward::Unknown;
        let forward = match self.forward {
            Forward::Equal => Some(format!("Switch to {}", same.local)),
            Forward::Behind if !same.current => {
                Some(format!("Switch to {} and fast-forward", same.local))
            }
            Forward::Behind | Forward::Unknown | Forward::Diverged => None,
        };
        let explanation = if same.current {
            format!(
                "A branch named {} is checked out already. Pull to update it, or create another branch from {}.",
                same.local, same.tracking
            )
        } else {
            format!(
                "A local branch named {} already exists. Choose what to do with {}.",
                same.local, same.tracking
            )
        };
        let mut dialog = Dialog::new("same-name-branch", format!("{} already exists", same.local))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .type_style(typography.md())
                            .text_color(colors.text_secondary)
                            .child(explanation),
                    )
                    .when_some(self.error.clone(), |column, error| {
                        column.child(
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.danger)
                                .child(error),
                        )
                    }),
            )
            .footer(
                Button::new("same-name-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("same-name-create", format!("Create {}", same.new_name))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.create_new(window, cx))),
            );
        if !same.current {
            dialog = dialog.footer(
                Button::new(
                    "same-name-reset",
                    format!("Reset {} to {}", same.local, same.tracking),
                )
                .disabled(busy)
                .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
            );
        }
        if let Some(label) = forward {
            dialog = dialog.footer(
                Button::new("same-name-forward", label)
                    .primary()
                    .loading(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.fast_forward(window, cx))),
            );
        }
        dialog
    }
}
