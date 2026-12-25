//! The branch dialogs: create, rename, delete locally and on the remote
//! and set the upstream.
//!
//! Each dialog runs its job quietly and shows a failure under its field, so a name that
//! exists or is not valid can be fixed in place. Closing a dialog does not take back
//! what git was asked, and a notice then says how it ended; but the remote is asked last, and
//! only while the dialog is open.

use bstr::ByteSlice as _;
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{BranchKind, CheckoutTarget, DeleteOutcome, Oid, Unmerged, UpstreamState};
use lycoris_state::{NewNotice, RepoSnapshot, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, Select, StyledExt as _, Surface, TextInput,
    TextInputEvent,
};

use super::delete_current::{self, SwitchFirst};
use super::ops;
use super::sections::sanitize_branch_name;
use super::switch;
use crate::notices;
use crate::shell::{close_dialog, close_if_shown, dialog_handler, is_open};
use crate::sync::verb::{current_branch, name_on_remote, remote_of};

/// A checkbox handler that sets a `bool` field of the dialog `V`.
fn toggle<V: 'static>(
    cx: &Context<'_, V>,
    field: fn(&mut V) -> &mut bool,
) -> impl Fn(CheckState, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity().downgrade();
    move |state, _, cx| {
        view.update(cx, |view, cx| {
            *field(view) = state == CheckState::Checked;
            cx.notify();
        })
        .ok();
    }
}

/// Says how the work of a dialog ended that was closed meanwhile. All of it is the title: a
/// toast draws nothing else.
fn tell(model: &Entity<RepositoryModel>, title: String, cx: &mut gpui::App) {
    let notice = NewNotice::warning(title);
    notices::post(notice.scope(model.read(cx).id), cx);
}

/// Clears the field's error as soon as the user edits it.
fn clear_error_on_edit<V: 'static>(
    input: &Entity<TextInput>,
    cx: &mut Context<'_, V>,
) -> Subscription {
    cx.subscribe(input, |_, input, event, cx| {
        if matches!(event, TextInputEvent::Changed) {
            input.update(cx, |input, cx| input.set_error(None, cx));
            cx.notify();
        }
    })
}

/// A secondary line under a field.
fn note(text: impl Into<SharedString>, cx: &gpui::App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_tertiary)
        .child(text.into())
}

/// The upstream of the local branch `name` when it is on a remote and still exists: the
/// remote and the branch name there.
pub(crate) fn live_upstream(snapshot: &RepoSnapshot, name: &str) -> Option<(String, String)> {
    let branch = current_branch(&snapshot.branches, name.as_bytes().as_bstr())?;
    let upstream = branch.upstream.as_ref()?;
    if !matches!(upstream.state, UpstreamState::Tracking(_)) {
        return None;
    }
    let remote = remote_of(upstream.name.as_bstr(), &snapshot.remotes)?;
    let there = name_on_remote(upstream.name.as_bstr(), remote)?;
    Some((remote.name.to_string(), there.to_str_lossy().into_owned()))
}

// -------------------------------------------------------------------------------------
// Create
// -------------------------------------------------------------------------------------

/// "Create branch": a name, where it starts, and whether to switch to it.
pub struct CreateBranchDialog {
    model: Entity<RepositoryModel>,
    start: Option<Oid>,
    /// What the branch starts from, as shown ("main", "v1.2.0", "3f2a9c1").
    from: SharedString,
    name: Entity<TextInput>,
    switch: bool,
    /// Switching brings uncommitted changes along whatever the setting says (the dialog was
    /// opened to move them off a branch that takes no direct pushes).
    carry: bool,
    task: Option<Task<()>>,
    _name_events: Subscription,
}

impl std::fmt::Debug for CreateBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateBranchDialog")
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

impl CreateBranchDialog {
    /// A dialog creating a branch at `start` (`HEAD` when `None`), shown as starting from
    /// `from`, with `name` filled in and focused.
    pub fn new(
        model: Entity<RepositoryModel>,
        start: Option<Oid>,
        from: SharedString,
        name: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Branch name")
                .with_text(name)
        });
        input.focus_handle(cx).focus(window, cx);
        let name_events = clear_error_on_edit(&input, cx);
        CreateBranchDialog {
            model,
            start,
            from,
            name: input,
            switch: true,
            carry: false,
            task: None,
            _name_events: name_events,
        }
    }

    /// Makes the switch to the new branch bring uncommitted changes along without asking:
    /// the new branch starts at `HEAD`, so nothing can be in their way.
    #[must_use]
    pub fn carrying_changes(mut self) -> Self {
        self.carry = true;
        self
    }

    /// The name field; a refused name shows its error here.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    fn sanitized(&self, cx: &gpui::App) -> String {
        sanitize_branch_name(self.name.read(cx).text())
    }

    /// Creates the branch (and switches to it when asked); closes on success.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let name = self.sanitized(cx);
        if name.is_empty() || self.task.is_some() {
            return;
        }
        if let Some(refusal) = crate::sync::branch_rules::name_refusal(&self.model, &name, cx) {
            self.name
                .update(cx, |input, cx| input.set_error(Some(refusal), cx));
            return;
        }
        // With nothing to ask about the changes, the switch is part of the job.
        let at_once = self.switch && self.carry && self.start.is_none();
        let task = if at_once {
            ops::create_and_switch(&self.model, name.clone(), cx)
        } else {
            ops::create_branch(&self.model, name.clone(), self.start, cx)
        };
        let model = self.model.clone();
        let switch_after = self.switch && !at_once;
        let window_handle = window.window_handle();
        // Held until git is done, so that closing the dialog meanwhile leaves nothing unsaid.
        let dialog = cx.entity();
        self.task = Some(cx.spawn(async move |_, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                dialog.update(cx, |this, cx| {
                    this.task = None;
                    let open = is_open(cx.entity_id(), cx);
                    match result {
                        Ok(()) => {
                            close_if_shown(cx.entity_id(), window, cx);
                            if switch_after {
                                let target = CheckoutTarget::Branch(name.into());
                                switch::switch(&model, target, cx);
                            }
                        }
                        Err(error) if !open => {
                            tell(
                                &model,
                                format!("Couldn't create the branch {name}: {error}"),
                                cx,
                            );
                        }
                        Err(error) => {
                            this.name
                                .update(cx, |input, cx| input.set_error(Some(error), cx));
                        }
                    }
                    cx.notify();
                });
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for CreateBranchDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for CreateBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let typed = self.name.read(cx).text().trim().to_owned();
        let name = self.sanitized(cx);
        let renamed = !name.is_empty() && name != typed;
        Dialog::new("create-branch", "Create branch")
            .on_confirm(dialog_handler(cx, Self::create))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.name.clone())
                    .when(renamed, |column| {
                        column.child(note(format!("Will be created as {name}"), cx))
                    })
                    .child(note(format!("From {}", self.from), cx))
                    .child(
                        Checkbox::new("create-branch-switch", CheckState::from(self.switch))
                            .label("Switch to the new branch")
                            .on_change(toggle(cx, |this: &mut Self| &mut this.switch)),
                    ),
            )
            .footer(
                Button::new("create-branch-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("create-branch-confirm", "Create branch")
                    .primary()
                    .disabled(name.is_empty())
                    .loading(self.task.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            )
    }
}

// -------------------------------------------------------------------------------------
// Rename
// -------------------------------------------------------------------------------------

/// "Rename branch": the new name, and whether to rename the branch on its remote too.
pub struct RenameBranchDialog {
    model: Entity<RepositoryModel>,
    from: String,
    /// The remote and the branch name there, when the branch tracks one that exists.
    upstream: Option<(String, String)>,
    on_remote: bool,
    name: Entity<TextInput>,
    task: Option<Task<()>>,
    _name_events: Subscription,
}

impl std::fmt::Debug for RenameBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenameBranchDialog")
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl RenameBranchDialog {
    /// A dialog renaming the local branch `from`.
    pub fn new(
        model: Entity<RepositoryModel>,
        from: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let upstream = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| live_upstream(snapshot, &from));
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .with_text(&from)
        });
        input.update(cx, TextInput::select_all);
        input.focus_handle(cx).focus(window, cx);
        let name_events = clear_error_on_edit(&input, cx);
        RenameBranchDialog {
            model,
            from,
            on_remote: upstream.is_some(),
            upstream,
            name: input,
            task: None,
            _name_events: name_events,
        }
    }

    /// The new-name field; a refused name shows its error here.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// Renames the branch (and its remote branch when asked); closes on success.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let to = sanitize_branch_name(self.name.read(cx).text());
        if to.is_empty() || to == self.from || self.task.is_some() {
            return;
        }
        if let Some(refusal) = crate::sync::branch_rules::name_refusal(&self.model, &to, cx) {
            self.name
                .update(cx, |input, cx| input.set_error(Some(refusal), cx));
            return;
        }
        let task = ops::rename_branch(&self.model, self.from.clone(), to.clone(), cx);
        let model = self.model.clone();
        let renamed = self.from.clone();
        let remote = self
            .upstream
            .clone()
            .filter(|_| self.on_remote)
            .map(|(remote, there)| (remote, there, to));
        let window_handle = window.window_handle();
        // Held until git is done, so that closing the dialog meanwhile leaves nothing unsaid.
        let dialog = cx.entity();
        self.task = Some(cx.spawn(async move |_, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                dialog.update(cx, |this, cx| {
                    this.task = None;
                    let open = is_open(cx.entity_id(), cx);
                    match result {
                        Ok(()) => {
                            close_if_shown(cx.entity_id(), window, cx);
                            match remote {
                                Some((remote, old, new)) if open => {
                                    ops::rename_on_remote(&model, &remote, old, &new, cx).detach();
                                }
                                // Cancelled before the remote was asked.
                                Some((remote, old, new)) => {
                                    let title = format!(
                                        "{old} is still on {remote}. Only the branch here is now \
                                         {new}."
                                    );
                                    tell(&model, title, cx);
                                }
                                None => {}
                            }
                        }
                        Err(error) if !open => {
                            tell(&model, format!("Couldn't rename {renamed}: {error}"), cx);
                        }
                        Err(error) => {
                            this.name
                                .update(cx, |input, cx| input.set_error(Some(error), cx));
                        }
                    }
                    cx.notify();
                });
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for RenameBranchDialog {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for RenameBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let typed = self.name.read(cx).text().trim().to_owned();
        let name = sanitize_branch_name(&typed);
        let renamed = !name.is_empty() && name != typed;
        let unchanged = name.is_empty() || name == self.from;
        Dialog::new("rename-branch", format!("Rename {}", self.from))
            .on_confirm(dialog_handler(cx, Self::rename))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.name.clone())
                    .when(renamed, |column| {
                        column.child(note(format!("Will be renamed to {name}"), cx))
                    })
                    .when_some(self.upstream.clone(), |column, (remote, _)| {
                        column.child(
                            Checkbox::new("rename-on-remote", CheckState::from(self.on_remote))
                                .label(format!("Also rename it on {remote}"))
                                .on_change(toggle(cx, |this: &mut Self| &mut this.on_remote)),
                        )
                    }),
            )
            .footer(
                Button::new("rename-branch-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("rename-branch-confirm", "Rename")
                    .primary()
                    .disabled(unchanged)
                    .loading(self.task.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.rename(window, cx))),
            )
    }
}

// -------------------------------------------------------------------------------------
// Delete
// -------------------------------------------------------------------------------------

/// "Delete branch": the local branch (undoable), optionally its remote branch (not), and a
/// second step for a branch with unmerged commits. For the current branch ("Delete current
/// branch…") it also says which branch it switches to first.
pub struct DeleteBranchDialog {
    model: Entity<RepositoryModel>,
    name: String,
    /// The switch before the delete, when `name` is the branch `HEAD` is on.
    first: Option<SwitchFirst>,
    upstream: Option<(String, String)>,
    on_remote: bool,
    /// What the next delete does with unmerged commits: [`Unmerged::Delete`] once git refused
    /// because the branch has commits that are not merged anywhere.
    unmerged: Unmerged,
    error: Option<SharedString>,
    focus: FocusHandle,
    task: Option<Task<()>>,
}

impl std::fmt::Debug for DeleteBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteBranchDialog")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl DeleteBranchDialog {
    /// A dialog deleting the local branch `name`.
    pub fn new(
        model: Entity<RepositoryModel>,
        name: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let upstream = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| live_upstream(snapshot, &name));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        DeleteBranchDialog {
            model,
            name,
            first: None,
            upstream,
            on_remote: false,
            unmerged: Unmerged::Refuse,
            error: None,
            focus,
            task: None,
        }
    }

    /// A dialog deleting `name`, the branch `HEAD` is on, after the switch `first`
    /// ("Delete current branch…").
    pub(crate) fn current(
        model: Entity<RepositoryModel>,
        name: String,
        first: SwitchFirst,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        DeleteBranchDialog {
            first: Some(first),
            ..Self::new(model, name, window, cx)
        }
    }

    /// The branch the dialog says it switches to first: set when it deletes the current
    /// branch.
    pub fn switches_to(&self) -> Option<&str> {
        self.first.as_ref().map(|first| first.to.as_str())
    }

    /// The sentence the dialog shows for a delete that failed or was refused.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Whether git refused because of unmerged commits, so the dialog now asks to force.
    pub fn is_asking_to_force(&self) -> bool {
        self.unmerged == Unmerged::Delete
    }

    /// Deletes the branch (forced after git refused once); closes on success.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            return;
        }
        self.error = None;
        let name = self.name.clone();
        let task = match self.first.clone() {
            Some(first) => delete_current::delete(&self.model, name, first, self.unmerged, cx),
            None => ops::delete_branch(&self.model, name, self.unmerged, cx),
        };
        let model = self.model.clone();
        let deleted = self.name.clone();
        let remote = self.upstream.clone().filter(|_| self.on_remote);
        let window_handle = window.window_handle();
        // Held until git is done, so that closing the dialog meanwhile leaves nothing unsaid.
        let dialog = cx.entity();
        self.task = Some(cx.spawn(async move |_, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                dialog.update(cx, |this, cx| {
                    this.task = None;
                    let open = is_open(cx.entity_id(), cx);
                    match result {
                        Ok(DeleteOutcome::Deleted { .. }) => {
                            close_if_shown(cx.entity_id(), window, cx);
                            match remote {
                                Some((remote, there)) if open => {
                                    ops::delete_on_remote(&model, remote, there, cx).detach();
                                }
                                // Cancelled before the remote was asked.
                                Some((remote, there)) => {
                                    let title = format!(
                                        "{there} is still on {remote}. Only {deleted} here was \
                                         deleted."
                                    );
                                    tell(&model, title, cx);
                                }
                                None => {}
                            }
                        }
                        Ok(DeleteOutcome::NotMerged) if !open => {
                            let title = format!(
                                "{deleted} was not deleted: it has commits that are not merged."
                            );
                            tell(&model, title, cx);
                        }
                        Err(error) if !open => {
                            tell(&model, format!("Couldn't delete {deleted}: {error}"), cx);
                        }
                        Ok(DeleteOutcome::NotMerged) => this.unmerged = Unmerged::Delete,
                        Err(error) => this.error = Some(error),
                    }
                    cx.notify();
                });
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for DeleteBranchDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DeleteBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let name = &self.name;
        let body = if self.is_asking_to_force() {
            // What git compared with: the upstream, else the branch `HEAD` is (or will be) on.
            let other = self
                .first
                .as_ref()
                .map_or("the current branch", |first| first.to.as_str());
            format!(
                "{name} has commits that are not merged into its upstream or {other}. \
                 Deleting it anyway can be undone with Ctrl+Z."
            )
        } else {
            "You can undo this with Ctrl+Z.".to_owned()
        };
        let switch_first = self.first.as_ref().map(SwitchFirst::sentence);
        Dialog::new("delete-branch", format!("Delete {name}?"))
            .on_confirm(dialog_handler(cx, Self::delete))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("delete-branch-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .when_some(switch_first, |column, sentence| {
                        column.child(
                            div()
                                .debug_selector(|| "delete-branch-switch-first".into())
                                .child(sentence),
                        )
                    })
                    .child(body)
                    .when_some(self.upstream.clone(), |column, (remote, there)| {
                        column.child(
                            div()
                                .debug_selector(|| "delete-on-remote".into())
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    Checkbox::new(
                                        "delete-on-remote",
                                        CheckState::from(self.on_remote),
                                    )
                                    .label(format!("Also delete {remote}/{there}"))
                                    .on_change(toggle(cx, |this: &mut Self| &mut this.on_remote)),
                                )
                                .when(self.on_remote, |column| {
                                    column.child(note(
                                        format!(
                                            "Deleting it on {remote} affects everyone and can't \
                                             be undone here."
                                        ),
                                        cx,
                                    ))
                                }),
                        )
                    })
                    .when_some(self.error.clone(), |column, error| {
                        column.child(
                            div()
                                .type_style(theme.typography.sm())
                                .text_color(colors.danger)
                                .child(error),
                        )
                    }),
            )
            .footer(
                Button::new("delete-branch-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new(
                    "delete-branch-confirm",
                    if self.is_asking_to_force() {
                        "Delete anyway"
                    } else {
                        "Delete"
                    },
                )
                .danger()
                .loading(self.task.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
    }
}

/// "Delete origin/x?": deletes a branch on its remote, after saying it cannot be undone.
pub struct DeleteRemoteBranchDialog {
    model: Entity<RepositoryModel>,
    remote: String,
    branch: String,
    focus: FocusHandle,
}

impl std::fmt::Debug for DeleteRemoteBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteRemoteBranchDialog")
            .field("branch", &self.branch)
            .finish_non_exhaustive()
    }
}

impl DeleteRemoteBranchDialog {
    /// A dialog deleting `branch` on `remote`.
    pub fn new(
        model: Entity<RepositoryModel>,
        remote: String,
        branch: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        DeleteRemoteBranchDialog {
            model,
            remote,
            branch,
            focus,
        }
    }

    /// Deletes the branch on the remote and closes.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        ops::delete_on_remote(&self.model, self.remote.clone(), self.branch.clone(), cx).detach();
    }
}

impl Focusable for DeleteRemoteBranchDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DeleteRemoteBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (remote, branch) = (&self.remote, &self.branch);
        Dialog::new("delete-remote-branch", format!("Delete {remote}/{branch}?"))
            .on_confirm(dialog_handler(cx, Self::delete))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("delete-remote-branch-body")
                    .track_focus(&self.focus)
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(format!(
                        "This deletes {branch} on {remote} for everyone who uses it. It can't be \
                         undone here; local branches are not affected."
                    )),
            )
            .footer(
                Button::new("delete-remote-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("delete-remote-confirm", format!("Delete on {remote}"))
                    .danger()
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
    }
}

// -------------------------------------------------------------------------------------
// Set upstream
// -------------------------------------------------------------------------------------

/// "Set upstream": which remote-tracking branch the local branch follows, or none.
pub(crate) struct SetUpstreamDialog {
    model: Entity<RepositoryModel>,
    branch: String,
    /// The remote-tracking branches, by short name (`origin/main`).
    choices: Vec<String>,
    /// The chosen index into `choices`; `None` for no upstream.
    selected: Option<usize>,
    focus: FocusHandle,
}

impl SetUpstreamDialog {
    /// A dialog choosing the upstream of the local branch `branch`.
    pub(crate) fn new(
        model: Entity<RepositoryModel>,
        branch: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot().cloned();
        let choices: Vec<String> = snapshot
            .iter()
            .flat_map(|snapshot| snapshot.branches.iter())
            .filter(|candidate| candidate.kind == BranchKind::Remote)
            .map(|candidate| candidate.name.to_string())
            .collect();
        let current = snapshot
            .as_ref()
            .and_then(|snapshot| current_branch(&snapshot.branches, branch.as_bytes().as_bstr()))
            .and_then(|local| local.upstream.as_ref())
            .map(|upstream| upstream.name.to_string());
        let selected = current.and_then(|current| choices.iter().position(|c| *c == current));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        SetUpstreamDialog {
            model,
            branch,
            choices,
            selected,
            focus,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        let upstream = self
            .selected
            .and_then(|index| self.choices.get(index).cloned());
        ops::set_upstream(&self.model, self.branch.clone(), upstream, cx).detach();
    }
}

impl Focusable for SetUpstreamDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SetUpstreamDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let select = self
            .choices
            .iter()
            .fold(
                Select::new("upstream-select")
                    .surface(Surface::Raised)
                    .option("No upstream"),
                |select, choice| select.option(choice.clone()),
            )
            .selected(Some(self.selected.map_or(0, |index| index + 1)))
            .on_select(move |index, _, cx| {
                view.update(cx, |this, cx| {
                    this.selected = index.checked_sub(1);
                    cx.notify();
                })
                .ok();
            });
        Dialog::new("set-upstream", format!("Upstream of {}", self.branch))
            .on_confirm(dialog_handler(cx, Self::save))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("set-upstream-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(select)
                    .child(note(
                        "Pull and push use it, and the counts compare against it.",
                        cx,
                    )),
            )
            .footer(
                Button::new("set-upstream-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("set-upstream-confirm", "Save")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}
