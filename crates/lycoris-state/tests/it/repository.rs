//! `RepositoryModel`: opening, scoped refreshes from watcher events, debouncing, missing and
//! untrusted folders, cached reads, and refreshes racing a commit.

use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_git::{
    CommitRequest, DiffRequest, DiffTarget, GitEnv, Head, Invalidation, LogQuery, LogScope,
    Operation,
};
use lycoris_state::{
    CommitGraphOffer, Job, RefreshScope, RepoSnapshot, RepoState, RepositoryEvent, RepositoryModel,
    WatchEvent,
};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;

use crate::support::{RepoServices, advance, record_events};

fn snapshot(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Arc<RepoSnapshot> {
    model.read_with(cx, |model, _| model.snapshot().cloned().unwrap())
}

fn state(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> RepoState {
    model.read_with(cx, |model, _| model.state().clone())
}

/// Delivers one watcher event for paths relative to the repository.
fn inject(
    model: &Entity<RepositoryModel>,
    repo: &TestRepo,
    changes: &[(&str, Invalidation)],
    cx: &mut TestAppContext,
) {
    let changes = changes
        .iter()
        .map(|(path, invalidation)| (repo.path().join(path), *invalidation))
        .collect();
    deliver(model, WatchEvent::Changed(changes), cx);
}

fn deliver(model: &Entity<RepositoryModel>, event: WatchEvent, cx: &mut TestAppContext) {
    model.update(cx, |model, cx| model.on_watch_event(event, cx));
}

/// The scopes of the snapshot refreshes recorded so far.
fn refreshes(events: &Mutex<Vec<RepositoryEvent>>) -> Vec<RefreshScope> {
    events
        .lock()
        .iter()
        .filter_map(|event| match event {
            RepositoryEvent::SnapshotChanged(scope) => Some(*scope),
            _ => None,
        })
        .collect()
}

fn names<T>(items: &[T], name: impl Fn(&T) -> String) -> Vec<String> {
    items.iter().map(name).collect()
}

#[gpui::test]
fn opening_reads_tags_remotes_stashes_and_the_operation_in_progress(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt base
         commit base
         tag v1.0
         branch topic
         write a.txt main
         commit main change
         switch topic
         write a.txt topic
         commit topic change
         write a.txt parked
         git stash push -m parked
         switch main
         git remote add origin https://example.invalid/team/project.git
         git! merge topic",
    );
    let fixture = RepoServices::new(repo.home(), cx);

    let model = fixture.open(repo.path(), cx);

    assert_eq!(state(&model, cx), RepoState::Open);
    let snapshot = snapshot(&model, cx);
    assert!(
        matches!(&snapshot.head, Head::Branch { name, .. } if name == "main"),
        "{:?}",
        snapshot.head
    );
    assert_eq!(names(&snapshot.tags, |tag| tag.name.to_string()), ["v1.0"]);
    assert_eq!(
        names(&snapshot.remotes, |remote| remote.name.to_string()),
        ["origin"]
    );
    assert_eq!(snapshot.stashes.len(), 1);
    assert!(snapshot.stashes[0].message.to_string().contains("parked"));
    assert!(
        matches!(&*snapshot.operation, Operation::Merge { .. }),
        "{:?}",
        snapshot.operation
    );
    let conflicted: Vec<String> = snapshot
        .status
        .entries
        .iter()
        .filter(|entry| entry.conflict.is_some())
        .map(|entry| entry.path.to_string())
        .collect();
    assert_eq!(conflicted, ["a.txt"]);
    let mut branches = names(&snapshot.branches, |branch| branch.name.to_string());
    branches.sort();
    assert_eq!(branches, ["main", "topic"]);
    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());
}

#[gpui::test]
fn a_config_change_is_read_afresh_for_branches_and_jobs(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\n\
         git remote add origin https://example.invalid/repo.git\n\
         git update-ref refs/remotes/origin/main HEAD",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let upstream = |model: &Entity<RepositoryModel>, cx: &mut TestAppContext| {
        let snapshot = snapshot(model, cx);
        let main = snapshot
            .branches
            .iter()
            .find(|branch| branch.name == "main");
        main.and_then(|branch| branch.upstream.as_ref())
            .map(|upstream| upstream.name.to_string())
    };
    assert_eq!(upstream(&model, cx), None);

    // Another tool sets the upstream; the watcher reports the config file.
    repo.git(&["branch", "--set-upstream-to=origin/main", "main"]);
    inject(&model, &repo, &[(".git/config", Invalidation::Config)], cx);
    advance(cx, 150);
    assert_eq!(upstream(&model, cx).as_deref(), Some("origin/main"));

    // Jobs that start afterwards see the new configuration too.
    let seen = Arc::new(Mutex::new(None));
    let job = {
        let seen = seen.clone();
        Job::local("Reading", move |job| {
            let branches = job.repository().branches()?;
            *seen.lock() = branches
                .into_iter()
                .find(|branch| branch.name == "main")
                .and_then(|branch| branch.upstream)
                .map(|upstream| upstream.name.to_string());
            Ok::<_, lycoris_git::GitError>(())
        })
    };
    let outcome = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.run_until_parked();
    drop(outcome);
    assert_eq!(seen.lock().as_deref(), Some("origin/main"));
}

#[gpui::test]
async fn only_a_job_that_rewrites_the_config_reopens_the_repository(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\n\
         git remote add origin https://example.invalid/repo.git\n\
         git update-ref refs/remotes/origin/main HEAD\n\
         write a.txt two",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let handle = |cx: &mut TestAppContext| {
        model.read_with(cx, |model, _| model.repository().cloned().unwrap())
    };
    let opened = handle(cx);

    // Staging writes the index, not the configuration: the handle stays.
    let staged = model.update(cx, |model, cx| {
        model.enqueue(
            Job::local("Staging", |job| job.repository().stage(&["a.txt".into()])),
            cx,
        )
    });
    cx.run_until_parked();
    assert!(staged.await.is_ok());
    assert!(Arc::ptr_eq(&opened, &handle(cx)), "no reopen for staging");

    // Setting the upstream rewrites `.git/config`: the refresh after the job reads it afresh.
    let events = record_events(&model, cx);
    let set = model.update(cx, |model, cx| {
        model.enqueue(
            Job::local("Setting the upstream", |job| {
                job.repository().set_upstream("main", Some("origin/main"))
            }),
            cx,
        )
    });
    cx.run_until_parked();
    assert!(set.await.is_ok());
    assert!(
        !Arc::ptr_eq(&opened, &handle(cx)),
        "reopened after the write"
    );
    assert!(
        refreshes(&events)
            .iter()
            .any(|scope| scope.contains(RefreshScope::CONFIG)),
        "views learn that the configuration changed"
    );
    let snapshot = snapshot(&model, cx);
    let upstream = snapshot
        .branches
        .iter()
        .find(|branch| branch.name == "main")
        .and_then(|branch| branch.upstream.as_ref())
        .map(|upstream| upstream.name.to_string());
    assert_eq!(upstream.as_deref(), Some("origin/main"));
}

#[gpui::test]
fn a_watcher_event_refreshes_only_the_parts_it_invalidates(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    // Two changes from outside: a new tag and an edited file. Only the tag's event arrives.
    repo.git(&["tag", "v2"]);
    repo.write("a.txt", "two\n");
    inject(
        &model,
        &repo,
        &[(".git/refs/tags/v2", Invalidation::Refs)],
        cx,
    );
    advance(cx, 150);

    let after_refs = snapshot(&model, cx);
    assert_eq!(names(&after_refs.tags, |tag| tag.name.to_string()), ["v2"]);
    assert!(
        after_refs.status.entries.is_empty(),
        "status is not read for a refs change"
    );
    assert_eq!(refreshes(&events), [RefreshScope::from(Invalidation::Refs)]);

    inject(&model, &repo, &[("a.txt", Invalidation::Status)], cx);
    advance(cx, 150);

    let after_status = snapshot(&model, cx);
    assert_eq!(
        names(&after_status.status.entries, |entry| entry.path.to_string()),
        ["a.txt"]
    );
    assert!(
        Arc::ptr_eq(&after_refs.tags, &after_status.tags),
        "a status change keeps the tags it did not read"
    );
    assert_eq!(
        refreshes(&events),
        [RefreshScope::from(Invalidation::Refs), RefreshScope::STATUS]
    );
}

#[gpui::test]
fn events_that_invalidate_nothing_refresh_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    inject(
        &model,
        &repo,
        &[(".git/index.lock", Invalidation::None)],
        cx,
    );
    advance(cx, 2_000);

    assert_eq!(refreshes(&events), Vec::<RefreshScope>::new());
}

#[gpui::test]
fn the_refresh_waits_for_150ms_of_quiet(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    inject(&model, &repo, &[("a.txt", Invalidation::Status)], cx);
    advance(cx, 100);
    inject(&model, &repo, &[("b.txt", Invalidation::Status)], cx);
    advance(cx, 149);
    assert!(refreshes(&events).is_empty(), "149 ms after the last event");

    advance(cx, 1);
    assert_eq!(refreshes(&events), [RefreshScope::STATUS]);
}

#[gpui::test]
fn a_steady_stream_of_events_refreshes_after_one_second(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    // An event every 90 ms from 0 to 900 ms: never 150 ms of quiet.
    for _ in 0..11 {
        inject(&model, &repo, &[("a.txt", Invalidation::Status)], cx);
        advance(cx, 90);
    }
    assert!(
        refreshes(&events).is_empty(),
        "990 ms after the first event"
    );

    advance(cx, 10);
    assert_eq!(refreshes(&events), [RefreshScope::STATUS]);
}

#[gpui::test]
fn more_than_500_changed_paths_cause_one_full_refresh(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    let paths: Vec<String> = (0..500).map(|n| format!("file-{n}.txt")).collect();
    let changes: Vec<(&str, Invalidation)> = paths
        .iter()
        .map(|path| (path.as_str(), Invalidation::Status))
        .collect();
    inject(&model, &repo, &changes, cx);
    advance(cx, 150);
    assert_eq!(refreshes(&events), [RefreshScope::STATUS], "500 paths");

    inject(&model, &repo, &changes, cx);
    inject(&model, &repo, &[("one-more.txt", Invalidation::Status)], cx);
    advance(cx, 150);
    assert_eq!(
        refreshes(&events),
        [RefreshScope::STATUS, RefreshScope::ALL],
        "501 paths"
    );
}

#[gpui::test]
fn an_overflow_causes_one_full_refresh(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    inject(&model, &repo, &[("a.txt", Invalidation::Status)], cx);
    deliver(&model, WatchEvent::Overflow, cx);
    inject(
        &model,
        &repo,
        &[(".git/refs/stash", Invalidation::Stash)],
        cx,
    );
    advance(cx, 150);

    assert_eq!(refreshes(&events), [RefreshScope::ALL]);
}

#[gpui::test]
fn reaching_the_watch_limit_is_reported_once(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);

    deliver(&model, WatchEvent::WatchLimitReached, cx);
    deliver(&model, WatchEvent::WatchLimitReached, cx);
    advance(cx, 2_000);

    assert!(model.read_with(cx, |model, _| model.is_watch_limited()));
    assert_eq!(
        fixture.notice_titles(cx),
        ["Live updates are limited in repo"]
    );
    assert_eq!(
        events
            .lock()
            .iter()
            .filter(|event| **event == RepositoryEvent::WatchLimited)
            .count(),
        1
    );
    assert!(
        refreshes(&events).is_empty(),
        "the limit itself changes nothing"
    );
}

#[gpui::test]
fn a_folder_that_disappears_becomes_missing_without_an_error_loop(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let moved = repo.path().with_file_name("moved");

    std::fs::rename(repo.path(), &moved).unwrap();
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();

    assert_eq!(state(&model, cx), RepoState::Missing);
    assert!(
        model.read_with(cx, |model, _| model.snapshot().is_some()),
        "the last snapshot stays visible"
    );

    // Watcher noise and time change nothing; another refresh probes once, quietly.
    inject(&model, &repo, &[("a.txt", Invalidation::Status)], cx);
    advance(cx, 5_000);
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(state(&model, cx), RepoState::Missing);
    assert!(
        fixture.notice_titles(cx).is_empty(),
        "no notice for a missing folder"
    );

    // The folder comes back: the next refresh (window focus) opens it.
    std::fs::rename(&moved, repo.path()).unwrap();
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(state(&model, cx), RepoState::Open);
}

#[gpui::test]
fn a_listed_folder_that_is_no_repository_is_missing(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    std::fs::remove_dir_all(repo.path().join(".git")).unwrap();

    let model = fixture.open(repo.path(), cx);

    assert_eq!(state(&model, cx), RepoState::Missing);
    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());
}

#[gpui::test]
async fn a_folder_owned_by_someone_else_opens_once_trusted(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let mut fixture = RepoServices::new(repo.home(), cx);
    fixture.services.options.env =
        GitEnv::hermetic(repo.home()).with_var("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");

    let model = fixture.open(repo.path(), cx);
    assert_eq!(
        state(&model, cx),
        RepoState::Untrusted {
            path: repo.path().to_owned()
        }
    );
    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());

    let trusted = model.update(cx, RepositoryModel::trust_folder);
    trusted.await.unwrap();
    cx.run_until_parked();

    assert_eq!(state(&model, cx), RepoState::Open);
    let global = std::fs::read_to_string(repo.home().join(".gitconfig")).unwrap();
    let expected = format!("directory = {}", repo.path().display());
    assert!(global.contains(&expected), "{global}");
}

/// The folder may be trusted outside Lycoris (`git config` in a terminal): the next refresh
/// (window focus) probes once and opens it, without passing through "Opening".
#[gpui::test]
fn an_untrusted_folder_trusted_elsewhere_opens_on_the_next_refresh(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let mut fixture = RepoServices::new(repo.home(), cx);
    fixture.services.options.env =
        GitEnv::hermetic(repo.home()).with_var("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");
    let model = fixture.open(repo.path(), cx);
    assert!(matches!(state(&model, cx), RepoState::Untrusted { .. }));
    let events = record_events(&model, cx);

    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert!(matches!(state(&model, cx), RepoState::Untrusted { .. }));
    assert!(
        events.lock().is_empty(),
        "probing again changes nothing shown"
    );

    let path = repo.path().to_string_lossy().into_owned();
    repo.git(&["config", "--global", "--add", "safe.directory", &path]);
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();

    assert_eq!(state(&model, cx), RepoState::Open);
    let states = events
        .lock()
        .iter()
        .filter(|event| **event == RepositoryEvent::StateChanged)
        .count();
    assert_eq!(states, 1, "untrusted to open in one step");
}

#[gpui::test]
fn a_repository_that_cannot_be_opened_reports_it_once(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    std::fs::write(repo.path().join(".git/config"), "[core\n\tbare = maybe\n").unwrap();

    let model = fixture.open(repo.path(), cx);
    assert!(
        matches!(state(&model, cx), RepoState::Failed { .. }),
        "{:?}",
        state(&model, cx)
    );
    assert_eq!(fixture.notice_titles(cx), ["Couldn't open repo"]);
    fixture
        .services
        .notices
        .update(cx, |notices, cx| notices.dismiss_where(|_| true, cx));

    // Every window focus probes again; the same failure is not announced again.
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert!(matches!(state(&model, cx), RepoState::Failed { .. }));
    assert_eq!(fixture.notice_titles(cx), Vec::<String>::new());
}

#[gpui::test]
async fn history_pages_are_cached_until_the_refs_move(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let query = LogQuery {
        scope: LogScope::Head,
        offset: 0,
        limit: 10,
    };

    let first = model.update(cx, |model, cx| model.log(query.clone(), cx));
    let first = first.await.unwrap();
    let again = model.update(cx, |model, cx| model.log(query.clone(), cx));
    let again = again.await.unwrap();
    assert!(Arc::ptr_eq(&first, &again), "served from the cache");

    repo.run("write a.txt two\ncommit second");
    model.update(cx, |model, cx| model.refresh(Invalidation::Refs, cx));
    cx.run_until_parked();
    let after = model.update(cx, |model, cx| model.log(query.clone(), cx));
    let after = after.await.unwrap();

    let subjects: Vec<String> = after
        .commits
        .iter()
        .map(|commit| commit.summary.to_string())
        .collect();
    assert_eq!(subjects, ["second", "first"]);
}

/// A linear history of `count` commits, built with fast-import (each commit on `main`
/// continues from the previous one).
fn linear_history(count: usize) -> TestRepo {
    let mut stream = String::new();
    for index in 1..=count {
        stream.push_str("commit refs/heads/main\n");
        let time = 1_700_000_000 + index * 60;
        let message = format!("commit {index}");
        let content = index.to_string();
        write!(
            stream,
            "committer T <t@example.invalid> {time} +0000\ndata {}\n{message}\n\
             M 100644 inline f.txt\ndata {}\n{content}\n\n",
            message.len(),
            content.len() + 1,
        )
        .unwrap();
    }
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo
}

/// Reads page `offset..offset + limit` of `HEAD` through the model.
async fn page_of(
    model: &Entity<RepositoryModel>,
    offset: usize,
    limit: usize,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let query = LogQuery {
        scope: LogScope::Head,
        offset,
        limit,
    };
    let page = model.update(cx, |model, cx| model.log(query, cx));
    let page = page.await.unwrap();
    page.commits
        .iter()
        .map(|commit| commit.oid.to_string())
        .collect()
}

#[gpui::test]
async fn deep_history_pages_resume_the_walk_and_match_git(cx: &mut TestAppContext) {
    let repo = linear_history(250);
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let expected: Vec<String> = repo
        .git(&["log", "--topo-order", "--format=%H", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(expected.len(), 250);

    // More pages than the page cache holds, read in order: each resumes the last walk.
    for page in 0..25 {
        let rows = page_of(&model, page * 10, 10, cx).await;
        assert_eq!(rows, expected[page * 10..page * 10 + 10], "page {page}");
    }
    // Back to the first page after it fell out of the cache: a new walk.
    assert_eq!(page_of(&model, 0, 10, cx).await, expected[..10]);
    // Jumping ahead skips the commits in between.
    assert_eq!(page_of(&model, 200, 10, cx).await, expected[200..210]);
    assert_eq!(page_of(&model, 245, 10, cx).await, expected[245..]);

    // New refs start new walks.
    repo.run("write g.txt new\ncommit newest");
    model.update(cx, |model, cx| model.refresh(Invalidation::Refs, cx));
    cx.run_until_parked();
    let after = page_of(&model, 0, 2, cx).await;
    assert_eq!(after, [repo.rev_parse("HEAD"), expected[0].clone()]);
    assert_eq!(page_of(&model, 2, 2, cx).await, expected[1..3]);
}

#[gpui::test]
async fn a_history_page_shows_the_refs_of_the_snapshot_it_is_cached_under(cx: &mut TestAppContext) {
    let repo = linear_history(30);
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let expected: Vec<String> = repo
        .git(&["log", "--topo-order", "--format=%H", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    let generation = snapshot(&model, cx).refs_generation;

    // The refs move on disk, and the watcher has not refreshed the snapshot yet.
    repo.git(&["update-ref", "refs/heads/main", "HEAD~5"]);
    repo.git(&["tag", "later", "HEAD~2"]);
    let query = LogQuery {
        scope: LogScope::All,
        offset: 0,
        limit: 50,
    };
    let page = model.update(cx, |model, cx| model.log(query, cx));
    let page = page.await.unwrap();

    assert_eq!(snapshot(&model, cx).refs_generation, generation);
    let rows: Vec<String> = page.commits.iter().map(|c| c.oid.to_string()).collect();
    assert_eq!(rows, expected, "the walk starts from the snapshot's tips");
    let labels: Vec<String> = page
        .commits
        .iter()
        .flat_map(|commit| commit.refs.iter().map(|label| label.name.to_string()))
        .collect();
    assert_eq!(labels, ["main"], "and shows the snapshot's refs only");
    assert_eq!(
        page.commits[0].refs[0].kind,
        lycoris_git::RefKind::CurrentBranch
    );
}

#[gpui::test]
async fn a_large_history_without_a_commit_graph_offers_to_write_one(cx: &mut TestAppContext) {
    let repo = linear_history(lycoris_git::LARGE_HISTORY_COMMITS + 50);
    let graph_file = repo.path().join(".git/objects/info/commit-graph");
    assert!(!graph_file.exists());
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let offer =
        |cx: &mut TestAppContext| model.read_with(cx, |model, _| model.commit_graph_offer());
    assert_eq!(offer(cx), CommitGraphOffer::None);

    page_of(&model, 0, 50, cx).await;
    cx.run_until_parked();
    assert_eq!(offer(cx), CommitGraphOffer::Offered);

    let written = model.update(cx, RepositoryModel::write_commit_graph);
    assert_eq!(offer(cx), CommitGraphOffer::Writing);
    written.await.unwrap();
    assert_eq!(offer(cx), CommitGraphOffer::Settled);
    assert!(graph_file.exists(), "git wrote the graph");
    let config = repo.git(&["config", "--local", "--list"]);
    assert!(
        !config.contains("commitgraph"),
        "no setting changed: {config}"
    );

    // Not offered again this session.
    model.update(cx, |model, cx| model.refresh(Invalidation::Refs, cx));
    cx.run_until_parked();
    page_of(&model, 0, 50, cx).await;
    assert_eq!(offer(cx), CommitGraphOffer::Settled);
}

#[gpui::test]
async fn the_commit_graph_offer_is_dismissed_for_good_and_not_made_for_small_histories(
    cx: &mut TestAppContext,
) {
    let small = linear_history(300);
    let fixture = RepoServices::new(small.home(), cx);
    let model = fixture.open(small.path(), cx);
    page_of(&model, 0, 50, cx).await;
    assert_eq!(
        model.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::None
    );

    let large = linear_history(lycoris_git::LARGE_HISTORY_COMMITS + 50);
    let model = fixture.open(large.path(), cx);
    page_of(&model, 0, 50, cx).await;
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::Offered
    );
    model.update(cx, RepositoryModel::dismiss_commit_graph_offer);
    assert_eq!(
        model.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::Settled
    );
    // A new walk that needs the graph again does not bring the offer back.
    model.update(cx, |model, cx| model.refresh(Invalidation::Refs, cx));
    cx.run_until_parked();
    page_of(&model, 0, 50, cx).await;
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::Settled
    );

    // Nor after a restart: the next session's model of the same repository remembers.
    cx.run_until_parked();
    drop(model);
    let next_session = fixture.open(large.path(), cx);
    page_of(&next_session, 0, 50, cx).await;
    cx.run_until_parked();
    assert_eq!(
        next_session.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::Settled,
        "declining is remembered for the repository"
    );
    // Another large repository still gets the offer.
    let other = linear_history(lycoris_git::LARGE_HISTORY_COMMITS + 50);
    let other = fixture.open(other.path(), cx);
    page_of(&other, 0, 50, cx).await;
    cx.run_until_parked();
    assert_eq!(
        other.read_with(cx, |model, _| model.commit_graph_offer()),
        CommitGraphOffer::Offered
    );
}

#[gpui::test]
async fn working_tree_diffs_are_read_again_after_a_status_refresh(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let request = DiffRequest::new(DiffTarget::Unstaged);

    let first = model.update(cx, |model, cx| model.diff(request.clone(), cx));
    let first = first.await.unwrap();
    let again = model.update(cx, |model, cx| model.diff(request.clone(), cx));
    let again = again.await.unwrap();
    assert!(Arc::ptr_eq(&first, &again), "served from the cache");

    model.update(cx, |model, cx| model.refresh(RefreshScope::STATUS, cx));
    cx.run_until_parked();
    let after = model.update(cx, |model, cx| model.diff(request.clone(), cx));
    let after = after.await.unwrap();
    assert!(
        !Arc::ptr_eq(&first, &after),
        "read again after the status changed"
    );
}

/// History lists a commit's files without its patch, counts their lines
/// when asked, and both are read once (a commit never changes).
#[gpui::test]
async fn a_commits_files_and_line_counts_are_read_once_without_its_patch(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt one\\ntwo
        write b.txt new
        commit second
        ",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let unopened = fixture.model(repo.path(), cx);
    let oid: lycoris_git::Oid = repo.rev_parse("HEAD").parse().unwrap();
    let refused = unopened.update(cx, |model, cx| model.commit_files(oid, cx));
    assert!(matches!(
        cx.foreground_executor().block_test(refused),
        Err(lycoris_state::ReadError::NotOpen)
    ));
    let model = fixture.open(repo.path(), cx);

    let files = model.update(cx, |model, cx| model.commit_files(oid, cx));
    let files = files.await.unwrap();
    let paths: Vec<String> = files.iter().map(|file| file.path().to_string()).collect();
    assert_eq!(paths, ["a.txt", "b.txt"]);
    let again = model.update(cx, |model, cx| model.commit_files(oid, cx));
    let again = again.await.unwrap();
    assert!(Arc::ptr_eq(&files, &again), "a commit's list is read once");

    let counts = model.update(cx, |model, cx| model.commit_line_counts(oid, cx));
    let counts = counts.await.unwrap();
    let summary: Vec<(String, lycoris_git::LineCounts)> = counts
        .iter()
        .map(|file| (file.path.to_string(), file.counts))
        .collect();
    assert_eq!(
        summary,
        [
            (
                "a.txt".to_owned(),
                lycoris_git::LineCounts::Text {
                    added: 1,
                    removed: 0
                }
            ),
            (
                "b.txt".to_owned(),
                lycoris_git::LineCounts::Text {
                    added: 1,
                    removed: 0
                }
            ),
        ]
    );
    let counted_again = model.update(cx, |model, cx| model.commit_line_counts(oid, cx));
    assert!(Arc::ptr_eq(&counts, &counted_again.await.unwrap()));

    // A refresh moves no commit: the list stays.
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    let after = model.update(cx, |model, cx| model.commit_files(oid, cx));
    assert!(Arc::ptr_eq(&files, &after.await.unwrap()));
}

#[gpui::test]
fn reads_of_a_repository_that_is_not_open_are_refused(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.model(repo.path(), cx);
    let query = LogQuery {
        scope: LogScope::Head,
        offset: 0,
        limit: 10,
    };

    let page = model.update(cx, |model, cx| model.log(query, cx));
    let page = cx.foreground_executor().block_test(page);

    assert!(
        matches!(page, Err(lycoris_state::ReadError::NotOpen)),
        "{page:?}"
    );
}

/// The guarantee behind "never stale": a read that is overtaken never publishes. The newer
/// read covers the older one's scope, so nothing asked for is lost.
#[gpui::test]
fn a_newer_refresh_replaces_the_one_in_flight_and_takes_over_its_scope(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let events = record_events(&model, cx);
    repo.git(&["tag", "v2"]);
    repo.write("a.txt", "two\n");

    model.update(cx, |model, cx| {
        model.refresh(RefreshScope::TAGS, cx);
        model.refresh(RefreshScope::STATUS, cx);
    });
    cx.run_until_parked();

    assert_eq!(
        refreshes(&events),
        [RefreshScope::TAGS | RefreshScope::STATUS]
    );
    let snapshot = snapshot(&model, cx);
    assert_eq!(names(&snapshot.tags, |tag| tag.name.to_string()), ["v2"]);
    assert_eq!(snapshot.status.entries.len(), 1);
}

/// A refresh started before a commit job may finish before or after the job's own refresh;
/// either way the published snapshots move forward only. (The test executor runs foreground
/// continuations in order, so it cannot make an overtaken read finish last; the test above
/// pins the mechanism that prevents that.)
#[gpui::test(iterations = 50)]
async fn a_refresh_racing_a_commit_never_publishes_stale_state(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let before = repo.rev_parse("HEAD");
    let heads = Arc::new(Mutex::new(Vec::new()));
    let sink = heads.clone();
    cx.update(|cx| {
        cx.observe(&model, move |model, cx| {
            if let Some(snapshot) = model.read(cx).snapshot() {
                sink.lock()
                    .push(snapshot.head.oid().map(|oid| oid.to_string()));
            }
        })
        .detach();
    });

    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    let commit = Job::local("Committing", |job| {
        job.repository().create_commit(&CommitRequest {
            message: "second".to_owned(),
            ..CommitRequest::default()
        })
    });
    let outcome = model.update(cx, |model, cx| model.enqueue(commit, cx));
    model.update(cx, |model, cx| model.refresh(RefreshScope::STATUS, cx));
    let outcome = outcome.await.unwrap();
    cx.run_until_parked();

    let after = repo.rev_parse("HEAD");
    assert_ne!(before, after);
    assert_eq!(
        outcome
            .head
            .as_ref()
            .and_then(Head::oid)
            .map(|oid| oid.to_string()),
        Some(after.clone()),
        "the outcome carries HEAD after the job"
    );
    let heads = heads.lock().clone();
    if let Some(first_new) = heads
        .iter()
        .position(|head| head.as_deref() == Some(&after))
    {
        assert!(
            heads[first_new..]
                .iter()
                .all(|head| head.as_deref() == Some(&after)),
            "a snapshot from before the commit was published after it: {heads:?}"
        );
    }
    let last = snapshot(&model, cx);
    assert_eq!(last.head.oid().map(|oid| oid.to_string()), Some(after));
    assert!(last.status.entries.is_empty(), "{:?}", last.status.entries);
}

/// A range's files and line counts (a pull request's or a comparison's "Files") are read
/// once: opening the same range again runs no git process.
#[gpui::test]
async fn a_ranges_files_and_line_counts_are_read_once(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt one\\ntwo
        commit second
        write b.txt new
        commit third
        ",
    );
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let from: lycoris_git::Oid = repo.rev_parse("HEAD~2").parse().unwrap();
    let to: lycoris_git::Oid = repo.rev_parse("HEAD").parse().unwrap();
    let git_runs = || lycoris_git::command_log().recorded();

    let files = model.update(cx, |model, cx| model.range_files(from, to, cx));
    let files = files.await.unwrap();
    let paths: Vec<String> = files.iter().map(|file| file.path().to_string()).collect();
    assert_eq!(paths, ["a.txt", "b.txt"]);
    let counts = model.update(cx, |model, cx| model.range_line_counts(from, to, cx));
    let counts = counts.await.unwrap();
    assert_eq!(counts.len(), 2);

    // The second open of the same range.
    let before = git_runs();
    let again = model.update(cx, |model, cx| model.range_files(from, to, cx));
    assert!(
        Arc::ptr_eq(&files, &again.await.unwrap()),
        "the list is kept"
    );
    let counted_again = model.update(cx, |model, cx| model.range_line_counts(from, to, cx));
    assert!(
        Arc::ptr_eq(&counts, &counted_again.await.unwrap()),
        "the counts are kept"
    );
    assert_eq!(git_runs(), before, "a second open runs no git");

    // Another range is its own read; a refresh moves neither end, so the list stays.
    let other = model.update(cx, |model, cx| {
        model.range_files(from, repo.rev_parse("HEAD~1").parse().unwrap(), cx)
    });
    assert_eq!(other.await.unwrap().len(), 1);
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    let after = model.update(cx, |model, cx| model.range_files(from, to, cx));
    assert!(Arc::ptr_eq(&files, &after.await.unwrap()));
}
