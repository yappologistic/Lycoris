//! Regression tests for the merge tool, resolving conflicts and review replies. Each was
//! written failing against the bug and now pins the fix.

use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::TestAppContext;
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::{Screen, Shell};
use lycoris_git::{
    CaptureScope, GitEnv, Interrupt, MergeRequest, OpKind, PathScope, RemoteRepo, Repository,
    RepositoryOptions, Resolution,
};
use lycoris_github::{ReplayTransport, Transport};
use lycoris_state::Job;
use lycoris_testkit::TestRepo;
use serde_json::json;

use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{repository, review_thread_pages};
use crate::repositories::{identity, quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, active_model, test_services};

/// `Repository::run_merge_tool` passes an unvalidated `tool` to `git mergetool --tool=`,
/// which sources `$MERGE_TOOLS_DIR/$tool` via `/bin/sh` `. "$MERGE_TOOLS_DIR/$tool"`.
#[test]
fn merge_tool_name_with_path_traversal_must_not_execute_arbitrary_shell_script() {
    let repo = TestRepo::script(
        "write a.txt base
         commit base
         branch topic
         write a.txt main
         commit main
         switch topic
         write a.txt topic
         commit topic
         switch main",
    );
    let _ = repo.git_output(&["merge", "topic"]);
    let marker = tempfile::tempdir().unwrap();
    let payload = marker.path().join("pwn.sh");
    let proof = marker.path().join("executed");
    std::fs::write(
        &payload,
        format!(
            "touch {:?}\nmerge_cmd() {{ return 1; }}\n",
            proof.to_string_lossy()
        ),
    )
    .unwrap();
    let traversal = format!("../../../../../../../..{}", payload.to_string_lossy());
    let opened = Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: GitEnv::hermetic(repo.home()),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let _ = opened.run_merge_tool(&traversal, b"a.txt".as_bstr(), &Interrupt::new());
    assert!(
        !proof.exists(),
        "git mergetool sourced an arbitrary script outside MERGE_TOOLS_DIR via path traversal"
    );
}

/// An `OpKind::Resolve` ("Use ours") recorded mid-merge is only tracked in memory.
/// After a restart + Abort merge, Ctrl+Z undoes the stale `Resolve` entry on the clean repo
/// and writes unmerged `UU` stages + conflict markers back into the index with no merge open.
#[gpui::test]
fn undoing_a_persisted_resolve_after_restart_and_abort_must_not_corrupt_clean_repo(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let repo = TestRepo::script(
        "write a.txt base
         commit base
         branch topic
         write a.txt main
         commit main
         switch topic
         write a.txt topic
         commit topic
         switch main",
    );
    let dirs = Dirs::new();

    // Session 1: start a conflicting merge and resolve `a.txt` with "Use ours" (`OpKind::Resolve`).
    {
        let home = repo.home().to_owned();
        let paths = dirs.paths.clone();
        first.update(|cx| {
            let services = test_services(Some(paths), Some(&home), cx);
            let id = services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
            lycoris_app::init(services, cx);
        });
        let (_, cx) = first.add_window_view(Shell::new);
        cx.run_until_parked();
        let model = active_model(cx).expect("active repository");
        let merge_job = Job::local("Merging topic", |job| {
            job.repository().merge(&MergeRequest {
                theirs: "topic".into(),
                no_ff: false,
                squash: false,
            })
        })
        .destructive(OpKind::Merge, CaptureScope::new());
        let task = model.update(cx, |m, cx| m.enqueue(merge_job, cx));
        cx.run_until_parked();
        let _ = futures::executor::block_on(task).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain=v1"]), "UU a.txt\n");

        let scope = CaptureScope::new().with_paths(PathScope::Paths(vec!["a.txt".into()]));
        let resolve_job = Job::local("Resolving a.txt", |job| {
            job.repository().resolve("a.txt".into(), Resolution::Ours)
        })
        .destructive(OpKind::Resolve, scope);
        let task = model.update(cx, |m, cx| m.enqueue(resolve_job, cx));
        cx.run_until_parked();
        let _ = futures::executor::block_on(task).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain=v1"]), "");
    }

    // Session 2 (fresh AppState on the same DataDb): Abort merge, then Undo.
    {
        let home = repo.home().to_owned();
        let paths = dirs.paths;
        second.update(|cx| {
            let services = test_services(Some(paths), Some(&home), cx);
            lycoris_app::init(services, cx);
        });
        let (_, cx) = second.add_window_view(Shell::new);
        cx.run_until_parked();
        let model = active_model(cx).expect("active repository");
        let abort_job = Job::local("Aborting merge", |job| job.repository().abort_operation());
        let task = model.update(cx, |m, cx| m.enqueue(abort_job, cx));
        cx.run_until_parked();
        let _ = futures::executor::block_on(task).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain=v1"]), "");

        // Press Undo on the now-clean repository: it must NOT put unmerged stages back!
        let undo_task = model.update(cx, lycoris_state::RepositoryModel::undo);
        cx.run_until_parked();
        let _ = futures::executor::block_on(undo_task);
        assert_eq!(
            repo.git(&["status", "--porcelain=v1"]),
            "",
            "undoing a stale OpKind::Resolve after Abort wrote unmerged conflict stages into a clean repo"
        );
    }
}

/// `Timeline::quote_target` downcasts the timeline footer to `Composer`, which fails on
/// Pull Requests because `PullRequestDetail` installs `PullFooter` as the footer.
#[gpui::test]
fn quote_reply_on_a_pull_request_populates_the_composer(cx: &mut TestAppContext) {
    let scenario: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/merge_pull_detail.json"
    ))
    .unwrap();
    let mut exchanges = vec![
        viewer(),
        quiet_inbox(),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
        json!({
            "request": { "method": "GET", "url": "https://api.github.com/repos/octocat/Hello-World/pulls/1347" },
            "response": { "status": 200, "headers": { "etag": "W/\"p1\"" },
                "body": { "number": 1347, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
        })
        .to_string(),
    ];
    exchanges.extend(
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(serde_json::Value::to_string),
    );
    exchanges.extend(review_thread_pages());
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    );
    let dirs = Dirs::new();
    let clone = widgets();
    identity(clone.home());
    let home = clone.home().to_owned();
    let paths = dirs.paths;
    let served: Arc<dyn Transport> = transport;
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(clone.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-3");
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    };
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(OpenPullRequest { repo, number: 1347 }), cx);
    });
    cx.run_until_parked();

    let detail = shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.screen(), Screen::PullRequests);
        let screen = shell
            .screen_view(Screen::PullRequests)
            .unwrap()
            .downcast::<PullRequestsScreen>()
            .unwrap();
        screen.read(cx).detail().unwrap().clone()
    });
    let (timeline, composer) = detail.read_with(cx, |detail, _| {
        (detail.timeline().clone(), detail.composer().clone())
    });
    let quoted = timeline.update_in(cx, |timeline, window, cx| {
        timeline.quote_reply("Should this cap?", window, cx)
    });
    assert!(
        quoted,
        "quote_reply must target the PR conversation composer"
    );
    let text = composer.read_with(cx, |composer, cx| composer.text(cx).to_owned());
    assert!(
        text.contains("> Should this cap?"),
        "composer should contain the quoted text, got {text:?}"
    );
}

/// `suggestions_in` ignores outer non-suggestion code fences and misinterprets
/// ```` ```suggestion ```` inside a 4-backtick Markdown example as a real suggestion.
#[test]
fn suggestions_in_must_not_extract_blocks_inside_outer_code_fences() {
    let body = "Example:\n````markdown\n```suggestion\nnot a real suggestion\n```\n````\n";
    assert_eq!(
        lycoris_git::suggestions_in(body),
        Vec::<Vec<String>>::new(),
        "a suggestion fence inside an outer code block is example text, not a suggestion"
    );
}

/// A thread reply sent before the pending review was ever read (its panel
/// never opened, so `PendingReview` has no value) fails with `WriteError::Offline`, which the
/// detail drops; the composer already cleared its text and its draft. The reply must either
/// start the review on GitHub or stay where the user typed it.
#[gpui::test]
fn a_thread_reply_before_the_review_panel_opened_is_sent_or_kept(cx: &mut TestAppContext) {
    const THREAD: &str = "PRRT_kwDOAAABmc000001";
    const REPLY: &str = "Capped at a second now.";
    let scenario: serde_json::Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/merge_pull_detail.json"
    ))
    .unwrap();
    let mut exchanges = vec![
        viewer(),
        quiet_inbox(),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
        json!({
            "request": { "method": "GET", "url": "https://api.github.com/repos/octocat/Hello-World/pulls/1347" },
            "response": { "status": 200, "headers": { "etag": "W/\"p1\"" },
                "body": { "number": 1347, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
        })
        .to_string(),
    ];
    exchanges.extend(
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(serde_json::Value::to_string),
    );
    exchanges.extend(review_thread_pages());
    // Ctrl+Enter reads the pending review first; GitHub refuses it here, so the reply is
    // kept (the "kept" outcome; `merge_confirmation_and_suggestions` checks the notice that says
    // why).
    exchanges.push(
        json!({
            "request": { "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "PendingReview",
                    "variables": { "owner": "octocat", "name": "Hello-World", "number": 1347 } } },
            "response": { "status": 403, "body": { "message": "Resource not accessible" } }
        })
        .to_string(),
    );
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    );
    let dirs = Dirs::new();
    let clone = widgets();
    identity(clone.home());
    let home = clone.home().to_owned();
    let paths = dirs.paths;
    let served: Arc<dyn Transport> = transport.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(clone.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-3");
    let repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    };
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo: repo.clone(),
                number: 1347,
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let detail = shell.read_with(cx, |shell, cx| {
        let screen = shell
            .screen_view(Screen::PullRequests)
            .unwrap()
            .downcast::<PullRequestsScreen>()
            .unwrap();
        screen.read(cx).detail().unwrap().clone()
    });
    let (threads, pending) = detail.read_with(cx, |detail, _| {
        (detail.threads().clone(), detail.pending_review().clone())
    });
    assert!(
        threads.read_with(cx, |threads, _| threads.thread(THREAD).is_some()),
        "precondition: the threads were read"
    );
    assert!(
        !pending.read_with(cx, lycoris_state::PendingReview::is_ready),
        "precondition: the pending review was never read (its panel never opened)"
    );
    threads.update_in(cx, |threads, window, cx| {
        threads.open_reply(THREAD, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(REPLY);
    cx.run_until_parked();
    let key = lycoris_state::DraftKey::GitHub(lycoris_state::GitHubDraftKey {
        account: lycoris_store::AccountKey {
            host: "github.com".into(),
            login: "ada".into(),
        },
        repo,
        item: lycoris_state::DraftItem::Pull(1347),
        slot: lycoris_state::DraftSlot::Reply(THREAD.to_owned()),
    });
    let draft = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            lycoris_app::AppState::global(cx)
                .drafts
                .read(cx)
                .get(&key)
                .is_some()
        })
    };
    assert!(
        draft(cx),
        "precondition: the typed reply is a draft under the thread"
    );
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();

    let started = transport.requests().iter().any(|request| {
        request
            .body_bytes()
            .windows(b"AddPullRequestReview".len())
            .any(|window| window == b"AddPullRequestReview")
    });
    let kept = draft(cx);
    assert!(
        started || kept,
        "the reply neither started a review on GitHub nor kept its draft: it is gone"
    );
}

/// Editing a block of a CRLF file by hand and
/// pressing Ctrl+Enter without typing anything changes the block. `TextArea` turns the
/// stray `\r` that `trim_end_matches('\n')` leaves into `\n`, and `apply_edit` adds one more:
/// the block comes back LF-only with an extra blank line.
#[gpui::test]
fn an_untouched_hand_edit_of_a_crlf_block_keeps_its_bytes(cx: &mut TestAppContext) {
    let (app, cx) = crate::support::TestApp::with_repo(
        r"printf a.txt 1\r\n2\r\n3\r\n
commit first
branch feature
switch feature
printf a.txt 1\r\nF2\r\n3\r\n
commit feature work
switch main
printf a.txt 1\r\nM2\r\n3\r\n
commit main work
git! merge --no-edit feature",
        cx,
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let editor = app
        .shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| {
            view.downcast::<lycoris_app::conflicts::ConflictEditor>()
                .ok()
        })
        .expect("the conflict editor is open");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(editor.read_with(cx, |editor, _| editor.is_editing()));
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let choice = editor.read_with(cx, |editor, _| editor.choices()[0].clone());
    assert_eq!(
        choice,
        lycoris_git::BlockChoice::Custom("M2\r\nF2\r\n".into()),
        "an edit the user did not change must keep the block's bytes"
    );
}
