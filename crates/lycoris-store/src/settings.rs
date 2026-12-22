//! The typed shape of `settings.toml`.
//!
//! Every struct has `#[serde(default)]`, so a missing key or section takes its default and a
//! file written by an older version still loads. Field names equal the TOML keys and enums
//! serialize lowercase. Keys this version does not know are kept in a private table per
//! section and written back on save, so a newer version's settings survive a round trip
//! through an older one. Loading and saving live in `settings_file`.

mod user_commands;

use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use user_commands::{UserCommand, UserCommandProblem, UserCommands};

/// The settings file format version this build writes.
pub const SETTINGS_VERSION: u32 = 1;

/// The whole settings file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Format version of the file ([`SETTINGS_VERSION`]); a newer value loads with a warning.
    pub version: u32,
    /// Theme, fonts and sizes.
    pub appearance: AppearanceSettings,
    /// App-side git preferences. The commit identity is git config, not stored here.
    pub git: GitSettings,
    /// Staging and switching behaviour, background fetch.
    pub behaviour: BehaviourSettings,
    /// How diffs are shown.
    pub diff: DiffSettings,
    /// External editor and terminal.
    pub integrations: IntegrationSettings,
    /// GitHub hosts and their OAuth configuration.
    pub github: GitHubSettings,
    /// Which inbox events raise a desktop notification.
    pub notifications: NotificationSettings,
    /// The external merge tool.
    pub merge: MergeSettings,
    /// Attaching images and videos to comments.
    pub uploads: UploadSettings,
    /// Running without a window, and starting at login.
    pub background: BackgroundSettings,
    /// Writing commit messages.
    pub commit: CommitSettings,
    /// Where new worktrees go.
    pub worktrees: WorktreeSettings,
    /// The user's own palette commands, left out of the file while there are none.
    #[serde(skip_serializing_if = "UserCommands::is_empty")]
    pub commands: UserCommands,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: SETTINGS_VERSION,
            appearance: AppearanceSettings::default(),
            git: GitSettings::default(),
            behaviour: BehaviourSettings::default(),
            diff: DiffSettings::default(),
            integrations: IntegrationSettings::default(),
            github: GitHubSettings::default(),
            notifications: NotificationSettings::default(),
            merge: MergeSettings::default(),
            uploads: UploadSettings::default(),
            background: BackgroundSettings::default(),
            commit: CommitSettings::default(),
            worktrees: WorktreeSettings::default(),
            commands: UserCommands::default(),
            unknown: toml::Table::new(),
        }
    }
}

impl Settings {
    /// Dotted paths of every key this version does not know (`appearance.cursor`,
    /// `github.hosts[0].proxy`), in file order per section. They are kept on save.
    pub fn unknown_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        push_unknown(&mut keys, "", &self.unknown);
        push_unknown(&mut keys, "appearance.", &self.appearance.unknown);
        push_unknown(&mut keys, "git.", &self.git.unknown);
        push_unknown(&mut keys, "behaviour.", &self.behaviour.unknown);
        push_unknown(&mut keys, "diff.", &self.diff.unknown);
        push_unknown(&mut keys, "integrations.", &self.integrations.unknown);
        push_unknown(&mut keys, "github.", &self.github.unknown);
        push_unknown(&mut keys, "notifications.", &self.notifications.unknown);
        push_unknown(&mut keys, "merge.", &self.merge.unknown);
        push_unknown(&mut keys, "uploads.", &self.uploads.unknown);
        push_unknown(&mut keys, "background.", &self.background.unknown);
        push_unknown(&mut keys, "commit.", &self.commit.unknown);
        push_unknown(&mut keys, "worktrees.", &self.worktrees.unknown);
        for (index, host) in self.github.hosts.iter().enumerate() {
            push_unknown(&mut keys, &format!("github.hosts[{index}]."), &host.unknown);
        }
        for (index, query) in self.github.saved_queries.iter().enumerate() {
            push_unknown(
                &mut keys,
                &format!("github.saved_queries[{index}]."),
                &query.unknown,
            );
        }
        for (index, view) in self.github.saved_views.iter().enumerate() {
            push_unknown(
                &mut keys,
                &format!("github.saved_views[{index}]."),
                &view.unknown,
            );
        }
        keys
    }
}

fn push_unknown(keys: &mut Vec<String>, prefix: &str, table: &toml::Table) {
    keys.extend(table.keys().map(|key| format!("{prefix}{key}")));
}

/// `[appearance]`: applied live by the app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, one per key of the settings file"
)]
pub struct AppearanceSettings {
    /// Light, dark, or follow the desktop.
    pub theme: ThemeSetting,
    /// Interface font.
    pub ui_font: FontChoice,
    /// Interface text size in points, within [`Self::UI_SIZE_RANGE`].
    pub ui_size: f32,
    /// Font for diffs and code.
    pub code_font: FontChoice,
    /// Rendered code size in points, within [`Self::CODE_SIZE_RANGE`].
    pub code_size: f32,
    /// Programming ligatures in code outside diffs.
    pub ligatures: bool,
    /// Ligatures inside diffs too (only when `ligatures` is also on).
    pub ligatures_in_diffs: bool,
    /// Diff colours without red and green.
    pub colorblind_diffs: bool,
    /// The colour of selections, focus rings, checkboxes and links. `Azure`, the default,
    /// is the theme's designed accent: azure for Lycoris's own themes, a named theme's own
    /// accent otherwise.
    pub accent: AccentSetting,
    /// The colour theme used while the appearance is dark: [`Self::LYCORIS_THEME`] or a
    /// named theme's key (`"dracula"`, `"tokyo-night"`; the theme crate's `ThemeId::key`
    /// lists them). A key this version does not know, such as a theme added later, is kept
    /// and shows Lycoris's own theme.
    pub dark_theme: String,
    /// The colour theme used while the appearance is light, as [`Self::dark_theme`]
    /// (`"github-light"`, `"solarized-light"`).
    pub light_theme: String,
    /// How tall rows, panel headers and diff lines are. Files written by 0.1.0 carry
    /// `density = "default"`; their value is read.
    pub density: DensitySetting,
    /// How a time is written in lists and conversations: as an age, as a date, or both.
    pub dates: DateSetting,
    /// Underline links in comment and description text, so they do not rely on colour alone.
    pub underline_links: bool,
    /// Group the digits of counts (tab counts, badges, diffstats) in threes: `12,480`.
    pub thousands_separator: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl AppearanceSettings {
    /// The key of Lycoris's own themes, the default for both appearances.
    pub const LYCORIS_THEME: &'static str = "lycoris";

    /// Allowed interface sizes; out-of-range values are clamped on load (zoom uses the same
    /// bounds).
    pub const UI_SIZE_RANGE: RangeInclusive<f32> = 12.0..=16.0;
    /// Allowed code sizes; out-of-range values are clamped on load.
    pub const CODE_SIZE_RANGE: RangeInclusive<f32> = 11.0..=18.0;
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        AppearanceSettings {
            theme: ThemeSetting::System,
            ui_font: FontChoice::Bundled,
            ui_size: 13.0,
            code_font: FontChoice::Bundled,
            code_size: 12.5,
            ligatures: false,
            ligatures_in_diffs: false,
            colorblind_diffs: false,
            accent: AccentSetting::Azure,
            dark_theme: Self::LYCORIS_THEME.to_owned(),
            light_theme: Self::LYCORIS_THEME.to_owned(),
            density: DensitySetting::Default,
            dates: DateSetting::Relative,
            underline_links: false,
            thousands_separator: false,
            unknown: toml::Table::new(),
        }
    }
}

/// `appearance.theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeSetting {
    /// Follow the desktop's light or dark preference.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// `appearance.density`: how much room rows take (the theme crate's `Density` has the sizes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DensitySetting {
    /// More rows on screen.
    Compact,
    /// The designed density.
    #[default]
    Default,
    /// More air around rows.
    Comfortable,
}

/// `appearance.dates`: how a time is written wherever the app shows one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DateSetting {
    /// As an age ("3 hours ago", "3h"); the exact time is in the tooltip.
    #[default]
    Relative,
    /// As a date and time ("5 Dec 2026, 14:03").
    Absolute,
    /// The date followed by the age.
    Both,
}

/// `appearance.accent`: one of the curated accent colours, or the desktop's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccentSetting {
    /// The designed blue.
    #[default]
    Azure,
    /// Blue-green.
    Teal,
    /// Deep blue towards violet.
    Indigo,
    /// Rose pink.
    Pink,
    /// Warm orange.
    Orange,
    /// Grey-blue, nearly neutral.
    Slate,
    /// The desktop's accent colour (the `org.freedesktop.appearance` `accent-color`
    /// portal setting), azure while the desktop has none.
    Desktop,
}

/// A font setting. In TOML: `"bundled"`, `"desktop"`, or any other string naming a family.
/// An empty string reads as `Bundled`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FontChoice {
    /// The font shipped with the app (Inter for the interface, JetBrains Mono for code).
    #[default]
    Bundled,
    /// The desktop's configured font, read from the Settings portal.
    Desktop,
    /// An installed font family by name; the bundled font renders when it is missing.
    Family(String),
}

impl FontChoice {
    const BUNDLED: &'static str = "bundled";
    const DESKTOP: &'static str = "desktop";

    fn as_str(&self) -> &str {
        match self {
            FontChoice::Bundled => Self::BUNDLED,
            FontChoice::Desktop => Self::DESKTOP,
            FontChoice::Family(family) => family,
        }
    }
}

impl From<&str> for FontChoice {
    fn from(value: &str) -> Self {
        match value.trim() {
            "" | FontChoice::BUNDLED => FontChoice::Bundled,
            FontChoice::DESKTOP => FontChoice::Desktop,
            family => FontChoice::Family(family.to_owned()),
        }
    }
}

impl Serialize for FontChoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FontChoice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FontChoiceVisitor;
        impl Visitor<'_> for FontChoiceVisitor {
            type Value = FontChoice;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"bundled\", \"desktop\" or a font family name")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<FontChoice, E> {
                Ok(FontChoice::from(value))
            }
        }
        deserializer.deserialize_str(FontChoiceVisitor)
    }
}

/// `[git]`: app-side git preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitSettings {
    /// Branch name for new repositories.
    pub default_branch: String,
    /// Folder offered for clones; updated to the last folder used. A leading `~/` means the
    /// home directory (see [`GitSettings::clone_folder_path`]).
    pub clone_folder: String,
    /// Ref namespaces kept out of branch lists, history and decorations: full-name
    /// prefixes such as `refs/wip/` or `refs/heads/scratch/`. The refs themselves are never
    /// touched. Defaults to [`Self::DEFAULT_HIDDEN_REFS`]; an empty list hides nothing.
    pub hidden_refs: Vec<String>,
    /// How "Update from default branch" brings the default branch into the current one.
    pub update_from_default: UpdateFromDefault,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// `git.update_from_default`: how "Update from default branch" integrates the
/// default branch after fetching it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateFromDefault {
    /// As a pull would: rebase when git's `pull.rebase` is on, else merge.
    #[default]
    Follow,
    /// Merge the default branch into the current one.
    Merge,
    /// Rebase the current branch onto the default branch.
    Rebase,
}

impl Default for GitSettings {
    fn default() -> Self {
        GitSettings {
            default_branch: "main".to_owned(),
            clone_folder: "~/Desktop".to_owned(),
            hidden_refs: GitSettings::DEFAULT_HIDDEN_REFS
                .iter()
                .map(|&prefix| prefix.to_owned())
                .collect(),
            update_from_default: UpdateFromDefault::default(),
            unknown: toml::Table::new(),
        }
    }
}

impl GitSettings {
    /// The namespaces hidden until the list is edited: other tools' bookkeeping and
    /// Lycoris's own oplog refs. The same list as the git engine's `HiddenRefs::DEFAULT`
    /// (a test in the state crate holds the two together).
    pub const DEFAULT_HIDDEN_REFS: [&'static str; 5] = [
        "refs/t3/",
        "refs/claude/",
        "refs/jj/",
        "refs/wip/",
        "refs/lycoris/",
    ];

    /// How many namespaces of [`Self::hidden_refs`] are used; entries after these are kept
    /// in the file and ignored.
    pub const MAX_HIDDEN_REFS: usize = 64;

    /// The namespaces to hide: every entry of [`Self::hidden_refs`] that
    /// [`Self::hidden_ref_prefix`] accepts, normalised, without repeats, in file order, at
    /// most [`Self::MAX_HIDDEN_REFS`]. A hand-written entry that names no namespace is
    /// skipped, never treated as "hide everything".
    pub fn hidden_ref_prefixes(&self) -> Vec<String> {
        let mut prefixes: Vec<String> = Vec::new();
        for entry in &self.hidden_refs {
            if prefixes.len() == Self::MAX_HIDDEN_REFS {
                break;
            }
            if let Some(prefix) = Self::hidden_ref_prefix(entry)
                && !prefixes.contains(&prefix)
            {
                prefixes.push(prefix);
            }
        }
        prefixes
    }

    /// `text` as a hidden namespace: trimmed, with the trailing `/` added. `None` unless it
    /// is a full ref-name prefix under `refs/` that names a namespace (`refs/` alone would
    /// hide every ref) and holds nothing a ref name cannot (spaces, control characters,
    /// `..`, `//`, or one of `~ ^ : ? * [ \`).
    pub fn hidden_ref_prefix(text: &str) -> Option<String> {
        let trimmed = text.trim().trim_end_matches('/');
        let rest = trimmed.strip_prefix("refs/")?;
        let allowed = |c: char| !c.is_whitespace() && !c.is_control() && !"~^:?*[\\".contains(c);
        if rest.is_empty()
            || !rest.chars().all(allowed)
            || rest.contains("..")
            || rest.split('/').any(str::is_empty)
        {
            return None;
        }
        Some(format!("{trimmed}/"))
    }

    /// `clone_folder` as a path, with a leading `~` expanded to `home`.
    pub fn clone_folder_path(&self, home: &Path) -> PathBuf {
        match self.clone_folder.strip_prefix('~') {
            Some("") => home.to_owned(),
            Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
            _ => PathBuf::from(&self.clone_folder),
        }
    }
}

/// `[behaviour]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviourSettings {
    /// One list of checkboxes, or separate staged and unstaged sections.
    pub staging_mode: StagingMode,
    /// Stage files that change while the app is open.
    pub stage_new_changes: bool,
    /// Ask once before a commit includes staged files the Changes list's filter hides.
    pub ask_before_committing_hidden: bool,
    /// What switching branches does with uncommitted changes.
    pub on_switch_with_changes: SwitchWithChanges,
    /// Minutes between background fetches; 0 turns background fetching off.
    pub auto_fetch_minutes: u32,
    /// Hold background fetches back while the desktop's power profile is "power saver".
    /// Fetching by hand still works. On by default: it saves battery and asks for nothing.
    pub pause_fetch_on_power_saver: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl Default for BehaviourSettings {
    fn default() -> Self {
        BehaviourSettings {
            staging_mode: StagingMode::Simple,
            stage_new_changes: false,
            ask_before_committing_hidden: true,
            on_switch_with_changes: SwitchWithChanges::Ask,
            auto_fetch_minutes: 10,
            pause_fetch_on_power_saver: true,
            unknown: toml::Table::new(),
        }
    }
}

/// `behaviour.staging_mode`. Either way each file's state is the real index state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StagingMode {
    /// One list; a file's checkbox shows and toggles its index state.
    #[default]
    Simple,
    /// Staged and unstaged sections.
    Split,
}

/// `behaviour.on_switch_with_changes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchWithChanges {
    /// Ask each time.
    #[default]
    Ask,
    /// Carry the changes to the new branch.
    Bring,
    /// Stash them on the old branch.
    Stash,
}

/// `[diff]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffSettings {
    /// Unified or side by side.
    pub view: DiffView,
    /// Soft-wrap long lines.
    pub wrap: bool,
    /// Ignore whitespace-only changes.
    pub hide_whitespace: bool,
    /// Columns per tab, within [`Self::TAB_WIDTH_RANGE`].
    pub tab_width: u32,
    /// Word-level highlights inside changed lines.
    pub intraline: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl DiffSettings {
    /// Allowed tab widths; out-of-range values are clamped on load.
    pub const TAB_WIDTH_RANGE: RangeInclusive<u32> = 1..=16;
}

impl Default for DiffSettings {
    fn default() -> Self {
        DiffSettings {
            view: DiffView::Unified,
            wrap: false,
            hide_whitespace: false,
            tab_width: 4,
            intraline: true,
            unknown: toml::Table::new(),
        }
    }
}

/// `diff.view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffView {
    /// One column with removed and added lines interleaved.
    #[default]
    Unified,
    /// Old and new side by side.
    Split,
}

/// `[integrations]`. Values name an entry of the detected editors or terminals; an empty
/// string means "ask".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationSettings {
    /// The editor "Open in editor" uses.
    pub editor: String,
    /// The terminal "Open in terminal" uses.
    pub terminal: String,
    /// The git diff tool "Open in diff tool" runs (`git difftool --tool`); empty offers the
    /// setting instead of the tool.
    pub diff_tool: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// `[github]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubSettings {
    /// `[[github.hosts]]`: the GitHub hosts Lycoris signs in to.
    pub hosts: Vec<GitHubHost>,
    /// `[[github.saved_queries]]`: the user's own sections of the pull request dashboard,
    /// in the order they show. Left out of the file while there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_queries: Vec<SavedQuery>,
    /// `[[github.saved_views]]`: the filters the user named on the pull request list and
    /// the issue list, in the order their menus show them. Left out of the file while there
    /// are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_views: Vec<SavedView>,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// The client ID of Lycoris's own OAuth App on github.com, which "Sign in with browser" uses
/// there unless `settings.toml` names another ([`GitHubSettings::device_flow_client_id`]).
///
/// It is safe to publish. The app signs in with the OAuth device flow, which needs only this
/// public identifier and no client secret, so the app holds no secret at all: a client
/// shipped to users' machines could not keep one. The ID only says which app asks for access;
/// GitHub shows its name on the page where the user enters the code and approves, and the
/// token goes to the device that asked for it. Tokens of this app expire and come with a
/// refresh token, and each account remembers the client ID its token was issued with for
/// renewing it.
pub const GITHUB_COM_CLIENT_ID: &str = "Ov23li0M2hOXPOAl8bxg";

/// The host [`GITHUB_COM_CLIENT_ID`] belongs to.
const GITHUB_COM: &str = "github.com";

impl GitHubSettings {
    /// The OAuth App client ID that "Sign in with browser" (the OAuth device flow) uses for
    /// `host`, a normalised host name such as `github.com`: the `client_id` of `host`'s
    /// `[[github.hosts]]` entry when it is set, otherwise [`GITHUB_COM_CLIENT_ID`] for
    /// github.com, and `None` for any other host, which then offers only the GitHub CLI and a
    /// token.
    ///
    /// This is the one place the client ID is chosen. An empty or blank `client_id` counts as
    /// not set, so a file written before the built-in ID existed (`client_id = ""`) gets it
    /// too. The built-in ID is applied here, when it is looked up, and never stored in the
    /// settings, so saving them never writes it to `settings.toml`.
    pub fn device_flow_client_id(&self, host: &str) -> Option<&str> {
        let configured = self
            .hosts
            .iter()
            .filter(|configured| configured.host == host)
            .map(|configured| configured.client_id.trim())
            .find(|client_id| !client_id.is_empty());
        configured.or_else(|| (host == GITHUB_COM).then_some(GITHUB_COM_CLIENT_ID))
    }
}

impl Default for GitHubSettings {
    fn default() -> Self {
        GitHubSettings {
            hosts: vec![GitHubHost::default()],
            saved_queries: Vec::new(),
            saved_views: Vec::new(),
            unknown: toml::Table::new(),
        }
    }
}

/// One `[[github.hosts]]` entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubHost {
    /// Host name, `github.com` by default.
    pub host: String,
    /// OAuth App client ID for the browser sign-in (the device flow) on this host. Empty
    /// means none: github.com then uses [`GITHUB_COM_CLIENT_ID`], and any other host offers
    /// no browser sign-in. Read it through [`GitHubSettings::device_flow_client_id`].
    pub client_id: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl Default for GitHubHost {
    fn default() -> Self {
        GitHubHost {
            host: GITHUB_COM.to_owned(),
            client_id: String::new(),
            unknown: toml::Table::new(),
        }
    }
}

/// One `[[github.saved_queries]]` entry: a named pull request search the dashboard shows as
/// a section of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedQuery {
    /// The section's title ("Team reviews").
    pub name: String,
    /// The search in GitHub's syntax (`is:open review-requested:@me org:octo-org`); the
    /// dashboard adds `is:pr`.
    pub query: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl SavedQuery {
    /// The longest name the dashboard accepts, in characters.
    pub const MAX_NAME_CHARS: usize = 60;
    /// The longest query the dashboard accepts, in characters (GitHub's search takes at most
    /// 256).
    pub const MAX_QUERY_CHARS: usize = 256;

    /// A saved query named `name` searching `query`.
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> SavedQuery {
        SavedQuery {
            name: name.into(),
            query: query.into(),
            unknown: toml::Table::new(),
        }
    }
}

impl Default for SavedQuery {
    fn default() -> Self {
        SavedQuery::new("", "")
    }
}

/// One `[[github.saved_views]]` entry: a filter of the pull request list or the issue list
/// saved under a name, to switch back to from the list's Views menu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedView {
    /// The list it filters: [`SavedView::PULLS`] or [`SavedView::ISSUES`]. An entry naming
    /// anything else is kept in the file and shown by neither list.
    pub list: String,
    /// The view's name ("My bugs").
    pub name: String,
    /// The filter in GitHub's search syntax (`label:bug author:@me sort:created-asc`), as
    /// the list's filter field holds it.
    pub query: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl SavedView {
    /// `list` of a view of the pull request list.
    pub const PULLS: &'static str = "pulls";
    /// `list` of a view of the issue list.
    pub const ISSUES: &'static str = "issues";
    /// The longest name a list accepts, in characters.
    pub const MAX_NAME_CHARS: usize = 60;

    /// A view of `list` named `name` holding `query`.
    pub fn new(list: &str, name: impl Into<String>, query: impl Into<String>) -> SavedView {
        SavedView {
            list: list.to_owned(),
            name: name.into(),
            query: query.into(),
            unknown: toml::Table::new(),
        }
    }
}

impl Default for SavedView {
    fn default() -> Self {
        SavedView::new(SavedView::PULLS, "", "")
    }
}

/// `[notifications]`: which inbox events raise a desktop notification. Lycoris
/// notifies only while its window is not focused, once per event, and never with a sound.
/// Review requests and mentions notify by default; activity on the user's own pull
/// requests and finished workflow runs are opt-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, one per settings row"
)]
pub struct NotificationSettings {
    /// Desktop notifications at all; off silences every event below.
    pub desktop: bool,
    /// Someone asked the user, or a team of theirs, to review a pull request.
    pub review_requests: bool,
    /// Someone mentioned the user, or a team of theirs.
    pub mentions: bool,
    /// The user's own pull request was approved, had changes requested, got a comment or
    /// was merged.
    pub my_pull_requests: bool,
    /// A workflow run finished on a branch the user pushed from Lycoris in the last day.
    pub workflow_runs: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        NotificationSettings {
            desktop: true,
            review_requests: true,
            mentions: true,
            my_pull_requests: false,
            workflow_runs: false,
            unknown: toml::Table::new(),
        }
    }
}

/// `[merge]`: the external merge tool the conflicts panel offers ("Open in `<tool>`"), run as
/// `git mergetool --tool=<tool>` on the selected file. Empty (the default) offers none. The
/// name is one git knows: a built-in (`git mergetool --tool-help`: `meld`, `kdiff3`,
/// `vimdiff`, …) or one set up with `mergetool.<name>.cmd` in git config.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeSettings {
    /// The merge tool's name, as `git mergetool --tool` takes it.
    pub tool: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// `[uploads]`: pasting or dropping an image or video into a comment uploads it to GitHub's
/// attachment service (`uploads.github.com`), which is not part of GitHub's public API and may
/// stop working, so it is off until turned on in Settings → Accounts. github.com only: never
/// offered for a GitHub Enterprise Server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadSettings {
    /// Whether pasted and dropped files upload. Off by default.
    pub enabled: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// `[background]`: running without a window. Both switches are off until turned
/// on in Settings → Notifications.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundSettings {
    /// Keep the process running after the main window closes, so inbox notifications keep
    /// arriving. While no window is open only the inbox is polled.
    pub keep_running: bool,
    /// Start without a window when the user logs in (an entry in the desktop's autostart
    /// list). Has no effect, and is shown disabled, while [`Self::keep_running`] is off:
    /// see [`Self::starts_at_login`].
    pub start_at_login: bool,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl BackgroundSettings {
    /// Whether the autostart entry should exist: start at login is on **and** keep running
    /// is on (a process started without a window that quits at once would be pointless).
    pub fn starts_at_login(&self) -> bool {
        self.keep_running && self.start_at_login
    }
}

/// `[commit]`: writing commit messages in the Changes composer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitSettings {
    /// What choosing an emoji from the `:` completion inserts.
    pub emoji: EmojiStyle,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

/// `commit.emoji`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmojiStyle {
    /// The shortcode, `:tada:`, which GitHub draws as the emoji and stays plain text in a
    /// terminal.
    #[default]
    Shortcode,
    /// The character itself, `🎉`.
    Unicode,
}

/// `[worktrees]`: where "New worktree" offers to put a worktree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeSettings {
    /// The folder new worktrees go into, each under `<repository name>/<branch>`; a leading
    /// `~` is the home directory. Empty (the default) puts them beside the repository, in
    /// `<repository>-worktrees/<branch>`. See [`WorktreeSettings::default_path`].
    pub folder: String,
    #[serde(flatten)]
    pub(crate) unknown: toml::Table,
}

impl WorktreeSettings {
    /// The folder offered for a new worktree of the repository at `repository` on `branch`.
    ///
    /// - `folder` empty: `<repository>-worktrees/<branch>`, beside the repository.
    /// - `folder` set: `<folder>/<repository name>/<branch>`, with a leading `~` expanded to
    ///   `home`.
    ///
    /// A `/` in the branch name makes nested folders, as git's own examples do.
    pub fn default_path(&self, repository: &Path, branch: &str, home: &Path) -> PathBuf {
        let name = repository.file_name().unwrap_or(repository.as_os_str());
        let folder = self.folder.trim();
        let base = if folder.is_empty() {
            let mut beside = name.to_owned();
            beside.push("-worktrees");
            repository.with_file_name(beside)
        } else {
            let folder = match folder.strip_prefix('~') {
                Some("") => home.to_owned(),
                Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
                _ => PathBuf::from(folder),
            };
            folder.join(name)
        };
        base.join(branch.trim_matches('/'))
    }
}
