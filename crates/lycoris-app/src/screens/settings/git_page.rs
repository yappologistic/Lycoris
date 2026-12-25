//! Settings → Git: the identity commits are made with, commit signing and pull behaviour,
//! all read from and written to git's own configuration, plus the default branch name for
//! new repositories (an app setting) and the ref namespaces left out of lists and history
//! (`[git] hidden_refs`: a field that adds one on Enter, and the list with a Remove
//! button per entry; the refs themselves are never touched).
//!
//! The identity lives in the global git configuration; "Use a different identity in
//! `<repository>`" writes `user.name` and `user.email` to the active repository's own
//! configuration instead, through its write queue so the open repository is reopened with
//! the new values. Global reads and writes run on the background executor; a field is saved
//! when it loses focus or on Enter.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, IntoElement as _, Subscription, Task,
    WeakEntity, Window, div,
};
use lycoris_git::{
    ConfigScope, GitEnv, GitError, config_get_global, config_get_global_flag, config_set_global,
};
use lycoris_state::{Job, NewNotice, RepositoryModel};
use lycoris_store::GitSettings;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Segmented, StyledExt as _, TextInput, TextInputEvent, Toggle};

use super::rows::{Item, Row};
use crate::AppState;

/// How commits are signed (`commit.gpgSign` and `gpg.format`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Signing {
    /// Not signed.
    #[default]
    Off,
    /// Signed with an SSH key (`gpg.format = ssh`).
    Ssh,
    /// Signed with GPG (`gpg.format = openpgp`).
    Gpg,
}

/// What `git pull` does (`pull.rebase` and `pull.ff`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pull {
    /// Merge the upstream (git's default).
    #[default]
    Merge,
    /// Rebase onto the upstream (`pull.rebase = true`).
    Rebase,
    /// Only fast-forward (`pull.ff = only`).
    FastForward,
}

/// The git configuration the page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitConfig {
    /// Global `user.name`.
    pub name: Option<String>,
    /// Global `user.email`.
    pub email: Option<String>,
    /// Global commit signing.
    pub signing: Signing,
    /// Global `user.signingKey`.
    pub signing_key: Option<String>,
    /// Global pull behaviour.
    pub pull: Pull,
    /// The active repository's own `user.name`, when it sets one.
    pub local_name: Option<String>,
    /// The active repository's own `user.email`, when it sets one.
    pub local_email: Option<String>,
}

impl GitConfig {
    /// Whether the active repository overrides the global identity.
    pub fn overrides_identity(&self) -> bool {
        self.local_name.is_some() || self.local_email.is_some()
    }
}

/// Which identity field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Email,
    LocalName,
    LocalEmail,
    SigningKey,
    DefaultBranch,
    /// `[merge] tool` in the settings file.
    MergeTool,
    /// `[integrations] diff_tool` in the settings file.
    DiffTool,
    /// A namespace to add to `[git] hidden_refs`.
    HiddenRef,
}

/// Emitted when the configuration finished loading or a write finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitPageChanged;

/// The Git page's state.
pub struct GitPage {
    config: Option<GitConfig>,
    /// The repository `config`'s own identity was read from: what is typed there is saved
    /// there, also when another repository became active meanwhile.
    repository: Option<WeakEntity<RepositoryModel>>,
    name: Entity<TextInput>,
    email: Entity<TextInput>,
    local_name: Entity<TextInput>,
    local_email: Entity<TextInput>,
    signing_key: Entity<TextInput>,
    default_branch: Entity<TextInput>,
    merge_tool: Entity<TextInput>,
    diff_tool: Entity<TextInput>,
    hidden_ref: Entity<TextInput>,
    /// Whether the text last confirmed in `hidden_ref` named no ref namespace.
    hidden_ref_refused: bool,
    load: Option<Task<()>>,
    /// The latest configuration write; each write waits for the one before it.
    writes: Option<Task<()>>,
    /// Fields typed into since they were last saved: a reload (another field's save rewrites
    /// the config, which reloads the page) leaves their text alone.
    typed: Vec<Field>,
    _field_events: Vec<Subscription>,
}

impl std::fmt::Debug for GitPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitPage")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<GitPageChanged> for GitPage {}

impl GitPage {
    /// The page; call [`GitPage::load`] when it is shown.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| TextInput::new(window, cx).placeholder(placeholder))
        };
        let name = field("Your Name", window, cx);
        let email = field("you@example.com", window, cx);
        let local_name = field("Name for this repository", window, cx);
        let local_email = field("Email for this repository", window, cx);
        let signing_key = field("Key or path to a public key", window, cx);
        let default_branch = field("main", window, cx);
        let branch = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .git
            .default_branch
            .clone();
        default_branch.update(cx, |input, cx| input.set_text(&branch, cx));
        let merge_tool = field("None", window, cx);
        let tool = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .merge
            .tool
            .clone();
        merge_tool.update(cx, |input, cx| input.set_text(&tool, cx));
        let diff_tool = field("None", window, cx);
        let tool = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .integrations
            .diff_tool
            .clone();
        diff_tool.update(cx, |input, cx| input.set_text(&tool, cx));
        let hidden_ref = field("refs/…", window, cx);
        let field_events = [
            (&name, Field::Name),
            (&email, Field::Email),
            (&local_name, Field::LocalName),
            (&local_email, Field::LocalEmail),
            (&signing_key, Field::SigningKey),
            (&default_branch, Field::DefaultBranch),
            (&merge_tool, Field::MergeTool),
            (&diff_tool, Field::DiffTool),
            (&hidden_ref, Field::HiddenRef),
        ]
        .into_iter()
        .map(|(input, field)| {
            cx.subscribe(input, move |this, _, event, cx| match event {
                // A namespace is added on Enter only: leaving the field keeps its text.
                TextInputEvent::Confirmed if field == Field::HiddenRef => {
                    this.add_hidden_ref(cx);
                }
                TextInputEvent::Changed if field == Field::HiddenRef => {
                    if this.hidden_ref_refused {
                        this.hidden_ref_refused = false;
                        cx.emit(GitPageChanged);
                    }
                }
                _ if field == Field::HiddenRef => {}
                TextInputEvent::Changed if !this.typed.contains(&field) => {
                    this.typed.push(field);
                }
                TextInputEvent::Blurred | TextInputEvent::Confirmed => {
                    this.typed.retain(|typed| *typed != field);
                    this.save_field(field, cx);
                }
                _ => {}
            })
        })
        .collect();
        Self {
            config: None,
            repository: None,
            name,
            email,
            local_name,
            local_email,
            signing_key,
            default_branch,
            merge_tool,
            diff_tool,
            hidden_ref,
            hidden_ref_refused: false,
            load: None,
            writes: None,
            typed: Vec::new(),
            _field_events: field_events,
        }
    }

    /// The configuration, once read.
    pub fn config(&self) -> Option<&GitConfig> {
        self.config.as_ref()
    }

    /// The global name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The global email field.
    pub fn email_field(&self) -> &Entity<TextInput> {
        &self.email
    }

    /// The active repository's name field, shown while it overrides the identity.
    pub fn local_name_field(&self) -> &Entity<TextInput> {
        &self.local_name
    }

    /// The field that adds a hidden ref namespace on Enter.
    pub fn hidden_ref_field(&self) -> &Entity<TextInput> {
        &self.hidden_ref
    }

    /// Adds the namespace typed in the field to `[git] hidden_refs` and clears the field.
    /// Text that names no namespace ([`GitSettings::hidden_ref_prefix`]) stays, and the row
    /// says what is expected; one already listed, or one past the limit, only clears.
    fn add_hidden_ref(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.hidden_ref.read(cx).text().to_owned();
        if text.trim().is_empty() {
            return;
        }
        let Some(prefix) = GitSettings::hidden_ref_prefix(&text) else {
            self.hidden_ref_refused = true;
            cx.emit(GitPageChanged);
            return;
        };
        self.hidden_ref_refused = false;
        self.hidden_ref
            .update(cx, |input, cx| input.set_text("", cx));
        update_settings(cx, move |settings| {
            let listed = settings.git.hidden_ref_prefixes();
            if !listed.contains(&prefix) && listed.len() < GitSettings::MAX_HIDDEN_REFS {
                settings.git.hidden_refs.push(prefix);
            }
        });
        cx.emit(GitPageChanged);
    }

    /// Reads the configuration in the background (global, and the active repository's). An
    /// identity still being typed for the repository shown until now is saved there first.
    pub fn load(&mut self, cx: &mut Context<'_, Self>) {
        let env = git_env(cx);
        let model = active_model(cx);
        let shown = model.as_ref().map(Entity::downgrade);
        if self.repository != shown {
            for field in [Field::LocalName, Field::LocalEmail] {
                if self.typed.contains(&field) {
                    self.typed.retain(|typed| *typed != field);
                    self.save_field(field, cx);
                }
            }
        }
        let repository = model.and_then(|model| model.read(cx).repository().cloned());
        let read = cx.background_spawn(async move {
            let global = |key: &str| config_get_global(key, &env).ok().flatten();
            // As git reads them: a bare `gpgsign` is on, not empty.
            let flag = |key: &str| config_get_global_flag(key, &env).ok().flatten();
            let local = |key: &str| {
                repository
                    .as_ref()
                    .and_then(|repository| repository.config_get(key, ConfigScope::Local).ok())
                    .flatten()
            };
            GitConfig {
                name: global("user.name"),
                email: global("user.email"),
                signing: signing_of(
                    flag("commit.gpgsign").as_deref(),
                    global("gpg.format").as_deref(),
                ),
                signing_key: global("user.signingkey"),
                pull: pull_of(flag("pull.rebase").as_deref(), global("pull.ff").as_deref()),
                local_name: local("user.name"),
                local_email: local("user.email"),
            }
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let config = read.await;
            let _ = this.update(cx, |this, cx| {
                this.repository = shown;
                this.loaded(config, cx);
            });
        }));
    }

    fn loaded(&mut self, config: GitConfig, cx: &mut Context<'_, Self>) {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        for (field, input, value) in [
            (Field::Name, &self.name, text(&config.name)),
            (Field::Email, &self.email, text(&config.email)),
            (Field::LocalName, &self.local_name, text(&config.local_name)),
            (
                Field::LocalEmail,
                &self.local_email,
                text(&config.local_email),
            ),
            (
                Field::SigningKey,
                &self.signing_key,
                text(&config.signing_key),
            ),
        ] {
            if !self.typed.contains(&field) {
                input.update(cx, |input, cx| input.set_text(&value, cx));
            }
        }
        self.config = Some(config);
        cx.emit(GitPageChanged);
        cx.notify();
    }

    /// Saves the field when its text differs from what was read.
    fn save_field(&mut self, field: Field, cx: &mut Context<'_, Self>) {
        let input = match field {
            Field::Name => &self.name,
            Field::Email => &self.email,
            Field::LocalName => &self.local_name,
            Field::LocalEmail => &self.local_email,
            Field::SigningKey => &self.signing_key,
            Field::DefaultBranch => &self.default_branch,
            Field::MergeTool => &self.merge_tool,
            Field::DiffTool => &self.diff_tool,
            Field::HiddenRef => return,
        };
        let text = input.read(cx).text().trim().to_owned();
        if field == Field::DefaultBranch {
            if !text.is_empty() {
                update_settings(cx, move |settings| settings.git.default_branch = text);
            }
            return;
        }
        if field == Field::MergeTool {
            // Empty is a choice too: no tool offered.
            update_settings(cx, move |settings| settings.merge.tool = text);
            return;
        }
        if field == Field::DiffTool {
            update_settings(cx, move |settings| settings.integrations.diff_tool = text);
            return;
        }
        let Some(config) = self.config.as_mut() else {
            return;
        };
        let value = (!text.is_empty()).then_some(text);
        let (slot, key, local) = match field {
            Field::Name => (&mut config.name, "user.name", false),
            Field::Email => (&mut config.email, "user.email", false),
            Field::LocalName => (&mut config.local_name, "user.name", true),
            Field::LocalEmail => (&mut config.local_email, "user.email", true),
            Field::SigningKey => (&mut config.signing_key, "user.signingkey", false),
            Field::DefaultBranch | Field::MergeTool | Field::DiffTool | Field::HiddenRef => {
                return;
            }
        };
        if *slot == value {
            return;
        }
        slot.clone_from(&value);
        if local {
            self.write_local(vec![(key, value)], cx);
        } else {
            self.write_global(vec![(key, value)], cx);
        }
    }

    /// Writes `entries` to the global configuration in the background, after the writes
    /// queued before it.
    fn write_global(
        &mut self,
        entries: Vec<(&'static str, Option<String>)>,
        cx: &mut Context<'_, Self>,
    ) {
        let env = git_env(cx);
        let previous = self.writes.take();
        self.writes = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let written = cx
                .background_spawn(async move {
                    entries
                        .iter()
                        .try_for_each(|(key, value)| config_set_global(key, value.as_deref(), &env))
                })
                .await;
            if let Err(error) = written {
                report_failure(&error, cx);
                // Show what the file holds now.
                let _ = this.update(cx, Self::load);
            }
            let _ = this.update(cx, |_, cx| cx.emit(GitPageChanged));
        }));
    }

    /// Writes `entries` to the configuration of the repository shown through its write queue,
    /// which reopens the repository afterwards and reports failures itself.
    fn write_local(
        &mut self,
        entries: Vec<(&'static str, Option<String>)>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.repository.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let job = Job::local("Saving the repository's identity", move |job| {
            entries.iter().try_for_each(|(key, value)| {
                job.repository()
                    .config_set(key, value.as_deref(), ConfigScope::Local)
            })
        });
        let queued = model.update(cx, |model, cx| model.enqueue(job, cx));
        let previous = self.writes.take();
        self.writes = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let _ = queued.await;
            let _ = this.update(cx, |_, cx| cx.emit(GitPageChanged));
        }));
    }

    /// Sets commit signing.
    pub fn set_signing(&mut self, signing: Signing, cx: &mut Context<'_, Self>) {
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.signing == signing {
            return;
        }
        config.signing = signing;
        let entries = match signing {
            Signing::Off => vec![("commit.gpgsign", Some("false".to_owned()))],
            Signing::Ssh => vec![
                ("commit.gpgsign", Some("true".to_owned())),
                ("gpg.format", Some("ssh".to_owned())),
            ],
            Signing::Gpg => vec![
                ("commit.gpgsign", Some("true".to_owned())),
                ("gpg.format", Some("openpgp".to_owned())),
            ],
        };
        self.write_global(entries, cx);
        cx.notify();
    }

    /// Sets the pull behaviour.
    pub fn set_pull(&mut self, pull: Pull, cx: &mut Context<'_, Self>) {
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.pull == pull {
            return;
        }
        config.pull = pull;
        let entries = match pull {
            Pull::Merge => vec![("pull.rebase", Some("false".to_owned())), ("pull.ff", None)],
            Pull::Rebase => vec![("pull.rebase", Some("true".to_owned())), ("pull.ff", None)],
            Pull::FastForward => vec![("pull.ff", Some("only".to_owned())), ("pull.rebase", None)],
        };
        self.write_global(entries, cx);
        cx.notify();
    }

    /// Turns the active repository's own identity on (starting from the global one) or off
    /// (removing it from the repository's configuration).
    pub fn set_identity_override(&mut self, on: bool, cx: &mut Context<'_, Self>) {
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.overrides_identity() == on {
            return;
        }
        let entries = if on {
            let name = config.name.clone().filter(|name| !name.is_empty());
            let email = config.email.clone().filter(|email| !email.is_empty());
            // With no global identity to start from, the fields show empty for the user to
            // fill in; nothing is written until they do.
            config.local_name = Some(name.clone().unwrap_or_default());
            config.local_email = Some(email.clone().unwrap_or_default());
            [("user.name", name), ("user.email", email)]
                .into_iter()
                .filter(|(_, value)| value.is_some())
                .collect()
        } else {
            config.local_name = None;
            config.local_email = None;
            vec![("user.name", None), ("user.email", None)]
        };
        let local_name = config.local_name.clone().unwrap_or_default();
        let local_email = config.local_email.clone().unwrap_or_default();
        self.local_name
            .update(cx, |input, cx| input.set_text(&local_name, cx));
        self.local_email
            .update(cx, |input, cx| input.set_text(&local_email, cx));
        if !entries.is_empty() {
            self.write_local(entries, cx);
        }
        cx.notify();
    }

    /// The page's rows.
    pub(crate) fn items(page: &Entity<GitPage>, cx: &App) -> Vec<Item> {
        let this = page.read(cx);
        let config = this.config.clone().unwrap_or_default();
        let shown = this.repository.as_ref().and_then(WeakEntity::upgrade);
        let repository = shown.or_else(|| active_model(cx)).and_then(|model| {
            let model = model.read(cx);
            model
                .repository()
                .and_then(|repository| repository.work_dir().file_name())
                .map(|name| name.to_string_lossy().into_owned())
        });
        let mut items = vec![
            Item::Section("Identity"),
            Row::new("git-name", "Name", field(&this.name))
                .hint("Used for commits in every repository")
                .keywords("identity user.name author")
                .into(),
            Row::new("git-email", "Email", field(&this.email))
                .hint("Use the address GitHub knows to link commits to you")
                .keywords("identity user.email author")
                .into(),
        ];
        if let Some(repository) = repository {
            let toggle_page = page.clone();
            items.push(
                Row::new(
                    "git-identity-override",
                    format!("Use a different identity in {repository}"),
                    Toggle::new("git-identity-override-toggle", config.overrides_identity())
                        .on_change(move |on, _, cx| {
                            toggle_page.update(cx, |page, cx| page.set_identity_override(on, cx));
                        }),
                )
                .hint("Saved in the repository's own configuration")
                .keywords("identity per-repository local override")
                .into(),
            );
            if config.overrides_identity() {
                items.push(
                    Row::new(
                        "git-local-name",
                        "Name in this repository",
                        field(&this.local_name),
                    )
                    .keywords("identity local")
                    .into(),
                );
                items.push(
                    Row::new(
                        "git-local-email",
                        "Email in this repository",
                        field(&this.local_email),
                    )
                    .keywords("identity local")
                    .into(),
                );
            }
        }
        let signing_page = page.clone();
        items.push(Item::Section("Commits"));
        items.push(
            Row::new(
                "git-signing",
                "Sign commits",
                Segmented::new("git-signing-mode")
                    .segment("Off")
                    .segment("SSH")
                    .segment("GPG")
                    .selected(match config.signing {
                        Signing::Off => 0,
                        Signing::Ssh => 1,
                        Signing::Gpg => 2,
                    })
                    .on_select(move |index, _, cx| {
                        let signing = match index {
                            1 => Signing::Ssh,
                            2 => Signing::Gpg,
                            _ => Signing::Off,
                        };
                        signing_page.update(cx, |page, cx| page.set_signing(signing, cx));
                    }),
            )
            .hint("commit.gpgSign and gpg.format")
            .keywords("signature gpg ssh verified")
            .into(),
        );
        if config.signing != Signing::Off {
            items.push(
                Row::new("git-signing-key", "Signing key", field(&this.signing_key))
                    .hint(match config.signing {
                        Signing::Ssh => "A public key file, or the key itself",
                        _ => "A key ID; empty uses the key matching your email",
                    })
                    .keywords("user.signingkey gpg ssh")
                    .into(),
            );
        }
        items.push(
            Row::new(
                "git-default-branch",
                "Default branch name",
                field(&this.default_branch),
            )
            .hint("For repositories you create in Lycoris")
            .keywords("init main master")
            .into(),
        );
        let pull_page = page.clone();
        items.push(
            Row::new(
                "git-pull",
                "When pulling",
                Segmented::new("git-pull-mode")
                    .segment("Merge")
                    .segment("Rebase")
                    .segment("Fast-forward only")
                    .selected(match config.pull {
                        Pull::Merge => 0,
                        Pull::Rebase => 1,
                        Pull::FastForward => 2,
                    })
                    .on_select(move |index, _, cx| {
                        let pull = match index {
                            1 => Pull::Rebase,
                            2 => Pull::FastForward,
                            _ => Pull::Merge,
                        };
                        pull_page.update(cx, |page, cx| page.set_pull(pull, cx));
                    }),
            )
            .hint("pull.rebase and pull.ff")
            .keywords("pull rebase merge fast-forward ff")
            .into(),
        );
        items.push(
            Row::new("git-merge-tool", "Merge tool", field(&this.merge_tool))
                .hint("Offered for conflicted files: a tool git knows, such as meld or kdiff3")
                .keywords("mergetool conflict resolve meld kdiff3 external")
                .into(),
        );
        items.push(
            Row::new("git-diff-tool", "Diff tool", field(&this.diff_tool))
                .hint("Offered for a file's diff: a tool git knows, such as meld or kdiff3")
                .keywords("difftool compare meld kdiff3 external")
                .into(),
        );
        items.push(Item::Section("Hidden refs"));
        items.push(
            Row::new(
                "git-hidden-ref-add",
                "Hide refs under",
                field(&this.hidden_ref),
            )
            .hint(if this.hidden_ref_refused {
                HIDDEN_REF_REFUSED
            } else {
                HIDDEN_REFS_HINT
            })
            .keywords(HIDDEN_REFS_KEYWORDS)
            .into(),
        );
        let hidden = hidden_refs(cx);
        if !hidden.is_empty() {
            items.push(Item::Block {
                keywords: HIDDEN_REFS_KEYWORDS,
                element: hidden_ref_list(&hidden, cx),
            });
        }
        if hidden != GitSettings::default().hidden_ref_prefixes() {
            items.push(
                Row::new(
                    "git-hidden-refs-reset",
                    "Default namespaces",
                    Button::new("git-hidden-refs-reset-button", "Restore").on_click(|_, _, cx| {
                        update_settings(cx, |settings| {
                            settings.git.hidden_refs = GitSettings::default().hidden_refs;
                        });
                    }),
                )
                .hint("Hide only what other tools and Lycoris keep for themselves")
                .keywords(HIDDEN_REFS_KEYWORDS)
                .into(),
            );
        }
        // `[git] update_from_default`.
        items.push(Item::Section("Update from default branch"));
        items.push(
            Row::new(
                "git-update-from-default",
                "Bring the default branch in by",
                Segmented::new("git-update-from-default-mode")
                    .segment("Pull setting")
                    .segment("Merge")
                    .segment("Rebase")
                    .selected(
                        match AppState::global(cx)
                            .settings
                            .read(cx)
                            .settings()
                            .git
                            .update_from_default
                        {
                            lycoris_store::UpdateFromDefault::Follow => 0,
                            lycoris_store::UpdateFromDefault::Merge => 1,
                            lycoris_store::UpdateFromDefault::Rebase => 2,
                        },
                    )
                    .on_select(|index, _, cx| {
                        let mode = match index {
                            1 => lycoris_store::UpdateFromDefault::Merge,
                            2 => lycoris_store::UpdateFromDefault::Rebase,
                            _ => lycoris_store::UpdateFromDefault::Follow,
                        };
                        update_settings(cx, |settings| {
                            settings.git.update_from_default = mode;
                        });
                    }),
            )
            .hint("Pull setting follows \"When pulling\" above: rebase when it rebases, else merge")
            .keywords("update default branch main upstream merge rebase sync")
            .into(),
        );
        items
    }
}

/// What the "Hide refs under" row says.
const HIDDEN_REFS_HINT: &str = "Refs under these names stay out of branch lists and history. Press Enter to add one; the refs are never changed";
/// What it says after text that names no namespace.
const HIDDEN_REF_REFUSED: &str =
    "Type a ref namespace that starts with refs/, such as refs/wip/ or refs/heads/scratch/";
/// Words the settings search finds the hidden-ref rows by.
const HIDDEN_REFS_KEYWORDS: &str = "hidden refs namespace hide branches tags history refs/";

/// The namespaces `[git] hidden_refs` hides, as the repositories use them.
fn hidden_refs(cx: &App) -> Vec<String> {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .git
        .hidden_ref_prefixes()
}

/// The hidden namespaces, one line each: the name in the code font and a Remove button
/// (`git-hidden-ref-remove-<n>`; the line's selector carries the name).
fn hidden_ref_list(hidden: &[String], cx: &App) -> gpui::AnyElement {
    use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    div()
        .flex()
        .flex_col()
        .children(hidden.iter().enumerate().map(|(index, prefix)| {
            let selector = format!("git-hidden-ref {prefix}");
            let removed = prefix.clone();
            div()
                .id(("git-hidden-ref", index))
                .debug_selector(move || selector)
                .flex()
                .items_center()
                .gap_4()
                .min_h(lycoris_theme::metrics::SETTINGS_ROW_MIN_HEIGHT)
                .ml_6()
                .border_t(lycoris_theme::metrics::HAIRLINE)
                .border_color(colors.border_subtle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(typography.code_md())
                        .text_color(colors.text_secondary)
                        .child(prefix.clone()),
                )
                .child(
                    Button::new(("git-hidden-ref-remove", index), "Remove")
                        .ghost()
                        .on_click(move |_, _, cx| {
                            let removed = removed.clone();
                            update_settings(cx, move |settings| {
                                // Only this namespace goes; entries the list skips (hand
                                // written, invalid) stay in the file as they are.
                                settings.git.hidden_refs.retain(|entry| {
                                    GitSettings::hidden_ref_prefix(entry).as_ref() != Some(&removed)
                                });
                            });
                        }),
                )
        }))
        .into_any_element()
}

/// A text field sized like the other controls.
fn field(input: &Entity<TextInput>) -> impl gpui::IntoElement {
    use gpui::{ParentElement as _, Styled as _};
    div()
        .w(lycoris_theme::metrics::SETTINGS_CONTROL_WIDTH)
        .child(input.clone())
        .into_any_element()
}

/// Signing from `commit.gpgSign` and `gpg.format`.
fn signing_of(sign: Option<&str>, format: Option<&str>) -> Signing {
    if !sign.is_some_and(is_true) {
        return Signing::Off;
    }
    match format.map(str::to_ascii_lowercase).as_deref() {
        Some("ssh") => Signing::Ssh,
        _ => Signing::Gpg,
    }
}

/// Pull behaviour from `pull.rebase` and `pull.ff`.
fn pull_of(rebase: Option<&str>, ff: Option<&str>) -> Pull {
    if ff.is_some_and(|ff| ff.eq_ignore_ascii_case("only")) {
        Pull::FastForward
    } else if rebase.is_some_and(|rebase| {
        is_true(rebase) || ["merges", "interactive", "i", "m"].contains(&rebase)
    }) {
        Pull::Rebase
    } else {
        Pull::Merge
    }
}

/// git's boolean truth: `true`, `yes`, `on`, `1`.
fn is_true(value: &str) -> bool {
    ["true", "yes", "on", "1"].contains(&value.trim().to_ascii_lowercase().as_str())
}

/// Posts a failed global configuration write.
fn report_failure(error: &GitError, cx: &mut gpui::AsyncApp) {
    cx.update(|cx| {
        let notices = AppState::global(cx).notices.clone();
        notices.update(cx, |notices, cx| {
            notices.post(
                NewNotice::error("Couldn't save the git setting").caused_by(error),
                cx,
            );
        });
    });
}

fn git_env(cx: &App) -> GitEnv {
    AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .options
        .env
        .clone()
}

fn active_model(cx: &App) -> Option<Entity<RepositoryModel>> {
    AppState::global(cx).workspace.read(cx).active(cx).cloned()
}

fn update_settings(cx: &mut App, change: impl FnOnce(&mut lycoris_store::Settings)) {
    let settings = AppState::global(cx).settings.clone();
    settings.update(cx, |settings, cx| settings.update(change, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_reads_gpgsign_and_format() {
        assert_eq!(signing_of(None, Some("ssh")), Signing::Off);
        assert_eq!(signing_of(Some("false"), Some("ssh")), Signing::Off);
        assert_eq!(signing_of(Some("true"), Some("ssh")), Signing::Ssh);
        assert_eq!(signing_of(Some("yes"), None), Signing::Gpg);
        assert_eq!(signing_of(Some("1"), Some("x509")), Signing::Gpg);
    }

    #[test]
    fn pull_reads_rebase_and_ff() {
        assert_eq!(pull_of(None, None), Pull::Merge);
        assert_eq!(pull_of(Some("false"), None), Pull::Merge);
        assert_eq!(pull_of(Some("true"), None), Pull::Rebase);
        assert_eq!(pull_of(Some("merges"), None), Pull::Rebase);
        assert_eq!(pull_of(Some("true"), Some("only")), Pull::FastForward);
        assert_eq!(pull_of(None, Some("Only")), Pull::FastForward);
    }
}
