//! Stash writes against git's stash list, index and files.

use bstr::BString;
use lycoris_git::{GitError, Oid, RefError, StashOutcome, StashUse};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

fn stash_list(repo: &TestRepo) -> String {
    repo.git(&["stash", "list", "--format=%gs"])
}

#[test]
fn push_stashes_tracked_and_optionally_untracked_changes() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    assert_eq!(
        engine.stash_push(None, false).unwrap(),
        None,
        "nothing to stash"
    );

    repo.write("a.txt", "changed\n");
    repo.write("new.txt", "untracked\n");
    let oid = engine
        .stash_push(Some("tracked only"), false)
        .unwrap()
        .unwrap();
    assert_eq!(repo.rev_parse("stash@{0}"), oid.to_string());
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? new.txt\n");

    let oid = engine.stash_push(None, true).unwrap().unwrap();
    assert_eq!(repo.rev_parse("stash@{0}"), oid.to_string());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(
        stash_list(&repo),
        format!(
            "WIP on main: {} first\nOn main: tracked only\n",
            &repo.rev_parse("HEAD")[..7]
        )
    );
}

#[test]
fn apply_restores_staged_changes_as_staged_and_pop_drops_the_entry() {
    let repo = TestRepo::script(
        "
        write a.txt one
        write b.txt one
        commit first
        write a.txt staged
        add a.txt
        write b.txt unstaged
        git stash push -q -m work
        ",
    );
    let engine = open(&repo);
    let stash = oid(&repo, "stash@{0}");
    assert_eq!(
        engine.stash_apply(stash, StashUse::Apply).unwrap(),
        StashOutcome::Applied
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  a.txt\n M b.txt\n");
    assert_eq!(stash_list(&repo), "On main: work\n");

    repo.git(&["reset", "-q", "--hard"]);
    assert_eq!(
        engine.stash_apply(stash, StashUse::Pop).unwrap(),
        StashOutcome::Applied
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  a.txt\n M b.txt\n");
    assert_eq!(stash_list(&repo), "");
}

#[test]
fn apply_falls_back_to_unstaged_when_the_index_part_does_not_apply() {
    let repo = TestRepo::script(
        "
        write a.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9
        commit first
        write a.txt 1\\nTWO\\n3\\n4\\n5\\n6\\n7\\n8\\n9
        add a.txt
        write a.txt 1\\nTWO\\n3\\n4\\n5\\n6\\n7\\n8\\nNINE
        git stash push -q
        write a.txt 1\\n2\\n3\\n4\\nFIVE\\n6\\n7\\n8\\n9
        commit five changed since
        ",
    );
    // The staged part's patch no longer applies to the index (its context changed), but a
    // merge of the whole change still works: git says "Try without --index".
    assert!(
        String::from_utf8_lossy(&repo.git_output(&["stash", "apply", "--index"]).stderr)
            .contains("Try without --index")
    );
    assert_eq!(
        open(&repo)
            .stash_apply(oid(&repo, "stash@{0}"), StashUse::Apply)
            .unwrap(),
        StashOutcome::Applied
    );
    assert_eq!(repo.read("a.txt"), b"1\nTWO\n3\n4\nFIVE\n6\n7\n8\nNINE\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), " M a.txt\n");
}

#[test]
fn a_conflicting_pop_reports_the_files_and_keeps_the_entry() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt stashed
        git stash push -q -m mine
        write a.txt committed since
        commit since
        ",
    );
    let outcome = open(&repo)
        .stash_apply(oid(&repo, "stash@{0}"), StashUse::Pop)
        .unwrap();
    assert_eq!(
        outcome,
        StashOutcome::Conflicts {
            paths: vec![BString::from("a.txt")]
        }
    );
    assert_eq!(stash_list(&repo), "On main: mine\n");
    assert_eq!(
        repo.git(&["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n"
    );
}

#[test]
fn an_apply_during_a_conflicted_merge_changes_nothing_and_names_the_unresolved_files() {
    let repo = TestRepo::script(
        "
        write a.txt one
        write b.txt one
        commit first
        write b.txt stashed
        git stash push -q -m mine
        branch other
        write a.txt ours
        commit ours
        switch other
        write a.txt theirs
        commit theirs
        switch main
        git! merge -q other
        ",
    );
    assert_eq!(
        repo.git(&["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n",
        "the merge left a.txt conflicted"
    );

    let outcome = open(&repo).stash_apply(oid(&repo, "stash@{0}"), StashUse::Pop);

    assert_eq!(
        outcome.unwrap(),
        StashOutcome::Unresolved {
            paths: vec![BString::from("a.txt")]
        },
        "the merge's conflict is named as in the way, not as the stash's"
    );
    assert_eq!(stash_list(&repo), "On main: mine\n", "the entry is kept");
    assert_eq!(repo.read("b.txt"), b"one\n", "nothing was applied");
    assert_eq!(
        repo.git(&["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n",
        "the merge's conflict is untouched"
    );
}

#[test]
fn local_changes_in_the_way_refuse_the_apply_and_change_nothing() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt stashed
        write new.txt stashed untracked
        git stash push -q --include-untracked
        write a.txt local
        write new.txt local untracked
        ",
    );
    let outcome = open(&repo)
        .stash_apply(oid(&repo, "stash@{0}"), StashUse::Pop)
        .unwrap();
    let StashOutcome::WouldOverwrite { paths } = outcome else {
        panic!("expected WouldOverwrite, got {outcome:?}");
    };
    assert_eq!(paths, [BString::from("a.txt"), BString::from("new.txt")]);
    assert_eq!(repo.read("a.txt"), b"local\n");
    assert_eq!(repo.read("new.txt"), b"local untracked\n");
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
}

#[test]
fn drop_removes_the_entry_with_that_commit() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt older
        git stash push -q -m older
        write a.txt newer
        git stash push -q -m newer
        ",
    );
    assert!(open(&repo).stash_drop(oid(&repo, "stash@{1}")).unwrap());
    assert_eq!(stash_list(&repo), "On main: newer\n");
}

/// Two stashes, then a third pushed after the caller read the list: every position shifted.
const MOVED: &str = "
    write a.txt one
    commit first
    write a.txt older
    git stash push -q -m older
    write a.txt newer
    git stash push -q -m newer
";

#[test]
fn writes_find_their_stash_after_a_push_moved_it() {
    let repo = TestRepo::script(MOVED);
    let engine = open(&repo);
    let newer = oid(&repo, "stash@{0}");
    let older = oid(&repo, "stash@{1}");
    repo.write("b.txt", "pushed since\n");
    repo.git(&["stash", "push", "-q", "--include-untracked", "-m", "since"]);

    assert!(engine.stash_drop(newer).unwrap());
    assert_eq!(stash_list(&repo), "On main: since\nOn main: older\n");

    assert_eq!(
        engine.stash_apply(older, StashUse::Pop).unwrap(),
        StashOutcome::Applied
    );
    assert_eq!(repo.read("a.txt"), b"older\n");
    assert_eq!(
        stash_list(&repo),
        "On main: since\n",
        "the pop dropped `older`"
    );
}

#[test]
fn writes_aimed_at_a_stash_that_is_gone_change_nothing() {
    let repo = TestRepo::script(MOVED);
    let engine = open(&repo);
    let newer = oid(&repo, "stash@{0}");
    repo.git(&["stash", "drop", "-q"]);
    let list = stash_list(&repo);

    assert_eq!(
        engine.stash_apply(newer, StashUse::Apply).unwrap(),
        StashOutcome::Missing
    );
    assert_eq!(
        engine.stash_apply(newer, StashUse::Pop).unwrap(),
        StashOutcome::Missing
    );
    assert!(!engine.stash_drop(newer).unwrap());
    assert!(matches!(
        engine.stash_branch(newer, "from-stash"),
        Err(RefError::NotFound { .. })
    ));
    assert_eq!(stash_list(&repo), list);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.git(&["branch", "--list", "from-stash"]), "");
}

#[test]
fn a_branch_from_a_stash_starts_at_its_base_with_the_changes_applied() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt stashed
        git stash push -q -m work
        write a.txt moved on
        commit second
        ",
    );
    let engine = open(&repo);
    let base = repo.rev_parse("HEAD~1");
    engine
        .stash_branch(oid(&repo, "stash@{0}"), "from-stash")
        .unwrap();
    assert_eq!(
        repo.git(&["symbolic-ref", "HEAD"]),
        "refs/heads/from-stash\n"
    );
    assert_eq!(repo.rev_parse("HEAD"), base);
    assert_eq!(repo.read("a.txt"), b"stashed\n");
    assert_eq!(stash_list(&repo), "");

    repo.git(&["stash", "push", "-q"]);
    assert!(matches!(
        engine.stash_branch(oid(&repo, "stash@{0}"), "main"),
        Err(RefError::Exists { .. })
    ));
}

/// git cannot stash while a file is only marked to be added (`git add -N`): every form of
/// `git stash push` fails with "Entry 'new.txt' not uptodate. Cannot merge.", whichever
/// paths were asked for. The engine refuses first, in a sentence that names the file.
#[test]
fn a_stash_with_an_intent_to_add_file_is_refused_in_a_sentence_that_names_it() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\nwrite new.txt new\nwrite more.txt more",
    );
    repo.git(&["add", "-N", "new.txt"]);
    let engine = open(&repo);
    let status = repo.git(&["status", "--porcelain"]);
    for refused in [
        engine.stash_push(None, true),
        engine.stash_paths(None, &[BString::from("a.txt")]),
    ] {
        match refused {
            Err(GitError::Refused { reason }) => assert_eq!(
                reason,
                "Can't stash while new.txt is only marked to be added (git add -N). Stage it \
                 or discard it, then stash."
            ),
            other => panic!("expected a refusal that names the file, got {other:?}"),
        }
    }
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert_eq!(stash_list(&repo), "");

    repo.git(&["add", "-N", "more.txt"]);
    match engine.stash_push(None, true) {
        Err(GitError::Refused { reason }) => assert_eq!(
            reason,
            "Can't stash while more.txt and 1 more file are only marked to be added (git add \
             -N). Stage or discard them, then stash."
        ),
        other => panic!("expected a refusal that counts the files, got {other:?}"),
    }

    // Staged with their content, the same files stash like any other.
    repo.git(&["add", "new.txt", "more.txt"]);
    assert!(engine.stash_push(None, true).unwrap().is_some());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}
