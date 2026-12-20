//! `Repository::head` and `Repository::branches` against `git rev-parse` and
//! `git for-each-ref`.

use lycoris_git::{
    AheadBehind, Branch, BranchKind, Head, HiddenRefs, Repository, RepositoryOptions, UpstreamState,
};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

/// A clone whose branches cover every upstream state:
/// `main` ahead 1 and behind 2, `feature` in sync, `gone` with a pruned upstream, `local`
/// without upstream, `stacked` tracking the local branch `main`.
fn fixture() -> (TestRepo, TestRepo) {
    let origin = TestRepo::script(
        "
        write a.txt one
        commit first
        branch feature
        branch gone
        ",
    );
    let clone = TestRepo::clone_of(&origin);
    clone.run(
        "
        git branch -q --track feature origin/feature
        git branch -q --track gone origin/gone
        branch local
        git branch -q --track stacked main
        write b.txt local
        commit local work
        ",
    );
    origin.run(
        "
        write c.txt upstream
        commit upstream one
        write d.txt upstream
        commit upstream two
        git branch -q -D gone
        ",
    );
    clone.git(&["fetch", "-q", "--prune", "origin"]);
    clone.git(&["update-ref", "refs/lycoris/oplog/1", "HEAD"]);
    clone.git(&["update-ref", "refs/wip/snapshot", "HEAD"]);
    (origin, clone)
}

/// git's view: (full name, oid, upstream full name, track, commit time, is head).
fn git_view(repo: &TestRepo) -> Vec<(String, String, String, String, i64, bool)> {
    repo.git(&[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(upstream)%00%(upstream:track,nobracket)%00%(committerdate:unix)%00%(HEAD)%00%(symref)",
        "refs/heads",
        "refs/remotes",
    ])
    .lines()
    .filter_map(|line| {
        let fields: Vec<&str> = line.split('\0').collect();
        // Symbolic refs (origin/HEAD) are not branches.
        (fields[6].is_empty()).then(|| {
            (
                fields[0].to_owned(),
                fields[1].to_owned(),
                fields[2].to_owned(),
                fields[3].to_owned(),
                fields[4].parse().unwrap(),
                fields[5] == "*",
            )
        })
    })
    .collect()
}

fn our_view(branches: &[Branch]) -> Vec<(String, String, String, String, i64, bool)> {
    branches
        .iter()
        .map(|branch| {
            let (upstream, track) = match &branch.upstream {
                None => (String::new(), String::new()),
                Some(upstream) => (
                    upstream.full_name.to_string(),
                    match upstream.state {
                        UpstreamState::Gone => "gone".to_owned(),
                        UpstreamState::Tracking(AheadBehind { ahead, behind }) => {
                            match (ahead, behind) {
                                (0, 0) => String::new(),
                                (a, 0) => format!("ahead {a}"),
                                (0, b) => format!("behind {b}"),
                                (a, b) => format!("ahead {a}, behind {b}"),
                            }
                        }
                    },
                ),
            };
            (
                branch.full_name.to_string(),
                branch.oid.to_string(),
                upstream,
                track,
                branch.last_commit_time,
                branch.is_head,
            )
        })
        .collect()
}

#[test]
fn branches_match_for_each_ref_without_a_commit_graph() {
    let (_origin, clone) = fixture();
    assert!(!clone.path().join(".git/objects/info/commit-graph").exists());
    let branches = open(&clone).branches().unwrap();
    assert_eq!(our_view(&branches), git_view(&clone));
    let main = branches
        .iter()
        .find(|b| b.full_name == "refs/heads/main")
        .unwrap();
    assert_eq!(
        main.upstream.as_ref().unwrap().state,
        UpstreamState::Tracking(AheadBehind {
            ahead: 1,
            behind: 2
        })
    );
}

#[test]
fn branches_match_for_each_ref_with_a_commit_graph() {
    let (_origin, clone) = fixture();
    clone.git(&["commit-graph", "write", "--reachable"]);
    let branches = open(&clone).branches().unwrap();
    assert_eq!(our_view(&branches), git_view(&clone));
}

#[test]
fn branch_kinds_and_names_are_reported() {
    let (_origin, clone) = fixture();
    let branches = open(&clone).branches().unwrap();
    let names: Vec<(BranchKind, String)> = branches
        .iter()
        .map(|branch| (branch.kind, branch.name.to_string()))
        .collect();
    assert_eq!(
        names,
        [
            (BranchKind::Local, "feature".to_owned()),
            (BranchKind::Local, "gone".to_owned()),
            (BranchKind::Local, "local".to_owned()),
            (BranchKind::Local, "main".to_owned()),
            (BranchKind::Local, "stacked".to_owned()),
            (BranchKind::Remote, "origin/feature".to_owned()),
            (BranchKind::Remote, "origin/main".to_owned()),
        ]
    );
}

#[test]
fn custom_hidden_namespaces_hide_branches() {
    let repo = TestRepo::script("write a.txt x\ncommit base\nbranch wip/scratch\nbranch topic");
    let opened = Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: env(&repo),
            hidden_refs: HiddenRefs::new(["refs/heads/wip"]),
        },
    )
    .unwrap();
    let names: Vec<String> = opened
        .branches()
        .unwrap()
        .iter()
        .map(|branch| branch.name.to_string())
        .collect();
    assert_eq!(names, ["main", "topic"]);
}

#[test]
fn head_states_match_git() {
    let repo = TestRepo::new();
    assert_eq!(
        open(&repo).head().unwrap(),
        Head::Unborn {
            name: "main".into()
        }
    );

    repo.run("write a.txt x\ncommit first\nwrite a.txt y\ncommit second");
    let tip = repo.rev_parse("HEAD").parse().unwrap();
    assert_eq!(
        open(&repo).head().unwrap(),
        Head::Branch {
            name: "main".into(),
            oid: tip
        }
    );

    repo.run("git switch -q --detach HEAD~1");
    let detached = repo.rev_parse("HEAD").parse().unwrap();
    assert_eq!(
        open(&repo).head().unwrap(),
        Head::Detached { oid: detached }
    );

    repo.run("git switch -q --orphan fresh");
    assert_eq!(
        open(&repo).head().unwrap(),
        Head::Unborn {
            name: "fresh".into()
        }
    );
}

#[test]
fn reopening_reads_configuration_changed_since_the_open() {
    let (_origin, clone) = fixture();
    let repository = open(&clone);
    let upstream_of = |repository: &Repository, name: &str| {
        repository
            .branches()
            .unwrap()
            .into_iter()
            .find(|branch| branch.kind == BranchKind::Local && branch.name == name)
            .and_then(|branch| branch.upstream)
            .map(|upstream| upstream.full_name.to_string())
    };
    assert_eq!(upstream_of(&repository, "local"), None);
    clone.git(&["branch", "-q", "--set-upstream-to=origin/feature", "local"]);
    let reopened = repository.reopen().unwrap();
    assert_eq!(
        upstream_of(&reopened, "local").as_deref(),
        Some("refs/remotes/origin/feature")
    );
    assert_eq!(reopened.layout(), repository.layout());
}

#[test]
fn a_commit_is_on_a_remote_when_a_remote_tracking_branch_contains_it() {
    let origin = TestRepo::script("write a.txt one\ncommit root\nwrite a.txt two\ncommit second");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write a.txt local\ncommit local");
    let engine = open(&clone);
    let rev = |rev: &str| -> lycoris_git::Oid { clone.rev_parse(rev).parse().unwrap() };
    assert!(
        engine.is_on_remote(rev("HEAD~2")).unwrap(),
        "the root was pushed"
    );
    assert!(engine.is_on_remote(rev("HEAD~1")).unwrap());
    assert!(
        !engine.is_on_remote(rev("HEAD")).unwrap(),
        "the local commit was not"
    );
    // A local branch is not a remote.
    clone.git(&["branch", "-q", "keep", "HEAD"]);
    assert!(!engine.is_on_remote(rev("HEAD")).unwrap());
}

/// One read answers for a whole list: true when any of them is on a remote, whatever its
/// place in the list.
#[test]
fn any_of_several_commits_on_a_remote_is_found_in_one_read() {
    let origin = TestRepo::script("write a.txt one\ncommit root\nwrite a.txt two\ncommit second");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write a.txt local\ncommit local\nwrite a.txt more\ncommit more");
    let engine = open(&clone);
    let rev = |rev: &str| -> lycoris_git::Oid { clone.rev_parse(rev).parse().unwrap() };
    let (local, more, pushed) = (rev("HEAD~1"), rev("HEAD"), rev("HEAD~2"));
    assert!(!engine.any_on_remote(&[]).unwrap(), "no commits");
    assert!(!engine.any_on_remote(&[more, local]).unwrap(), "local only");
    assert!(
        engine.any_on_remote(&[more, local, pushed]).unwrap(),
        "pushed last"
    );
    assert!(
        engine.any_on_remote(&[pushed, more]).unwrap(),
        "pushed first"
    );
}
