//! What the palette lists, and what each row does: its default action (Enter) and the
//! secondary actions Tab lists.
//!
//! | Item | Enter | Tab |
//! |---|---|---|
//! | Command | runs it | — |
//! | Repository | switches to it | open in editor, terminal, file manager; copy path |
//! | Branch | checks it out | merge into current, rebase onto, delete; copy name |
//! | Tag | checks it out (detached `HEAD`) | show commit; copy name |
//! | Commit | shows it in History | check out (detached), create branch here; copy SHA |
//! | File | opens it in the editor (at its line) | default app, file manager; copy path |
//! | Pull request | opens it on GitHub | copy URL |
//! | Issue (pasted link) | opens it in the Issues screen | open on GitHub; copy URL |
//! | Workflow run (pasted link) | opens it in the Actions screen (its job's log) | open on GitHub; copy URL |
//! | Line | moves the focused diff there | — |
//!
//! Actions run after the palette closed and focus went back where it was, so an action that
//! dispatches (merge, show commit) behaves as its shortcut would there.

use std::path::{Path, PathBuf};

use gpui::{Action, App, ClipboardItem, FocusHandle, SharedString, Window};
use lycoris_assets::IconName;
use lycoris_git::{BranchKind, CheckoutTarget, Oid, RemoteRepo};
use lycoris_store::RepoId;

use crate::screens::{actions, branches, history, issues};
use crate::{AppState, Shell, integrations, operations, pull_requests};

/// A palette row's content.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    /// A registered command, by registry index. `disabled` holds the reason it cannot run;
    /// such a row is listed only when its title is typed exactly.
    Command {
        /// Index into the command registry.
        index: usize,
        /// The command's title.
        title: SharedString,
        /// Why it cannot run now, for a row shown disabled.
        disabled: Option<SharedString>,
    },
    /// An added repository.
    Repository {
        /// Its id in the workspace.
        id: RepoId,
        /// What the user calls it.
        name: SharedString,
        /// Its working folder.
        path: PathBuf,
    },
    /// A branch of the active repository.
    Branch(BranchItem),
    /// A tag of the active repository, with the commit it points at.
    Tag {
        /// The tag's short name.
        name: SharedString,
        /// The commit after peeling.
        target: Oid,
    },
    /// A commit of the active repository, found from a revision or a commit link.
    Commit {
        /// Its id.
        oid: Oid,
        /// Its summary line.
        summary: SharedString,
    },
    /// A path in the active repository's index.
    File {
        /// The path relative to the working folder.
        path: SharedString,
        /// The line a link pointed at.
        line: Option<u32>,
    },
    /// An open pull request of the active repository's GitHub repository (from the cache).
    PullRequest {
        /// Its number.
        number: u64,
        /// Its title.
        title: SharedString,
        /// Its page on GitHub.
        url: SharedString,
        /// The author's login.
        author: Option<SharedString>,
    },
    /// An issue of the active repository's GitHub repository, from a pasted link.
    Issue {
        /// The hosted repository.
        repo: RemoteRepo,
        /// Its number.
        number: u64,
    },
    /// A workflow run of the active repository's GitHub repository, from a pasted link.
    Run {
        /// The hosted repository.
        repo: RemoteRepo,
        /// The run's id.
        run_id: u64,
        /// The job whose log the link named.
        job_id: Option<u64>,
    },
    /// "Go to line N" in the focused diff.
    Line {
        /// The 1-based new-side line.
        line: u32,
        /// Why it cannot run (focus is not in a diff).
        disabled: Option<SharedString>,
    },
}

/// A branch row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchItem {
    /// The short name (`main`, `origin/main`).
    pub(crate) name: SharedString,
    /// Local or remote-tracking.
    pub(crate) kind: BranchKind,
    /// Whether it is checked out.
    pub(crate) is_head: bool,
    /// For a remote-tracking branch: the remote and the branch's name there.
    pub(crate) remote: Option<(SharedString, SharedString)>,
}

/// The group header a row is listed under, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Group {
    /// Commands run recently (empty query only).
    Recent,
    /// Commands.
    Commands,
    /// "Go to line".
    Line,
    /// Commits a revision or link names.
    Commits,
    /// Repositories.
    Repositories,
    /// Branches.
    Branches,
    /// Tags.
    Tags,
    /// Files.
    Files,
    /// Pull requests.
    PullRequests,
    /// Issues (pasted links).
    Issues,
    /// Workflow runs (pasted links).
    Runs,
}

impl Group {
    /// The header text.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Recent => "Recent",
            Self::Commands => "Commands",
            Self::Line => "Go to line",
            Self::Commits => "Commits",
            Self::Repositories => "Repositories",
            Self::Branches => "Branches",
            Self::Tags => "Tags",
            Self::Files => "Files",
            Self::PullRequests => "Pull requests",
            Self::Issues => "Issues",
            Self::Runs => "Workflow runs",
        }
    }
}

/// Something Tab lists for an item, or Enter's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemAction {
    /// The item's default action (Enter on the row).
    Default,
    /// Merge the branch into the current one.
    MergeIntoCurrent,
    /// Rebase the current branch onto this one.
    RebaseOnto,
    /// Delete the local branch (asks first).
    DeleteBranch,
    /// Open the create-pull-request dialog for the checked-out branch.
    CreatePullRequest,
    /// Show the commit in History.
    ShowCommit,
    /// Check out the commit, detaching `HEAD`.
    CheckOutDetached,
    /// Create a branch at the commit.
    CreateBranchHere,
    /// Open in the editor.
    OpenInEditor,
    /// Open a terminal there.
    OpenInTerminal,
    /// Open with the desktop's default application.
    OpenWithDefaultApp,
    /// Show in the file manager.
    RevealInFileManager,
    /// Open the item's page on GitHub.
    OpenOnGitHub,
    /// Copy the name, path, id or URL.
    Copy,
}

impl Item {
    /// The row's main text.
    pub(crate) fn label(&self) -> SharedString {
        match self {
            Self::Command { title, .. } | Self::PullRequest { title, .. } => title.clone(),
            Self::Repository { name, .. } | Self::Tag { name, .. } => name.clone(),
            Self::Branch(branch) => branch.name.clone(),
            Self::Commit { summary, .. } => summary.clone(),
            Self::File { path, .. } => path.clone(),
            Self::Line { line, .. } => format!("Go to line {line}").into(),
            Self::Issue { number, .. } => format!("Issue #{number}").into(),
            Self::Run { run_id, .. } => format!("Workflow run {run_id}").into(),
        }
    }

    /// The row's secondary text (`type.sm`, `text.secondary`): what tells similar rows apart.
    pub(crate) fn detail(&self) -> Option<SharedString> {
        match self {
            Self::Command { disabled, .. } | Self::Line { disabled, .. } => disabled.clone(),
            Self::Repository { path, .. } => Some(home_relative(path).into()),
            Self::Branch(branch) => branch.is_head.then(|| "Current branch".into()),
            Self::Tag { target, .. } => Some(short(*target).into()),
            Self::Commit { oid, .. } => Some(short(*oid).into()),
            Self::File { line, .. } => line.map(|line| format!("Line {line}").into()),
            Self::PullRequest { number, author, .. } => Some(match author {
                Some(author) => format!("#{number} by {author}").into(),
                None => format!("#{number}").into(),
            }),
            Self::Issue { repo, .. } => Some(format!("{}/{}", repo.owner, repo.name).into()),
            Self::Run { job_id, .. } => job_id.map(|job| format!("Job {job}").into()),
        }
    }

    /// Whether the label is a name from the repository (a branch, tag or path), drawn in the
    /// code font.
    pub(crate) fn code_label(&self) -> bool {
        matches!(self, Self::Branch(_) | Self::Tag { .. } | Self::File { .. })
    }

    /// Whether the secondary text is a path or a SHA, drawn in the code font.
    pub(crate) fn code_detail(&self) -> bool {
        matches!(
            self,
            Self::Repository { .. } | Self::Tag { .. } | Self::Commit { .. }
        )
    }

    /// The row's 16 px icon; commands have none.
    pub(crate) fn icon(&self) -> Option<IconName> {
        Some(match self {
            Self::Command { .. } | Self::Line { .. } => return None,
            Self::Repository { .. } => IconName::Folder,
            Self::Branch(_) => IconName::GitBranch,
            Self::Tag { .. } => IconName::Tag,
            Self::Commit { .. } => IconName::GitCommit,
            Self::File { .. } => IconName::File,
            Self::PullRequest { .. } => IconName::GitPullRequest,
            Self::Issue { .. } => IconName::CircleDot,
            Self::Run { .. } => IconName::CirclePlay,
        })
    }

    /// Why the row cannot run, for a row shown disabled.
    pub(crate) fn disabled(&self) -> Option<&SharedString> {
        match self {
            Self::Command { disabled, .. } | Self::Line { disabled, .. } => disabled.as_ref(),
            _ => None,
        }
    }

    /// What the row's name reads as in the secondary list's header: "main", "#12".
    pub(crate) fn subject(&self) -> SharedString {
        match self {
            Self::PullRequest { number, .. } => format!("#{number}").into(),
            Self::Commit { oid, .. } => short(*oid).into(),
            _ => self.label(),
        }
    }

    /// The secondary actions Tab lists, with their labels; empty when the item has none.
    pub(crate) fn secondary_actions(&self) -> Vec<(ItemAction, &'static str)> {
        match self {
            Self::Command { .. } | Self::Line { .. } => Vec::new(),
            Self::Repository { .. } => vec![
                (ItemAction::Default, "Switch to repository"),
                (ItemAction::OpenInEditor, "Open in editor"),
                (ItemAction::OpenInTerminal, "Open in terminal"),
                (ItemAction::RevealInFileManager, "Show in file manager"),
                (ItemAction::Copy, "Copy path"),
            ],
            Self::Branch(branch) => {
                let mut actions = Vec::new();
                if !branch.is_head {
                    actions.extend([
                        (ItemAction::Default, "Switch to branch"),
                        (ItemAction::MergeIntoCurrent, "Merge into current branch"),
                        (ItemAction::RebaseOnto, "Rebase current branch onto it"),
                    ]);
                    if branch.kind == BranchKind::Local {
                        actions.push((ItemAction::DeleteBranch, "Delete branch…"));
                    }
                }
                if branch.is_head && branch.kind == BranchKind::Local {
                    // The dialog proposes the checked-out branch as the head.
                    actions.push((ItemAction::CreatePullRequest, pull_requests::CREATE_NAME));
                }
                actions.push((ItemAction::Copy, "Copy branch name"));
                actions
            }
            Self::Tag { .. } => vec![
                (ItemAction::Default, "Check out tag"),
                (ItemAction::ShowCommit, "Show commit"),
                (ItemAction::Copy, "Copy tag name"),
            ],
            Self::Commit { .. } => vec![
                (ItemAction::Default, "Show in History"),
                (ItemAction::CheckOutDetached, "Check out commit"),
                (ItemAction::CreateBranchHere, "Create branch here…"),
                (ItemAction::Copy, "Copy SHA"),
            ],
            Self::File { .. } => vec![
                (ItemAction::Default, "Open in editor"),
                (ItemAction::OpenWithDefaultApp, "Open with default app"),
                (ItemAction::RevealInFileManager, "Show in file manager"),
                (ItemAction::Copy, "Copy path"),
            ],
            Self::PullRequest { .. } => vec![
                (ItemAction::Default, "Open on GitHub"),
                (ItemAction::Copy, "Copy link"),
            ],
            Self::Issue { .. } => vec![
                (ItemAction::Default, "Open issue"),
                (ItemAction::OpenOnGitHub, "Open on GitHub"),
                (ItemAction::Copy, "Copy link"),
            ],
            Self::Run { .. } => vec![
                (ItemAction::Default, "Open run"),
                (ItemAction::OpenOnGitHub, "Open on GitHub"),
                (ItemAction::Copy, "Copy link"),
            ],
        }
    }
}

/// Runs `action` on `item` in the main window, with `origin` (the element focused before the
/// palette opened, focused again by now) as the place dispatched actions start from.
pub(crate) fn perform(
    item: &Item,
    action: ItemAction,
    origin: Option<&FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    let dispatch = |action: Box<dyn Action>, window: &mut Window, cx: &mut App| match origin {
        Some(origin) => origin.dispatch_action(action.as_ref(), window, cx),
        None => window.dispatch_action(action, cx),
    };
    let workdir = active_workdir(cx);
    match (item, action) {
        (Item::Command { .. } | Item::Line { .. }, _) => {
            // Commands and lines run through the palette's own paths (see `Shell`).
        }
        (Item::Repository { id, .. }, ItemAction::Default) => {
            let id = *id;
            AppState::global(cx)
                .workspace
                .clone()
                .update(cx, |workspace, cx| workspace.activate(id, cx));
        }
        (Item::Repository { path, .. }, ItemAction::OpenInEditor) => {
            integrations::open_in_editor(path, None, cx).detach();
        }
        (Item::Repository { path, .. }, ItemAction::OpenInTerminal) => {
            integrations::open_terminal(path, cx).detach();
        }
        (Item::Repository { path, .. }, ItemAction::RevealInFileManager) => {
            integrations::reveal_in_file_manager(path, cx).detach();
        }
        (Item::Repository { path, .. }, ItemAction::Copy) => copy(&path.to_string_lossy(), cx),
        (Item::Branch(branch), ItemAction::Default) => {
            if let Some(target) = checkout_target(branch) {
                switch(target, cx);
            }
        }
        (Item::Branch(branch), ItemAction::MergeIntoCurrent) => dispatch(
            Box::new(operations::MergeIntoCurrent {
                branch: Some(branch.name.to_string()),
            }),
            window,
            cx,
        ),
        (Item::Branch(branch), ItemAction::RebaseOnto) => {
            if let Some(model) = active_model(cx) {
                branches::RebaseDialog::open(model, Some(branch.name.to_string()), cx);
            }
        }
        (Item::Branch(branch), ItemAction::DeleteBranch) => {
            if let Some(model) = active_model(cx) {
                let name = branch.name.to_string();
                Shell::open_dialog(window, cx, |window, cx| {
                    branches::DeleteBranchDialog::new(model, name, window, cx)
                });
            }
        }
        (Item::Branch(_), ItemAction::CreatePullRequest) => {
            dispatch(Box::new(pull_requests::Create), window, cx);
        }
        (Item::Branch(branch), ItemAction::Copy) => copy(&branch.name, cx),
        (Item::Tag { name, .. }, ItemAction::Default) => {
            switch(CheckoutTarget::Tag(name.to_string().into()), cx);
        }
        (Item::Tag { target, .. }, ItemAction::ShowCommit)
        | (Item::Commit { oid: target, .. }, ItemAction::Default) => {
            dispatch(Box::new(history::ShowCommit { oid: *target }), window, cx);
        }
        (Item::Tag { name, .. }, ItemAction::Copy) => copy(name, cx),
        (Item::Commit { oid, .. }, ItemAction::CheckOutDetached) => {
            switch(CheckoutTarget::Detached(*oid), cx);
        }
        (Item::Commit { oid, .. }, ItemAction::CreateBranchHere) => dispatch(
            Box::new(branches::CreateBranch { start: Some(*oid) }),
            window,
            cx,
        ),
        (Item::Commit { oid, .. }, ItemAction::Copy) => copy(&oid.to_string(), cx),
        (Item::File { path, line }, ItemAction::Default) => {
            if let Some(dir) = workdir {
                integrations::open_in_editor(&dir.join(path.as_ref()), *line, cx).detach();
            }
        }
        (Item::File { path, .. }, ItemAction::OpenWithDefaultApp) => {
            if let Some(dir) = workdir {
                integrations::open_with_default_app(&dir.join(path.as_ref()), cx).detach();
            }
        }
        (Item::File { path, .. }, ItemAction::RevealInFileManager) => {
            if let Some(dir) = workdir {
                integrations::reveal_in_file_manager(&dir.join(path.as_ref()), cx).detach();
            }
        }
        (Item::File { path, .. }, ItemAction::Copy) => copy(path, cx),
        (Item::PullRequest { url, .. }, ItemAction::Default) => {
            crate::github_status::open_web(url, cx);
        }
        (Item::PullRequest { url, .. }, ItemAction::Copy) => copy(url, cx),
        (Item::Issue { repo, number }, ItemAction::Default) => dispatch(
            Box::new(issues::OpenIssue {
                repo: repo.clone(),
                number: *number,
            }),
            window,
            cx,
        ),
        (
            Item::Run {
                repo,
                run_id,
                job_id,
            },
            ItemAction::Default,
        ) => dispatch(
            Box::new(actions::OpenRun {
                repo: repo.clone(),
                run_id: *run_id,
                job_id: *job_id,
            }),
            window,
            cx,
        ),
        (Item::Issue { .. } | Item::Run { .. }, ItemAction::OpenOnGitHub) => {
            crate::github_status::open_web(&item.web_url(), cx);
        }
        (Item::Issue { .. } | Item::Run { .. }, ItemAction::Copy) => copy(&item.web_url(), cx),
        (item, action) => {
            debug_assert!(false, "{action:?} is not listed for {item:?}");
        }
    }
}

impl Item {
    /// The GitHub page of an issue or run row (empty for other rows, which keep their own).
    fn web_url(&self) -> String {
        match self {
            Self::Issue { repo, number } => format!(
                "https://{}/{}/{}/issues/{number}",
                repo.host, repo.owner, repo.name
            ),
            Self::Run {
                repo,
                run_id,
                job_id,
            } => actions::OpenRun {
                repo: repo.clone(),
                run_id: *run_id,
                job_id: *job_id,
            }
            .url(),
            _ => String::new(),
        }
    }
}

/// How to check out `branch`: by name, or as a new local branch tracking a remote one.
fn checkout_target(branch: &BranchItem) -> Option<CheckoutTarget> {
    if branch.is_head {
        return None;
    }
    Some(match (&branch.kind, &branch.remote) {
        (BranchKind::Remote, Some((remote, name))) => CheckoutTarget::RemoteBranch {
            remote: remote.to_string().into(),
            branch: name.to_string().into(),
        },
        _ => CheckoutTarget::Branch(branch.name.to_string().into()),
    })
}

/// Switches the active repository to `target`, following the uncommitted-changes setting.
fn switch(target: CheckoutTarget, cx: &mut App) {
    if let Some(model) = active_model(cx) {
        branches::switch_to(&model, target, cx);
    }
}

fn active_model(cx: &App) -> Option<gpui::Entity<lycoris_state::RepositoryModel>> {
    AppState::global(cx).workspace.read(cx).active(cx).cloned()
}

fn active_workdir(cx: &App) -> Option<PathBuf> {
    active_model(cx).map(|model| model.read(cx).path().to_owned())
}

fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
}

/// The short form of a commit id.
fn short(oid: Oid) -> String {
    oid.to_string().chars().take(7).collect()
}

/// `path` with the home folder written as `~`.
fn home_relative(path: &Path) -> String {
    match std::env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_repository_take_the_code_font() {
        let oid: Oid = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".parse().unwrap();
        let branch = Item::Branch(BranchItem {
            name: "main".into(),
            kind: BranchKind::Local,
            is_head: true,
            remote: None,
        });
        let file = Item::File {
            path: "src/main.rs".into(),
            line: None,
        };
        let commit = Item::Commit {
            oid,
            summary: "Spin the widget".into(),
        };
        let pull = Item::PullRequest {
            number: 12,
            title: "Spin the widget".into(),
            url: "https://github.com/ada/repo/pull/12".into(),
            author: None,
        };
        // Branch and path labels are code; the branch's "Current branch" note is prose.
        assert!(branch.code_label() && !branch.code_detail());
        assert!(file.code_label());
        // A commit is named by its summary (prose) and told apart by its SHA (code).
        assert!(!commit.code_label() && commit.code_detail());
        assert!(!pull.code_label() && !pull.code_detail());
    }
}
