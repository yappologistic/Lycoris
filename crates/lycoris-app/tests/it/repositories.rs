//! Repositories over real folders: adding (a subfolder, a folder that isn't a repository, one
//! already listed), removing with Undo, the switcher, cloning from a local bare remote (and
//! cancelling), creating with starter files, publishing through the replay transport, and the
//! gate's missing and untrusted states.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    Modifiers, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window,
    div,
};
use lycoris_app::Shell;
use lycoris_app::repositories::{
    CloneDialog, CloneRequest, CloneSource, CloneState, Clones, CreateDialog, NotARepositoryDialog,
    PublishDialog, PublishRepository, RepositoryGate, main_switcher,
};
use lycoris_git::{AheadBehind, CloneOptions, GitEnv, UpstreamState, config_set_global};
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_state::{NoticeAction, RepoState};
use lycoris_store::AccountKey;
use lycoris_testkit::TestRepo;

use crate::operations::{all_notices, dialog, last_toast, press};
use crate::support::{Dirs, TestApp, active_model, app_state, test_services};

pub(crate) const TOKEN: &str = "ghp_FAKErepositoriestoken";

/// Every listed repository's folder, in list order.
fn listed(cx: &mut VisualTestContext) -> Vec<PathBuf> {
    app_state(cx, |state, cx| {
        state
            .workspace
            .read(cx)
            .repositories()
            .iter()
            .map(|model| model.read(cx).path().to_owned())
            .collect()
    })
}

/// The active repository's folder.
fn active_path(cx: &mut VisualTestContext) -> Option<PathBuf> {
    active_model(cx).map(|model| model.read_with(cx, |model, _| model.path().to_owned()))
}

/// Gives `home` a commit identity, so `git init` can make its first commit there.
pub(crate) fn identity(home: &Path) {
    let env = GitEnv::hermetic(home);
    config_set_global("user.name", Some("Ada Lovelace"), &env).unwrap();
    config_set_global("user.email", Some("ada@example.com"), &env).unwrap();
}

/// Builds the git environment of an app from its home directory.
pub(crate) type EnvFor = Box<dyn FnOnce(&Path) -> GitEnv>;

/// An app like [`TestApp`] whose transport serves `exchanges` (JSON objects) and whose git
/// runs with the environment `env` makes from the home (the home's hermetic environment when
/// `None`). The home gets a commit identity.
pub(crate) fn open_app<'a>(
    repo: Option<TestRepo>,
    exchanges: &[String],
    env: Option<EnvFor>,
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    open_app_with(repo, exchanges, env, true, cx)
}

/// [`open_app`], giving the home a commit identity only when `with_identity` is set.
pub(crate) fn open_app_with<'a>(
    repo: Option<TestRepo>,
    exchanges: &[String],
    env: Option<EnvFor>,
    with_identity: bool,
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    let dirs = Dirs::new();
    let home = repo
        .as_ref()
        .map_or_else(|| dirs.home(), |repo| repo.home().to_owned());
    if with_identity {
        identity(&home);
    }
    let exchanges = with_quiet_inbox(exchanges);
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    );
    let paths = dirs.paths.clone();
    let served = transport.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        if let Some(env) = env {
            services.options.env = env(&home);
        }
        if let Some(repo) = &repo {
            let id = services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (TestApp { dirs, repo, shell }, transport, cx)
}

/// `GET /notifications`: an empty inbox whose next poll is a day away. The inbox polls as soon
/// as an account with classic scopes signs in, whatever screen is showing, so tests
/// of other features get this answer instead of an unmatched request.
pub(crate) fn quiet_inbox() -> String {
    r#"{
        "request": { "method": "GET",
                     "url": "https://api.github.com/notifications?all=true&is_done=false&per_page=50" },
        "response": { "status": 200,
                      "headers": { "etag": "W/\"quiet\"", "x-poll-interval": "86400" },
                      "body": [] }
    }"#
    .to_owned()
}

/// `exchanges`, plus [`quiet_inbox`] when they sign in with classic scopes (so the inbox will
/// poll) and serve no notifications of their own (the inbox's tests serve their listings).
fn with_quiet_inbox(exchanges: &[String]) -> Vec<String> {
    let mut all = exchanges.to_vec();
    let signs_in = exchanges.iter().any(|exchange| {
        exchange.contains("\"https://api.github.com/user\"") && exchange.contains("x-oauth-scopes")
    });
    let serves_notifications = exchanges
        .iter()
        .any(|exchange| exchange.contains("api.github.com/notifications"));
    if signs_in && !serves_notifications {
        all.push(quiet_inbox());
    }
    all
}

/// `GET /user` answering for [`TOKEN`] as `ada`.
pub(crate) fn viewer() -> String {
    format!(
        r#"{{
            "request": {{ "method": "GET", "url": "https://api.github.com/user",
                          "headers": {{ "authorization": "Bearer {TOKEN}" }} }},
            "response": {{ "status": 200, "headers": {{ "x-oauth-scopes": "repo, read:org" }},
                           "body": {{ "login": "ada", "id": 1, "name": null,
                                      "avatar_url": "https://avatars.example.com/u/1" }} }}
        }}"#
    )
}

/// `GET /user/memberships/orgs`: no organisations.
pub(crate) fn no_organisations() -> String {
    r#"{
        "request": { "method": "GET",
                     "url": "https://api.github.com/user/memberships/orgs?state=active&per_page=100" },
        "response": { "status": 200, "body": [] }
    }"#
    .to_owned()
}

/// A repository as the REST API describes it.
pub(crate) fn repo_json(name: &str, clone_url: &str) -> String {
    format!(
        r#"{{
            "id": 7, "node_id": "R_7", "name": "{name}", "owner": {{ "login": "ada" }},
            "private": true, "fork": false, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/ada/{name}", "clone_url": "{clone_url}",
            "ssh_url": "git@github.com:ada/{name}.git", "parent": null,
            "permissions": {{ "admin": true, "push": true, "pull": true }}
        }}"#
    )
}

/// `GET /repos/ada/<name>` answering `status` with `body`.
fn lookup(name: &str, status: u16, body: &str) -> String {
    format!(
        r#"{{
            "request": {{ "method": "GET", "url": "https://api.github.com/repos/ada/{name}" }},
            "response": {{ "status": {status}, "body": {body} }}
        }}"#
    )
}

/// Signs in to github.com with [`TOKEN`] (the transport must serve [`viewer`] first).
pub(crate) fn sign_in(cx: &mut VisualTestContext) {
    let session = app_state(cx, |state, _| state.session.clone());
    let task = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
}

/// Adds `path` as a dropped folder is added.
fn add(path: PathBuf, cx: &mut VisualTestContext) {
    cx.update(|_, cx| lycoris_app::repositories::add_folder(path, cx));
}

/// Answers the folder chooser with `path`.
fn choose(path: &Path, cx: &mut VisualTestContext) {
    let path = path.to_owned();
    cx.simulate_path_prompt_response(move |_| Some(vec![path]));
    cx.run_until_parked();
}

/// A repository with one commit.
fn one_commit() -> TestRepo {
    TestRepo::script("write a.txt one\ncommit first")
}

#[gpui::test]
fn adding_a_folder_lists_it_and_makes_it_active(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let repo = one_commit();

    cx.simulate_keystrokes("ctrl-o");
    cx.run_until_parked();
    choose(repo.path(), cx);

    assert_eq!(listed(cx), vec![repo.path().to_owned()]);
    assert_eq!(active_path(cx).as_deref(), Some(repo.path()));
}

#[gpui::test]
fn a_subfolder_adds_the_whole_repository_with_a_note(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let repo = TestRepo::script("write src/lib.rs code\ncommit first");

    add(repo.path().join("src"), cx);
    cx.run_until_parked();

    assert_eq!(listed(cx), vec![repo.path().to_owned()]);
    let toast = last_toast(cx).expect("a note about the top folder");
    assert!(
        toast.title.contains("added the whole repository"),
        "{}",
        toast.title
    );
}

#[gpui::test]
fn adding_a_listed_repository_only_activates_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let other = one_commit();
    add(other.path().to_owned(), cx);
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(other.path()));

    add(app.repo().path().to_owned(), cx);
    cx.run_until_parked();

    assert_eq!(listed(cx).len(), 2, "nothing is listed twice");
    assert_eq!(active_path(cx).as_deref(), Some(app.repo().path()));
}

#[gpui::test]
fn a_folder_that_is_not_a_repository_offers_to_create_one(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app(None, &[], None, cx);
    let folder = app.dirs.home().join("notes");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("todo.txt"), "milk\n").unwrap();

    add(folder.clone(), cx);
    cx.run_until_parked();
    let offer = dialog::<NotARepositoryDialog>(&app, cx).expect("the offer opens");
    assert_eq!(
        offer.read_with(cx, |offer, _| offer.path().to_owned()),
        folder
    );

    offer.update(cx, |offer, cx| offer.create_here(cx));
    cx.run_until_parked();
    let create = dialog::<CreateDialog>(&app, cx).expect("the create dialog replaces it");
    let (name, path) = create.read_with(cx, |create, cx| {
        (
            create.name_input().read(cx).text().to_owned(),
            create.path_input().read(cx).text().to_owned(),
        )
    });
    assert_eq!(name, "notes");
    assert_eq!(path, "~/notes");

    create.update_in(cx, CreateDialog::create);
    cx.run_until_parked();

    assert_eq!(
        active_path(cx),
        Some(std::fs::canonicalize(&folder).unwrap())
    );
    let git = |args: &[&str]| {
        let output = lycoris_git::GitCommand::new(&folder)
            .args(args.iter().copied())
            .env(&GitEnv::hermetic(&app.dirs.home()))
            .run(&lycoris_git::Interrupt::new())
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    assert_eq!(git(&["log", "-1", "--format=%s"]), "Initial commit");
    assert_eq!(git(&["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(folder.join("README.md")).unwrap(),
        "# notes\n"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("todo.txt")).unwrap(),
        "milk\n",
        "the files already there are untouched"
    );
    assert!(
        dialog::<CreateDialog>(&app, cx).is_none(),
        "the dialog closed"
    );
}

#[gpui::test]
fn removing_keeps_the_folder_and_undo_lists_it_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);

    cx.simulate_keystrokes("ctrl-backspace");
    cx.run_until_parked();

    assert_eq!(listed(cx), Vec::<PathBuf>::new());
    assert!(
        app.repo().path().join("a.txt").exists(),
        "files stay on disk"
    );
    let toast = last_toast(cx).expect("the removal is announced");
    assert!(toast.title.starts_with("Removed "), "{}", toast.title);
    let undo = toast
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Custom(name) if name == "Undo"))
        .cloned()
        .expect("with Undo");

    press(&toast, &undo, cx);

    assert_eq!(listed(cx), vec![app.repo().path().to_owned()]);
    assert_eq!(active_path(cx).as_deref(), Some(app.repo().path()));
}

/// A clone that ends in the background leaves the user in the repository they went on with;
/// its toast opens the new one.
#[gpui::test]
fn a_clone_in_the_background_ends_without_switching_repository(cx: &mut TestAppContext) {
    let source = TestRepo::script("write b.txt one\ncommit first");
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let dest = app.dirs.home().join("demo");
    let clones = cx.update(|_, cx| Clones::global(cx));
    let request = CloneRequest {
        name: "demo".into(),
        url: source.path().display().to_string(),
        dest: dest.clone(),
        options: CloneOptions::default(),
    };
    clones.update(cx, |clones, cx| {
        assert!(clones.start(request, cx));
        clones.send_to_background(cx);
    });
    cx.run_until_parked();

    assert_eq!(active_path(cx).as_deref(), Some(app.repo().path()));
    assert_eq!(listed(cx), vec![app.repo().path().to_owned(), dest.clone()]);
    let toast = last_toast(cx).expect("the end is announced");
    press(&toast, &toast.actions[0], cx);
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert!(last_toast(cx).is_none_or(|last| last.id != toast.id));
}

/// Undo of a removal brings back what Lycoris keeps for the repository, not only its folder:
/// its undo history, name, account, pin and place in the list.
#[gpui::test]
fn undoing_a_removal_brings_back_everything_kept_for_the_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let other = TestRepo::script("write b.txt one\ncommit first");
    let account = AccountKey {
        host: "github.com".to_owned(),
        login: "ada".to_owned(),
    };
    let model = active_model(cx).unwrap();
    let id = model.read_with(cx, |model, _| model.id);
    add(other.path().to_owned(), cx);
    cx.run_until_parked();
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    let bound = account.clone();
    workspace.update(cx, |workspace, cx| {
        workspace.activate(id, cx);
        workspace.set_alias(id, "Widgets", cx).detach();
        workspace.set_pinned(id, true, cx).detach();
        workspace.bind_account(id, Some(bound), cx).detach();
    });
    cx.run_until_parked();
    // Something to undo in it.
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"one\n", "discarded");

    cx.dispatch_action(lycoris_app::repositories::Remove);
    cx.run_until_parked();
    assert_eq!(listed(cx), vec![other.path().to_owned()]);
    let toast = last_toast(cx).expect("the removal is announced");
    press(&toast, &NoticeAction::Custom("Undo".into()), cx);

    assert_eq!(
        listed(cx),
        vec![app.repo().path().to_owned(), other.path().to_owned()]
    );
    assert_eq!(active_path(cx).as_deref(), Some(app.repo().path()));
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.alias(id).map(AsRef::as_ref), Some("Widgets"));
        assert!(workspace.is_pinned(id));
        assert_eq!(workspace.account_binding(id), Some(&account));
    });
    cx.dispatch_action(lycoris_app::undo::Undo);
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"two\n", "Undo still knows it");
}

/// Once its toast is gone, a removal is final: a restart does not list the repository.
#[gpui::test]
fn a_removal_nobody_undid_is_saved(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let db = app_state(cx, |state, cx| {
        state.workspace.read(cx).services().db.clone()
    });
    cx.dispatch_action(lycoris_app::repositories::Remove);
    cx.run_until_parked();
    let toast = last_toast(cx).expect("the removal is announced");
    let notices = app_state(cx, |state, _| state.notices.clone());
    notices.update(cx, |notices, cx| notices.dismiss(toast.id, cx));
    cx.run_until_parked();
    assert_eq!(db.repos().unwrap(), Vec::new());
}

#[gpui::test]
fn the_switcher_filters_and_switches(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let other = TestRepo::script("write b.txt two\ncommit second");
    add(other.path().to_owned(), cx);
    cx.run_until_parked();
    assert_eq!(active_path(cx).as_deref(), Some(other.path()));

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let switcher = cx
        .update(|_, cx| main_switcher(cx))
        .expect("the title bar has it");
    let popover = switcher
        .read_with(cx, |switcher, _| switcher.popover().cloned())
        .expect("Ctrl+T opens it");
    assert_eq!(
        popover.read_with(cx, |popover, _| popover.rows().count()),
        2
    );

    let name = app
        .repo()
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    cx.simulate_input(&name);
    cx.run_until_parked();
    let highlighted = popover.read_with(cx, |popover, _| {
        popover.highlighted().map(|row| row.path.clone())
    });
    assert_eq!(highlighted.as_deref(), Some(app.repo().path()));
    let branches: Vec<Option<String>> = popover.read_with(cx, |popover, _| {
        popover
            .rows()
            .map(|row| row.branch.as_ref().map(ToString::to_string))
            .collect()
    });
    assert!(
        branches
            .iter()
            .all(|branch| branch.as_deref() == Some("main"))
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(active_path(cx).as_deref(), Some(app.repo().path()));
    assert!(!switcher.read_with(cx, |switcher, _| switcher.is_open()));
}

/// Each switcher row says how far its current branch is from its upstream: the
/// active repository is one commit ahead ("↑1"), the other's upstream was deleted
/// ("upstream gone").
#[gpui::test]
fn the_switcher_shows_each_branch_against_its_upstream(cx: &mut TestAppContext) {
    let remote = TestRepo::new_bare();
    let url = remote.path().to_string_lossy().into_owned();
    let ahead = TestRepo::script("write a.txt one\ncommit first");
    ahead.git(&["remote", "add", "origin", &url]);
    ahead.git(&["push", "-q", "-u", "origin", "main"]);
    ahead.git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    let gone = TestRepo::script("write b.txt two\ncommit second");
    gone.git(&["remote", "add", "origin", &url]);
    gone.git(&["push", "-q", "-u", "origin", "main:topic"]);
    gone.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    let (_app, cx) = TestApp::with(ahead, cx);
    add(gone.path().to_owned(), cx);
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let popover = cx
        .update(|_, cx| main_switcher(cx))
        .and_then(|switcher| switcher.read_with(cx, |switcher, _| switcher.popover().cloned()))
        .expect("Ctrl+T opens the switcher");
    let states: Vec<Option<UpstreamState>> = popover.read_with(cx, |popover, _| {
        popover.rows().map(|row| row.upstream).collect()
    });
    assert!(
        states.contains(&Some(UpstreamState::Tracking(AheadBehind {
            ahead: 1,
            behind: 0
        }))),
        "{states:?}"
    );
    assert!(states.contains(&Some(UpstreamState::Gone)), "{states:?}");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("upstream-ahead-1").is_some(), "↑1 is drawn");
    assert!(
        cx.debug_bounds("upstream-behind-0").is_none(),
        "a zero count is left out"
    );
    assert!(cx.debug_bounds("upstream-gone").is_some());
}

/// "Recent" lists the repositories opened last, newest first, without the active one; with
/// more than five repositories it leads the list.
#[gpui::test]
fn the_switchers_recent_group_skips_the_active_repository(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let repos: Vec<TestRepo> = (1..=6)
        .map(|n| TestRepo::script(&format!("write {n}.txt {n}\ncommit c{n}")))
        .collect();
    for repo in &repos {
        add(repo.path().to_owned(), cx);
        cx.run_until_parked();
    }
    assert_eq!(active_path(cx).as_deref(), Some(repos[5].path()));

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let popover = cx
        .update(|_, cx| main_switcher(cx))
        .and_then(|switcher| switcher.read_with(cx, |switcher, _| switcher.popover().cloned()))
        .expect("Ctrl+T opens the switcher");
    let listed: Vec<PathBuf> = popover.read_with(cx, |popover, _| {
        popover.rows().map(|row| row.path.clone()).collect()
    });
    let recent: Vec<&Path> = repos[..5].iter().rev().map(TestRepo::path).collect();
    assert_eq!(
        listed
            .iter()
            .take(5)
            .map(PathBuf::as_path)
            .collect::<Vec<_>>(),
        recent,
        "the five opened before the active one, newest first"
    );
    assert_eq!(listed.len(), 5 + 6, "then every repository by owner");
}

/// A bare remote holding one commit on `main`.
fn bare_remote() -> (TestRepo, TestRepo) {
    let source = TestRepo::script("write README.md hello\ncommit First commit");
    let remote = TestRepo::new_bare();
    let url = remote.path().to_string_lossy().into_owned();
    source.git(&["push", "-q", &url, "main"]);
    (source, remote)
}

fn open_clone_dialog(
    app: &TestApp,
    url: &str,
    dest: &Path,
    cx: &mut VisualTestContext,
) -> Entity<CloneDialog> {
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let dialog = dialog::<CloneDialog>(app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    let dest = dest.display().to_string();
    let url = url.to_owned();
    dialog.update(cx, |dialog, cx| {
        dialog
            .url_input()
            .update(cx, |input, cx| input.set_text(&url, cx));
        dialog
            .path_input()
            .update(cx, |input, cx| input.set_text(&dest, cx));
    });
    dialog
}

#[gpui::test]
fn tab_and_the_arrows_switch_the_clone_dialogs_source(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    let source = |cx: &mut VisualTestContext| clone.read_with(cx, |clone, _| clone.source());
    assert_eq!(
        source(cx),
        CloneSource::Url,
        "signed out, the URL tab opens"
    );

    // The URL field has focus; Tab moves on to the path field.
    let path_before = clone.read_with(cx, |clone, cx| {
        clone.path_input().read(cx).text().to_owned()
    });
    cx.simulate_keystrokes("tab");
    cx.simulate_input("x");
    assert_eq!(
        clone.read_with(cx, |clone, cx| clone
            .path_input()
            .read(cx)
            .text()
            .to_owned()),
        format!("{path_before}x"),
        "Tab moved to the path field"
    );

    // Shift+Tab twice reaches the source control above the URL field; ← shows GitHub.
    cx.simulate_keystrokes("shift-tab shift-tab left");
    cx.run_until_parked();
    assert_eq!(source(cx), CloneSource::GitHub);
    assert!(
        dialog::<CloneDialog>(&app, cx).is_some(),
        "the arrows never close the dialog"
    );
}

#[gpui::test]
fn cloning_from_a_bare_remote_opens_the_clone(cx: &mut TestAppContext) {
    let (source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("code").join("hello");
    let url = remote.path().to_string_lossy().into_owned();
    open_clone_dialog(&app, &url, &dest, cx);

    // Enter in the focused URL field clones, once.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let tasks = app_state(cx, |state, cx| state.tasks.read(cx).tasks().count());
    assert_eq!(tasks, 1, "one clone ran");
    let dest = std::fs::canonicalize(&dest).unwrap();
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert_eq!(
        std::fs::read_to_string(dest.join("README.md")).unwrap(),
        "hello\n"
    );
    assert!(
        dialog::<CloneDialog>(&app, cx).is_none(),
        "the dialog closes"
    );
    let folder = app_state(cx, |state, cx| {
        state.settings.read(cx).settings().git.clone_folder.clone()
    });
    assert_eq!(folder, "~/code", "the clone folder remembers where it went");
    // A clone gets a commit-graph that its later fetches keep current.
    lycoris_testkit::git_in(&dest, &["commit-graph", "verify"]);
    assert!(dest.join(".git/objects/info/commit-graph").exists());
    assert_eq!(local_config(&dest, "fetch.writeCommitGraph"), "true");
    drop(source);
}

/// One value from the repository's own configuration file, empty when it is not set there.
fn local_config(dir: &Path, key: &str) -> String {
    lycoris_testkit::git_in(dir, &["config", "--local", "--default=", "--get", key])
        .trim()
        .to_owned()
}

#[gpui::test]
fn an_opened_repository_is_never_given_a_commit_graph(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    cx.run_until_parked();
    let repo = app.repo.as_ref().expect("the test opened a repository");
    assert!(active_path(cx).is_some(), "the repository is open");
    assert!(!repo.path().join(".git/objects/info/commit-graph").exists());
    assert_eq!(local_config(repo.path(), "fetch.writeCommitGraph"), "");
}

#[gpui::test]
fn cancelling_a_clone_leaves_nothing_behind(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("hello");
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    let clones = cx.update(|_, cx| Clones::global(cx));

    clone.update(cx, CloneDialog::clone_repository);
    assert!(clones.read_with(cx, |clones, _| clones.is_running()));
    clones.update(cx, Clones::cancel);
    cx.run_until_parked();

    assert!(!dest.exists(), "the clone's folder is gone");
    assert_eq!(listed(cx), Vec::<PathBuf>::new());
    assert!(clones.read_with(cx, |clones, _| clones.run().is_none()));
    assert!(
        dialog::<CloneDialog>(&app, cx).is_some(),
        "the form shows again"
    );
}

#[gpui::test]
fn a_folder_in_the_way_is_shown_on_the_path_field(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("taken");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("keep.txt"), "mine").unwrap();
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    let clones = cx.update(|_, cx| Clones::global(cx));

    clone.update(cx, CloneDialog::clone_repository);
    cx.run_until_parked();

    assert!(clones.read_with(cx, |clones, _| !matches!(
        clones.run().map(|run| &run.state),
        Some(CloneState::Running(_))
    )));
    let error = clone.read_with(cx, |clone, _| clone.path_error().cloned());
    assert_eq!(
        error.as_deref(),
        Some(format!("{} already exists and isn't empty", dest.display()).as_str()),
        "the reason shows on the path field"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("keep.txt")).unwrap(),
        "mine"
    );
    assert_eq!(listed(cx), Vec::<PathBuf>::new());
}

#[gpui::test]
fn a_clone_started_elsewhere_fails_against_its_own_folder(cx: &mut TestAppContext) {
    // As step 3 of the first run starts a clone and then shows the dialog.
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("taken");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("keep.txt"), "mine").unwrap();
    let url = remote.path().to_string_lossy().into_owned();
    let clones = cx.update(|_, cx| Clones::global(cx));
    clones.update(cx, |clones, cx| {
        clones.start(
            CloneRequest {
                name: "hello".into(),
                url: url.clone(),
                dest: dest.clone(),
                options: CloneOptions::default(),
            },
            cx,
        );
    });

    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();

    let clone = dialog::<CloneDialog>(&app, cx).expect("the dialog shows the clone");
    let (shown_url, shown_path, error) = clone.read_with(cx, |clone, cx| {
        (
            clone.url_input().read(cx).text().to_owned(),
            clone.path_input().read(cx).text().to_owned(),
            clone.path_error().cloned(),
        )
    });
    assert_eq!(shown_url, url);
    assert_eq!(shown_path, "~/taken");
    assert_eq!(
        error.as_deref(),
        Some(format!("{} already exists and isn't empty", dest.display()).as_str())
    );
}

#[gpui::test]
fn cancelling_a_clone_into_an_empty_folder_keeps_the_folder(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("prepared");
    std::fs::create_dir_all(&dest).unwrap();
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    let clones = cx.update(|_, cx| Clones::global(cx));

    clone.update(cx, CloneDialog::clone_repository);
    clones.update(cx, Clones::cancel);
    cx.run_until_parked();

    assert!(dest.is_dir(), "a folder the user made is never deleted");
    assert_eq!(
        std::fs::read_dir(&dest).unwrap().count(),
        0,
        "and nothing the clone wrote stays in it"
    );
    assert_eq!(listed(cx), Vec::<PathBuf>::new());
}

#[gpui::test]
fn creating_signed_out_offers_no_templates_and_commits_the_readme(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app(None, &[], None, cx);
    cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    let create = dialog::<CreateDialog>(&app, cx).expect("Ctrl+N opens it");
    let dest = app.dirs.home().join("projects").join("tools");
    let shown = dest.display().to_string();
    create.update(cx, |create, cx| {
        assert_eq!(create.starter_options(), (Vec::new(), Vec::new()));
        assert!(!create.publishes(), "nobody to publish as");
        create
            .name_input()
            .update(cx, |input, cx| input.set_text("tools", cx));
        create
            .path_input()
            .update(cx, |input, cx| input.set_text(&shown, cx));
        create
            .branch_input()
            .update(cx, |input, cx| input.set_text("trunk", cx));
    });

    // Enter in the focused name field creates the repository, once.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let dest = std::fs::canonicalize(&dest).unwrap();
    assert_eq!(active_path(cx).as_deref(), Some(dest.as_path()));
    assert_eq!(listed(cx), std::slice::from_ref(&dest), "listed once");
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["rev-list", "--count", "HEAD"]),
        "1\n",
        "one initial commit"
    );
    let notices: Vec<_> = all_notices(cx)
        .into_iter()
        .map(|notice| notice.title)
        .collect();
    assert!(notices.is_empty(), "nothing went wrong: {notices:?}");
    assert_eq!(
        std::fs::read_to_string(dest.join("README.md")).unwrap(),
        "# tools\n"
    );
    let model = active_model(cx).unwrap();
    let head = model.read_with(cx, |model, _| {
        model.snapshot().map(|snapshot| snapshot.head.clone())
    });
    assert!(
        matches!(&head, Some(lycoris_git::Head::Branch { name, .. }) if name == "trunk"),
        "{head:?}"
    );
}

#[gpui::test]
fn closing_the_create_dialog_before_it_writes_creates_nothing(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app(None, &[], None, cx);
    cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    let create = dialog::<CreateDialog>(&app, cx).expect("Ctrl+N opens it");
    let dest = app.dirs.home().join("second-thoughts");
    let shown = dest.display().to_string();
    create.update(cx, |create, cx| {
        create
            .name_input()
            .update(cx, |input, cx| input.set_text("second-thoughts", cx));
        create
            .path_input()
            .update(cx, |input, cx| input.set_text(&shown, cx));
    });

    create.update_in(cx, CreateDialog::create);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(dialog::<CreateDialog>(&app, cx).is_none());
    assert!(!dest.exists(), "nothing was written");
    assert_eq!(listed(cx), Vec::<PathBuf>::new());
}

#[gpui::test]
fn creating_signed_in_writes_the_chosen_gitignore_and_license(cx: &mut TestAppContext) {
    let exchanges = [
        viewer(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/gitignore/templates" },
             "response": { "status": 200, "body": ["Rust", "Node"] } }"#
            .to_owned(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/licenses?per_page=100" },
             "response": { "status": 200, "body": [
                 { "key": "mit", "name": "MIT License", "spdx_id": "MIT" } ] } }"#
            .to_owned(),
        viewer(),
        no_organisations(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/gitignore/templates/Rust" },
             "response": { "status": 200, "body": { "name": "Rust", "source": "/target\n" } } }"#
            .to_owned(),
        r#"{ "request": { "method": "GET", "url": "https://api.github.com/licenses/mit" },
             "response": { "status": 200, "body": { "key": "mit", "name": "MIT License",
                 "spdx_id": "MIT", "body": "Copyright (c) [year] [fullname]\n" } } }"#
            .to_owned(),
    ];
    // With a repository listed, so the first-run screen (which would list your
    // repositories) stays hidden.
    let (app, transport, cx) = open_app(Some(one_commit()), &exchanges, None, cx);
    sign_in(cx);
    cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    let create = dialog::<CreateDialog>(&app, cx).expect("Ctrl+N opens it");
    let dest = app.dirs.home().join("crate");
    let shown = dest.display().to_string();
    create.update(cx, |create, cx| {
        assert_eq!(
            create.starter_options(),
            (
                vec!["Rust".to_owned(), "Node".to_owned()],
                vec!["mit".to_owned()]
            )
        );
        assert!(create.publishes(), "on when signed in");
        create.set_publish(false, cx);
        create.set_readme(false, cx);
        create
            .name_input()
            .update(cx, |input, cx| input.set_text("crate", cx));
        create
            .path_input()
            .update(cx, |input, cx| input.set_text(&shown, cx));
    });

    // Both pickers filter as you type; Enter takes the first match.
    choose_template(&create, "create-gitignore", "ru", &["Rust"], cx);
    choose_template(&create, "create-license", "mit", &["MIT License"], cx);

    create.update_in(cx, CreateDialog::create);
    cx.run_until_parked();

    assert_eq!(
        std::fs::read_to_string(dest.join(".gitignore")).unwrap(),
        "/target\n"
    );
    let license = std::fs::read_to_string(dest.join("LICENSE")).unwrap();
    assert!(license.ends_with(" Ada Lovelace\n"), "{license}");
    assert!(!license.contains("[year]"), "{license}");
    assert!(!dest.join("README.md").exists());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// Opens the create dialog's picker drawn as `picker` and closes it with Escape, opens it
/// again, types `query`, checks the options it keeps, and presses Enter. Neither key reaches
/// the dialog around it.
fn choose_template(
    create: &Entity<CreateDialog>,
    picker: &'static str,
    query: &str,
    kept: &[&str],
    cx: &mut VisualTestContext,
) {
    let entity = create.read_with(cx, |create, _| {
        if picker == "create-gitignore" {
            create.gitignore_picker().clone()
        } else {
            create.license_picker().clone()
        }
    });
    let trigger = cx.debug_bounds(picker).expect("the picker is drawn");
    cx.simulate_click(trigger.center(), Modifiers::none());
    assert!(entity.read_with(cx, |picker, _| picker.is_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!entity.read_with(cx, |picker, _| picker.is_open()));
    assert!(
        cx.debug_bounds(picker).is_some(),
        "Escape closed the picker, not the dialog"
    );

    cx.simulate_click(trigger.center(), Modifiers::none());
    cx.simulate_input(query);
    let shown: Vec<String> = entity.read_with(cx, |picker, cx| {
        picker
            .shown(cx)
            .into_iter()
            .map(|(_, name)| name.to_string())
            .collect()
    });
    assert_eq!(shown, kept, "{picker} keeps the matches of {query:?}");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!entity.read_with(cx, |picker, _| picker.is_open()));
    assert!(
        cx.debug_bounds(picker).is_some(),
        "Enter chose a template without creating the repository"
    );
}

/// An app over a repository with one commit, signed in, with the publish dialog open and its
/// name set to `hello`.
fn publish_dialog<'a>(
    more: &[String],
    cx: &'a mut TestAppContext,
) -> (
    TestApp,
    Arc<ReplayTransport>,
    Entity<PublishDialog>,
    &'a mut VisualTestContext,
) {
    let mut exchanges = vec![viewer(), viewer(), no_organisations()];
    exchanges.extend_from_slice(more);
    let repo = TestRepo::script("write README.md hello\ncommit First commit");
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.dispatch_action(PublishRepository);
    cx.run_until_parked();
    let publish = dialog::<PublishDialog>(&app, cx).expect("the publish dialog opens");
    publish.update(cx, |publish, cx| {
        assert_eq!(publish.owners().len(), 1);
        publish
            .name_input()
            .update(cx, |input, cx| input.set_text("hello", cx));
    });
    (app, transport, publish, cx)
}

#[gpui::test]
fn a_taken_name_shows_on_the_field_before_anything_changes(cx: &mut TestAppContext) {
    let taken = repo_json("hello", "https://github.com/ada/hello.git");
    let (app, transport, publish, cx) = publish_dialog(&[lookup("hello", 200, &taken)], cx);

    publish.update_in(cx, PublishDialog::publish);
    cx.run_until_parked();

    let error = publish.read_with(cx, |publish, _| publish.name_error().cloned());
    assert_eq!(
        error.as_deref(),
        Some("ada already has a repository named hello")
    );
    assert_eq!(app.repo().git(&["remote"]), "", "no remote was added");
    assert!(
        dialog::<PublishDialog>(&app, cx).is_some(),
        "the dialog stays open"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn publishing_adds_origin_and_the_branch_tracks_it(cx: &mut TestAppContext) {
    let remote = TestRepo::new_bare();
    let url = remote.path().to_string_lossy().into_owned();
    let created = format!(
        r#"{{
            "request": {{ "method": "POST", "url": "https://api.github.com/user/repos",
                          "body": {{ "name": "hello", "private": true }} }},
            "response": {{ "status": 201, "body": {} }}
        }}"#,
        repo_json("hello", &url)
    );
    let missing = lookup("hello", 404, r#"{ "message": "Not Found" }"#);
    let (app, transport, _publish, cx) = publish_dialog(&[missing, created], cx);

    // Enter in the focused name field publishes, once.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        dialog::<PublishDialog>(&app, cx).is_none(),
        "the dialog closes"
    );
    let creates = transport
        .requests()
        .iter()
        .filter(|request| request.method() == "POST")
        .count();
    assert_eq!(creates, 1, "one repository was created");
    assert_eq!(app.repo().git(&["remote", "get-url", "origin"]).trim(), url);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"])
            .trim(),
        "origin/main"
    );
    assert_eq!(
        remote.rev_parse("refs/heads/main"),
        app.repo().rev_parse("HEAD")
    );
    let toast = last_toast(cx).expect("success is announced");
    assert_eq!(toast.title, "Published ada/hello");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn publishing_finishes_when_the_dialog_is_closed(cx: &mut TestAppContext) {
    let remote = TestRepo::new_bare();
    let url = remote.path().to_string_lossy().into_owned();
    let created = format!(
        r#"{{
            "request": {{ "method": "POST", "url": "https://api.github.com/user/repos",
                          "body": {{ "name": "hello", "private": true }} }},
            "response": {{ "status": 201, "body": {} }}
        }}"#,
        repo_json("hello", &url)
    );
    let missing = lookup("hello", 404, r#"{ "message": "Not Found" }"#);
    let (app, transport, publish, cx) = publish_dialog(&[missing, created], cx);

    publish.update_in(cx, PublishDialog::publish);
    // Esc in the name field closes the dialog before the request goes out.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(dialog::<PublishDialog>(&app, cx).is_none());
    assert_eq!(
        app.repo().git(&["remote", "get-url", "origin"]).trim(),
        url,
        "the repository created on GitHub is connected"
    );
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"])
            .trim(),
        "origin/main"
    );
    let toast = last_toast(cx).expect("the outcome is announced");
    assert_eq!(toast.title, "Published ada/hello");
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// A view that puts the gate around a marker, shown in the dialog layer.
struct GateHost;

impl Render for GateHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(RepositoryGate::new(
            div()
                .debug_selector(|| "gated-content".into())
                .child("content"),
        ))
    }
}

/// Shows a [`GateHost`] over the window and lays it out.
fn show_gate(app: &TestApp, cx: &mut VisualTestContext) {
    let shell = app.shell.clone();
    cx.update(|window, cx| {
        let host = cx.new(|_| GateHost);
        shell.update(cx, |shell, cx| {
            shell.show_dialog_view(host.into(), window, cx);
        });
    });
    cx.run_until_parked();
}

/// Clicks the middle of the element with `selector`.
fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn an_open_repository_shows_the_content(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    show_gate(&app, cx);
    assert!(cx.debug_bounds("gated-content").is_some());
    assert!(cx.debug_bounds("repository-gate").is_none());
}

#[gpui::test]
fn a_missing_repository_is_located_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let moved = app.dirs.home().join("moved");
    std::fs::rename(app.repo().path(), &moved).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Missing
    );

    show_gate(&app, cx);
    assert!(cx.debug_bounds("gated-content").is_none());
    click("gate-locate", cx);
    choose(&moved, cx);

    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Open
    );
    assert_eq!(
        active_path(cx),
        Some(std::fs::canonicalize(&moved).unwrap())
    );
    // Put the folder back so the fixture cleans up after itself.
    std::fs::rename(&moved, app.repo().path()).unwrap();
}

#[gpui::test]
fn trusting_a_folder_runs_only_on_click(cx: &mut TestAppContext) {
    let repo = one_commit();
    let home = repo.home().to_owned();
    let env: EnvFor =
        Box::new(|home| GitEnv::hermetic(home).with_var("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1"));
    let (app, _transport, cx) = open_app(Some(repo), &[], Some(env), cx);
    let model = active_model(cx).unwrap();
    assert!(matches!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Untrusted { .. }
    ));
    let config = || std::fs::read_to_string(home.join(".gitconfig")).unwrap_or_default();

    show_gate(&app, cx);
    assert!(!config().contains("safe.directory") && !config().contains("[safe]"));
    click("gate-trust", cx);

    let expected = format!("directory = {}", app.repo().path().display());
    assert!(config().contains(&expected), "{}", config());
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Open
    );
}

/// A bare remote whose `main` holds the submodule `lib` (another bare remote) and which also
/// has a branch `feature` (without the submodule). Returns the remote and the submodule's
/// remote, which must outlive the clone.
fn remote_with_submodule_and_branch() -> (TestRepo, TestRepo) {
    let library = TestRepo::new_bare();
    let library_seed = TestRepo::script("write lib.txt library\ncommit library");
    library_seed.git(&["push", "-q", library.path().to_str().unwrap(), "main"]);
    let remote = TestRepo::new_bare();
    let seed = TestRepo::script(
        "write a.txt one
         commit first
         branch feature
         switch feature
         write f.txt feature
         commit on feature
         switch main",
    );
    let library_url = library.path().to_string_lossy().into_owned();
    seed.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &library_url,
        "lib",
    ]);
    seed.git(&["commit", "-qm", "add the library"]);
    seed.git(&[
        "push",
        "-q",
        remote.path().to_str().unwrap(),
        "main",
        "feature",
    ]);
    (remote, library)
}

/// The app's git, allowing `file://` submodules (git refuses them by default).
fn allowing_file_submodules() -> EnvFor {
    Box::new(|home| GitEnv::hermetic(home).with_config("protocol.file.allow", "always"))
}

#[gpui::test]
fn a_clone_includes_the_submodules_by_default(cx: &mut TestAppContext) {
    let (remote, _library) = remote_with_submodule_and_branch();
    let (app, _transport, cx) = open_app(None, &[], Some(allowing_file_submodules()), cx);
    let dest = app.dirs.home().join("with-lib");
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    assert!(cx.debug_bounds("clone-options").is_some());
    let (branch, submodules) = clone.read_with(cx, |clone, cx| {
        (
            clone.branch_input().read(cx).text().to_owned(),
            clone.includes_submodules(),
        )
    });
    assert_eq!(branch, "", "empty means the remote's default branch");
    assert!(submodules, "on by default");

    clone.update(cx, CloneDialog::clone_repository);
    cx.run_until_parked();

    let status = lycoris_testkit::git_in(&dest, &["submodule", "status"]);
    assert!(
        status.starts_with(' ') && status.contains(" lib"),
        "initialized at the recorded commit: {status:?}"
    );
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["branch", "--show-current"]).trim(),
        "main"
    );
}

#[gpui::test]
fn a_clone_checks_out_the_chosen_branch_without_submodules(cx: &mut TestAppContext) {
    let (remote, _library) = remote_with_submodule_and_branch();
    let (app, _transport, cx) = open_app(None, &[], Some(allowing_file_submodules()), cx);
    let dest = app.dirs.home().join("on-feature");
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    clone.update(cx, |clone, cx| {
        clone
            .branch_input()
            .update(cx, |input, cx| input.set_text("feature", cx));
    });
    let checkbox = cx
        .debug_bounds("clone-submodules")
        .expect("the submodules checkbox is drawn");
    cx.simulate_click(checkbox.center(), Modifiers::none());
    assert!(!clone.read_with(cx, |clone, _| clone.includes_submodules()));

    clone.update(cx, CloneDialog::clone_repository);
    cx.run_until_parked();

    assert_eq!(
        lycoris_testkit::git_in(&dest, &["branch", "--show-current"]).trim(),
        "feature"
    );
    assert!(dest.join("f.txt").exists());
}

#[gpui::test]
fn a_clone_runs_as_a_task_centre_task(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("hello");
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);
    // A task is named after the repository cloned: the remote's folder.
    let label = format!(
        "Cloning {}",
        remote.path().file_name().unwrap().to_string_lossy()
    );

    clone.update(cx, CloneDialog::clone_repository);
    let running: Vec<String> = app_state(cx, |state, cx| {
        state
            .tasks
            .read(cx)
            .running()
            .map(|task| task.label.to_string())
            .collect()
    });
    assert_eq!(running, [label.as_str()]);
    assert!(
        cx.debug_bounds("task-indicator").is_some(),
        "the status bar shows it"
    );
    cx.run_until_parked();

    let finished = app_state(cx, |state, cx| {
        state
            .tasks
            .read(cx)
            .tasks()
            .map(|task| (task.label.to_string(), task.state.clone(), task.repo))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        finished,
        [(
            label,
            lycoris_state::TaskState::Succeeded,
            lycoris_state::TaskScope::App
        )]
    );
    assert!(
        cx.debug_bounds("task-indicator").is_none(),
        "the indicator leaves once nothing runs"
    );
}

#[gpui::test]
fn a_clone_cancelled_from_the_task_centre_stops(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let (app, cx) = TestApp::new(cx);
    let dest = app.dirs.home().join("hello");
    let url = remote.path().to_string_lossy().into_owned();
    let clone = open_clone_dialog(&app, &url, &dest, cx);

    clone.update(cx, CloneDialog::clone_repository);
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    let id = tasks.read_with(cx, |tasks, _| tasks.running().next().map(|task| task.id));
    let id = id.expect("the clone is running");
    assert!(tasks.update(cx, |tasks, _| tasks.cancel(id)));
    cx.run_until_parked();

    assert!(!dest.exists(), "the clone's folder is gone");
    let state = tasks.read_with(cx, |tasks, _| tasks.get(id).map(|task| task.state.clone()));
    assert_eq!(state, Some(lycoris_state::TaskState::Cancelled));
    assert!(tasks.read_with(cx, |tasks, _| tasks.can_retry(id)));
    assert_eq!(listed(cx), Vec::<PathBuf>::new());
}

/// Drops `paths` on the middle of the window.
fn drop_paths(paths: Vec<PathBuf>, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds("sheet")
        .expect("the sheet is drawn")
        .center();
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position,
        paths: gpui::ExternalPaths(paths.into()),
    });
    cx.simulate_event(gpui::FileDropEvent::Submit { position });
    cx.run_until_parked();
}

#[gpui::test]
fn folders_dropped_anywhere_are_each_added(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let first = one_commit();
    let second = one_commit();

    drop_paths(vec![first.path().to_owned(), second.path().to_owned()], cx);

    let mut added = listed(cx);
    added.sort();
    let mut expected = vec![first.path().to_owned(), second.path().to_owned()];
    expected.sort();
    assert_eq!(added, expected);
}

#[gpui::test]
fn a_dropped_file_asks_for_a_folder(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(one_commit(), cx);
    let file = app.repo().path().join("a.txt");

    drop_paths(vec![file], cx);

    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Drop a folder to add a repository")
    );
    assert_eq!(listed(cx), vec![app.repo().path().to_owned()]);
}

/// On a desktop without a folder chooser, Add asks for the folder's path as text instead
/// of stopping at an error. A path with no folder keeps the dialog open and says so.
#[gpui::test]
fn without_a_folder_chooser_the_folder_is_typed(cx: &mut TestAppContext) {
    use lycoris_app::repositories::{FolderPathDialog, NO_FOLDER, chosen_or_typed_folder};

    let (app, cx) = TestApp::new(cx);
    let repo = one_commit();
    let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
    cx.update(|_, cx| {
        let answer = answer.clone();
        cx.spawn(async move |cx| {
            let failed = Ok(Err(anyhow::anyhow!("no file chooser portal")));
            let typed = chosen_or_typed_folder(failed, "Add repository", cx).await;
            *answer.borrow_mut() = Some(typed);
        })
        .detach();
    });
    cx.run_until_parked();

    let typing = dialog::<FolderPathDialog>(&app, cx).expect("the path is asked for");
    assert!(
        !all_notices(cx)
            .iter()
            .any(|notice| notice.title.as_ref() == "Couldn't open the folder chooser"),
        "the failure is not reported: the dialog takes its place"
    );
    let missing = repo.path().join("not-here");
    typing.update_in(cx, |dialog, window, cx| {
        dialog.field().update(cx, |field, cx| {
            field.set_text(&missing.display().to_string(), cx);
        });
        dialog.save(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        typing.read_with(cx, |dialog, _| dialog.problem().cloned()),
        Some(NO_FOLDER.into())
    );
    assert!(dialog::<FolderPathDialog>(&app, cx).is_some(), "still open");
    assert!(answer.borrow().is_none(), "nothing answered yet");

    // Typed, as the user would: the note goes with the first change.
    typing.update(cx, |dialog, cx| {
        dialog
            .field()
            .update(cx, |field, cx| field.set_text("", cx));
    });
    cx.simulate_input(&repo.path().display().to_string());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(
        typing.read_with(cx, |dialog, _| dialog.problem().cloned()),
        None,
        "typing clears the note"
    );
    let open = cx
        .debug_bounds("repository-folder-path-open")
        .expect("the Open button is drawn");
    cx.simulate_click(open.center(), Modifiers::none());
    cx.run_until_parked();

    assert!(
        dialog::<FolderPathDialog>(&app, cx).is_none(),
        "Open closes it"
    );
    assert_eq!(*answer.borrow(), Some(Some(repo.path().to_owned())));
}

/// Browse… before the name is typed chooses where the new folder goes, not the folder that
/// becomes the repository: the chosen folder itself, with everything in it, is never
/// turned into one.
#[gpui::test]
fn a_repository_named_after_browsing_goes_into_its_own_folder(cx: &mut TestAppContext) {
    let (app, _transport, cx) = open_app(None, &[], None, cx);
    let parent = app.dirs.home().join("work");
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(parent.join("taxes.txt"), "private\n").unwrap();
    cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    let create = dialog::<CreateDialog>(&app, cx).expect("Ctrl+N opens it");
    let path = |cx: &mut VisualTestContext| {
        create.read_with(cx, |create, cx| {
            create.path_input().read(cx).text().to_owned()
        })
    };

    click("create-browse", cx);
    choose(&parent, cx);
    assert_eq!(path(cx), "~/work");
    let name = create.read_with(cx, |create, _| create.name_input().clone());
    cx.update(|window, cx| window.focus(&name.focus_handle(cx), cx));
    cx.simulate_input("tools");
    cx.run_until_parked();
    assert_eq!(path(cx), "~/work/tools");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        !parent.join(".git").exists(),
        "the chosen folder is no repository"
    );
    assert_eq!(
        active_path(cx),
        Some(std::fs::canonicalize(parent.join("tools")).unwrap())
    );
}

/// The clone dialog's Browse… chooses the parent folder too, also before there is a URL to
/// name the clone's own folder after.
#[gpui::test]
fn a_url_pasted_after_browsing_clones_below_the_chosen_folder(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let url = remote.path().to_string_lossy().into_owned();
    let (app, cx) = TestApp::new(cx);
    let parent = app.dirs.home().join("work");
    std::fs::create_dir_all(&parent).unwrap();
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");

    click("clone-browse", cx);
    choose(&parent, cx);
    let field = clone.read_with(cx, |clone, _| clone.url_input().clone());
    cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    cx.simulate_input(&url);
    cx.run_until_parked();

    let name = remote.path().file_stem().unwrap();
    assert_eq!(
        clone
            .read_with(cx, CloneDialog::request)
            .map(|request| request.dest),
        Some(parent.join(name))
    );
}

/// A folder name typed by hand stays when Browse… chooses the parent, also while there is no
/// URL yet, and the URL pasted then does not replace it.
#[gpui::test]
fn a_typed_folder_name_survives_browsing_before_the_url(cx: &mut TestAppContext) {
    let (_source, remote) = bare_remote();
    let url = remote.path().to_string_lossy().into_owned();
    let (app, cx) = TestApp::new(cx);
    let parent = app.dirs.home().join("work");
    std::fs::create_dir_all(&parent).unwrap();
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    let (path, url_field) = clone.read_with(cx, |clone, _| {
        (clone.path_input().clone(), clone.url_input().clone())
    });
    cx.update(|window, cx| window.focus(&path.focus_handle(cx), cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("~/elsewhere/mine");

    click("clone-browse", cx);
    choose(&parent, cx);
    cx.update(|window, cx| window.focus(&url_field.focus_handle(cx), cx));
    cx.simulate_input(&url);
    cx.run_until_parked();

    assert_eq!(
        clone
            .read_with(cx, CloneDialog::request)
            .map(|request| request.dest),
        Some(parent.join("mine"))
    );
}

/// A push that fails after GitHub made the repository says so: the repository is there, and
/// publishing again could only fail.
#[gpui::test]
fn a_push_that_fails_after_the_repository_was_created_says_it_exists(cx: &mut TestAppContext) {
    let nowhere = tempfile::tempdir().unwrap();
    let url = nowhere
        .path()
        .join("gone.git")
        .to_string_lossy()
        .into_owned();
    let created = format!(
        r#"{{
            "request": {{ "method": "POST", "url": "https://api.github.com/user/repos",
                          "body": {{ "name": "hello", "private": true }} }},
            "response": {{ "status": 201, "body": {} }}
        }}"#,
        repo_json("hello", &url)
    );
    let missing = lookup("hello", 404, r#"{ "message": "Not Found" }"#);
    let (app, _transport, publish, cx) = publish_dialog(&[missing, created], cx);

    publish.update_in(cx, PublishDialog::publish);
    cx.run_until_parked();

    assert!(
        dialog::<PublishDialog>(&app, cx).is_none(),
        "there is nothing left to publish"
    );
    let notice = all_notices(cx)
        .into_iter()
        .find(|notice| notice.title == "Created ada/hello on GitHub, but the push failed")
        .expect("the outcome is announced");
    assert!(
        notice
            .actions
            .contains(&NoticeAction::Open("https://github.com/ada/hello".into()))
    );
}

/// The GitHub tab's list follows the selection from the keyboard.
#[gpui::test]
fn the_clone_dialog_scrolls_to_the_selected_repository(cx: &mut TestAppContext) {
    let repos: Vec<String> = (0..30)
        .map(|n| {
            format!(
                r#"{{ "name": "repo-{n}", "owner": {{ "login": "ada" }}, "description": null,
                     "private": false, "fork": false, "pushed_at": "2026-11-30T10:00:00Z",
                     "clone_url": "https://github.com/ada/repo-{n}.git",
                     "ssh_url": "git@github.com:ada/repo-{n}.git" }}"#
            )
        })
        .collect();
    let listing = format!(
        r#"{{ "request": {{ "method": "GET",
                 "url": "https://api.github.com/user/repos?per_page=100&sort=pushed" }},
              "response": {{ "status": 200, "body": [{}] }} }}"#,
        repos.join(",")
    );
    let (app, _transport, cx) = open_app(None, &[viewer(), listing], None, cx);
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    let clone = dialog::<CloneDialog>(&app, cx).expect("Ctrl+Shift+O opens the clone dialog");
    assert_eq!(
        clone.read_with(cx, |clone, _| clone.source()),
        CloneSource::GitHub
    );
    let in_view = |row: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let list = cx.debug_bounds("clone-repos").expect("the list is drawn");
        let row = cx.debug_bounds(row).expect("the row is laid out");
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(!in_view("clone-repo-29", cx));
    assert!(cx.debug_bounds("clone-repo-row-0").is_some());
    let drawn = cx.debug_bounds("clone-repo-row-29");
    assert!(drawn.is_none(), "a repository out of view is not drawn");
    for _ in 0..30 {
        cx.simulate_keystrokes("down");
    }
    assert!(in_view("clone-repo-29", cx));
}
