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

// ---- taking back the commit that concluded a merge ----

/// `main` and `feature` both edit `a.txt`; the merge stops on it. `feature` also adds a file.
const MERGE_STOPPED: &str = "
    write a.txt base
    commit first
    switch -c feature
    write a.txt feature
    write f.txt feature
    commit feature work
    switch main
    write a.txt main
    commit main work
    git! merge --no-edit feature
";

/// Resolves the stopped merge of [`MERGE_STOPPED`] and concludes it with a commit recorded
/// in the oplog; returns the record.
fn conclude_recorded(repo: &TestRepo) -> lycoris_git::OpRecord {
    use lycoris_git::{CaptureScope, CommitOutcome, CommitRequest, OpKind};

    repo.run("write a.txt merged\nadd a.txt");
    let engine = open(repo);
    let mut record = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    let outcome = engine
        .create_commit(&CommitRequest {
            message: "Merge feature by hand".to_owned(),
            ..CommitRequest::default()
        })
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed { .. }));
    engine.finish_capture(&mut record).unwrap();
    record
}

fn parent_count(repo: &TestRepo) -> usize {
    repo.git(&["rev-list", "--parents", "-1", "HEAD"])
        .split_whitespace()
        .count()
        - 1
}

/// Undoing the commit that concluded a merge leaves what the merge brought staged. Without
/// the merge in progress again, the next commit would have one parent: the merge would
/// silently become a squash, and `feature` would never count as merged.
#[test]
fn undoing_the_commit_that_concluded_a_merge_puts_the_merge_back_in_progress() {
    use lycoris_git::{CommitRequest, UndoBlocked};

    let repo = TestRepo::script(MERGE_STOPPED);
    let (main, feature) = (oid(&repo, "main"), oid(&repo, "feature"));
    let record = conclude_recorded(&repo);
    let merged = oid(&repo, "HEAD");
    assert_eq!(parent_count(&repo), 2);

    let engine = open(&repo);
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(oid(&repo, "HEAD"), main, "the branch is back");
    assert_eq!(
        engine.operation().unwrap(),
        Operation::Merge {
            heads: vec![feature],
            message: Some("Merge feature by hand".into()),
        },
        "the merge is in progress again, with the message of the commit taken back"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "M  a.txt\nA  f.txt\n",
        "the resolution is still staged"
    );

    // Committing again is the merge again, with both parents.
    engine
        .create_commit(&CommitRequest {
            message: "Merge feature, second try".to_owned(),
            ..CommitRequest::default()
        })
        .unwrap();
    assert_eq!(parent_count(&repo), 2);
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^1", "HEAD^2"]),
        format!("{main}\n{feature}\n")
    );
    assert_eq!(engine.operation().unwrap(), Operation::None);
    // The first merge commit was replaced: its undo no longer applies.
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::HeadMoved)
    ));
    assert_ne!(oid(&repo, "HEAD"), merged);
}

/// Redo (the undo of the undo) makes the merge commit `HEAD` again and ends the merge the
/// undo put back, instead of refusing because an operation is in progress.
#[test]
fn redoing_the_commit_that_concluded_a_merge_ends_the_merge_again() {
    use lycoris_git::{CaptureScope, OpKind};

    let repo = TestRepo::script(MERGE_STOPPED);
    let record = conclude_recorded(&repo);
    let merged = oid(&repo, "HEAD");
    let engine = open(&repo);

    let mut undo = engine
        .capture(OpKind::Undo, &CaptureScope::undo_of(&record))
        .unwrap();
    engine
        .run_undo(&engine.plan_undo(&record).unwrap())
        .unwrap();
    engine.finish_capture(&mut undo).unwrap();
    assert!(matches!(
        engine.operation().unwrap(),
        Operation::Merge { .. }
    ));

    let redo = engine.plan_undo(&undo).unwrap();
    engine.run_undo(&redo).unwrap();
    assert_eq!(oid(&repo, "HEAD"), merged, "the merge commit is back");
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// "Undo last commit" on a merge commit is a soft reset to its first parent; `resume_merge`
/// then puts the merge back, and refuses anything that is not that state.
#[test]
fn resume_merge_follows_a_soft_reset_of_a_merge_commit_and_refuses_anything_else() {
    use lycoris_git::ResetMode;

    let repo = fixture(CLEAN);
    let (main, topic) = (oid(&repo, "main"), oid(&repo, "topic"));
    let engine = open(&repo);
    // Not a merge commit.
    assert!(engine.resume_merge(main).is_err());
    engine.merge(&request("topic", true)).unwrap();
    let merged = oid(&repo, "HEAD");
    // `HEAD` is still the merge commit, not its first parent.
    assert!(engine.resume_merge(merged).is_err());
    assert_eq!(engine.operation().unwrap(), Operation::None);

    engine.reset(main, ResetMode::Soft).unwrap();
    engine.resume_merge(merged).unwrap();
    assert_eq!(
        engine.operation().unwrap(),
        Operation::Merge {
            heads: vec![topic],
            message: Some("Merge branch 'topic'".into()),
        }
    );
    // A merge is already in progress.
    assert!(engine.resume_merge(merged).is_err());
    // git agrees it is a merge, and aborting it returns to `main` with nothing staged.
    repo.git(&["merge", "--abort"]);
    assert_eq!(oid(&repo, "HEAD"), main);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// `CLEAN` with a remote-tracking `origin/topic` at `topic`'s first commit, and tags called
/// `topic` and `origin/topic` at `base`, which `main` already has: taking a tag for the branch
/// merges nothing.
fn tagged_like_its_branches() -> TestRepo {
    let repo = fixture(CLEAN);
    repo.git(&["update-ref", "refs/remotes/origin/topic", "topic~1"]);
    repo.git(&["tag", "topic", "behind"]);
    repo.git(&["tag", "origin/topic", "behind"]);
    repo
}

#[test]
fn a_branch_that_shares_its_name_with_a_tag_is_the_one_merged() {
    for (theirs, title) in [
        ("refs/heads/topic", "Merge branch 'topic'"),
        (
            "refs/remotes/origin/topic",
            "Merge remote-tracking branch 'origin/topic'",
        ),
    ] {
        let repo = tagged_like_its_branches();
        let (main, tip) = (oid(&repo, "HEAD"), oid(&repo, theirs));
        let engine = open(&repo);
        assert_eq!(
            engine.merge(&request(theirs, false)).unwrap(),
            IntegrationOutcome::Done {
                head: oid(&repo, "HEAD")
            },
            "{theirs}"
        );
        assert_eq!(
            repo.git(&["log", "-1", "--format=%P"]).trim_end(),
            format!("{main} {tip}")
        );
        assert_eq!(message(&repo, "HEAD"), format!("{title}\n"));
        // Again: the branch is merged now, and there is no title to make.
        assert_eq!(
            engine.merge(&request(theirs, false)).unwrap(),
            IntegrationOutcome::UpToDate
        );
    }
}

#[test]
fn the_message_for_a_branch_named_like_a_tag_follows_gits_rules() {
    let repo = tagged_like_its_branches();
    repo.git(&["switch", "-q", "-c", "work"]);
    repo.git(&["config", "merge.log", "true"]);
    open(&repo)
        .merge(&request("refs/heads/topic", false))
        .unwrap();
    // The oracle: the same merge where no tag is in the way.
    let twin = fixture(CLEAN);
    twin.git(&["switch", "-q", "-c", "work"]);
    twin.git(&["config", "merge.log", "true"]);
    twin.git(&["merge", "-q", "--no-edit", "topic"]);
    assert_eq!(message(&repo, "HEAD"), message(&twin, "HEAD"));
    assert!(message(&repo, "HEAD").starts_with("Merge branch 'topic' into work\n"));
}

#[test]
fn a_branch_that_shares_its_name_with_a_tag_is_the_one_squashed() {
    let repo = tagged_like_its_branches();
    let outcome = open(&repo)
        .merge(&MergeRequest {
            theirs: "refs/heads/topic".into(),
            no_ff: false,
            squash: true,
        })
        .unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        "t.txt\nt2.txt\n"
    );
}
