//! `merge_preview` and `merge`, each checked against git running the same merge.

use lycoris_git::{IntegrationOutcome, MergePreview, MergeRequest, Operation};
use lycoris_testkit::TestRepo;

use crate::sequencer::{DIVERGED, fixture, history, message, oid, unmerged};
use crate::support::open;

/// `topic` adds two files on top of `base`; `main` adds one; `behind` stays at `base`.
const CLEAN: &str = "
    write f.txt base
    write h.txt base
    commit base
    branch behind
    switch -c topic
    write t.txt one
    commit topic one
    write t2.txt two
    commit topic two
    switch main
    write m.txt main
    commit main edit
";

fn request(theirs: &str, no_ff: bool) -> MergeRequest {
    MergeRequest {
        theirs: theirs.into(),
        no_ff,
        squash: false,
    }
}

#[test]
fn preview_and_merge_agree_on_a_clean_merge() {
    let repo = fixture(CLEAN);
    let engine = open(&repo);
    assert_eq!(
        engine.merge_preview(oid(&repo, "topic")).unwrap(),
        MergePreview::Clean { commits: 2 }
    );
    let outcome = engine.merge(&request("topic", false)).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );

    let twin = TestRepo::script(CLEAN);
    twin.run("merge topic");
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(message(&repo, "HEAD"), "Merge branch 'topic'\n");
}

#[test]
fn preview_and_merge_agree_on_a_fast_forward() {
    let repo = fixture(&format!("{CLEAN}\nswitch behind"));
    let engine = open(&repo);
    assert_eq!(
        engine.merge_preview(oid(&repo, "topic")).unwrap(),
        MergePreview::FastForward { commits: 2 }
    );
    let outcome = engine.merge(&request("topic", false)).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "topic")
        }
    );
    assert_eq!(repo.rev_parse("behind"), repo.rev_parse("topic"));
}

#[test]
fn no_ff_creates_a_merge_commit_where_a_fast_forward_was_possible() {
    let repo = fixture(&format!("{CLEAN}\nswitch behind"));
    let outcome = open(&repo).merge(&request("topic", true)).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );

    let twin = TestRepo::script(&format!("{CLEAN}\nswitch behind\nmerge --no-ff topic"));
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(repo.rev_parse("HEAD^2"), repo.rev_parse("topic"));
}

#[test]
fn preview_and_merge_agree_when_up_to_date() {
    let repo = fixture(CLEAN);
    let head = repo.rev_parse("HEAD");
    let engine = open(&repo);
    assert_eq!(
        engine.merge_preview(oid(&repo, "behind")).unwrap(),
        MergePreview::UpToDate
    );
    assert_eq!(
        engine.merge(&request("behind", false)).unwrap(),
        IntegrationOutcome::UpToDate
    );
    assert_eq!(repo.rev_parse("HEAD"), head);
}

#[test]
fn preview_names_exactly_the_paths_the_merge_conflicts_in() {
    let script = format!(
        "{DIVERGED}
        switch topic
        write h.txt topic
        write 'with space.txt' topic
        commit topic more
        switch main
        write h.txt main
        write 'with space.txt' main
        commit main more"
    );
    let repo = fixture(&script);
    let engine = open(&repo);
    let preview = engine.merge_preview(oid(&repo, "topic")).unwrap();
    let outcome = engine.merge(&request("topic", false)).unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(matches!(operation, Operation::Merge { .. }));
    assert_eq!(conflicts, unmerged(&repo));
    assert_eq!(
        preview,
        MergePreview::Conflicts {
            paths: vec!["f.txt".into(), "h.txt".into(), "with space.txt".into()]
        }
    );
    assert_eq!(conflicts, ["f.txt", "h.txt", "with space.txt"]);
}

#[test]
fn an_unborn_branch_previews_a_fast_forward_over_the_whole_history() {
    let repo = fixture(&format!("{CLEAN}\ngit switch --orphan empty"));
    let engine = open(&repo);
    assert_eq!(
        engine.merge_preview(oid(&repo, "topic")).unwrap(),
        MergePreview::FastForward { commits: 3 }
    );
}

#[test]
fn local_changes_in_the_way_are_named_and_nothing_changes() {
    let cases: [(&str, &str, &[&str]); 3] = [
        (
            "unstaged change to a merged file",
            "write t.txt mine",
            &["t.txt"],
        ),
        (
            "staged change, dirty index",
            "write h.txt mine\nadd h.txt",
            &["h.txt"],
        ),
        (
            "untracked file in the way",
            "write t2.txt mine",
            &["t2.txt"],
        ),
    ];
    for (name, dirty, expected) in cases {
        let script = if name.starts_with("unstaged") {
            // t.txt must exist on main for an unstaged change to it.
            format!("{CLEAN}\nwrite t.txt base\ncommit add t\n{dirty}")
        } else {
            format!("{CLEAN}\n{dirty}")
        };
        let repo = fixture(&script);
        let head = repo.rev_parse("HEAD");
        let outcome = open(&repo).merge(&request("topic", false)).unwrap();
        assert_eq!(
            outcome,
            IntegrationOutcome::WouldOverwrite {
                paths: expected.iter().map(|path| (*path).into()).collect()
            },
            "{name}"
        );
        assert_eq!(repo.rev_parse("HEAD"), head, "{name}");
        assert_eq!(open(&repo).operation().unwrap(), Operation::None, "{name}");
    }
}
