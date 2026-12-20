//! Undo at the edges, and paging:
//! - After `amend_older` stopped on a conflict and the app restarted, the user finishes the
//!   rebase and presses Ctrl+Z: the held `OpKind::Amend` entry is found again, so Ctrl+Z
//!   undoes the amend instead of answering `Blocked(Unfinished)`.
//! - An *orphan* (an unfinished entry no operation holds, here an amend whose rebase was
//!   aborted while the app was closed) is explained once by Ctrl+Z and then forgotten, so
//!   the next Ctrl+Z reaches the older entries: undo is never dead for the repository.
//! - A Restore jump whose undo would drop pushed commits is marked "pushed" in the undo
//!   history, as `undo()` answers.
//! - A refresh drops the next page of the search listing it replaces.

use gpui::{AppContext as _, TestAppContext};
use lycoris_git::{
    AmendOlder, CaptureScope, CommitRequest, IntegrationOutcome, Oid, OpKind, PathScope,
    UndoBlocked,
};
use lycoris_state::{Job, RefreshScope, RepositoryModel, RestoreOutcome, UndoOutcome};
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

#[gpui::test]
async fn ctrl_z_undoes_an_amend_older_finished_after_a_restart(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "
        write f.txt line1
        commit c0
        write f.txt line1-c1
        commit c1
        write f.txt line1-c2
        commit c2
        ",
    );
    let c1: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    repo.write("f.txt", "line1-amended\n");
    repo.git(&["add", "f.txt"]);

    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |m, _| m.id);
    let scratch_path = scratch.path().to_path_buf();
    let job = Job::local("Amending an older commit", move |job| {
        job.repository().amend_older(c1, &scratch_path)
    })
    .destructive(
        OpKind::Amend,
        CaptureScope::new().with_paths(PathScope::AllChanges),
    );
    let outcome = model.update(cx, |m, cx| m.enqueue(job, cx)).await.unwrap();
    cx.run_until_parked();
    assert!(matches!(
        outcome.value,
        AmendOlder::Edited(IntegrationOutcome::Stopped { .. })
    ));

    // The app restarts: a new model over the same database.
    drop(model);
    let reopened = cx.new(|_| {
        RepositoryModel::new(
            repo_id,
            repo.path().to_path_buf(),
            services.services.clone(),
        )
    });
    reopened.update(cx, RepositoryModel::load);
    cx.run_until_parked();

    // The user resolves every stop and continues until the rebase ends.
    for _ in 0..5 {
        if !repo.path().join(".git/rebase-merge").exists() {
            break;
        }
        repo.write("f.txt", "resolved\n");
        repo.git(&["add", "f.txt"]);
        let _ = repo.git_output(&["-c", "core.editor=true", "rebase", "--continue"]);
    }
    assert!(
        !repo.path().join(".git/rebase-merge").exists(),
        "the rebase ended"
    );
    reopened.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();

    let undone = reopened
        .update(cx, RepositoryModel::undo)
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(
            undone,
            UndoOutcome::Undone {
                kind: OpKind::Amend,
                ..
            }
        ),
        "Ctrl+Z after finishing the amend must undo it, got {undone:?}"
    );
}

/// `amend_older` stops on a conflict, the app quits, and the user
/// aborts the rebase and takes the `fixup!` commit back in a terminal before reopening. The
/// amend's entry can never be finished: the first Ctrl+Z says so ("the operation did not
/// finish") and forgets it; the second undoes the commit made before the amend.
#[gpui::test]
async fn an_orphaned_unfinished_entry_is_explained_once_then_older_entries_undo(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script(
        "
        write f.txt line1
        commit c0
        write f.txt line1-c1
        commit c1
        ",
    );
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    let repo_id = model.read_with(cx, |m, _| m.id);

    // An older operation that stays undoable: commit c2 through the model.
    repo.write("f.txt", "line1-c2\n");
    repo.git(&["add", "f.txt"]);
    let commit = Job::local("Committing", |job| {
        job.repository().create_commit(&CommitRequest {
            message: "c2".into(),
            ..CommitRequest::default()
        })
    })
    .destructive(OpKind::Commit, CaptureScope::new());
    model
        .update(cx, |m, cx| m.enqueue(commit, cx))
        .await
        .unwrap();
    cx.run_until_parked();
    let c2 = repo.rev_parse("HEAD");

    // Amend c1 with a change that conflicts with c2: the rebase stops.
    let c1: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch_path = scratch.path().to_path_buf();
    repo.write("f.txt", "line1-amended\n");
    repo.git(&["add", "f.txt"]);
    let amend = Job::local("Amending an older commit", move |job| {
        job.repository().amend_older(c1, &scratch_path)
    })
    .destructive(
        OpKind::Amend,
        CaptureScope::new().with_paths(PathScope::AllChanges),
    );
    let outcome = model
        .update(cx, |m, cx| m.enqueue(amend, cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(matches!(
        outcome.value,
        AmendOlder::Edited(IntegrationOutcome::Stopped { .. })
    ));

    // The app quits; in a terminal the user aborts and drops the fixup commit (keeping its
    // change staged), so HEAD is c2 again.
    drop(model);
    repo.git(&["rebase", "--abort"]);
    repo.git(&["reset", "--soft", "HEAD~1"]);
    assert_eq!(repo.rev_parse("HEAD"), c2);
    repo.git(&["stash", "--quiet"]);

    let reopened = cx.new(|_| {
        RepositoryModel::new(
            repo_id,
            repo.path().to_path_buf(),
            services.services.clone(),
        )
    });
    reopened.update(cx, RepositoryModel::load);
    cx.run_until_parked();

    let first = reopened
        .update(cx, RepositoryModel::undo)
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(first, UndoOutcome::Blocked(UndoBlocked::Unfinished)),
        "the first Ctrl+Z explains the orphan, got {first:?}"
    );
    let second = reopened
        .update(cx, RepositoryModel::undo)
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(
            second,
            UndoOutcome::Undone {
                kind: OpKind::Commit,
                ..
            }
        ),
        "the second Ctrl+Z undoes the commit before the amend, got {second:?}"
    );
    assert_eq!(
        repo.rev_parse("HEAD"),
        c1.to_string(),
        "c2 was undone (git is the oracle)"
    );
}

/// Commits `message` through `model`, as the commit box does (amending HEAD when `amend`).
async fn commit_through(
    model: &gpui::Entity<RepositoryModel>,
    message: &str,
    amend: bool,
    cx: &mut TestAppContext,
) {
    let message = message.to_owned();
    let kind = if amend { OpKind::Amend } else { OpKind::Commit };
    let job = Job::local("Committing", move |job| {
        job.repository().create_commit(&CommitRequest {
            message: message.clone(),
            amend,
            ..CommitRequest::default()
        })
    })
    .destructive(kind, CaptureScope::new());
    model.update(cx, |m, cx| m.enqueue(job, cx)).await.unwrap();
    cx.run_until_parked();
}

/// C1 is committed and pushed, then amended into c1'; "Restore
/// to before" c1 stores one jump (c1' → c1 → c0). Undoing that jump would amend again and
/// drop the pushed c1, so `undo()` answers `Pushed`, and the undo history marks the jump
/// "pushed" too (it used to skip jumps).
#[gpui::test]
async fn a_jump_whose_undo_drops_pushed_commits_is_marked_pushed(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt 0\ncommit c0");
    origin.git(&["config", "receive.denyCurrentBranch", "ignore"]);
    let clone = TestRepo::clone_of(&origin);
    let services = RepoServices::new(clone.home(), cx);
    let model = services.open(clone.path(), cx);

    clone.write("a.txt", "1\n");
    clone.git(&["add", "a.txt"]);
    commit_through(&model, "c1", false, cx).await;
    clone.git(&["push", "-q", "origin", "main"]);
    clone.write("a.txt", "1 amended\n");
    clone.git(&["add", "a.txt"]);
    commit_through(&model, "c1 amended", true, cx).await;
    model.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    model.update(cx, |m, cx| m.want_undo_marks(true, cx));
    cx.run_until_parked();

    let commit_entry = model.read_with(cx, |m, _| {
        let history = m.undo_history();
        assert_eq!(history.len(), 2, "the amend, then the commit: {history:?}");
        history[1].id
    });
    let restored = model
        .update(cx, |m, cx| m.restore_to_pushed(commit_entry, cx))
        .await
        .unwrap()
        .value;
    cx.run_until_parked();
    assert!(
        matches!(restored, RestoreOutcome::Restored { .. }),
        "expected Restored, got {restored:?}"
    );
    model.update(cx, |m, cx| m.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();

    let jump = model.read_with(cx, |m, _| m.undo_history()[0].clone());
    assert_eq!(jump.kind, OpKind::Restore);
    assert_eq!(jump.steps, 2, "one jump over the amend and the commit");
    let undone = model.update(cx, RepositoryModel::undo).await.unwrap().value;
    cx.run_until_parked();
    assert!(
        matches!(undone, UndoOutcome::Pushed { .. }),
        "undoing the jump amends the pushed c1 again, got {undone:?}"
    );
    assert!(
        jump.pushed,
        "the undo history marks the jump as `undo()` answers"
    );
}

// ---------------------------------------------------------------------------------------
// A search refreshed while its next page is read

const SEARCH_TOKEN: &str = "ghp_FAKEsearchtoken";

/// An open issue found by the search.
fn found_issue(number: u64) -> serde_json::Value {
    serde_json::json!({
        "__typename": "Issue", "number": number, "title": format!("Issue {number}"),
        "url": format!("https://github.com/ada/widgets/issues/{number}"),
        "updatedAt": "2026-12-04T08:00:00Z", "issueState": "OPEN", "stateReason": null,
        "author": { "login": "grace", "avatarUrl": "https://avatars.example.com/u/3", "__typename": "User" },
        "repository": { "name": "widgets", "owner": { "login": "ada" } },
        "comments": { "totalCount": 0 },
    })
}

/// `SearchItems` for `is:open` after `after`, answered with `numbers` and `next`.
fn search_page(after: Option<&str>, numbers: &[u64], next: Option<&str>) -> serde_json::Value {
    let nodes: Vec<serde_json::Value> = numbers.iter().map(|n| found_issue(*n)).collect();
    serde_json::json!({
        "request": { "method": "POST", "url": "https://api.github.com/graphql",
            "body": { "operationName": "SearchItems",
                      "variables": { "query": "is:open", "after": after } } },
        "response": { "status": 200, "body": { "data": {
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" },
            "search": {
                "issueCount": 3,
                "pageInfo": { "endCursor": next, "hasNextPage": next.is_some() },
                "nodes": nodes,
            },
        } } }
    })
}

/// "Load more" and the periodic refresh start together. The refresh replaces the
/// first page (where #1 moved up); the next page read for the listing being replaced is
/// dropped, never appended to the new first page, so no row shows twice.
#[gpui::test]
fn a_refresh_drops_the_next_page_of_the_listing_it_replaces(cx: &mut TestAppContext) {
    use std::sync::Arc;

    use lycoris_github::{Host, Secret};
    use lycoris_state::ItemSearch;
    use lycoris_store::MemoryStore;

    use crate::support::{FakeGh, advance, replay, session, viewer_exchange};

    let transport = replay(serde_json::json!([
        viewer_exchange(SEARCH_TOKEN, "ada"),
        search_page(None, &[3, 2], Some("Y3Vyc29yOjI=")),
        // The refresh: #1 was updated and moved to the top; the cursor is positional.
        // No exchange is recorded for the old listing's next page (`after: "Y3Vyc29yOjI="`):
        // strict replay fails if that dropped page is ever requested.
        search_page(None, &[1, 3], Some("Y3Vyc29yOjI=")),
    ]));
    let (_, session) = session(
        cx,
        Arc::new(MemoryStore::new()),
        transport.clone(),
        Arc::new(FakeGh::default()),
    );
    let signed_in = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(SEARCH_TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(signed_in).unwrap();

    let search = cx.new(|_| ItemSearch::new(session.clone()));
    search.update(cx, |search, cx| {
        search.set_host(Some("github.com".to_owned()), cx);
        search.set_query("is:open", cx);
        search.set_shown(true, cx);
    });
    advance(cx, 3_000);
    let numbers = |search: &gpui::Entity<ItemSearch>, cx: &mut TestAppContext| {
        search.read_with(cx, |search, _| {
            search.results().map_or_else(Vec::new, |results| {
                results
                    .items
                    .iter()
                    .map(|item| item.number)
                    .collect::<Vec<u64>>()
            })
        })
    };
    assert_eq!(numbers(&search, cx), [3, 2]);

    search.update(cx, |search, cx| {
        search.load_more(cx);
        search.submit(cx);
    });
    advance(cx, 3_000);

    let shown = numbers(&search, cx);
    let mut unique = shown.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), shown.len(), "no row shows twice: {shown:?}");
    assert_eq!(shown, [1, 3], "the refreshed first page");
    let next_pages = transport
        .requests()
        .iter()
        .filter_map(|request| {
            serde_json::from_slice::<serde_json::Value>(request.body_bytes()).ok()
        })
        .filter(|body| !body["variables"]["after"].is_null())
        .count();
    assert_eq!(next_pages, 0, "the old listing's next page was not read");
}
