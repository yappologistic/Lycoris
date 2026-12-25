//! `history_plan` and `edit_history`: each edit is compared with the same result
//! built from plain git commands (reset, cherry-pick, commit) in a twin fixture, so the oracle
//! does not share the engine's interactive-rebase recipe.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use lycoris_git::{
    GitError, IntegrationOutcome, Operation, PlanError, TodoError, TodoItem, TodoList, Verb,
};
use lycoris_testkit::TestRepo;

use crate::sequencer::{fixture, history, message, oid};
use crate::support::open;

/// Four commits on `base`, each adding its own file.
const LINEAR: &str = "
    write base.txt base
    commit base
    write a.txt a
    commit add a
    write b.txt b
    commit add b
    write c.txt c
    commit add c
    write d.txt d
    commit add d
";

/// A scratch directory for todo files beside the fixture, checked empty after every edit.
struct Scratch(PathBuf);

impl Scratch {
    fn new(repo: &TestRepo) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = repo
            .home()
            .join(format!("scratch-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&path).unwrap();
        Scratch(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn assert_empty(&self) {
        let left: Vec<_> = std::fs::read_dir(self.path()).unwrap().collect();
        assert!(left.is_empty(), "todo files left behind: {left:?}");
    }
}

/// The plan for everything above `base` in `repo`.
fn plan(repo: &TestRepo) -> TodoList {
    open(repo).history_plan(Some(oid(repo, "HEAD~4"))).unwrap()
}

/// Carries out `plan` and expects it to finish.
fn edit(repo: &TestRepo, plan: &TodoList) {
    let scratch = Scratch::new(repo);
    let outcome = open(repo).edit_history(plan, scratch.path()).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(repo, "HEAD")
        }
    );
    scratch.assert_empty();
    assert_eq!(open(repo).operation().unwrap(), Operation::None);
}

/// A twin of `LINEAR` rebuilt from `base` with plain git: `script` runs after
/// `git reset --hard <base>`, with `$a`…`$d` replaced by the original commits.
fn rebuilt(script: &str) -> TestRepo {
    let twin = TestRepo::script(LINEAR);
    let mut script = script.to_owned();
    for (name, rev) in [
        ("$a", "HEAD~3"),
        ("$b", "HEAD~2"),
        ("$c", "HEAD~1"),
        ("$d", "HEAD"),
    ] {
        script = script.replace(name, &twin.rev_parse(rev));
    }
    let base = twin.rev_parse("HEAD~4");
    twin.run(&format!("git reset --hard {base}\n{script}"));
    twin
}

#[test]
fn the_plan_lists_the_range_oldest_first() {
    let repo = fixture(LINEAR);
    let plan = plan(&repo);
    assert_eq!(plan.base, Some(oid(&repo, "HEAD~4")));
    assert_eq!(plan.head, oid(&repo, "HEAD"));
    let rows: Vec<(String, Verb)> = plan
        .items
        .iter()
        .map(|item| (item.summary.to_string(), item.verb.clone()))
        .collect();
    assert_eq!(
        rows,
        ["add a", "add b", "add c", "add d"].map(|name| (name.to_owned(), Verb::Pick))
    );
    assert_eq!(plan.items[0].commit, oid(&repo, "HEAD~3"));
}

#[test]
fn reorder_matches_picking_in_the_new_order() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.move_item(3, 0).unwrap();
    edit(&repo, &plan);
    let twin = rebuilt("git cherry-pick $d $a $b $c");
    assert_eq!(history(&repo), history(&twin));
}

#[test]
fn squash_gives_one_commit_with_the_combined_message() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    let combined = "Add b and c\n\nBoth files at once.\n";
    plan.squash(1..3, combined.to_owned()).unwrap();
    edit(&repo, &plan);
    let twin = rebuilt(
        "git cherry-pick $a
         git cherry-pick --no-commit $b $c
         commit Add b and c\\n\\nBoth files at once.
         git cherry-pick $d",
    );
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(message(&repo, "HEAD~1"), combined);
}

#[test]
fn a_squash_verb_without_a_new_message_keeps_both_messages() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.items[2].verb = Verb::Squash;
    edit(&repo, &plan);
    assert_eq!(message(&repo, "HEAD~1"), "add b\n\nadd c\n");
    assert_eq!(
        repo.git(&["log", "--format=%s", "HEAD~3..HEAD"]),
        "add d\nadd b\nadd a\n"
    );
}

#[test]
fn fixup_melds_a_later_commit_into_an_earlier_one() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.fixup_into(3, 0).unwrap();
    edit(&repo, &plan);
    let twin = rebuilt(
        "git cherry-pick $a
         git cherry-pick --no-commit $d
         git commit --amend --no-edit
         git cherry-pick $b $c",
    );
    assert_eq!(history(&repo), history(&twin));
    assert_eq!(message(&repo, "HEAD~2"), "add a\n");
}

#[test]
fn reword_sets_the_message_byte_for_byte() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    let reworded = "Add the b file\n\nIt holds one letter; \"quoted\" and $(not run).\n\n\
                    Co-authored-by: Someone <someone@example.com>\n\
                    Signed-off-by: Lycoris Test <test@lycoris.invalid>\n";
    plan.reword(1, reworded.to_owned()).unwrap();
    edit(&repo, &plan);
    assert_eq!(message(&repo, "HEAD~2"), reworded);
    let twin = TestRepo::script(LINEAR);
    let trees = |repo: &TestRepo| repo.git(&["log", "--format=%T", "HEAD"]);
    assert_eq!(trees(&repo), trees(&twin), "only the message changed");
    assert_eq!(
        repo.git(&["log", "--format=%s", "HEAD~4..HEAD"]),
        "add d\nadd c\nAdd the b file\nadd a\n"
    );
}

#[test]
fn drop_leaves_the_commit_out() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.drop_item(2).unwrap();
    edit(&repo, &plan);
    let twin = rebuilt("git cherry-pick $a $b $d");
    assert_eq!(history(&repo), history(&twin));
    assert!(!repo.path().join("c.txt").exists());
}

#[test]
fn edit_stops_at_the_commit_and_continues() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.items[1].verb = Verb::Edit;
    let scratch = Scratch::new(&repo);
    let outcome = open(&repo).edit_history(&plan, scratch.path()).unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, Vec::<bstr::BString>::new());
    assert!(
        matches!(
            operation,
            Operation::Rebase {
                step: 2,
                total: 4,
                // An `edit` stop is on the commit itself: amending it is the point.
                awaits_commit: false,
                ..
            }
        ),
        "{operation:?}"
    );
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "add b\n");
    scratch.assert_empty();

    repo.write("b.txt", "b, amended\n");
    repo.git(&["commit", "--all", "--amend", "--no-edit"]);
    let done = open(&repo).continue_operation().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(repo.git(&["show", "HEAD~2:b.txt"]), "b, amended\n");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "add d\n");
}

#[test]
fn a_plan_that_changes_nothing_is_up_to_date() {
    let repo = fixture(LINEAR);
    let head = repo.rev_parse("HEAD");
    let plan = plan(&repo);
    let scratch = Scratch::new(&repo);
    let outcome = open(&repo).edit_history(&plan, scratch.path()).unwrap();
    assert_eq!(outcome, IntegrationOutcome::UpToDate);
    assert_eq!(repo.rev_parse("HEAD"), head);
}

#[test]
fn the_root_commit_can_be_edited() {
    let repo = fixture(LINEAR);
    let mut plan = open(&repo).history_plan(None).unwrap();
    assert_eq!(plan.base, None);
    assert_eq!(plan.items.len(), 5);
    plan.reword(0, "Start\n".to_owned()).unwrap();
    edit(&repo, &plan);
    assert_eq!(message(&repo, "HEAD~4"), "Start\n");
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "5\n");
}

/// A clone of `LINEAR` (five commits) that fetched only the newest `depth`.
fn shallow(depth: usize) -> TestRepo {
    shallow_of(&fixture(LINEAR), depth)
}

/// A clone of `origin`'s `main` that fetched only the newest `depth` commits.
pub(crate) fn shallow_of(origin: &TestRepo, depth: usize) -> TestRepo {
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["fetch", "-q", &format!("--depth={depth}"), &url, "main"]);
    clone.git(&["reset", "-q", "--hard", "FETCH_HEAD"]);
    clone
}

/// Expects the refusal of a range that holds the commit a shallow clone is cut at.
#[track_caller]
fn assert_cut_off<T: std::fmt::Debug>(refused: &Result<T, PlanError>) {
    let Err(PlanError::Git(error)) = refused else {
        panic!("{refused:?}");
    };
    assert_refused_at_cut(error);
}

/// Expects `error` to be the refusal to write the commit a shallow clone is cut at anew.
#[track_caller]
pub(crate) fn assert_refused_at_cut(error: &GitError) {
    let GitError::Refused { reason } = error else {
        panic!("{error:?}");
    };
    assert!(
        reason.ends_with("Fetch the rest of the history first."),
        "{reason}"
    );
}

#[test]
fn a_shallow_clones_whole_history_is_not_planned() {
    let clone = shallow(3);
    assert_cut_off(&open(&clone).history_plan(None));
    // A quick action on the oldest commit plans what is above the parent it names.
    let repo = open(&clone);
    let named = repo.commit(oid(&clone, "HEAD~2")).unwrap().parents;
    assert_eq!(named.len(), 1);
    assert_cut_off(&repo.history_plan(named.first().copied()));
}

#[test]
fn a_history_edit_never_drops_the_parent_a_shallow_clone_lacks() {
    let clone = shallow(3);
    let before = clone.rev_parse("HEAD");
    let mut plan = TodoList {
        base: None,
        head: oid(&clone, "HEAD"),
        items: ["HEAD~2", "HEAD~1", "HEAD"]
            .map(|rev| TodoItem {
                verb: Verb::Pick,
                commit: oid(&clone, rev),
                summary: "a commit".into(),
            })
            .into(),
    };
    plan.reword(0, "Add b, reworded\n".to_owned()).unwrap();
    let scratch = Scratch::new(&clone);
    let refused = open(&clone).edit_history(&plan, scratch.path());
    // The commit object itself: `git log` shows no parent at the cut in either case.
    let oldest = clone.git(&["cat-file", "commit", "HEAD~2"]);
    assert!(
        oldest.lines().any(|line| line.starts_with("parent ")),
        "the branch lost its older history:\n{oldest}"
    );
    assert_cut_off(&refused);
    assert_eq!(clone.rev_parse("HEAD"), before);
    assert_eq!(open(&clone).operation().unwrap(), Operation::None);
    scratch.assert_empty();
}

#[test]
fn a_shallow_clones_history_above_the_cut_can_be_edited() {
    let clone = shallow(3);
    let cut = oid(&clone, "HEAD~2");
    let mut plan = open(&clone).history_plan(Some(cut)).unwrap();
    plan.reword(0, "Add c, reworded\n".to_owned()).unwrap();
    edit(&clone, &plan);
    assert_eq!(message(&clone, "HEAD~1"), "Add c, reworded\n");
    assert_eq!(oid(&clone, "HEAD~2"), cut);
}

#[test]
fn a_root_at_the_depth_of_a_shallow_clone_can_be_edited() {
    // git lists the root as cut off here, though it has no parent to lose.
    let clone = shallow(5);
    let root = clone.rev_parse("HEAD~4");
    let listed = std::fs::read_to_string(clone.path().join(".git/shallow")).unwrap();
    assert_eq!(listed.trim(), root.trim());
    let mut plan = open(&clone).history_plan(None).unwrap();
    plan.reword(0, "Start\n".to_owned()).unwrap();
    edit(&clone, &plan);
    assert_eq!(message(&clone, "HEAD~4"), "Start\n");
}

#[test]
fn autosquash_arranges_fixup_squash_and_amend_commits_like_git() {
    let script = "
        git config rebase.autoSquash true
        write base.txt base
        commit base
        write a.txt a
        commit add a
        write b.txt b
        commit add b
        write a.txt a fixed
        commit fixup! add a
        write b.txt b more
        commit squash! add b\\n\\nMore b.
        write a.txt a amended
        commit amend! add a\\n\\nAdd a, properly\\n\\nWith a reason.
    ";
    let repo = fixture(script);
    let plan = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~5")))
        .unwrap();
    let verbs: Vec<(String, Verb)> = plan
        .items
        .iter()
        .map(|item| (item.summary.to_string(), item.verb.clone()))
        .collect();
    assert_eq!(
        verbs,
        [
            (
                "add a".to_owned(),
                Verb::Reword("Add a, properly\n\nWith a reason.\n".to_owned())
            ),
            ("fixup! add a".to_owned(), Verb::Fixup),
            ("amend! add a".to_owned(), Verb::Fixup),
            ("add b".to_owned(), Verb::Pick),
            ("squash! add b".to_owned(), Verb::Squash),
        ]
    );
    edit(&repo, &plan);

    // git's own autosquash, accepting the todo list it generates.
    let twin = TestRepo::script(script);
    twin.run("git rebase --interactive --autosquash HEAD~5");
    assert_eq!(history(&repo), history(&twin));
    for rev in ["HEAD", "HEAD~1"] {
        assert_eq!(message(&repo, rev), message(&twin, rev), "{rev}");
    }
}

#[test]
fn without_autosquash_configured_every_commit_is_a_pick() {
    let repo = fixture(&format!("{LINEAR}\nwrite a.txt fixed\ncommit fixup! add a"));
    let plan = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~5")))
        .unwrap();
    assert!(plan.items.iter().all(|item| item.verb == Verb::Pick));
    assert_eq!(plan.items[4].summary, "fixup! add a");
}

#[test]
fn invalid_plans_are_refused_before_anything_changes() {
    let repo = fixture(LINEAR);
    let head = repo.rev_parse("HEAD");
    let scratch = Scratch::new(&repo);

    let mut leading = plan(&repo);
    leading.items[0].verb = Verb::Fixup;
    let error = open(&repo)
        .edit_history(&leading, scratch.path())
        .unwrap_err();
    assert!(
        matches!(
            error,
            PlanError::Invalid(TodoError::LeadingSquash { index: 0 })
        ),
        "{error:?}"
    );

    let mut dropped = plan(&repo);
    for index in 0..4 {
        dropped.drop_item(index).unwrap();
    }
    let error = open(&repo)
        .edit_history(&dropped, scratch.path())
        .unwrap_err();
    assert!(
        matches!(error, PlanError::Invalid(TodoError::AllDropped)),
        "{error:?}"
    );

    assert_eq!(repo.rev_parse("HEAD"), head);
    scratch.assert_empty();
}

#[test]
fn a_range_with_merges_is_refused() {
    let repo = fixture(&format!(
        "{LINEAR}
        switch -c side HEAD~2
        write s.txt s
        commit side
        switch main
        merge side
        write e.txt e
        commit add e"
    ));
    let error = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~5")))
        .unwrap_err();
    let PlanError::ContainsMerges { merges } = error else {
        panic!("{error:?}");
    };
    assert_eq!(merges, [oid(&repo, "HEAD~1")]);
    // Above the merge the range is linear again.
    let plan = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~1")))
        .unwrap();
    assert_eq!(plan.items.len(), 1);
}

#[test]
fn a_base_off_the_branch_is_refused() {
    let repo = fixture(&format!(
        "{LINEAR}\nswitch -c other HEAD~2\nwrite o.txt o\ncommit other\nswitch main"
    ));
    let error = open(&repo)
        .history_plan(Some(oid(&repo, "other")))
        .unwrap_err();
    assert!(
        matches!(error, PlanError::NotAnAncestor { .. }),
        "{error:?}"
    );
}

#[test]
fn a_plan_made_before_head_moved_is_stale() {
    let repo = fixture(LINEAR);
    let mut plan = plan(&repo);
    plan.drop_item(0).unwrap();
    repo.run("write e.txt e\ncommit add e");
    let head = repo.rev_parse("HEAD");
    let error = open(&repo)
        .edit_history(&plan, Scratch::new(&repo).path())
        .unwrap_err();
    assert!(matches!(error, PlanError::Stale), "{error:?}");

    // A plan whose commits are not the range is stale too.
    let mut tampered = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~5")))
        .unwrap();
    tampered.items.pop();
    let error = open(&repo)
        .edit_history(&tampered, Scratch::new(&repo).path())
        .unwrap_err();
    assert!(matches!(error, PlanError::Stale), "{error:?}");
    assert_eq!(repo.rev_parse("HEAD"), head);
}

#[test]
fn a_scratch_path_with_a_quote_is_refused() {
    let repo = fixture(LINEAR);
    let scratch = Scratch::new(&repo);
    let quoted = scratch.path().join("it's");
    std::fs::create_dir(&quoted).unwrap();
    let error = open(&repo).edit_history(&plan(&repo), &quoted).unwrap_err();
    assert!(
        matches!(error, PlanError::UnsafeScratch { .. }),
        "{error:?}"
    );
}

#[test]
fn the_todo_file_is_written_in_the_scratch_directory() {
    let repo = fixture(LINEAR);
    let head = repo.rev_parse("HEAD");
    let missing = Scratch::new(&repo).path().join("missing");
    let mut plan = plan(&repo);
    plan.drop_item(0).unwrap();
    let error = open(&repo).edit_history(&plan, &missing).unwrap_err();
    let PlanError::Scratch { path, .. } = error else {
        panic!("{error:?}");
    };
    assert!(path.starts_with(&missing), "{}", path.display());
    assert_eq!(repo.rev_parse("HEAD"), head, "nothing ran");
}

#[test]
fn a_rejected_reword_is_retried_when_continued() {
    let repo = fixture(LINEAR);
    repo.run(
        "printf .git/hooks/commit-msg #!/bin/sh\\necho 'commit-msg says no' >&2\\nexit 1\\n
         chmod +x .git/hooks/commit-msg",
    );
    let mut plan = plan(&repo);
    plan.reword(2, "Add c, reworded\n".to_owned()).unwrap();
    let scratch = Scratch::new(&repo);
    let outcome = open(&repo).edit_history(&plan, scratch.path()).unwrap();
    let IntegrationOutcome::CommitFailed { operation, output } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(matches!(operation, Operation::Rebase { .. }));
    assert!(output.contains("commit-msg says no"), "{output}");
    scratch.assert_empty();

    repo.run("rm .git/hooks/commit-msg");
    let done = open(&repo).continue_operation().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(message(&repo, "HEAD~1"), "Add c, reworded\n");
}

#[test]
fn a_conflicting_reorder_stops_and_the_reword_survives_the_stop() {
    // Both later commits change `a.txt`; putting the last first conflicts.
    let repo = fixture(
        "write base.txt base
         commit base
         write a.txt one
         commit first
         write a.txt two
         commit second",
    );
    let mut plan = open(&repo)
        .history_plan(Some(oid(&repo, "HEAD~2")))
        .unwrap();
    plan.move_item(1, 0).unwrap();
    plan.reword(0, "Second, first\n".to_owned()).unwrap();
    let outcome = open(&repo)
        .edit_history(&plan, Scratch::new(&repo).path())
        .unwrap();
    let IntegrationOutcome::Stopped { conflicts, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, ["a.txt"]);

    repo.write("a.txt", "two\n");
    open(&repo)
        .resolve("a.txt".into(), lycoris_git::Resolution::MarkResolved)
        .unwrap();
    let outcome = open(&repo).continue_operation().unwrap();
    // `first` now conflicts with the reordered `second`.
    let IntegrationOutcome::Stopped { conflicts, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(conflicts, ["a.txt"]);
    repo.write("a.txt", "one\n");
    open(&repo)
        .resolve("a.txt".into(), lycoris_git::Resolution::MarkResolved)
        .unwrap();
    let done = open(&repo).continue_operation().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "HEAD~2..HEAD"]),
        "first\nSecond, first\n"
    );
}
