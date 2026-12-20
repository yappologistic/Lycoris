//! `RepositoryModel::search_history`, `compare` and `contains`: updates while the search
//! runs, the latest search winning, and a `content:` search listed in the task centre.

use gpui::TestAppContext;
use lycoris_git::{CommitQuery, LogScope, SearchDates};
use lycoris_state::{HistorySearch, SearchEnded, SearchUpdate, TaskState};
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

/// Four commits: two mention the parser, one adds a file holding `needle`.
fn fixture() -> TestRepo {
    TestRepo::script(
        "write a.txt one\ncommit Start the project\n\
         write parser.rs one\ncommit Add the parser\n\
         write notes.txt needle\ncommit Take notes\n\
         write parser.rs two\ncommit Fix the parser",
    )
}

/// Every update of `search` until it ends.
async fn updates(mut search: HistorySearch) -> Vec<SearchUpdate> {
    let mut all = Vec::new();
    while let Some(update) = search.next().await {
        all.push(update);
    }
    all
}

fn subjects(updates: &[SearchUpdate]) -> Vec<String> {
    updates
        .iter()
        .flat_map(|update| &update.matches)
        .map(|commit| commit.summary.to_string())
        .collect()
}

fn start(
    model: &gpui::Entity<lycoris_state::RepositoryModel>,
    query: &str,
    cx: &mut TestAppContext,
) -> HistorySearch {
    let query = CommitQuery::parse(query).unwrap();
    model
        .update(cx, |model, cx| {
            model.search_history(query, LogScope::Head, SearchDates::default(), cx)
        })
        .unwrap()
}

#[gpui::test]
async fn a_search_reports_its_matches_in_order_and_then_that_it_is_done(cx: &mut TestAppContext) {
    let repo = fixture();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);

    let found = updates(start(&model, "parser", cx)).await;
    assert_eq!(subjects(&found), ["Fix the parser", "Add the parser"]);
    let last = found.last().unwrap();
    assert_eq!(last.ended, Some(SearchEnded::Done));
    assert_eq!((last.scanned, last.total), (4, Some(4)));
    assert!(
        found
            .iter()
            .rev()
            .skip(1)
            .all(|update| update.ended.is_none())
    );
    // A search the task centre has no reason to list.
    fixture.services.tasks.read_with(cx, |tasks, _| {
        assert_eq!(tasks.tasks().count(), 0);
    });

    let by_path = updates(start(&model, "path:parser.rs fix", cx)).await;
    assert_eq!(subjects(&by_path), ["Fix the parser"]);
    assert_eq!(by_path.last().unwrap().ended, Some(SearchEnded::Done));
}

#[gpui::test]
async fn a_content_search_is_a_task_with_a_count_that_ends_with_the_search(
    cx: &mut TestAppContext,
) {
    let repo = fixture();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let tasks = fixture.services.tasks.clone();

    let search = start(&model, "content:needle", cx);
    let (id, label, cancellable) = tasks.read_with(cx, |tasks, _| {
        let task = tasks
            .running()
            .next()
            .expect("the search is listed while it runs");
        (task.id, task.label.to_string(), tasks.can_cancel(task.id))
    });
    assert_eq!(label, "Searching file contents for “needle”");
    assert!(cancellable);

    let found = updates(search).await;
    assert_eq!(subjects(&found), ["Take notes"]);
    assert_eq!(found.last().unwrap().ended, Some(SearchEnded::Done));
    tasks.read_with(cx, |tasks, _| {
        assert_eq!(tasks.get(id).unwrap().state, TaskState::Succeeded);
        assert!(
            !tasks.can_retry(id),
            "a search is asked again by typing, not retried"
        );
    });
}

#[gpui::test]
async fn cancelling_the_task_ends_the_search_as_cancelled(cx: &mut TestAppContext) {
    let repo = fixture();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let tasks = fixture.services.tasks.clone();

    let search = start(&model, "content:needle", cx);
    let id = tasks.read_with(cx, |tasks, _| tasks.running().next().unwrap().id);
    assert!(tasks.update(cx, |tasks, _| tasks.cancel(id)));

    let found = updates(search).await;
    assert_eq!(subjects(&found), Vec::<String>::new());
    assert_eq!(found.last().unwrap().ended, Some(SearchEnded::Cancelled));
    tasks.read_with(cx, |tasks, _| {
        assert_eq!(tasks.get(id).unwrap().state, TaskState::Cancelled);
    });
}

#[gpui::test]
async fn a_dropped_search_stops_and_its_task_ends(cx: &mut TestAppContext) {
    let repo = fixture();
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let tasks = fixture.services.tasks.clone();

    // The latest search wins: the first is replaced before it ran.
    let first = start(&model, "content:needle", cx);
    let first_id = tasks.read_with(cx, |tasks, _| tasks.running().next().unwrap().id);
    drop(first);
    let second = start(&model, "content:two", cx);
    let found = updates(second).await;
    cx.run_until_parked();

    assert_eq!(subjects(&found), ["Fix the parser"]);
    tasks.read_with(cx, |tasks, _| {
        assert_eq!(tasks.get(first_id).unwrap().state, TaskState::Cancelled);
        assert_eq!(tasks.running().count(), 0);
    });
    // The replaced search's git never ran to its end; the one that replaced it did.
    let log = lycoris_git::command_log().entries();
    let exits = |flag: &str| -> Vec<Option<i32>> {
        log.iter()
            .filter(|entry| entry.line.contains(flag))
            .map(|entry| entry.exit_code)
            .collect()
    };
    assert_eq!(exits("-Sneedle"), [None], "interrupted before git started");
    assert_eq!(exits("-Stwo"), [Some(0)]);
}

#[gpui::test]
async fn a_comparison_and_a_containment_are_read_off_the_ui_thread(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit base\nbranch topic\nwrite a.txt two\ncommit on main\n\
         switch topic\nwrite b.txt b\ncommit on topic\nswitch main\ntag v1",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let main = repo.rev_parse("main").parse().unwrap();
    let topic = repo.rev_parse("topic").parse().unwrap();

    let compared = model
        .update(cx, |model, cx| model.compare(main, topic, cx))
        .await
        .unwrap();
    let summaries = |side: &lycoris_git::ComparedSide| -> Vec<String> {
        side.commits
            .iter()
            .map(|commit| commit.summary.to_string())
            .collect()
    };
    assert_eq!(summaries(&compared.ahead), ["on main"]);
    assert_eq!(summaries(&compared.behind), ["on topic"]);
    assert_eq!(
        compared.merge_base,
        Some(repo.rev_parse("main~1").parse().unwrap())
    );
    // The rows carry the snapshot's labels.
    assert!(
        compared.behind.commits[0]
            .refs
            .iter()
            .any(|label| label.name == "topic")
    );

    let base = repo.rev_parse("main~1").parse().unwrap();
    let contained = model
        .update(cx, |model, cx| model.contains(base, cx))
        .await
        .unwrap();
    assert_eq!(contained.branches, ["main", "topic"]);
    assert_eq!(contained.tags, ["v1"]);
    assert!(
        !model
            .update(cx, |model, cx| model.history_is_shallow(cx))
            .await
    );
}
