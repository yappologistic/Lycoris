//! Tags: create (plain or annotated, signed when git is set up to), check out
//! detached, branch from, push one or all, delete locally (undoable) and on the remote
//! (confirmed).
//!
//! The tag list lives in the branch switcher's Tags tab and the Branches screen's Tags
//! section; both call the functions here. [`CreateTag`] opens the create dialog from
//! anywhere, such as a commit's context menu in History with that commit as the target;
//! [`CopyTagName`] and [`DeleteTag`] are that menu's entries for a tagged commit.

mod actions;
mod create_dialog;
mod ops;

use std::rc::Rc;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use lycoris_git::{CheckoutTarget, PushOutcome, Tag};
use lycoris_state::{NewNotice, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

pub use actions::{CopyTagName, CreateTag, DeleteTag, PushAll};
pub use create_dialog::CreateTagDialog;

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::screens::branches::{
    active_model, dialogs::CreateBranchDialog, ops::commit_label, switch,
};
use crate::shell::{close_dialog, dialog_handler};
use crate::sync::verb::default_remote;
use crate::{AppState, Shell};

/// Registers the tag actions and commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|action: &CreateTag, cx| open_create(action.target, cx));
    cx.on_action(|action: &CopyTagName, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(action.name.clone()));
    });
    cx.on_action(|action: &DeleteTag, cx| {
        if let Some(model) = active_model(cx) {
            ops::delete_local(&model, action.name.clone(), cx);
        }
    });
    cx.on_action(|_: &PushAll, cx| {
        if let Some(model) = active_model(cx) {
            push_all(&model, cx);
        }
    });
    let has_commit = Availability::When(Rc::new(|_, cx| {
        active_model(cx)
            .and_then(|model| model.read(cx).snapshot().and_then(|s| s.head.oid()))
            .is_some()
    }));
    let has_tags_and_remote = Availability::When(Rc::new(|_, cx| {
        active_model(cx)
            .and_then(|model| model.read(cx).snapshot().cloned())
            .is_some_and(|snapshot| !snapshot.tags.is_empty() && !snapshot.remotes.is_empty())
    }));
    CommandRegistry::register(
        Command::new(CreateTag::default(), "Create tag…", Category::Branches)
            .synonyms(&["new tag", "tag release", "annotated tag"])
            .available(has_commit),
        cx,
    );
    CommandRegistry::register(
        Command::new(PushAll, "Push all tags", Category::Branches)
            .synonyms(&["push tags", "publish tags"])
            .available(has_tags_and_remote),
        cx,
    );
}

/// Opens "Create tag" on `target`, or on `HEAD` when it is `None`.
fn open_create(target: Option<lycoris_git::Oid>, cx: &mut App) {
    let Some(model) = active_model(cx) else {
        return;
    };
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return;
    };
    let Some(oid) = target.or_else(|| ops::head_commit(&model, cx)) else {
        return;
    };
    let on = commit_label(&snapshot, Some(oid));
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CreateTagDialog::new(model, oid, on, window, cx)
        });
    });
}

/// Checks out `tag`, detaching `HEAD` at its commit.
pub fn checkout(model: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    switch::switch(model, CheckoutTarget::Tag(tag.name.clone()), cx);
}

/// Opens "Create branch" starting at `tag`'s commit.
pub fn branch_from(model: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    let model = model.clone();
    let start = tag.target;
    let from = tag.name.to_string().into();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CreateBranchDialog::new(model, Some(start), from, "", window, cx)
        });
    });
}

/// Deletes the local tag `tag`; the toast offers Undo.
pub fn delete_local(model: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    ops::delete_local(model, tag.name.to_string(), cx);
}

/// The remote tags are pushed to: `origin`, else the first remote.
fn tag_remote(model: &Entity<RepositoryModel>, cx: &App) -> Option<String> {
    let snapshot = model.read(cx).snapshot()?;
    default_remote(&snapshot.remotes).map(|remote| remote.name.to_string())
}

/// Pushes `tag` to the default remote.
pub fn push_one(model: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    push_names(model, vec![tag.name.to_string()], cx);
}

/// Pushes every local tag to the default remote.
pub fn push_all(model: &Entity<RepositoryModel>, cx: &mut App) {
    let names = model.read(cx).snapshot().map_or_else(Vec::new, |snapshot| {
        snapshot
            .tags
            .iter()
            .map(|tag| tag.name.to_string())
            .collect()
    });
    if !names.is_empty() {
        push_names(model, names, cx);
    }
}

/// Pushes `names` and says how many tags the remote did not have yet. The result shows
/// nowhere else, so success gets a toast; a refusal gets the push-rejected banner.
fn push_names(model: &Entity<RepositoryModel>, names: Vec<String>, cx: &mut App) {
    let Some(remote) = tag_remote(model, cx) else {
        return;
    };
    let repo = model.read(cx).id;
    let task = ops::push(model, remote.clone(), names, cx);
    let notices = AppState::global(cx).notices.clone();
    cx.spawn(async move |cx| {
        let Some(PushOutcome::Pushed { refs, .. }) = task.await else {
            return;
        };
        let new = refs
            .iter()
            .filter(|pushed| pushed.kind == lycoris_git::PushedRefKind::New)
            .count();
        let title = match new {
            0 => format!("{remote} already has these tags"),
            1 => format!("Pushed 1 tag to {remote}"),
            n => format!("Pushed {n} tags to {remote}"),
        };
        notices.update(cx, |notices, cx| {
            notices.post(NewNotice::success(title).scope(repo), cx);
        });
    })
    .detach();
}

/// Asks before deleting `tag` on the default remote.
pub fn confirm_delete_on_remote(model: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    let Some(remote) = tag_remote(model, cx) else {
        return;
    };
    let model = model.clone();
    let name = tag.name.to_string();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            DeleteRemoteTagDialog::new(model, remote, name, window, cx)
        });
    });
}

/// "Delete tag v1.0 on origin?".
pub struct DeleteRemoteTagDialog {
    model: Entity<RepositoryModel>,
    remote: String,
    name: String,
    focus: FocusHandle,
}

impl std::fmt::Debug for DeleteRemoteTagDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteRemoteTagDialog")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl DeleteRemoteTagDialog {
    fn new(
        model: Entity<RepositoryModel>,
        remote: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        DeleteRemoteTagDialog {
            model,
            remote,
            name,
            focus,
        }
    }

    /// Deletes the tag on the remote and closes.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        ops::delete_on_remote(&self.model, self.remote.clone(), self.name.clone(), cx).detach();
    }
}

impl Focusable for DeleteRemoteTagDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DeleteRemoteTagDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (remote, name) = (&self.remote, &self.name);
        Dialog::new(
            "delete-remote-tag",
            format!("Delete tag {name} on {remote}?"),
        )
        .on_confirm(dialog_handler(cx, Self::delete))
        .on_cancel(close_dialog)
        .child(
            div()
                .id("delete-remote-tag-body")
                .track_focus(&self.focus)
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_secondary)
                .child(format!(
                    "Anyone who fetches from {remote} stops getting {name}. It can't be \
                         undone here; your local tag stays."
                )),
        )
        .footer(
            Button::new("delete-remote-tag-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("delete-remote-tag-confirm", format!("Delete on {remote}"))
                .danger()
                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
        )
    }
}
