//! The Remotes tab: the repository's remotes from its snapshot, and one form to add a
//! remote or to rename one and change its URL.
//!
//! Saving checks the URL first (`git ls-remote --heads`, with the app's credentials), inside
//! the network job that then writes: a URL git cannot read is refused and nothing changes.
//! "Save anyway" then appears, for a remote that is only unreachable right now (offline, a
//! VPN that is down).
//!
//! Removing asks first, in the tab: "Remove" gives the button row over to the question
//! ("Remove remote origin? …") with "Cancel" and "Remove remote". The sheet stays open, no
//! button changes its label under the pointer, and the button that removes is at the other
//! end of the row from "Remove".
//!
//! Removing never runs beside a fetch ([`Job::waits_for_fetch`]); a quiet auto-fetch running
//! or waiting in the repository is stopped first, as for a pull or a push, so the removal
//! never waits minutes for a slow remote the user did not ask to fetch.

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
};
use lycoris_assets::IconName;
use lycoris_git::{GitError, RemoteCheck};
use lycoris_state::{Job, RefreshScope, RepositoryModel};
use lycoris_ui::{Button, ListRow, RowSelection, Surface, TextInput, TextInputEvent};

use super::{caption, problem};
use crate::git_jobs;
use crate::sync::controller::network_access;

/// How saving ended.
enum Saved {
    /// The remote was written.
    Done,
    /// The URL could not be read; nothing was written. git's reason.
    Unreachable(String),
}

/// The Remotes tab.
pub struct RemotesTab {
    model: Entity<RepositoryModel>,
    /// The remote being edited; `None` while the form adds a new one.
    editing: Option<SharedString>,
    name: Entity<TextInput>,
    url: Entity<TextInput>,
    error: Option<SharedString>,
    /// The last check could not reach the URL: "Save anyway" is offered.
    unreachable: bool,
    /// "Remove" was clicked for the remote being edited: the question is showing.
    remove_armed: bool,
    saving: Option<Task<()>>,
    _subscriptions: [Subscription; 3],
}

impl std::fmt::Debug for RemotesTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemotesTab")
            .field("editing", &self.editing)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl RemotesTab {
    pub(super) fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
            })
        };
        let name = field("Name (origin)", window, cx);
        let url = field("URL", window, cx);
        let edited = |this: &mut Self,
                      _: Entity<TextInput>,
                      event: &TextInputEvent,
                      cx: &mut Context<'_, Self>| {
            if *event == TextInputEvent::Changed {
                this.error = None;
                this.unreachable = false;
                this.remove_armed = false;
                cx.notify();
            }
        };
        let subscriptions = [
            cx.subscribe(&name, edited),
            cx.subscribe(&url, edited),
            cx.observe(&model, |_, _, cx| cx.notify()),
        ];
        RemotesTab {
            model,
            editing: None,
            name,
            url,
            error: None,
            unreachable: false,
            remove_armed: false,
            saving: None,
            _subscriptions: subscriptions,
        }
    }

    /// The remotes listed: name and fetch URL, from the snapshot.
    pub fn remotes(&self, cx: &App) -> Vec<(SharedString, SharedString)> {
        self.model
            .read(cx)
            .snapshot()
            .map_or_else(Vec::new, |snapshot| {
                snapshot
                    .remotes
                    .iter()
                    .map(|remote| {
                        (
                            remote.name.to_string().into(),
                            remote.fetch_url.to_string().into(),
                        )
                    })
                    .collect()
            })
    }

    /// The name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The URL field.
    pub fn url_field(&self) -> &Entity<TextInput> {
        &self.url
    }

    /// What stopped the last save.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Whether a save is running (the URL check included).
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Puts remote `name` in the form to edit, or empties the form to add one (`None`).
    pub fn edit(&mut self, name: Option<&str>, cx: &mut Context<'_, Self>) {
        let remote = name.and_then(|name| {
            self.remotes(cx)
                .into_iter()
                .find(|(candidate, _)| candidate.as_ref() == name)
        });
        let (name, url) = remote.clone().unwrap_or_default();
        self.editing = remote.map(|(name, _)| name);
        self.name.update(cx, |field, cx| field.set_text(&name, cx));
        self.url.update(cx, |field, cx| field.set_text(&url, cx));
        self.error = None;
        self.unreachable = false;
        self.remove_armed = false;
        cx.notify();
    }

    /// Saves the form: adds the remote, or renames the edited one and sets its URL. The URL
    /// is checked first unless `anyway`; one git cannot read is refused with its reason and
    /// nothing is written.
    pub fn save(&mut self, anyway: bool, cx: &mut Context<'_, Self>) {
        if self.saving.is_some() {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        let url = self.url.read(cx).text().trim().to_owned();
        let remotes = self.remotes(cx);
        let original = self.editing.as_ref().and_then(|editing| {
            remotes
                .iter()
                .find(|(candidate, _)| candidate == editing)
                .cloned()
        });
        let taken = remotes.iter().any(|(candidate, _)| {
            candidate.as_ref() == name && original.as_ref().is_none_or(|(old, _)| old != candidate)
        });
        let refusal =
            if name.is_empty() || name.contains(char::is_whitespace) || name.starts_with('-') {
                Some("Give the remote a name without spaces")
            } else if taken {
                Some("A remote with that name exists already")
            } else if url.is_empty() {
                Some("Enter the remote's URL")
            } else {
                None
            };
        if let Some(refusal) = refusal {
            self.error = Some(refusal.into());
            cx.notify();
            return;
        }
        let (access, runtime) = network_access(cx);
        let job = git_jobs::network_job("Saving remote", access, runtime, move |job, net| {
            let repository = job.repository();
            let url_changed = original.as_ref().is_none_or(|(_, old)| old.as_ref() != url);
            if !anyway
                && url_changed
                && let RemoteCheck::Unreachable { message } =
                    repository.check_remote_url(&url, net, job.interrupt())?
            {
                return Ok(Saved::Unreachable(message.to_string()));
            }
            match &original {
                None => repository.add_remote(&name, &url)?,
                Some((old, _)) => {
                    if old.as_ref() != name {
                        repository.rename_remote(old, &name)?;
                    }
                    if url_changed {
                        repository.set_remote_url(&name, &url)?;
                    }
                }
            }
            Ok::<_, GitError>(Saved::Done)
        });
        let run = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.saving = Some(cx.spawn(async move |this, cx| {
            let outcome = run.await;
            this.update(cx, |this, cx| {
                this.saving = None;
                match outcome.map(|outcome| outcome.value) {
                    Ok(Saved::Done) => {
                        this.model.update(cx, |model, cx| {
                            model.refresh(RefreshScope::REMOTES | RefreshScope::CONFIG, cx);
                        });
                        this.edit(None, cx);
                    }
                    Ok(Saved::Unreachable(reason)) => {
                        this.unreachable = true;
                        this.error = Some(
                            format!("Couldn't reach that URL, so nothing was saved: {reason}")
                                .into(),
                        );
                    }
                    // The queue reported the failure with git's output.
                    Err(_) => this.error = Some("Couldn't save the remote".into()),
                }
                cx.notify();
            })
            .ok();
        }));
        self.error = None;
        cx.notify();
    }

    /// Whether the tab is asking before it removes the remote being edited.
    pub fn is_asking_to_remove(&self) -> bool {
        self.remove_armed
    }

    /// Takes the removal question away again; nothing is removed.
    pub fn cancel_remove(&mut self, cx: &mut Context<'_, Self>) {
        self.remove_armed = false;
        cx.notify();
    }

    /// Removes the remote being edited: the first call asks (the buttons give way to the
    /// question, with "Cancel" and "Remove remote"), the second removes.
    pub fn remove(&mut self, cx: &mut Context<'_, Self>) {
        let Some(name) = self.editing.clone() else {
            return;
        };
        if !self.remove_armed {
            self.remove_armed = true;
            cx.notify();
            return;
        }
        let target = name.to_string();
        // It deletes the remote's tracking branches: never beside a fetch, which would
        // write them back for a remote that is gone. A quiet auto-fetch gives way.
        let repo = self.model.read(cx).id;
        if let Some(controller) = crate::sync::SyncController::global(cx) {
            controller.update(cx, |controller, cx| {
                controller.stop_background_fetch(repo, cx);
            });
        }
        let job = Job::local(format!("Removing remote {name}"), move |job| {
            job.repository().remove_remote(&target)
        })
        .waits_for_fetch();
        let run = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.saving = Some(cx.spawn(async move |this, cx| {
            let outcome = run.await;
            this.update(cx, |this, cx| {
                this.saving = None;
                if outcome.is_ok() {
                    this.model.update(cx, |model, cx| {
                        model.refresh(RefreshScope::REMOTES | RefreshScope::CONFIG, cx);
                    });
                    this.edit(None, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for RemotesTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let remotes = self.remotes(cx);
        let list = div()
            .debug_selector(|| "repository-remotes".into())
            .flex()
            .flex_col()
            .children(remotes.iter().enumerate().map(|(index, (name, url))| {
                let target = name.clone();
                ListRow::new(("repository-remote", index))
                    .surface(Surface::Raised)
                    .icon(IconName::CloudUpload)
                    .label(name.clone())
                    .code_label()
                    .secondary(url.clone())
                    .secondary_middle()
                    // Focus is in the form's fields, not in the list.
                    .selection(if self.editing.as_ref() == Some(name) {
                        RowSelection::Unfocused
                    } else {
                        RowSelection::None
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.edit(Some(&target), cx)))
            }))
            .children(
                remotes
                    .is_empty()
                    .then(|| super::note("This repository has no remotes yet.", cx)),
            );
        let editing = self.editing.clone();
        let heading = match &editing {
            Some(name) => format!("Edit {name}"),
            None => "Add a remote".to_owned(),
        };
        let saving = self.saving.is_some();
        // The question takes the row's place, so no button changes under the pointer and the
        // one that removes is not where "Remove" was.
        let buttons = if let (Some(name), true) = (&editing, self.remove_armed) {
            div()
                .debug_selector(|| "repository-remote-confirm".into())
                .flex()
                .items_center()
                .gap_2()
                .child(
                    caption(
                        format!(
                            "Remove remote {name}? Its remote-tracking branches are deleted \
                             from this clone. Nothing changes on the server."
                        ),
                        cx,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(
                    Button::new("repository-remote-keep", "Cancel")
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_remove(cx))),
                )
                .child(
                    Button::new("repository-remote-remove-confirm", "Remove remote")
                        .danger()
                        .disabled(saving)
                        .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                )
        } else {
            let mut right = div().flex().items_center().gap_2();
            if editing.is_some() {
                right = right.child(
                    Button::new("repository-remote-new", "New remote")
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.edit(None, cx))),
                );
            }
            if self.unreachable {
                right = right.child(
                    Button::new("repository-remote-save-anyway", "Save anyway")
                        .disabled(saving)
                        .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                );
            }
            right = right.child(
                Button::new(
                    "repository-remote-save",
                    if editing.is_some() {
                        "Save remote"
                    } else {
                        "Add remote"
                    },
                )
                .primary()
                .loading(saving)
                .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
            );
            // Remove sits at the far left, away from Save.
            let remove = editing.is_some().then(|| {
                Button::new("repository-remote-remove", "Remove")
                    .danger()
                    .disabled(saving)
                    .on_click(cx.listener(|this, _, _, cx| this.remove(cx)))
            });
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().flex_none().children(remove))
                .child(right)
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(caption(heading, cx))
                    .child(self.name.clone())
                    .child(self.url.clone())
                    .children(self.error.clone().map(|error| {
                        problem(error, cx).debug_selector(|| "repository-remote-error".into())
                    })),
            )
            .child(buttons)
    }
}
