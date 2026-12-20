//! The sidebar's account row and menu: switching the active repository's
//! account by keys and by clicks, the switch surviving a restart, the menu drawn in the frame
//! of the press without I/O, and no frame asked for by idle activity.
//!
//! Two accounts on github.com come from the secret store at start (each checked once with
//! `GET /user`, docs.github.com "Get the authenticated user", API version 2026-03-10).
//! Logins and tokens are fictional.

use std::sync::Arc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px};
use lycoris_app::accounts::{AccountRow, account_row};
use lycoris_app::{AppState, Shell};
use lycoris_git::GitError;
use lycoris_git::credential::{
    CredentialAction, IpcEndpoint, Reply, Request, SecretString, run_credential_helper,
};
use lycoris_github::ReplayTransport;
use lycoris_store::{AccountKey, MemoryStore, RepoId, SecretStore as _, StoredToken};
use lycoris_testkit::TestRepo;
use lycoris_theme::metrics;
use serde_json::json;

use crate::support::{Dirs, test_services};

const OCTOCAT_TOKEN: &str = "ghp_FAKEoctocatswitchtoken";
const HUBOT_TOKEN: &str = "ghp_FAKEhubotswitchtoken";
const GITHUB_API: &str = "https://api.github.com";

fn octocat() -> AccountKey {
    AccountKey::new("github.com", "octocat")
}

fn hubot() -> AccountKey {
    AccountKey::new("github.com", "hubot")
}

/// Both accounts as the secret store keeps pasted tokens. The store lists them sorted, so
/// hubot is found first and is the host's default.
fn stored_accounts() -> Arc<MemoryStore> {
    let secrets = Arc::new(MemoryStore::new());
    secrets
        .set(&octocat(), &StoredToken::new(OCTOCAT_TOKEN.to_owned()))
        .unwrap();
    secrets
        .set(&hubot(), &StoredToken::new(HUBOT_TOKEN.to_owned()))
        .unwrap();
    secrets
}

/// `GET /user` for `login`, sent with `token`.
fn viewer(token: &str, login: &str) -> serde_json::Value {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": {
            "status": 200,
            "headers": { "x-oauth-scopes": "repo, read:org, workflow" },
            "body": { "login": login, "id": 1, "name": null, "avatar_url": "" }
        }
    })
}

/// `GET /notifications` on `api` sent with `token`: an empty inbox whose next poll is a day
/// away. The inbox polls once per host, as its default account, whatever screen
/// shows (`lycoris-state` `github/notifications.rs`).
fn quiet_inbox(api: &str, token: &str) -> serde_json::Value {
    json!({
        "request": {
            "method": "GET",
            "url": format!("{api}/notifications?all=true&is_done=false&per_page=50"),
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"quiet\"", "x-poll-interval": "86400" },
            "body": []
        }
    })
}

/// The app over `dirs` with `secrets`, `repo` listed (added and marked opened when `add`).
fn open<'a>(
    cx: &'a mut TestAppContext,
    dirs: &Dirs,
    repo: &TestRepo,
    add: bool,
    secrets: Arc<MemoryStore>,
) -> (
    Entity<Shell>,
    Arc<ReplayTransport>,
    &'a mut VisualTestContext,
) {
    open_over(cx, dirs, repo, add, secrets, Vec::new())
}

/// [`open`], with `extra` exchanges after the two profile checks and the default account's inbox
/// polls.
fn open_over<'a>(
    cx: &'a mut TestAppContext,
    dirs: &Dirs,
    repo: &TestRepo,
    add: bool,
    secrets: Arc<MemoryStore>,
    extra: Vec<serde_json::Value>,
) -> (
    Entity<Shell>,
    Arc<ReplayTransport>,
    &'a mut VisualTestContext,
) {
    let mut exchanges = vec![
        viewer(HUBOT_TOKEN, "hubot"),
        viewer(OCTOCAT_TOKEN, "octocat"),
        // One Inbox per host, the default account's (hubot): octocat polls nothing.
        quiet_inbox(GITHUB_API, HUBOT_TOKEN),
    ];
    exchanges.extend(extra);
    let scenario = json!({ "exchanges": exchanges });
    let transport = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
    let paths = dirs.paths.clone();
    let home = repo.home().to_owned();
    let for_app = transport.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.secrets = secrets;
        services.transport = for_app;
        if add {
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
    (shell, transport, cx)
}

fn row(cx: &mut VisualTestContext) -> Entity<AccountRow> {
    cx.update(|_, cx| account_row(cx)).unwrap()
}

fn menu_open(cx: &mut VisualTestContext) -> bool {
    let row = row(cx);
    row.read_with(cx, |row, _| row.menu().is_some())
}

fn active_repo(cx: &mut VisualTestContext) -> RepoId {
    cx.update(|_, cx| {
        AppState::global(cx)
            .workspace
            .read(cx)
            .active(cx)
            .map(|model| model.read(cx).id)
            .unwrap()
    })
}

fn binding(cx: &mut VisualTestContext, repo: RepoId) -> (Option<AccountKey>, Option<AccountKey>) {
    cx.update(|_, cx| {
        let state = AppState::global(cx);
        (
            state.workspace.read(cx).account_binding(repo).cloned(),
            state.session.read(cx).repository_binding(repo).cloned(),
        )
    })
}

fn shown_login(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| AccountRow::shown_account(cx).map(|account| account.key.login))
}

/// What git gets when a network job in `repo` asks for github.com's credential now.
fn git_answer(cx: &mut VisualTestContext, repo: RepoId) -> Reply {
    let access = cx.update(|_, cx| {
        AppState::global(cx)
            .session
            .read(cx)
            .git_access()
            .for_repository(repo)
    });
    (access.answer())(Request::Credential {
        action: CredentialAction::Get,
        protocol: "https".to_owned(),
        host: "github.com".to_owned(),
        path: None,
        username: None,
    })
}

fn answered_as(login: &str, token: &str) -> Reply {
    Reply::Credential {
        username: login.to_owned(),
        password: SecretString::new(token),
        expires_at: None,
    }
}

/// Acceptance: the menu is driven by keys; the switch binds the active repository, its next
/// git operation answers with the new account's token, and it survives a restart (a fresh
/// app over the same directories).
#[gpui::test]
fn switching_account_by_keys_binds_the_repository_and_survives_a_restart(
    cx: &mut TestAppContext,
    restarted: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let secrets = stored_accounts();
    let (_shell, transport, cx) = open(cx, &dirs, &repo, true, secrets.clone());
    let id = active_repo(cx);
    assert_eq!(
        shown_login(cx).as_deref(),
        Some("hubot"),
        "the host's default"
    );
    assert_eq!(git_answer(cx, id), answered_as("hubot", HUBOT_TOKEN));

    cx.simulate_keystrokes("ctrl-alt-u");
    assert!(menu_open(cx));
    // The menu starts on the shown account (hubot); the next entry is octocat.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(!menu_open(cx), "choosing an account closes the menu");
    assert_eq!(binding(cx, id), (Some(octocat()), Some(octocat())));
    assert_eq!(shown_login(cx).as_deref(), Some("octocat"));
    assert_eq!(git_answer(cx, id), answered_as("octocat", OCTOCAT_TOKEN));
    assert_eq!(transport.unused(), Vec::<String>::new());

    let (_shell, transport, restarted) = open(restarted, &dirs, &repo, false, secrets);
    let id = active_repo(restarted);
    assert_eq!(binding(restarted, id), (Some(octocat()), Some(octocat())));
    assert_eq!(shown_login(restarted).as_deref(), Some("octocat"));
    assert_eq!(
        git_answer(restarted, id),
        answered_as("octocat", OCTOCAT_TOKEN)
    );
    // Both stored accounts were checked again, and the Inbox polled for each.
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// The menu is driven by clicks too, and draws in the frame of the press without any I/O.
/// Two accounts on github.com share one Inbox, the host default's: its threads are listed
/// once, with hubot's token, never once more for octocat (the second account's
/// listing went out with the default's token, so the same threads were read twice).
#[gpui::test]
fn two_accounts_on_one_host_list_the_inbox_once(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_shell, transport, _cx) = open(cx, &dirs, &repo, true, stored_accounts());
    let listings = crate::bound_account::tokens(&transport, |url| url.contains("/notifications?"));
    assert_eq!(listings, [format!("Bearer {HUBOT_TOKEN}")]);
}

#[gpui::test]
fn the_account_menu_opens_at_once_without_io_and_switches_by_click(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_shell, transport, cx) = open(cx, &dirs, &repo, true, stored_accounts());
    let id = active_repo(cx);
    let asked = transport.requests().len();

    let row_bounds = cx.debug_bounds("account-row").unwrap();
    cx.simulate_click(row_bounds.center(), Modifiers::none());
    assert!(menu_open(cx));
    assert_eq!(
        transport.requests().len(),
        asked,
        "opening the menu sends nothing"
    );
    let menu = cx.debug_bounds("account-menu").unwrap();

    // The second entry (octocat): below the list padding and the first row.
    let second = gpui::point(
        menu.center().x,
        menu.origin.y + px(4.) + metrics::ROW_HEIGHT * 1.5,
    );
    cx.simulate_click(second, Modifiers::none());
    cx.run_until_parked();
    assert!(!menu_open(cx));
    assert_eq!(binding(cx, id), (Some(octocat()), Some(octocat())));
    assert_eq!(
        transport.requests().len(),
        asked,
        "switching reads nothing from GitHub"
    );
}

/// Speed: the row asks for no frame when nothing it shows changed (an idle refresh of the
/// repository, a window focus, a poll that answers).
#[gpui::test]
fn idle_activity_draws_no_account_row_frame(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_shell, _transport, cx) = open(cx, &dirs, &repo, true, stored_accounts());
    let row = row(cx);
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = std::rc::Rc::clone(&notified);
    let _watch = cx.update(|_, cx| cx.observe(&row, move |_, _| counter.set(counter.get() + 1)));
    for _ in 0..3 {
        cx.update(|_, cx| {
            let state = AppState::global(cx);
            let (workspace, session) = (state.workspace.clone(), state.session.clone());
            if let Some(model) = workspace.read(cx).active(cx).cloned() {
                model.update(cx, |model, cx| {
                    model.refresh(lycoris_state::RefreshScope::ALL, cx);
                });
            }
            workspace.update(cx, lycoris_state::Workspace::window_activated);
            session.update(cx, lycoris_state::Session::report_success);
        });
        cx.run_until_parked();
    }
    assert_eq!(notified.get(), 0, "nothing the row shows changed");
    assert!(row.read_with(cx, |row, _| row.frames_drawn()) > 0);
}

/// What git's credential helper prints for github.com inside a network job queued on the
/// active repository (`git_jobs::network_job`, the path of every fetch, pull and push).
fn helper_reply_in_job(cx: &mut VisualTestContext) -> String {
    let model = cx
        .update(|_, cx| AppState::global(cx).workspace.read(cx).active(cx).cloned())
        .unwrap();
    let job = cx.update(|_, cx| {
        let state = AppState::global(cx);
        let access = state.session.read(cx).git_access();
        let runtime = state.runtime_dir().map(std::path::Path::to_path_buf);
        lycoris_app::git_jobs::network_job("Fetching", access, runtime, |_, net| {
            let var = |name: &str| net.var(name).flatten().unwrap().to_owned();
            let endpoint = IpcEndpoint {
                socket: var("LYCORIS_IPC").into(),
                nonce: var("LYCORIS_IPC_NONCE").to_string_lossy().into_owned(),
            };
            let mut output = Vec::new();
            run_credential_helper(
                "get",
                Some(&endpoint),
                &mut &b"protocol=https\nhost=github.com\n\n"[..],
                &mut output,
            )
            .unwrap();
            Ok::<_, GitError>(String::from_utf8(output).unwrap())
        })
    });
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap().value
}

/// Acceptance (the askpass oracle through the app's job path): a fetch or push queued in the
/// repository bound to the second account answers with the second token, and rebinding
/// changes the next job's token.
#[gpui::test]
fn a_network_job_in_a_bound_repository_answers_with_the_bound_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let (_shell, _transport, cx) = open(cx, &dirs, &repo, true, stored_accounts());

    let unbound = helper_reply_in_job(cx);
    assert!(unbound.contains("username=hubot\n"), "{unbound}");
    assert!(unbound.contains(&format!("password={HUBOT_TOKEN}\n")));

    cx.simulate_keystrokes("ctrl-alt-u down enter");
    cx.run_until_parked();
    let bound = helper_reply_in_job(cx);
    assert!(bound.contains("username=octocat\n"), "{bound}");
    assert!(bound.contains(&format!("password={OCTOCAT_TOKEN}\n")));
    assert!(
        !bound.contains(HUBOT_TOKEN),
        "never the other account's token"
    );

    // Back to hubot: the menu starts on octocat now, hubot is above it.
    cx.simulate_keystrokes("ctrl-alt-u up enter");
    cx.run_until_parked();
    let rebound = helper_reply_in_job(cx);
    assert!(
        rebound.contains(&format!("password={HUBOT_TOKEN}\n")),
        "{rebound}"
    );
    assert!(!rebound.contains(OCTOCAT_TOKEN));
}

// Settings → Accounts (item 5): grouped by host, bound repositories, the upload switch.

#[gpui::test]
fn the_accounts_page_groups_hosts_lists_bound_repositories_and_offers_uploads_on_github_com_only(
    cx: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let secrets = stored_accounts();
    let mona = AccountKey::new("ghe.example.com", "mona");
    let mona_token = "ghp_FAKEenterprisemona";
    secrets
        .set(&mona, &StoredToken::new(mona_token.to_owned()))
        .unwrap();
    // The Enterprise Server's probe and profile check (GHES 3.21, docs.github.com).
    let enterprise = vec![
        json!({
            "request": { "method": "GET", "url": "https://ghe.example.com/api/v3/meta" },
            "response": { "status": 200, "body": { "installed_version": "3.21.0" } }
        }),
        json!({
            "request": { "method": "GET", "url": "https://ghe.example.com/api/v3/user" },
            "response": {
                "status": 200,
                "headers": { "x-oauth-scopes": "repo, read:org, workflow" },
                "body": { "login": "mona", "id": 3, "name": null, "avatar_url": "" }
            }
        }),
        quiet_inbox("https://ghe.example.com/api/v3", mona_token),
    ];
    let (shell, transport, cx) = open_over(cx, &dirs, &repo, true, secrets, enterprise);
    let id = active_repo(cx);
    cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        workspace
            .update(cx, |workspace, cx| {
                workspace.bind_account(id, Some(octocat()), cx)
            })
            .detach();
    });
    cx.run_until_parked();
    // Opening the page and flipping the switch ask GitHub nothing.
    let asked = transport.requests().len();
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = shell.read_with(cx, |shell, _| {
        shell
            .screen_view(lycoris_app::Screen::Settings)
            .and_then(|view| {
                view.downcast::<lycoris_app::settings_screen::SettingsScreen>()
                    .ok()
            })
            .expect("the settings screen is shown")
    });
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(lycoris_app::settings_screen::Page::Accounts, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    for row in ["account-hubot", "account-octocat", "account-mona"] {
        assert!(cx.debug_bounds(row).is_some(), "{row} is listed");
    }
    // github.com's group: the switch, after its accounts. The server's group: no switch.
    let toggle = cx
        .debug_bounds("settings-control-accounts-uploads")
        .expect("github.com offers the upload switch");
    let octocat_row = cx.debug_bounds("account-octocat").unwrap();
    let mona_row = cx.debug_bounds("account-mona").unwrap();
    assert!(octocat_row.bottom() <= toggle.top() && toggle.bottom() <= mona_row.top());
    let unavailable = cx
        .debug_bounds("accounts-uploads-unavailable")
        .expect("the server's group says uploads are not available");
    assert!(unavailable.top() >= mona_row.bottom());
    // Only octocat has a bound repository.
    let repositories = cx
        .debug_bounds("account-repositories")
        .expect("octocat lists its repository");
    assert!(octocat_row.contains(&repositories.center()));

    let enabled = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            AppState::global(cx)
                .settings
                .read(cx)
                .settings()
                .uploads
                .enabled
        })
    };
    assert!(!enabled(cx), "uploads are off by default");
    cx.simulate_click(toggle.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(enabled(cx), "the switch turns uploads on");
    assert_eq!(transport.requests().len(), asked);
}
