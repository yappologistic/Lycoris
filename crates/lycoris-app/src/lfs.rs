//! Git LFS banners: a repository that uses LFS says so when the tool is
//! missing or the repository is not set up for it.
//!
//! # What is checked, and when
//!
//! [`LfsMonitor`] reads each open repository's [`LfsState`] in the
//! background: when the repository opens, when `HEAD` or the configuration changed, and
//! when a status refresh lists a changed `.gitattributes`. A repository where no attribute
//! file names the `lfs` filter costs file reads only: `git lfs` is never started for it.
//! Once `git lfs` has run in this session it is not probed again; while it is missing it is
//! probed with each check, so the banner goes away after the user installs it.
//!
//! # Banners
//!
//! - Tool missing: "Git LFS isn't installed, so this repository's large files are small
//!   pointer files.", then how to install it. On a distribution this module knows
//!   ([`package_hint`]) that is the command, and "Copy command" copies exactly that
//!   command; on any other it is a sentence naming the package, and there is nothing to
//!   copy, so the button is not there. It never blocks anything.
//! - Tool present, repository not set up: "Git LFS isn't set up in this repository", whose
//!   button "Set up Git LFS" runs `git lfs install --local` as a job of that repository.
//!
//! A banner the user dismissed stays away until the state changes.
//!
//! # Threading
//!
//! Checks run on the background executor (latest wins per repository); the install is a job
//! on the repository's queue.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, Global, Subscription, Task};
use lycoris_git::{LfsInstallOutcome, LfsState, Repository};
use lycoris_state::{
    Job, NewNotice, NoticeAction, NoticeId, Placement, RefreshScope, RepositoryEvent,
    RepositoryModel, Workspace, WorkspaceEvent,
};
use lycoris_store::RepoId;

use crate::AppState;
use crate::notices::{self, HandlerKind};

/// The button of the set-up banner.
pub const INITIALIZE_ACTION: &str = "Set up Git LFS";
/// The button of the missing-tool banner that copies the install command.
pub const COPY_COMMAND_ACTION: &str = "Copy command";
/// The missing-tool banner's sentence, before how to install it.
pub const MISSING_TITLE: &str =
    "Git LFS isn't installed, so this repository's large files are small pointer files.";
/// The set-up banner's sentence.
pub const INITIALIZE_TITLE: &str = "Git LFS isn't set up in this repository";

/// Which banner a repository shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BannerKind {
    /// `git lfs` does not run.
    ToolMissing,
    /// The hooks and filter commands are not installed.
    NeedsInstall,
}

impl BannerKind {
    fn of(state: LfsState) -> Option<BannerKind> {
        if state.tool_missing() {
            Some(BannerKind::ToolMissing)
        } else if state.needs_install() {
            Some(BannerKind::NeedsInstall)
        } else {
            None
        }
    }
}

/// Each open repository's LFS state and the banner it led to.
pub struct LfsMonitor {
    workspace: Entity<Workspace>,
    states: HashMap<RepoId, LfsState>,
    banners: HashMap<RepoId, (BannerKind, NoticeId)>,
    /// The running check per repository; a newer one replaces it.
    checks: HashMap<RepoId, Task<()>>,
    /// Set once `git lfs` ran in this session: it is then not probed again.
    tool_seen: Arc<AtomicBool>,
    tracked: HashMap<RepoId, Subscription>,
    _workspace: Subscription,
}

impl std::fmt::Debug for LfsMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LfsMonitor")
            .field("states", &self.states)
            .finish_non_exhaustive()
    }
}

struct Monitor(Entity<LfsMonitor>);

impl Global for Monitor {}

/// Starts the monitor and registers the banners' buttons.
pub(crate) fn init(cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let monitor = cx.new(|cx| LfsMonitor::new(workspace, cx));
    cx.set_global(Monitor(monitor));
    notices::register(
        HandlerKind::Custom(INITIALIZE_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(repo) = notice.scope {
                initialize(repo, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(COPY_COMMAND_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(command) = notice.detail.as_ref() {
                cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()));
            }
        },
        cx,
    );
}

/// The monitor, once the app has started.
pub fn monitor(cx: &App) -> Option<Entity<LfsMonitor>> {
    cx.try_global::<Monitor>().map(|global| global.0.clone())
}

impl LfsMonitor {
    fn new(workspace: Entity<Workspace>, cx: &mut Context<'_, Self>) -> LfsMonitor {
        let subscription = cx.subscribe(&workspace, |this, _, event, cx| {
            if *event == WorkspaceEvent::RepositoriesChanged {
                this.track(cx);
            }
        });
        let mut monitor = LfsMonitor {
            workspace,
            states: HashMap::new(),
            banners: HashMap::new(),
            checks: HashMap::new(),
            tool_seen: Arc::new(AtomicBool::new(false)),
            tracked: HashMap::new(),
            _workspace: subscription,
        };
        monitor.track(cx);
        monitor
    }

    /// The last state read for repository `id`; `None` until its first check ends.
    pub fn state(&self, id: RepoId) -> Option<LfsState> {
        self.states.get(&id).copied()
    }

    /// Checks repository `id` again (after an install). Nothing happens while it is not
    /// open.
    pub fn check(&mut self, id: RepoId, cx: &mut Context<'_, Self>) {
        let repository = self
            .workspace
            .read(cx)
            .repository(id, cx)
            .and_then(|model| model.read(cx).repository().cloned());
        if let Some(repository) = repository {
            self.read(id, repository, cx);
        }
    }

    /// Follows every listed repository, checks those already open, and forgets the ones that
    /// left the list.
    fn track(&mut self, cx: &mut Context<'_, Self>) {
        let models: Vec<Entity<RepositoryModel>> = self.workspace.read(cx).repositories().to_vec();
        let mut listed = Vec::with_capacity(models.len());
        for model in models {
            let id = model.read(cx).id;
            listed.push(id);
            if self.tracked.contains_key(&id) {
                continue;
            }
            let subscription = cx.subscribe(&model, |this, model, event, cx| {
                let RepositoryEvent::SnapshotChanged(scope) = event else {
                    return;
                };
                let model = model.read(cx);
                let attributes_changed = || {
                    scope.intersects(RefreshScope::STATUS)
                        && model.snapshot().is_some_and(|snapshot| {
                            snapshot
                                .status
                                .entries
                                .iter()
                                .any(|entry| entry.path.ends_with_str(".gitattributes"))
                        })
                };
                if !scope.intersects(RefreshScope::HEAD | RefreshScope::CONFIG)
                    && !attributes_changed()
                {
                    return;
                }
                let id = model.id;
                if let Some(repository) = model.repository().cloned() {
                    this.read(id, repository, cx);
                }
            });
            self.tracked.insert(id, subscription);
            if let Some(repository) = model.read(cx).repository().cloned() {
                self.read(id, repository, cx);
            }
        }
        self.tracked.retain(|id, _| listed.contains(id));
        self.states.retain(|id, _| listed.contains(id));
        self.checks.retain(|id, _| listed.contains(id));
    }

    /// Reads the state in the background, then updates the repository's banner.
    fn read(&mut self, id: RepoId, repository: Arc<Repository>, cx: &mut Context<'_, Self>) {
        let tool_seen = self.tool_seen.clone();
        let task = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let known = tool_seen.load(Ordering::Relaxed).then_some(true);
                    let state = repository.lfs_state_with(known)?;
                    if state.tool_installed {
                        tool_seen.store(true, Ordering::Relaxed);
                    }
                    let hint = state
                        .tool_missing()
                        .then(|| {
                            package_hint(
                                &std::fs::read_to_string("/etc/os-release").unwrap_or_default(),
                            )
                        })
                        .flatten();
                    Ok::<_, lycoris_git::GitError>((state, hint))
                })
                .await;
            this.update(cx, |this, cx| match read {
                Ok((state, hint)) => this.apply(id, state, hint, cx),
                Err(error) => tracing::debug!(%error, "couldn't read the Git LFS state"),
            })
            .ok();
        });
        self.checks.insert(id, task);
    }

    /// Records `state` and makes the repository's banner match it.
    fn apply(
        &mut self,
        id: RepoId,
        state: LfsState,
        hint: Option<&'static str>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.states.insert(id, state) != Some(state) {
            cx.notify();
        }
        let wanted = BannerKind::of(state);
        if self.banners.get(&id).map(|(kind, _)| *kind) == wanted {
            return;
        }
        let center = AppState::global(cx).notices.clone();
        if let Some((_, old)) = self.banners.remove(&id) {
            center.update(cx, |center, cx| center.dismiss(old, cx));
        }
        let notice = match wanted {
            None => return,
            Some(BannerKind::ToolMissing) => {
                let banner = missing_tool_banner(hint);
                let notice = NewNotice::warning(banner.title);
                match banner.command {
                    // The detail is what "Copy command" copies: only ever a command.
                    Some(command) => notice
                        .detail(command)
                        .action(NoticeAction::Custom(COPY_COMMAND_ACTION.into())),
                    None => notice,
                }
            }
            Some(BannerKind::NeedsInstall) => NewNotice::info(INITIALIZE_TITLE)
                .primary(NoticeAction::Custom(INITIALIZE_ACTION.into())),
        };
        let posted = center.update(cx, |center, cx| {
            center.post(notice.placement(Placement::Banner).scope(id), cx)
        });
        if let Some(kind) = wanted {
            self.banners.insert(id, (kind, posted));
        }
    }
}

/// What the missing-tool banner says, and the command its "Copy command" button copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingToolBanner {
    /// The banner's sentence, ending in how to install Git LFS.
    pub title: String,
    /// The install command, when the distribution is known. Without one the banner has no
    /// "Copy command" button: a sentence is not something to paste into a terminal.
    pub command: Option<&'static str>,
}

/// The missing-tool banner for a distribution whose install command is `command`
/// ([`package_hint`]).
pub fn missing_tool_banner(command: Option<&'static str>) -> MissingToolBanner {
    let title = match command {
        Some(command) => format!("{MISSING_TITLE} Install it with: {command}"),
        None => format!("{MISSING_TITLE} Install the git-lfs package with your package manager."),
    };
    MissingToolBanner { title, command }
}

/// The command that installs `git-lfs` on the distribution `/etc/os-release` describes
/// (`os_release` is that file's text); `None` for a distribution this module does not know.
/// `ID` is tried first, then each word of `ID_LIKE`, so derivatives get their family's
/// command.
pub fn package_hint(os_release: &str) -> Option<&'static str> {
    let field = |name: &str| {
        os_release.lines().find_map(|line| {
            let value = line.strip_prefix(name)?.strip_prefix('=')?;
            Some(value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
        })
    };
    let ids = [field("ID"), field("ID_LIKE")];
    ids.iter()
        .flatten()
        .flat_map(|ids| ids.split_whitespace())
        .find_map(|id| match id {
            "arch" | "cachyos" | "manjaro" | "endeavouros" => Some("sudo pacman -S git-lfs"),
            "debian" | "ubuntu" => Some("sudo apt install git-lfs"),
            "fedora" | "rhel" | "centos" => Some("sudo dnf install git-lfs"),
            "suse" | "opensuse" | "opensuse-tumbleweed" | "opensuse-leap" => {
                Some("sudo zypper install git-lfs")
            }
            "alpine" => Some("sudo apk add git-lfs"),
            "void" => Some("sudo xbps-install git-lfs"),
            "gentoo" => Some("sudo emerge dev-vcs/git-lfs"),
            "nixos" => Some("nix-env -iA nixos.git-lfs"),
            _ => None,
        })
}

/// Runs `git lfs install --local` in repository `repo` as a job, then checks it again (the
/// banner goes once the hooks are there). A hook of the user's own in the way is reported
/// with what `git lfs` said.
pub fn initialize(repo: RepoId, cx: &mut App) {
    let Some(model) = AppState::global(cx)
        .workspace
        .read(cx)
        .repository(repo, cx)
        .cloned()
    else {
        return;
    };
    let job = Job::local("Setting up Git LFS", |context| {
        context.repository().lfs_install()
    });
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        // A failed job has reported itself in the notice centre.
        let Ok(outcome) = run.await else {
            return;
        };
        cx.update(|cx| {
            match outcome.value {
                LfsInstallOutcome::Installed => {
                    notices::post(
                        NewNotice::success("Git LFS is set up for this repository").scope(repo),
                        cx,
                    );
                }
                LfsInstallOutcome::ToolMissing => {}
                LfsInstallOutcome::HookInTheWay { message } => {
                    notices::post(
                        NewNotice::error("Couldn't set up Git LFS: a hook is in the way")
                            .detail(message.to_str_lossy().into_owned())
                            .action(NoticeAction::CopyDetails)
                            .scope(repo),
                        cx,
                    );
                }
            }
            // The configuration changed on disk: later reads need it, and the monitor's
            // check follows the configuration refresh.
            model.update(cx, |model, cx| model.refresh(RefreshScope::CONFIG, cx));
            if let Some(monitor) = monitor(cx) {
                monitor.update(cx, |monitor, cx| monitor.check(repo, cx));
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_hint_follows_the_distribution_and_its_family() {
        let cases = [
            ("ID=arch\n", Some("sudo pacman -S git-lfs")),
            (
                "NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n",
                Some("sudo pacman -S git-lfs"),
            ),
            (
                "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
                Some("sudo apt install git-lfs"),
            ),
            (
                "ID=\"fedora\"\nVERSION_ID=41\n",
                Some("sudo dnf install git-lfs"),
            ),
            (
                "ID=rocky\nID_LIKE=\"rhel centos fedora\"\n",
                Some("sudo dnf install git-lfs"),
            ),
            (
                "ID=opensuse-tumbleweed\nID_LIKE=\"opensuse suse\"\n",
                Some("sudo zypper install git-lfs"),
            ),
            // `VERSION_ID` and other fields that start with "ID" are not the id.
            ("VERSION_ID=arch\nID=plan9\n", None),
            ("", None),
        ];
        for (os_release, expected) in cases {
            assert_eq!(package_hint(os_release), expected, "{os_release:?}");
        }
    }

    /// On a distribution without a known command the banner used to end
    /// in "Install it with: your package manager (…)" and "Copy command" copied that
    /// sentence. There is a command to copy only when there is a command.
    #[test]
    fn copy_command_exists_only_when_there_is_a_command_to_copy() {
        let known = missing_tool_banner(package_hint("ID=debian\n"));
        assert_eq!(known.command, Some("sudo apt install git-lfs"));
        assert!(
            known
                .title
                .ends_with("Install it with: sudo apt install git-lfs"),
            "{}",
            known.title
        );

        let unknown = missing_tool_banner(package_hint("ID=plan9\n"));
        assert_eq!(unknown.command, None, "nothing to copy");
        assert!(
            unknown
                .title
                .ends_with("Install the git-lfs package with your package manager."),
            "{}",
            unknown.title
        );
        assert!(
            !unknown.title.contains("Install it with"),
            "{}",
            unknown.title
        );
        for banner in [known, unknown] {
            assert!(banner.title.starts_with(MISSING_TITLE));
        }
    }
}
