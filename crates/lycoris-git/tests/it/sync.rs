//! Network sync against local bare remotes: fetch, pull, push (branches, leases, tags,
//! publishing, hooks) and fetching a pull request's head. git itself is the oracle for what
//! reached the remote (`ls-remote`, `rev-parse` in the bare repository).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use lycoris_git::{CommitOutcome, DetectedSecret, command_log, detected_secrets};
use lycoris_git::{
    FetchRequest, FetchTarget, GitError, HookSide, Interrupt, Operation, Progress, PullMode,
    PullOutcome, PullRequest, PushOutcome, PushRequest, PushedRefKind, RefUpdateKind, RejectReason,
    Repository,
};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

/// A bare remote holding `main` with one commit, and a clone of it.
fn remote_and_clone() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", path(&origin), "main"]);
    let clone = TestRepo::clone_of(&origin);
    (origin, clone)
}

fn path(repo: &TestRepo) -> &str {
    repo.path().to_str().unwrap()
}

/// Another clone of `origin` that commits `message` on `main` and pushes it.
fn push_from_elsewhere(origin: &TestRepo, file: &str, message: &str) -> TestRepo {
    let other = TestRepo::clone_of(origin);
    other.run(&format!("write {file} {message}\ncommit {message}"));
    other.git(&["push", "-q", "origin", "main"]);
    other
}

fn fetch_all(engine: &Repository, repo: &TestRepo) -> lycoris_git::FetchOutcome {
    engine
        .fetch(&FetchRequest::all(), &env(repo), |_| {}, &Interrupt::new())
        .unwrap()
}

fn push(engine: &Repository, repo: &TestRepo, request: &PushRequest) -> PushOutcome {
    engine
        .push(request, &env(repo), |_| {}, &Interrupt::new())
        .unwrap()
}

fn pull(engine: &Repository, repo: &TestRepo, mode: PullMode) -> PullOutcome {
    engine
        .pull(&PullRequest { mode }, &env(repo), |_| {}, &Interrupt::new())
        .unwrap()
}

fn push_main() -> PushRequest {
    PushRequest {
        remote: "origin".to_owned(),
        branch: Some("main".to_owned()),
        ..PushRequest::default()
    }
}

fn remote_tags(origin: &TestRepo) -> Vec<String> {
    origin
        .git(&["for-each-ref", "--format=%(refname:short)", "refs/tags"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn hook(repo_git_dir: &Path, name: &str, script: &str) {
    let hooks = repo_git_dir.join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let path = hooks.join(name);
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

// Fetch

#[test]
fn fetch_reports_every_changed_ref_and_its_progress() {
    let (origin, clone) = remote_and_clone();
    let before = clone.rev_parse("origin/main");
    let other = push_from_elsewhere(&origin, "b.txt", "second");
    other.run("branch topic\ntag v1");
    other.git(&["push", "-q", "origin", "topic", "v1"]);

    let engine = open(&clone);
    let mut progress: Vec<Progress> = Vec::new();
    let outcome = engine
        .fetch(
            &FetchRequest::all(),
            &env(&clone),
            |event| progress.push(event),
            &Interrupt::new(),
        )
        .unwrap();

    let mut changed: Vec<(RefUpdateKind, String)> = outcome
        .updates
        .iter()
        .map(|update| (update.kind, update.local_ref.to_string()))
        .collect();
    changed.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        changed,
        [
            (
                RefUpdateKind::FastForward,
                "refs/remotes/origin/main".to_owned()
            ),
            (RefUpdateKind::New, "refs/remotes/origin/topic".to_owned()),
            (RefUpdateKind::New, "refs/tags/v1".to_owned()),
        ]
    );
    let main = outcome
        .updates
        .iter()
        .find(|update| update.local_ref == "refs/remotes/origin/main")
        .unwrap();
    assert_eq!(main.old.unwrap().to_string(), before);
    assert_eq!(
        main.new.unwrap().to_string(),
        clone.rev_parse("origin/main")
    );
    assert_eq!(clone.rev_parse("origin/main"), other.rev_parse("main"));
    // A pack this small is unpacked without a local progress phase; the remote's phases
    // (relayed as `remote: ` lines) are what git prints.
    assert!(
        progress
            .iter()
            .any(|event| event.phase == "Counting objects"
                && event.finished
                && event.total.is_some()),
        "git's progress reaches the callback: {progress:?}"
    );
}

#[test]
fn a_fetch_with_nothing_new_changes_nothing() {
    let (_origin, clone) = remote_and_clone();
    let outcome = fetch_all(&open(&clone), &clone);
    assert_eq!(outcome.updates, []);
}

#[test]
fn pruning_removes_gone_remote_branches_but_never_local_tags() {
    let (origin, clone) = remote_and_clone();
    origin.git(&["branch", "topic", "main"]);
    let engine = open(&clone);
    fetch_all(&engine, &clone);
    clone.git(&["tag", "mine"]);
    origin.git(&["branch", "-D", "topic"]);

    let outcome = fetch_all(&engine, &clone);
    let pruned: Vec<String> = outcome
        .updates
        .iter()
        .filter(|update| update.kind == RefUpdateKind::Pruned)
        .map(|update| update.local_ref.to_string())
        .collect();
    assert_eq!(pruned, ["refs/remotes/origin/topic"]);
    assert_eq!(clone.git(&["tag", "--list"]).trim(), "mine");
}

#[test]
fn fetching_one_remote_leaves_the_others_alone() {
    let (origin, clone) = remote_and_clone();
    let second = TestRepo::new_bare();
    clone.git(&["remote", "add", "second", path(&second)]);
    clone.git(&["push", "-q", "second", "main"]);
    push_from_elsewhere(&origin, "b.txt", "second");
    second.git(&["branch", "extra", "main"]);

    let request = FetchRequest {
        target: FetchTarget::Remote("origin".to_owned()),
        prune: false,
    };
    let outcome = open(&clone)
        .fetch(&request, &env(&clone), |_| {}, &Interrupt::new())
        .unwrap();
    assert!(
        outcome
            .updates
            .iter()
            .all(|update| update.local_ref.starts_with(b"refs/remotes/origin/")),
        "{outcome:?}"
    );
    let extra = clone.git_output(&["rev-parse", "--verify", "--quiet", "second/extra"]);
    assert!(!extra.status.success(), "the second remote was not fetched");
}

/// The `git fetch` command lines the runner ran since `since`.
fn fetches_since(since: u64) -> Vec<String> {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.starts_with("git fetch"))
        .map(|entry| entry.line)
        .collect()
}

/// A fetch of every remote talks to all of them at once (a fork and its
/// upstream cost one round trip, not two) and still reports what each one changed, although
/// git then prints the porcelain lines on stderr.
#[test]
fn every_remote_is_fetched_at_once_and_each_ones_updates_are_reported() {
    let (origin, clone) = remote_and_clone();
    let second = TestRepo::new_bare();
    clone.git(&["remote", "add", "second", path(&second)]);
    clone.git(&["push", "-q", "second", "main"]);
    push_from_elsewhere(&origin, "b.txt", "second");
    second.git(&["branch", "extra", "main"]);
    // Each remote answers only after a pause, like a server across the internet: one after
    // the other, the fetch would take at least four seconds.
    for remote in ["origin", "second"] {
        let key = format!("remote.{remote}.uploadpack");
        clone.git(&["config", &key, "sleep 2; git-upload-pack"]);
    }
    let since = command_log().recorded();

    let started = std::time::Instant::now();
    let outcome = fetch_all(&open(&clone), &clone);
    let took = started.elapsed();

    let mut changed: Vec<String> = outcome
        .updates
        .iter()
        .map(|update| format!("{:?} {}", update.kind, update.local_ref))
        .collect();
    changed.sort();
    assert_eq!(
        changed,
        [
            "FastForward refs/remotes/origin/main",
            "New refs/remotes/second/extra"
        ]
    );
    assert_eq!(
        outcome.updates[0].new.map(|oid| oid.to_string()).as_deref(),
        Some(
            clone
                .rev_parse(&outcome.updates[0].local_ref.to_string())
                .as_str()
        ),
    );
    assert_eq!(
        fetches_since(since),
        ["git fetch --porcelain --progress --tags --prune --all --jobs=2"]
    );
    assert!(
        took < std::time::Duration::from_millis(3_500),
        "the remotes answered side by side: {took:?}"
    );
}

/// With one remote, or with the user's own `fetch.parallel`, git is left to
/// its configuration.
#[test]
fn the_users_fetch_parallel_and_a_single_remote_are_left_to_git() {
    let (_origin, clone) = remote_and_clone();
    let since = command_log().recorded();
    fetch_all(&open(&clone), &clone);
    let second = TestRepo::new_bare();
    clone.git(&["remote", "add", "second", path(&second)]);
    clone.git(&["config", "fetch.parallel", "1"]);
    fetch_all(&open(&clone), &clone);
    assert_eq!(
        fetches_since(since),
        [
            "git fetch --porcelain --progress --tags --prune --all",
            "git fetch --porcelain --progress --tags --prune --all",
        ]
    );
}

/// A fetch nobody waits for (the automatic one) gives up at its deadline on a
/// remote that accepted the connection and then says nothing, and git is stopped.
#[test]
fn a_fetch_with_a_deadline_gives_up_on_a_remote_that_says_nothing() {
    let (_origin, clone) = remote_and_clone();
    clone.git(&[
        "config",
        "remote.origin.uploadpack",
        "sleep 30; git-upload-pack",
    ]);

    let started = std::time::Instant::now();
    let result = open(&clone).fetch_within(
        &FetchRequest::all(),
        std::time::Duration::from_secs(1),
        &env(&clone),
        |_| {},
        &Interrupt::new(),
    );
    let took = started.elapsed();

    assert!(
        matches!(result, Err(GitError::TimedOut { .. })),
        "{result:?}"
    );
    assert!(
        took < std::time::Duration::from_secs(10),
        "stopped, not waited out: {took:?}"
    );
}

/// The `http.lowspeed*` values git ran with, as its trace reports them.
fn low_speed_settings(trace: &Path) -> Vec<String> {
    let mut seen: Vec<String> = fs::read_to_string(trace)
        .unwrap()
        .lines()
        .filter(|line| line.contains(r#""event":"def_param""#))
        .filter_map(|line| {
            let param = line.split(r#""param":""#).nth(1)?.split('"').next()?;
            let value = line.split(r#""value":""#).nth(1)?.split('"').next()?;
            Some(format!("{param}={value}"))
        })
        .collect();
    seen.sort();
    seen.dedup();
    seen
}

/// Network git gives up on a transfer that carries no data for a minute (a
/// dead connection) instead of hanging, unless the user set a low-speed limit themselves.
#[test]
fn network_git_gives_up_on_a_dead_transfer_unless_the_user_set_a_limit() {
    let (_origin, clone) = remote_and_clone();
    let trace = clone.path().join(".git").join("trace2.json");
    let traced = env(&clone)
        .with_var("GIT_TRACE2_EVENT", trace.as_os_str())
        .with_var(
            "GIT_TRACE2_CONFIG_PARAMS",
            "http.lowspeedlimit,http.lowspeedtime",
        );
    let engine = open(&clone);
    engine
        .fetch(&FetchRequest::all(), &traced, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(
        low_speed_settings(&trace),
        ["http.lowspeedlimit=1", "http.lowspeedtime=60"]
    );

    fs::remove_file(&trace).unwrap();
    clone.git(&["config", "http.lowSpeedTime", "5"]);
    engine
        .fetch(&FetchRequest::all(), &traced, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(low_speed_settings(&trace), ["http.lowspeedtime=5"]);
}

#[test]
fn fetching_an_unknown_remote_is_an_error() {
    let (_origin, clone) = remote_and_clone();
    let request = FetchRequest {
        target: FetchTarget::Remote("nowhere".to_owned()),
        prune: true,
    };
    let error = open(&clone)
        .fetch(&request, &env(&clone), |_| {}, &Interrupt::new())
        .unwrap_err();
    assert!(error.to_string().contains("nowhere"), "{error}");
}

#[test]
fn a_pull_request_head_is_fetched_into_a_hidden_ref() {
    let (origin, clone) = remote_and_clone();
    let contributor = TestRepo::clone_of(&origin);
    contributor.run("switch -c fix\nwrite fix.txt fixed\ncommit fix");
    contributor.git(&["push", "-q", "origin", "fix:refs/pull/1/head"]);
    let head = contributor.rev_parse("fix");

    let engine = open(&clone);
    let oid = engine
        .fetch_pull_request("origin", 1, None, &env(&clone), |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(oid.to_string(), head);
    assert_eq!(clone.rev_parse("refs/lycoris/pr/1"), head);

    // A force-push to the pull request replaces what the hidden ref held.
    contributor.run("write fix.txt fixed again\ngit commit -q --amend -a -m fix");
    contributor.git(&["push", "-q", "-f", "origin", "fix:refs/pull/1/head"]);
    let oid = engine
        .fetch_pull_request("origin", 1, None, &env(&clone), |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(oid.to_string(), contributor.rev_parse("fix"));

    let missing = engine
        .fetch_pull_request("origin", 2, None, &env(&clone), |_| {}, &Interrupt::new())
        .unwrap_err();
    assert!(matches!(missing, GitError::NotFound { .. }), "{missing:?}");
}

#[test]
fn a_pull_request_fetched_with_its_base_brings_the_base_tip_too() {
    let (origin, clone) = remote_and_clone();
    let contributor = TestRepo::clone_of(&origin);
    contributor.run("switch -c fix\nwrite fix.txt fixed\ncommit fix");
    contributor.git(&["push", "-q", "origin", "fix:refs/pull/1/head"]);
    // The base moves on after the clone last fetched it.
    let base = push_from_elsewhere(&origin, "b.txt", "second").rev_parse("main");
    assert_ne!(clone.rev_parse("refs/remotes/origin/main"), base);

    let engine = open(&clone);
    let oid = engine
        .fetch_pull_request(
            "origin",
            1,
            Some("main"),
            &env(&clone),
            |_| {},
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(oid.to_string(), contributor.rev_parse("fix"));
    assert_eq!(
        clone.rev_parse("refs/remotes/origin/main"),
        base,
        "the base's remote-tracking ref is up to date"
    );

    // A base the remote does not have fails the fetch, not as a missing pull request.
    let error = engine
        .fetch_pull_request(
            "origin",
            1,
            Some("gone"),
            &env(&clone),
            |_| {},
            &Interrupt::new(),
        )
        .unwrap_err();
    assert!(!matches!(error, GitError::NotFound { .. }), "{error:?}");
}

// Pull

#[test]
fn pulling_behind_fast_forwards_and_then_is_up_to_date() {
    let (origin, clone) = remote_and_clone();
    let other = push_from_elsewhere(&origin, "b.txt", "second");
    let engine = open(&clone);
    assert_eq!(
        pull(&engine, &clone, PullMode::Configured),
        PullOutcome::FastForwarded { commits: 1 }
    );
    assert_eq!(clone.rev_parse("HEAD"), other.rev_parse("main"));
    assert_eq!(
        pull(&engine, &clone, PullMode::Configured),
        PullOutcome::UpToDate
    );
}

/// The clone and the remote each gain a commit on `main` touching different files.
fn diverged() -> (TestRepo, TestRepo) {
    let (origin, clone) = remote_and_clone();
    push_from_elsewhere(&origin, "theirs.txt", "theirs");
    clone.run("write ours.txt ours\ncommit ours");
    (origin, clone)
}

#[test]
fn diverged_branches_without_configuration_stop_for_a_decision() {
    let (_origin, clone) = diverged();
    let head = clone.rev_parse("HEAD");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Configured),
        PullOutcome::Diverged
    );
    assert_eq!(clone.rev_parse("HEAD"), head, "nothing changed");
}

#[test]
fn fast_forward_only_refuses_diverged_branches() {
    let (_origin, clone) = diverged();
    let head = clone.rev_parse("HEAD");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::FastForwardOnly),
        PullOutcome::Diverged
    );
    clone.git(&["config", "pull.ff", "only"]);
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Configured),
        PullOutcome::Diverged
    );
    assert_eq!(clone.rev_parse("HEAD"), head);
}

#[test]
fn pull_rebase_from_configuration_rebases() {
    let (_origin, clone) = diverged();
    clone.git(&["config", "pull.rebase", "true"]);
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Configured),
        PullOutcome::Rebased { commits: 1 }
    );
    assert_eq!(clone.rev_parse("HEAD~"), clone.rev_parse("origin/main"));
    assert_eq!(clone.git(&["log", "-1", "--format=%s"]).trim(), "ours");
}

#[test]
fn an_explicit_merge_creates_a_merge_commit() {
    let (_origin, clone) = diverged();
    let ours = clone.rev_parse("HEAD");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Merge),
        PullOutcome::Merged { commits: 1 }
    );
    assert_eq!(clone.rev_parse("HEAD^1"), ours);
    assert_eq!(clone.rev_parse("HEAD^2"), clone.rev_parse("origin/main"));
}

#[test]
fn a_pull_counts_only_the_upstream_commits_it_brought_in() {
    // Two upstream commits against two local ones: neither the merge commit nor the
    // replayed local commits count.
    let two_each = || {
        let (origin, clone) = remote_and_clone();
        let other = push_from_elsewhere(&origin, "b.txt", "two");
        other.run("write c.txt three\ncommit three\ngit push -q origin main");
        clone.run("write ours.txt ours\ncommit ours\nwrite more.txt more\ncommit more");
        (origin, clone)
    };
    let (_origin, clone) = two_each();
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Rebase),
        PullOutcome::Rebased { commits: 2 }
    );
    let (_origin, clone) = two_each();
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Merge),
        PullOutcome::Merged { commits: 2 }
    );
}

#[test]
fn an_explicit_rebase_overrides_the_configuration() {
    let (_origin, clone) = diverged();
    clone.git(&["config", "pull.rebase", "false"]);
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Rebase),
        PullOutcome::Rebased { commits: 1 }
    );
}

#[test]
fn conflicting_changes_leave_the_merge_in_progress() {
    let (origin, clone) = remote_and_clone();
    push_from_elsewhere(&origin, "a.txt", "theirs");
    clone.run("write a.txt ours\ncommit ours");
    let engine = open(&clone);
    assert_eq!(
        pull(&engine, &clone, PullMode::Merge),
        PullOutcome::Conflicts
    );
    assert!(matches!(
        engine.operation().unwrap(),
        Operation::Merge { .. }
    ));
}

#[test]
fn local_changes_in_the_way_are_named() {
    let (origin, clone) = remote_and_clone();
    push_from_elsewhere(&origin, "a.txt", "theirs");
    clone.write("a.txt", "uncommitted\n");
    let head = clone.rev_parse("HEAD");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Merge),
        PullOutcome::WouldOverwrite {
            paths: vec!["a.txt".into()]
        }
    );
    assert_eq!(clone.rev_parse("HEAD"), head);
    assert_eq!(clone.read("a.txt"), b"uncommitted\n");
}

#[test]
fn a_merging_pull_over_staged_changes_names_the_staged_files() {
    // git refuses a merge over a dirty index by joining the staged paths with spaces on one
    // line, so the names come from the status; a name with a space must survive.
    let (_origin, clone) = diverged();
    clone.write("sp ace.txt", "staged\n");
    clone.git(&["add", "sp ace.txt"]);
    let head = clone.rev_parse("HEAD");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Merge),
        PullOutcome::WouldOverwrite {
            paths: vec!["sp ace.txt".into()]
        }
    );
    assert_eq!(clone.rev_parse("HEAD"), head);
}

#[test]
fn a_rebase_pull_over_a_dirty_tree_names_the_changed_files() {
    let (_origin, clone) = diverged();
    clone.write("a.txt", "uncommitted\n");
    assert_eq!(
        pull(&open(&clone), &clone, PullMode::Rebase),
        PullOutcome::WouldOverwrite {
            paths: vec!["a.txt".into()]
        }
    );
    assert_eq!(clone.read("a.txt"), b"uncommitted\n");
}

// Push

#[test]
fn pushing_ahead_fast_forwards_the_remote() {
    let (origin, clone) = remote_and_clone();
    clone.run("write b.txt two\ncommit second");
    let outcome = push(&open(&clone), &clone, &push_main());
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].kind, PushedRefKind::FastForward);
    assert_eq!(refs[0].to, "refs/heads/main");
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("main"));
}

#[test]
fn a_push_behind_the_remote_is_rejected_as_non_fast_forward() {
    let (origin, clone) = remote_and_clone();
    let theirs = push_from_elsewhere(&origin, "b.txt", "theirs").rev_parse("main");
    clone.run("write c.txt ours\ncommit ours");
    let outcome = push(&open(&clone), &clone, &push_main());
    let PushOutcome::Rejected { reason, refs } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    assert_eq!(reason, RejectReason::NonFastForward);
    assert_eq!(refs[0].kind, PushedRefKind::Rejected);
    assert_eq!(
        origin.rev_parse("main"),
        theirs,
        "the remote kept its commit"
    );
}

#[test]
fn a_lease_on_the_old_remote_commit_refuses_after_someone_else_pushed() {
    let (origin, clone) = remote_and_clone();
    let leased = clone.rev_parse("origin/main");
    let theirs = push_from_elsewhere(&origin, "b.txt", "theirs").rev_parse("main");
    clone.run("git commit -q --amend -m rewritten");

    let request = PushRequest {
        force_with_lease: Some(leased.parse().unwrap()),
        ..push_main()
    };
    let outcome = push(&open(&clone), &clone, &request);
    let PushOutcome::Rejected { reason, .. } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    assert_eq!(reason, RejectReason::NonFastForward);
    assert_eq!(origin.rev_parse("main"), theirs, "their commit survived");
}

#[test]
fn a_lease_that_still_holds_forces_the_push() {
    let (origin, clone) = remote_and_clone();
    let leased = clone.rev_parse("origin/main");
    clone.run("git commit -q --amend -m rewritten");
    let request = PushRequest {
        force_with_lease: Some(leased.parse().unwrap()),
        ..push_main()
    };
    let outcome = push(&open(&clone), &clone, &request);
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert_eq!(refs[0].kind, PushedRefKind::Forced);
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("main"));
}

/// The clone pushed a commit and amended it, then a teammate pushed on top of the pushed
/// commit, and the clone fetched: `origin/main` now holds the teammate's commit, which the
/// clone's branch never contained. Returns the remote, the clone and the teammate's commit.
fn amended_after_a_teammate_pushed() -> (TestRepo, TestRepo, String) {
    let (origin, clone) = remote_and_clone();
    clone.run("write b.txt mine\ncommit mine\ngit push -q origin main");
    clone.run("write d.txt more\ngit add -A\ngit commit -q --amend -m 'mine, again'");
    let theirs = push_from_elsewhere(&origin, "c.txt", "theirs").rev_parse("main");
    fetch_all(&open(&clone), &clone);
    assert_eq!(clone.rev_parse("origin/main"), theirs);
    (origin, clone, theirs)
}

fn force_main(lease: &str) -> PushRequest {
    PushRequest {
        force_with_lease: Some(lease.parse().unwrap()),
        ..push_main()
    }
}

#[test]
fn a_force_push_over_a_fetched_commit_never_integrated_is_refused() {
    let (origin, clone, theirs) = amended_after_a_teammate_pushed();

    // The lease is the fetched tip, so git's own lease check alone would let this through.
    let outcome = push(&open(&clone), &clone, &force_main(&theirs));

    let PushOutcome::Rejected { reason, refs } = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    let RejectReason::Unintegrated { commits } = reason else {
        panic!("expected Unintegrated, got {reason:?}");
    };
    let named: Vec<(String, String)> = commits
        .iter()
        .map(|commit| (commit.oid.to_string(), commit.summary.to_string()))
        .collect();
    assert_eq!(named, [(theirs.clone(), "theirs".to_owned())]);
    assert!(refs.is_empty(), "git push never ran");
    assert_eq!(origin.rev_parse("main"), theirs, "their commit survived");
}

#[test]
fn replacing_unintegrated_commits_on_request_still_forces_with_the_lease() {
    let (origin, clone, theirs) = amended_after_a_teammate_pushed();
    let request = PushRequest {
        replace_unintegrated: true,
        ..force_main(&theirs)
    };

    let outcome = push(&open(&clone), &clone, &request);

    assert!(
        matches!(outcome, PushOutcome::Pushed { .. }),
        "expected a push, got {outcome:?}"
    );
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("main"));
}

#[test]
fn a_fetched_commit_integrated_then_rewritten_away_may_be_replaced() {
    let (origin, clone, theirs) = amended_after_a_teammate_pushed();
    // Integrate their commit (rebase), then drop it again on purpose (`main~1` is theirs):
    // the branch no longer contains it, but its reflog shows the user had it.
    clone.run("git rebase -q origin/main");
    assert!(
        clone
            .git_output(&["merge-base", "--is-ancestor", theirs.as_str(), "main"])
            .status
            .success()
    );
    clone.run("git rebase -q --onto main~2 main~1 main");
    assert!(
        !clone
            .git_output(&["merge-base", "--is-ancestor", theirs.as_str(), "main"])
            .status
            .success(),
        "their commit is no longer on the branch"
    );
    let engine = open(&clone);
    assert_eq!(
        engine
            .unintegrated("main", theirs.as_str().parse().unwrap())
            .unwrap(),
        []
    );

    let outcome = push(&engine, &clone, &force_main(&theirs));

    assert!(
        matches!(outcome, PushOutcome::Pushed { .. }),
        "expected a push, got {outcome:?}"
    );
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("main"));
}

#[test]
fn a_fetched_commit_merged_into_the_branch_is_integrated() {
    let (origin, clone, theirs) = amended_after_a_teammate_pushed();
    clone.run("git merge -q --no-edit origin/main");

    let outcome = push(&open(&clone), &clone, &force_main(&theirs));

    assert!(
        matches!(outcome, PushOutcome::Pushed { .. }),
        "expected a push, got {outcome:?}"
    );
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("main"));
}

#[test]
fn a_branch_goes_to_the_branch_it_tracks() {
    let (origin, clone) = remote_and_clone();
    clone.run(
        "switch -c local-name
         git branch -q --set-upstream-to=origin/main
         write b.txt two
         commit second",
    );
    let request = PushRequest {
        remote: "origin".to_owned(),
        branch: Some("local-name".to_owned()),
        ..PushRequest::default()
    };
    assert!(matches!(
        push(&open(&clone), &clone, &request),
        PushOutcome::Pushed { .. }
    ));
    assert_eq!(origin.rev_parse("main"), clone.rev_parse("local-name"));
    let stray = origin.git_output(&["rev-parse", "--verify", "--quiet", "local-name"]);
    assert!(
        !stray.status.success(),
        "no branch named after the local one"
    );
}

#[test]
fn publishing_adds_the_remote_and_sets_the_upstream() {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::script("write a.txt one\ncommit first\nswitch -c topic");
    let engine = open(&repo);
    engine.add_remote("origin", path(&origin)).unwrap();
    let request = PushRequest {
        remote: "origin".to_owned(),
        branch: Some("topic".to_owned()),
        set_upstream: true,
        ..PushRequest::default()
    };
    let outcome = push(&engine, &repo, &request);
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert_eq!(refs[0].kind, PushedRefKind::New);
    assert_eq!(origin.rev_parse("topic"), repo.rev_parse("topic"));
    assert_eq!(
        repo.git(&["config", "branch.topic.remote"]).trim(),
        "origin"
    );
    assert_eq!(
        repo.git(&["config", "branch.topic.merge"]).trim(),
        "refs/heads/topic"
    );
}

#[test]
fn tags_are_pushed_one_or_several_and_deleted_on_the_remote() {
    let (origin, clone) = remote_and_clone();
    clone.run("tag v1\ntag v2\ntag v3");
    let engine = open(&clone);
    let tags = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    let request = |push: &[&str], delete: &[&str]| PushRequest {
        remote: "origin".to_owned(),
        tags: tags(push),
        delete_tags: tags(delete),
        ..PushRequest::default()
    };

    push(&engine, &clone, &request(&["v1"], &[]));
    assert_eq!(remote_tags(&origin), ["v1"], "only the listed tag travels");

    let outcome = push(&engine, &clone, &request(&["v2", "v3"], &[]));
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert!(refs.iter().all(|pushed| pushed.kind == PushedRefKind::New));
    assert_eq!(remote_tags(&origin), ["v1", "v2", "v3"]);

    let outcome = push(&engine, &clone, &request(&[], &["v1", "v3"]));
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert!(
        refs.iter()
            .all(|pushed| pushed.kind == PushedRefKind::Deleted)
    );
    assert_eq!(remote_tags(&origin), ["v2"]);
    assert_eq!(
        clone
            .git(&["ls-remote", "--tags", "origin"])
            .lines()
            .count(),
        1,
        "git agrees"
    );
    assert_eq!(
        clone.git(&["tag", "--list"]).lines().count(),
        3,
        "local tags stay"
    );
}

#[test]
fn remote_branches_are_deleted_with_their_tracking_branches() {
    let (origin, clone) = remote_and_clone();
    clone.git(&["push", "-q", "origin", "main:topic", "main:other"]);
    clone.git(&["fetch", "-q", "origin"]);
    let engine = open(&clone);
    let request = PushRequest {
        remote: "origin".to_owned(),
        delete_branches: vec!["topic".to_owned()],
        ..PushRequest::default()
    };

    let outcome = push(&engine, &clone, &request);
    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].kind, PushedRefKind::Deleted);
    assert_eq!(refs[0].to, "refs/heads/topic");
    // git itself agrees about what the remote holds now.
    let remote_heads: Vec<String> = clone
        .git(&["ls-remote", "--heads", "origin"])
        .lines()
        .filter_map(|line| line.split('\t').nth(1).map(str::to_owned))
        .collect();
    assert_eq!(remote_heads, ["refs/heads/main", "refs/heads/other"]);
    assert!(
        clone
            .git_output(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/remotes/origin/topic"
            ])
            .stdout
            .is_empty(),
        "the remote-tracking branch went with it"
    );
    assert_eq!(origin.rev_parse("other"), clone.rev_parse("main"));

    // The remote no longer has it: deleting it again is an outcome (this git accepts it with a
    // warning), never an error.
    push(&engine, &clone, &request);
    assert_eq!(origin.rev_parse("other"), clone.rev_parse("main"));
}

#[test]
fn a_request_with_nothing_to_push_runs_nothing() {
    let (_origin, clone) = remote_and_clone();
    let request = PushRequest {
        remote: "does-not-exist".to_owned(),
        ..PushRequest::default()
    };
    assert_eq!(
        push(&open(&clone), &clone, &request),
        PushOutcome::Pushed {
            refs: Vec::new(),
            messages: Vec::new()
        }
    );
}

#[test]
fn a_remote_hook_refusal_carries_its_message() {
    let (origin, clone) = remote_and_clone();
    hook(
        origin.path(),
        "pre-receive",
        "echo 'commit messages must reference an issue'; exit 1",
    );
    clone.run("write b.txt two\ncommit second");
    let outcome = push(&open(&clone), &clone, &push_main());
    let PushOutcome::Rejected { reason, .. } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    assert_eq!(
        reason,
        RejectReason::Hook {
            side: HookSide::Remote,
            output: "commit messages must reference an issue".to_owned(),
        }
    );
}

#[test]
fn a_failing_local_pre_push_hook_is_a_local_hook_refusal() {
    let (origin, clone) = remote_and_clone();
    hook(
        &clone.path().join(".git"),
        "pre-push",
        "echo '3 tests failed' >&2; exit 1",
    );
    let before = origin.rev_parse("main");
    clone.run("write b.txt two\ncommit second");
    let outcome = push(&open(&clone), &clone, &push_main());
    let PushOutcome::Rejected { reason, refs } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    assert_eq!(
        reason,
        RejectReason::Hook {
            side: HookSide::Local,
            output: "3 tests failed".to_owned(),
        }
    );
    assert_eq!(refs, []);
    assert_eq!(origin.rev_parse("main"), before);
}

#[test]
fn an_unreachable_remote_is_an_error_not_a_rejection() {
    let (_origin, clone) = remote_and_clone();
    clone.git(&[
        "remote",
        "set-url",
        "origin",
        "/nonexistent/lycoris-remote.git",
    ]);
    clone.run("write b.txt two\ncommit second");
    let result = open(&clone).push(&push_main(), &env(&clone), |_| {}, &Interrupt::new());
    assert!(result.is_err(), "{result:?}");
}

// Recorded push output (tests/fixtures/push)

fn sample(name: &str) -> Option<PushOutcome> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/push");
    let stdout = fs::read(dir.join(format!("{name}.stdout"))).unwrap();
    let stderr = fs::read(dir.join(format!("{name}.stderr"))).unwrap();
    let succeeded = name.starts_with("pushed");
    PushOutcome::parse(&stdout, &stderr, succeeded)
}

fn rejection(name: &str) -> RejectReason {
    match sample(name) {
        Some(PushOutcome::Rejected { reason, .. }) => reason,
        other => panic!("{name}: expected a rejection, got {other:?}"),
    }
}

#[test]
fn recorded_refusals_are_classified() {
    assert_eq!(rejection("non_fast_forward"), RejectReason::NonFastForward);
    assert_eq!(rejection("stale_lease"), RejectReason::NonFastForward);
    assert_eq!(rejection("workflow_scope"), RejectReason::WorkflowScope);

    let RejectReason::Protected { message } = rejection("protected_branch") else {
        panic!("GH006 is a protected branch");
    };
    assert_eq!(
        message,
        "error: GH006: Protected branch update failed for refs/heads/main.\n\
         error: Changes must be made through a pull request.",
        "the remote's progress (`Resolving deltas`) is not part of the message"
    );

    let RejectReason::Protected { message } = rejection("repository_rules") else {
        panic!("GH013 is a ruleset refusal");
    };
    assert!(
        message.starts_with("error: GH013: Repository rule violations"),
        "{message}"
    );
    assert!(message.contains("- Changes must be made through a pull request."));

    // Push protection also arrives as GH013; the secret is what the user must act on.
    let RejectReason::PushProtection { message } = rejection("push_protection") else {
        panic!("push protection is recognised before the generic ruleset refusal");
    };
    assert!(
        message.contains("path: config/settings.toml:3"),
        "{message}"
    );

    assert_eq!(
        rejection("pre_receive_hook"),
        RejectReason::Hook {
            side: HookSide::Remote,
            output: "commit messages must reference an issue".to_owned(),
        }
    );
    assert_eq!(
        rejection("local_pre_push"),
        RejectReason::Hook {
            side: HookSide::Local,
            output: "running the test suite before pushing\n3 tests failed".to_owned(),
        }
    );
}

#[test]
fn a_recorded_new_branch_keeps_the_remotes_message() {
    let Some(PushOutcome::Pushed { refs, messages }) = sample("pushed_new_branch") else {
        panic!("expected a push");
    };
    assert_eq!(refs[0].kind, PushedRefKind::New);
    assert_eq!(
        messages,
        [
            "Create a pull request for 'topic' on GitHub by visiting:",
            "     https://github.com/octo-org/hello/pull/new/topic",
        ]
    );
}

/// A hook that rejects the merge commit stops the pull without conflicts.
/// The app must show what the hook said, not "resolve the conflicts" over an empty list.
#[test]
fn a_hook_that_rejects_the_merge_commit_is_reported_with_its_output() {
    let (_origin, clone) = diverged();
    hook(
        &clone.path().join(".git"),
        "pre-merge-commit",
        "echo 'merge commits need a ticket number' >&2\nexit 1",
    );
    let engine = open(&clone);
    let PullOutcome::CommitFailed { operation, output } = pull(&engine, &clone, PullMode::Merge)
    else {
        panic!("a rejected merge commit is not a conflict");
    };
    assert!(
        matches!(operation, Operation::Merge { .. }),
        "{operation:?}"
    );
    assert!(
        output.contains("merge commits need a ticket number"),
        "the hook's words reach the report: {output:?}"
    );
    assert!(
        !output.contains('\r'),
        "fetch progress is settled, not replayed: {output:?}"
    );
    assert_eq!(
        clone.git(&["diff", "--name-only", "--diff-filter=U"]),
        "",
        "nothing conflicts"
    );
}

// Push to another branch, GH007, push protection

#[test]
fn a_push_with_a_destination_goes_there_and_the_preview_is_what_git_ran() {
    let (origin, clone) = remote_and_clone();
    clone.run("write b.txt two\ncommit second");
    let request = PushRequest {
        remote: "origin".to_owned(),
        branch: Some("main".to_owned()),
        destination: Some("release/1".to_owned()),
        ..PushRequest::default()
    };
    assert_eq!(
        request.preview().as_deref(),
        Some("git push origin refs/heads/main:refs/heads/release/1")
    );
    let since = command_log().recorded();

    let outcome = push(&open(&clone), &clone, &request);

    let PushOutcome::Pushed { refs, .. } = outcome else {
        panic!("expected a push, got {outcome:?}");
    };
    assert_eq!(refs[0].kind, PushedRefKind::New);
    assert_eq!(refs[0].to, "refs/heads/release/1");
    // `main` tracks `origin/main`, and still the push went only where it was sent.
    assert_eq!(
        origin.git(&["ls-remote", "--heads", ".", "release/1"]),
        format!("{}\trefs/heads/release/1\n", clone.rev_parse("main"))
    );
    assert_ne!(origin.rev_parse("main"), clone.rev_parse("main"));
    // The refspec the dialog shows is the one the runner received.
    let ran: Vec<String> = command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.starts_with("git push"))
        .map(|entry| entry.line)
        .collect();
    assert!(
        ran.contains(
            &"git push --porcelain --progress --end-of-options origin \
              refs/heads/main:refs/heads/release/1"
                .to_owned()
        ),
        "{ran:?}"
    );

    // With the upstream ticked, the pushed branch becomes the upstream.
    let tracked = PushRequest {
        set_upstream: true,
        ..request
    };
    assert_eq!(
        tracked.preview().as_deref(),
        Some("git push --set-upstream origin refs/heads/main:refs/heads/release/1")
    );
    push(&open(&clone), &clone, &tracked);
    assert_eq!(
        clone.git(&["rev-parse", "--abbrev-ref", "main@{u}"]),
        "origin/release/1\n"
    );
}

#[test]
fn a_request_without_a_destination_has_no_preview() {
    assert_eq!(push_main().preview(), None);
    assert_eq!(push_main().explicit_refspec(), None);
    let only_destination = PushRequest {
        remote: "origin".to_owned(),
        destination: Some("x".to_owned()),
        ..PushRequest::default()
    };
    assert_eq!(only_destination.preview(), None, "nothing is pushed");
}

#[test]
fn a_recorded_private_email_refusal_is_its_own_reason() {
    let RejectReason::PrivateEmail { message } = rejection("private_email") else {
        panic!("GH007 is the private-email block");
    };
    assert_eq!(
        message,
        "error: GH007: Your push would publish a private email address.\n\
         You can make your email public or disable this protection by visiting:\n\
         http://github.com/settings/emails"
    );
}

#[test]
fn a_recorded_push_protection_report_lists_each_secret_and_its_link() {
    let RejectReason::PushProtection { message } = rejection("push_protection_links") else {
        panic!("push protection is recognised");
    };
    let token = |commit: &str| DetectedSecret {
        kind: "GitHub Personal Access Token".to_owned(),
        path: "README.md".to_owned(),
        line: Some(4),
        commit: commit.to_owned(),
        bypass_url: Some(
            "https://github.com/octo-org/hello/security/secret-scanning/unblock-secret/\
             2abcDEFghiJKLmnoPQRstuVWXyz"
                .to_owned(),
        ),
        placeholder_id: Some("2abcDEFghiJKLmnoPQRstuVWXyz".to_owned()),
    };
    assert_eq!(
        detected_secrets(&message),
        [
            token("8728dbe67"),
            token("03d69e5d3"),
            DetectedSecret {
                kind: "Stripe API Key".to_owned(),
                path: "config/pay ments.toml".to_owned(),
                line: Some(12),
                commit: "8053f7b27".to_owned(),
                // This block has no link: bypassing it is not allowed.
                bypass_url: None,
                placeholder_id: None,
            },
        ]
    );

    // The older sample (no link at all) still names its secret; other refusals name none.
    let RejectReason::PushProtection { message } = rejection("push_protection") else {
        panic!("push protection is recognised");
    };
    let secrets = detected_secrets(&message);
    assert_eq!(secrets.len(), 1);
    assert_eq!(
        secrets[0].commit,
        "8728dbe67d1cf8bc4d6fc8ffd8c4fd9c8cde01ad"
    );
    assert_eq!(
        (secrets[0].path.as_str(), secrets[0].line),
        ("config/settings.toml", Some(3))
    );
    assert_eq!(secrets[0].bypass_url, None);
    let RejectReason::Protected { message } = rejection("repository_rules") else {
        panic!("a ruleset refusal");
    };
    assert_eq!(detected_secrets(&message), []);
}

/// Commits what is staged with `author` as the author's address; the committer stays the
/// fixture identity (the fixture environment pins it).
fn commit_as(repo: &TestRepo, author: &str, message: &str) {
    repo.git(&[
        "commit",
        "-q",
        &format!("--author=Ada <{author}>"),
        "-m",
        message,
    ]);
}

#[test]
fn the_commits_a_push_would_publish_with_an_address_are_found() {
    let (_origin, clone) = remote_and_clone();
    clone.run("write b.txt two\nadd b.txt");
    commit_as(&clone, "Private@Example.com", "mine");
    clone.run("write c.txt three\nadd c.txt");
    commit_as(&clone, "42+ada@users.noreply.github.com", "safe");
    clone.run("write d.txt four\nadd d.txt");
    commit_as(&clone, "private@example.com", "mine again");
    let engine = open(&clone);

    let found = engine
        .commits_with_email("main", "origin", "private@example.com", &Interrupt::new())
        .unwrap();

    let summaries: Vec<&str> = found.iter().map(|commit| commit.summary.as_str()).collect();
    assert_eq!(
        summaries,
        ["mine again", "mine"],
        "newest first; the pushed commit and the noreply one are left out"
    );
    assert_eq!(found[0].oid.to_string(), clone.rev_parse("HEAD"));
    assert_eq!(
        found[0].parent.map(|oid| oid.to_string()),
        Some(clone.rev_parse("HEAD~1"))
    );
    // The committer's address counts as well: the fixture identity committed all three.
    let committed = engine
        .commits_with_email("main", "origin", lycoris_testkit::EMAIL, &Interrupt::new())
        .unwrap();
    assert_eq!(committed.len(), 3, "the pushed first commit is not listed");
    // Once pushed, nothing is left to fix.
    clone.git(&["push", "-q", "origin", "main"]);
    assert_eq!(
        engine
            .commits_with_email("main", "origin", "private@example.com", &Interrupt::new())
            .unwrap(),
        []
    );
}

#[test]
fn reauthoring_head_takes_the_configured_address_and_keeps_message_tree_and_staged_changes() {
    let (_origin, clone) = remote_and_clone();
    clone.run("write b.txt two\nadd b.txt");
    commit_as(&clone, "private@example.com", "second line");
    clone.run("write c.txt staged\nadd c.txt");
    let before_tree = clone.rev_parse("HEAD^{tree}");
    let before = clone.rev_parse("HEAD");
    clone.git(&["config", "user.email", "42+ada@users.noreply.github.com"]);
    // The fixture environment pins the identity; without those variables git reads
    // `user.email`, as it does for the app's users.
    let engine = Repository::discover_with(
        clone.path(),
        lycoris_git::RepositoryOptions {
            env: env(&clone)
                .without_var("GIT_AUTHOR_EMAIL")
                .without_var("GIT_COMMITTER_EMAIL"),
            ..lycoris_git::RepositoryOptions::default()
        },
    )
    .unwrap();

    let outcome = engine.reauthor_head().unwrap();

    let CommitOutcome::Committed { oid, .. } = outcome else {
        panic!("expected a commit, got {outcome:?}");
    };
    assert_eq!(oid.to_string(), clone.rev_parse("HEAD"));
    assert_ne!(clone.rev_parse("HEAD"), before);
    assert_eq!(
        clone.git(&["log", "-1", "--format=%ae %ce %s"]),
        "42+ada@users.noreply.github.com 42+ada@users.noreply.github.com second line\n"
    );
    assert_eq!(clone.rev_parse("HEAD^{tree}"), before_tree, "the same tree");
    assert_eq!(clone.rev_parse("HEAD~1"), clone.rev_parse("origin/main"));
    assert_eq!(
        clone.git(&["status", "--porcelain"]),
        "A  c.txt\n",
        "what was staged stays staged, outside the commit"
    );
}

/// Push protection names commits by abbreviated id: only the unpushed ones among them are
/// found, newest first, with their parents.
#[test]
fn the_unpushed_commits_a_refusal_names_are_found_by_abbreviated_id() {
    let (_origin, clone) = remote_and_clone();
    let pushed = clone.rev_parse("HEAD");
    clone.run("write b.txt two\ncommit second\nwrite c.txt three\ncommit third\nwrite d.txt four\ncommit fourth");
    let (second, fourth) = (clone.rev_parse("HEAD~2"), clone.rev_parse("HEAD"));
    let names = vec![
        second[..9].to_owned(),
        fourth[..12].to_uppercase(),
        pushed[..9].to_owned(),
        "ab".to_owned(),
    ];

    let found = open(&clone)
        .unpushed_commits_named("main", "origin", &names, &Interrupt::new())
        .unwrap();

    let rows: Vec<(String, Option<String>, &str)> = found
        .iter()
        .map(|commit| {
            (
                commit.oid.to_string(),
                commit.parent.map(|parent| parent.to_string()),
                commit.summary.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (fourth, Some(clone.rev_parse("HEAD~1")), "fourth"),
            (second, Some(pushed), "second"),
        ],
        "the pushed commit and the too-short name match nothing"
    );
}

/// A clone with `feature` made on the command line from `origin/main`
/// (`git switch -c feature origin/main`, which tracks `origin/main`), one commit ahead.
fn feature_tracking_main() -> (TestRepo, TestRepo) {
    let (origin, clone) = remote_and_clone();
    clone.git(&["switch", "-q", "-c", "feature", "origin/main"]);
    clone.run("write f.txt feature\ncommit feature work");
    assert_eq!(
        clone.git(&["config", "branch.feature.merge"]).trim(),
        "refs/heads/main",
        "git tracks the start point"
    );
    (origin, clone)
}

#[test]
fn a_branch_tracking_the_default_branch_under_another_name_is_planned_onto_it() {
    let (origin, clone) = feature_tracking_main();
    let engine = open(&clone);
    let plan = engine.push_plan("feature").unwrap().unwrap();
    assert_eq!(
        (plan.route.remote.as_str(), plan.route.destination.as_str()),
        ("origin", "main")
    );
    assert!(plan.route.renamed());
    assert_eq!(plan.default_branch.as_deref(), Some("main"));
    assert!(plan.renames_onto_default());
    assert!(!plan.confirmed);
    assert_eq!(engine.push_route("feature"), Some(plan.route.clone()));
    let main_before = origin.git(&["rev-parse", "main"]);

    // "Push as new branch": publishes under its own name and tracks it from then on.
    let outcome = push(&engine, &clone, &plan.route.as_new_branch());
    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        origin.git(&["rev-parse", "main"]),
        main_before,
        "main untouched"
    );
    assert_eq!(
        origin.git(&["rev-parse", "feature"]),
        clone.git(&["rev-parse", "feature"])
    );
    assert_eq!(
        clone.git(&["config", "branch.feature.merge"]).trim(),
        "refs/heads/feature"
    );
    let after = open(&clone).push_plan("feature").unwrap().unwrap();
    assert!(!after.route.renamed() && !after.renames_onto_default());
}

#[test]
fn a_confirmed_destination_is_remembered_per_branch_until_it_changes() {
    let (origin, clone) = feature_tracking_main();
    let engine = open(&clone);
    engine
        .remember_push_destination("feature", Some("main"))
        .unwrap();
    let plan = engine.push_plan("feature").unwrap().unwrap();
    assert!(plan.confirmed);
    let outcome = push(&engine, &clone, &plan.route.request());
    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        origin.git(&["rev-parse", "main"]),
        clone.git(&["rev-parse", "feature"]),
        "the confirmed push lands on main"
    );

    // Tracking another branch asks again.
    clone.git(&["push", "-q", "origin", "main:release"]);
    clone.git(&["fetch", "-q", "origin"]);
    clone.git(&[
        "branch",
        "-q",
        "--set-upstream-to=origin/release",
        "feature",
    ]);
    let moved = open(&clone).push_plan("feature").unwrap().unwrap();
    assert_eq!(moved.route.destination, "release");
    assert!(!moved.confirmed && !moved.renames_onto_default());
    engine.remember_push_destination("feature", None).unwrap();
    assert_eq!(
        clone
            .git_output(&["config", "branch.feature.lycorisConfirmedPush"])
            .status
            .code(),
        Some(1),
        "forgotten"
    );
}

#[test]
fn an_explicit_push_remote_or_push_default_current_pushes_under_the_branch_name() {
    let (_origin, clone) = feature_tracking_main();
    let fork = TestRepo::new_bare();
    clone.git(&["remote", "add", "fork", path(&fork)]);
    let route = |clone: &TestRepo| open(clone).push_route("feature").unwrap();

    clone.git(&["config", "remote.pushDefault", "fork"]);
    let by_default = route(&clone);
    assert_eq!(
        (by_default.remote.as_str(), by_default.destination.as_str()),
        ("fork", "feature"),
        "a triangular setup pushes to the same name, as git does"
    );
    clone.git(&["config", "branch.feature.pushRemote", "origin"]);
    assert_eq!(
        route(&clone).remote,
        "origin",
        "pushRemote wins over pushDefault"
    );
    clone.git(&["config", "--unset", "remote.pushDefault"]);
    clone.git(&["config", "--unset", "branch.feature.pushRemote"]);
    assert_eq!(route(&clone).destination, "main");
    clone.git(&["config", "push.default", "current"]);
    assert_eq!(route(&clone).destination, "feature");

    // The plan reads the configuration afresh; the route of a pushRemote is pushed there.
    clone.git(&["config", "--unset", "push.default"]);
    clone.git(&["config", "branch.feature.pushRemote", "fork"]);
    let engine = open(&clone);
    let plan = engine.push_plan("feature").unwrap().unwrap();
    assert_eq!(plan.route.remote, "fork");
    assert!(!plan.renames_onto_default());
    let outcome = push(&engine, &clone, &plan.route.request());
    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        fork.git(&["rev-parse", "feature"]),
        clone.git(&["rev-parse", "feature"])
    );
}

#[test]
fn a_remote_without_a_recorded_head_falls_back_to_main() {
    let (_origin, clone) = feature_tracking_main();
    clone.git(&["remote", "set-head", "origin", "--delete"]);
    let plan = open(&clone).push_plan("feature").unwrap().unwrap();
    assert_eq!(plan.default_branch.as_deref(), Some("main"));
    assert!(plan.renames_onto_default());
}
