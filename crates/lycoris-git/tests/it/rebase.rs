//! `rebase_preview` and `rebase`, checked against `git rev-list` and against git running the
//! same rebase.

use lycoris_git::{IntegrationOutcome, Operation, RebaseRequest};
use lycoris_testkit::TestRepo;

use crate::sequencer::{DIVERGED, fixture, history, oid};
use crate::support::open;

/// `topic` has three commits on `base` touching their own files, with `part` pointing at the
/// second; `main` gained two commits since.
const STACK: &str = "
    write f.txt base
    write h.txt base
    commit base
    switch -c topic
    write a.txt a
    commit add a
    write b.txt b
    commit add b
    branch part
    write c.txt c
    commit add c
    switch main
    write m.txt m
    commit main one
    write n.txt n
    commit main two
    switch topic
";

fn request(onto: lycoris_git::Oid) -> RebaseRequest {
    RebaseRequest {
        onto,
        update_refs: false,
        autostash: false,
    }
}

fn count(repo: &TestRepo, range: &str) -> usize {
    repo.git(&["rev-list", "--count", range])
        .trim()
        .parse()
        .unwrap()
}

#[test]
fn preview_counts_match_rev_list() {
    let repo = fixture(STACK);
    let preview = open(&repo).rebase_preview(oid(&repo, "main")).unwrap();
    assert_eq!(preview.commits, count(&repo, "main..topic"));
    assert_eq!(preview.onto_ahead, count(&repo, "topic..main"));
    assert_eq!((preview.commits, preview.onto_ahead), (3, 2));
    assert_eq!(preview.merges, 0);
    assert_eq!(preview.dependent_branches, ["part"]);
    assert!(!preview.already_pushed);
}

#[test]
fn preview_counts_merges_in_the_range() {
    let repo = fixture(&format!(
        "{STACK}
        switch -c side main~2
        write s.txt s
        commit side
        switch topic
        merge side"
    ));
    let preview = open(&repo).rebase_preview(oid(&repo, "main")).unwrap();
    assert_eq!(preview.merges, 1);
    assert_eq!(preview.commits, count(&repo, "main..topic"));
}

#[test]
fn already_pushed_is_true_exactly_when_a_remote_tracking_branch_reaches_the_range() {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write f.txt base\ncommit base\ngit push origin main");
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "switch -c topic
         write a.txt a
         commit add a
         write b.txt b
         commit add b
         switch main
         write m.txt m
         commit main one
         git push origin main
         switch topic",
    );
    let onto = oid(&repo, "main");
    assert!(!open(&repo).rebase_preview(onto).unwrap().already_pushed);

    repo.run("git push origin topic~1:refs/heads/topic");
    assert_eq!(
        repo.rev_parse("refs/remotes/origin/topic"),
        repo.rev_parse("topic~1")
    );
    assert!(open(&repo).rebase_preview(onto).unwrap().already_pushed);
}

#[test]
fn a_clean_rebase_matches_git() {
    let repo = fixture(STACK);
    let outcome = open(&repo).rebase(&request(oid(&repo, "main"))).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );

    let twin = TestRepo::script(&format!("{STACK}\ngit rebase main"));
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(repo.git(&["branch", "--show-current"]), "topic\n");
    assert_eq!(
        repo.rev_parse("part"),
        twin.rev_parse("part"),
        "part stays behind"
    );
}

#[test]
fn update_refs_moves_a_dependent_branch() {
    let repo = fixture(STACK);
    let old_part = repo.rev_parse("part");
    let outcome = open(&repo)
        .rebase(&RebaseRequest {
            update_refs: true,
            ..request(oid(&repo, "main"))
        })
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Done { .. }));
    assert_ne!(repo.rev_parse("part"), old_part);
    assert_eq!(repo.rev_parse("part"), repo.rev_parse("topic~1"));
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "part"]), "add b\n");
}

#[test]
fn a_conflicting_rebase_stops_with_its_progress() {
    let repo = fixture(DIVERGED);
    repo.run("switch topic");
    let outcome = open(&repo).rebase(&request(oid(&repo, "main"))).unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, ["f.txt"]);
    let Operation::Rebase {
        step,
        total,
        head_name,
        onto,
        ..
    } = operation
    else {
        panic!("{operation:?}");
    };
    assert_eq!((step, total), (1, 2));
    assert_eq!(head_name.unwrap(), "topic");
    assert_eq!(onto, Some(oid(&repo, "main")));
}

#[test]
fn a_branch_already_on_onto_is_up_to_date() {
    let repo = fixture(STACK);
    repo.run("git rebase main");
    let head = repo.rev_parse("HEAD");
    let outcome = open(&repo).rebase(&request(oid(&repo, "main"))).unwrap();
    assert_eq!(outcome, IntegrationOutcome::UpToDate);
    assert_eq!(repo.rev_parse("HEAD"), head);
}

#[test]
fn local_changes_are_refused_with_every_changed_file_or_stashed_on_request() {
    let dirty = format!(
        "{STACK}\nwrite h.txt staged\nadd h.txt\nwrite f.txt unstaged\nwrite new.txt untracked"
    );
    let repo = fixture(&dirty);
    let head = repo.rev_parse("HEAD");
    let outcome = open(&repo).rebase(&request(oid(&repo, "main"))).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::WouldOverwrite {
            paths: vec!["f.txt".into(), "h.txt".into()]
        }
    );
    assert_eq!(repo.rev_parse("HEAD"), head);

    let outcome = open(&repo)
        .rebase(&RebaseRequest {
            autostash: true,
            ..request(oid(&repo, "main"))
        })
        .unwrap();
    assert!(
        matches!(outcome, IntegrationOutcome::Done { .. }),
        "{outcome:?}"
    );
    assert_eq!(repo.read("f.txt"), b"unstaged\n");
    assert_eq!(repo.read("h.txt"), b"staged\n");
    assert_eq!(repo.rev_parse("HEAD~3"), repo.rev_parse("main"));
}
