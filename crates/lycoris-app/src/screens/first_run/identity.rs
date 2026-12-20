//! Step 2 of the first run: the commit identity (`user.name` and `user.email` in the global
//! git configuration).
//!
//! The fields are read from `git config --global` in the background and written back when a
//! field loses focus (or Enter is pressed), only if its value changed. An empty field removes
//! the key. Until both are set, step 3 stays disabled: git refuses to commit without them.

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Task, Window};
use lycoris_git::{GitEnv, GitError, config_get_global, config_set_global};
use lycoris_state::NewNotice;
use lycoris_ui::{TextInput, TextInputEvent};

use crate::AppState;

/// The two keys, in field order.
const NAME: &str = "user.name";
const EMAIL: &str = "user.email";

/// Where reading the identity stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdentityState {
    /// `git config` is being read.
    Loading,
    /// Read: whether either key was set before.
    Loaded {
        /// The global configuration held a name or an email.
        found: bool,
    },
}

/// The identity changed (a write finished), so the step can re-check completeness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IdentityChanged;

/// The identity fields and their stored values.
pub(crate) struct Identity {
    env: GitEnv,
    pub(crate) name: Entity<TextInput>,
    pub(crate) email: Entity<TextInput>,
    /// What the configuration holds, as last read or written.
    stored: [Option<String>; 2],
    state: IdentityState,
    read: Option<Task<()>>,
    writes: [Option<Task<()>>; 2],
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<IdentityChanged> for Identity {}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("state", &self.state)
            .field("stored", &self.stored)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// The fields, filled from the global configuration once it is read.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let env = AppState::global(cx)
            .workspace
            .read(cx)
            .services()
            .options
            .env
            .clone();
        let name = cx.new(|cx| TextInput::new(window, cx).placeholder("Full name"));
        let email = cx.new(|cx| TextInput::new(window, cx).placeholder("you@example.com"));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, |identity, _, event, _, cx| {
                identity.on_field_event(0, event, cx);
            }),
            cx.subscribe_in(&email, window, |identity, _, event, _, cx| {
                identity.on_field_event(1, event, cx);
            }),
        ];
        let mut identity = Identity {
            env,
            name,
            email,
            stored: [None, None],
            state: IdentityState::Loading,
            read: None,
            writes: [None, None],
            _subscriptions: subscriptions,
        };
        identity.load(cx);
        identity
    }

    /// Where reading stands.
    pub(crate) fn state(&self) -> IdentityState {
        self.state
    }

    /// Whether both the name and the email are stored.
    pub(crate) fn is_complete(&self) -> bool {
        self.stored.iter().all(|value| {
            value
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        })
    }

    fn load(&mut self, cx: &mut Context<'_, Self>) {
        let env = self.env.clone();
        let read = cx.background_spawn(async move {
            let name = config_get_global(NAME, &env)?;
            let email = config_get_global(EMAIL, &env)?;
            Ok::<_, GitError>([name, email])
        });
        self.read = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |identity, cx| identity.loaded(result, cx));
        }));
    }

    fn loaded(
        &mut self,
        result: Result<[Option<String>; 2], GitError>,
        cx: &mut Context<'_, Self>,
    ) {
        let values = match result {
            Ok(values) => values,
            Err(error) => {
                // The fields start empty; saving them reports whether git can write there.
                post_error("Couldn't read your commit identity", &error, cx);
                [None, None]
            }
        };
        let found = values.iter().any(Option::is_some);
        for (field, value) in [&self.name, &self.email].into_iter().zip(&values) {
            let text = value.clone().unwrap_or_default();
            field.update(cx, |field, cx| field.set_text(&text, cx));
        }
        self.stored = values;
        self.state = IdentityState::Loaded { found };
        cx.emit(IdentityChanged);
        cx.notify();
    }

    fn on_field_event(&mut self, index: usize, event: &TextInputEvent, cx: &mut Context<'_, Self>) {
        match event {
            TextInputEvent::Blurred | TextInputEvent::Confirmed => self.save(index, cx),
            TextInputEvent::Changed => {
                let field = self.field(index).clone();
                field.update(cx, |field, cx| field.set_error(None, cx));
            }
            TextInputEvent::Cancelled | TextInputEvent::Focused => {}
        }
    }

    fn field(&self, index: usize) -> &Entity<TextInput> {
        if index == 0 { &self.name } else { &self.email }
    }

    /// Writes field `index` to the global configuration when it changed.
    pub(crate) fn save(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.state == IdentityState::Loading {
            return;
        }
        let field = self.field(index).clone();
        let text = field.read(cx).text().trim().to_owned();
        let value = (!text.is_empty()).then_some(text);
        let Some(stored) = self.stored.get(index) else {
            return;
        };
        if *stored == value {
            return;
        }
        let key = if index == 0 { NAME } else { EMAIL };
        let env = self.env.clone();
        let written = value.clone();
        let write =
            cx.background_spawn(async move { config_set_global(key, written.as_deref(), &env) });
        let task = cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |identity, cx| match result {
                Ok(()) => {
                    if let Some(stored) = identity.stored.get_mut(index) {
                        *stored = value;
                    }
                    cx.emit(IdentityChanged);
                    cx.notify();
                }
                Err(error) => {
                    field.update(cx, |field, cx| {
                        field.set_error(Some("Couldn't save to ~/.gitconfig".into()), cx);
                    });
                    post_error("Couldn't save your commit identity", &error, cx);
                }
            });
        });
        if let Some(slot) = self.writes.get_mut(index) {
            *slot = Some(task);
        }
    }
}

fn post_error(title: &'static str, error: &GitError, cx: &mut App) {
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        notices.post(NewNotice::error(title).caused_by(error), cx);
    });
}
