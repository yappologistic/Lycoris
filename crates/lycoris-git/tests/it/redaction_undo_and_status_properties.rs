//! Properties and counterexamples for redaction, undo, patches and status:
//! - Redaction of a split-argument `http.extraheader` and of a quote in a URL password.
//! - A stash-apply conflict resolved under `Operation::None` should not stay undoable once
//!   the conflict ends (ignored counterexample: it records
//!   `made_in = Some(OperationId::None)`).
//! - `undo ∘ redo` is the identity across random local operations.
//! - `lycoris_diff::parse` and `selection_patch` agree with `git apply`.
//! - `CommitQuery::decide` is sound against `search_commits_with`.
//! - Random valid and unreadable loose refs in `list_branches` and `list_tags`.
//! - The `porcelain=v2` status fallback on an unreadable `HEAD`.
//! - `marker_blocks` with per-block marker widths and stray banners.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use bstr::ByteSlice as _;
use lycoris_diff::{
    LineId, LineKind, LineSelection, PatchMode, parse as parse_diff, selection_patch,
};
use lycoris_git::Unmerged;
use lycoris_git::{
    CaptureScope, CommitQuery, CommitRequest, Discard, GitCommand, Interrupt, LogQuery, LogScope,
    NewTag, Oid, OpKind, OperationId, PathScope, ResetMode, Resolution, SearchDates, Verdict,
    marker_blocks,
};
use lycoris_testkit::{TestRepo, porcelain_status};
use proptest::prelude::*;

use crate::oplog::round_trip;
use crate::support::{env, open};

// ---------------------------------------------------------------------------------------
// Counterexamples
// ---------------------------------------------------------------------------------------

/// Counterexample: `redact::command_line` redacts each argv element
/// independently, so `git config --get http.extraheader "AUTHORIZATION: bearer ghp_..."`
/// leaves the credential value completely unredacted in `GitError`.
#[test]
fn separate_arg_extraheader_is_redacted() {
    let repo = TestRepo::new();
    let secret = "ghp_TEST7SPLITARGSECRET";
    let err = GitCommand::new(repo.path())
        .args([
            "config",
            "--get",
            "http.extraheader",
            &format!("AUTHORIZATION: bearer {secret}"),
        ])
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap()
        .ensure_success()
        .unwrap_err();
    let rendered = format!("{err} | {err:?}");
    assert!(
        !rendered.contains(secret),
        "split-arg http.extraheader secret leaked in error: {rendered}"
    );
}

/// Counterexample: `redact_urls` terminates its authority scan at `'`
/// and `"`, so a URL password containing a quote stops before `@` and leaks verbatim.
#[test]
fn url_password_with_quote_is_redacted() {
    let repo = TestRepo::new();
    let secret = "sec'TEST7QUOTEPASS";
    let err = GitCommand::new(repo.path())
        .args([
            "config",
            "--get",
            &format!("https://user:{secret}@github.com/octocat/Hello-World.git"),
        ])
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap()
        .ensure_success()
        .unwrap_err();
    let rendered = format!("{err} | {err:?}");
    assert!(
        !rendered.contains("TEST7QUOTEPASS"),
        "URL password containing quote leaked in error: {rendered}"
    );
}

/// Counterexample: a `git stash apply` conflict creates unmerged stages
/// with `Operation::None`. `capture(OpKind::Resolve, ...)` records `made_in = Some(OperationId::None)`,
/// which matches `Operation::None` forever — even after all conflicts are resolved and a new
/// commit is created.
#[test]
#[ignore = "counterexample: a resolve after a stash-apply conflict records OperationId::None"]
fn stash_conflict_resolve_is_not_undoable_after_conflict_ends() {
    let repo = TestRepo::script(
        "write f.txt base\n\
         commit first\n\
         write f.txt stashed\n\
         git stash push -q -m saved\n\
         write f.txt main-change\n\
         commit second\n\
         git! stash apply",
    );
    let engine = open(&repo);
    let scope = CaptureScope::new().with_paths(PathScope::Paths(vec!["f.txt".into()]));
    let mut record = engine.capture(OpKind::Resolve, &scope).unwrap();
    engine.resolve("f.txt".into(), Resolution::Ours).unwrap();
    engine.finish_capture(&mut record).unwrap();

    // Conflict is over (no unmerged paths left). A Resolve record must never bind to
    // OperationId::None and remain undoable once no operation is in progress.
    assert_ne!(
        record.made_in,
        Some(OperationId::None),
        "Resolve outside a tracked operation must not record Some(OperationId::None)"
    );
    assert!(
        engine.plan_undo(&record).is_err(),
        "Resolve from a finished stash-apply conflict must not remain undoable forever"
    );
}

// ---------------------------------------------------------------------------------------
// Properties that hold
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum LocalOp {
    Commit(u8),
    BranchCreate(u8),
    BranchDelete,
    TagCreate(u8),
    Reset(ResetMode),
    Discard,
}

fn local_op_strategy() -> impl Strategy<Value = LocalOp> {
    prop_oneof![
        any::<u8>().prop_map(LocalOp::Commit),
        (1u8..=8).prop_map(LocalOp::BranchCreate),
        Just(LocalOp::BranchDelete),
        (1u8..=8).prop_map(LocalOp::TagCreate),
        prop_oneof![
            Just(ResetMode::Soft),
            Just(ResetMode::Mixed),
            Just(ResetMode::Hard),
        ]
        .prop_map(LocalOp::Reset),
        Just(LocalOp::Discard),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// For random local operations, capture → execute → finish → undo → redo
    /// restores the exact `HEAD`, refs, index, worktree, stashes, and branch config.
    #[test]
    fn undo_redo_identity_over_random_local_ops(ops in prop::collection::vec(local_op_strategy(), 1..=4)) {
        let repo = TestRepo::script(
            "write a.txt base\n\
             commit c0\n\
             write a.txt v1\n\
             commit c1\n\
             branch removable",
        );
        let mut step = 0usize;
        for op in ops {
            step += 1;
            match op {
                LocalOp::Commit(n) => {
                    repo.write("a.txt", format!("commit-{step}-{n}\n"));
                    repo.git(&["add", "a.txt"]);
                    round_trip(&repo, OpKind::Commit, &CaptureScope::new(), |engine| {
                        engine
                            .create_commit(&CommitRequest {
                                message: format!("commit {step} {n}"),
                                no_verify: true,
                                ..CommitRequest::default()
                            })
                            .unwrap();
                    });
                }
                LocalOp::BranchCreate(n) => {
                    let name = format!("b-{step}-{n}");
                    let scope = CaptureScope::new().with_branch(name.as_str());
                    round_trip(&repo, OpKind::BranchCreate, &scope, |engine| {
                        engine.create_branch(&name, None).unwrap();
                    });
                }
                LocalOp::BranchDelete => {
                    let exists = repo
                        .git_output(&["show-ref", "--verify", "--quiet", "refs/heads/removable"])
                        .status
                        .success();
                    if exists {
                        let scope = CaptureScope::new().with_branch("removable");
                        round_trip(&repo, OpKind::BranchDelete, &scope, |engine| {
                            engine.delete_branch("removable", Unmerged::Delete).unwrap();
                        });
                    }
                }
                LocalOp::TagCreate(n) => {
                    let name = format!("t-{step}-{n}");
                    let head: Oid = repo.rev_parse("HEAD").trim().parse().unwrap();
                    let scope = CaptureScope::new().with_tag(&name);
                    round_trip(&repo, OpKind::TagCreate, &scope, |engine| {
                        engine
                            .create_tag(&NewTag {
                                name: name.clone(),
                                target: head,
                                message: None,
                            })
                            .unwrap();
                    });
                }
                LocalOp::Reset(mode) => {
                    let parent = repo.git_output(&["rev-parse", "--verify", "--quiet", "HEAD~1"]);
                    if parent.status.success() {
                        let target: Oid = String::from_utf8(parent.stdout)
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        let scope = CaptureScope::reset(target, mode);
                        round_trip(&repo, OpKind::Reset, &scope, |engine| {
                            engine.reset(target, mode).unwrap();
                        });
                    }
                }
                LocalOp::Discard => {
                    repo.write("a.txt", format!("dirty-{step}\n"));
                    let scope = CaptureScope::discard(&Discard::Paths(vec!["a.txt".into()]));
                    round_trip(&repo, OpKind::Discard, &scope, |engine| {
                        engine
                            .discard(&Discard::Paths(vec!["a.txt".into()]))
                            .unwrap();
                    });
                }
            }
        }
    }
}

fn text_file_strategy() -> impl Strategy<Value = Vec<u8>> {
    (
        prop::collection::vec(
            prop_oneof![
                Just("alpha"),
                Just("beta"),
                Just("gamma"),
                Just("delta"),
                Just("epsilon"),
                Just("same line"),
                Just(""),
            ],
            0..=14,
        ),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(lines, crlf, trailing_nl)| {
            if lines.is_empty() {
                return Vec::new();
            }
            let sep = if crlf { "\r\n" } else { "\n" };
            let mut out = lines.join(sep);
            if trailing_nl {
                out.push_str(sep);
            }
            out.into_bytes()
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// For random `(old, new)` text files and random non-empty subsets of changed
    /// lines, `lycoris_diff::parse` + `selection_patch` produces patches that apply cleanly
    /// via real `git apply` (Stage forward from `old`, Discard reverse from `new`), and
    /// selecting all changed lines reconstructs `new` / `old` byte-for-byte.
    #[test]
    fn diff_selection_patch_applies_via_git_apply(
        old in text_file_strategy(),
        new in text_file_strategy(),
        mask in any::<u64>(),
    ) {
        prop_assume!(old != new);
        // Skip empty-file edge cases where git diff uses /dev/null (pure add/delete is not
        // partial-line modified).
        prop_assume!(!old.is_empty() && !new.is_empty());

        let repo = TestRepo::new();
        repo.write("file.txt", &old);
        repo.git(&["add", "file.txt"]);
        repo.git(&["commit", "-q", "-m", "base"]);
        repo.write("file.txt", &new);

        let raw = repo.git_output(&["diff", "--no-color", "--no-ext-diff", "--", "file.txt"]);
        let parsed = parse_diff(&raw.stdout);
        prop_assert_eq!(parsed.files.len(), 1);
        let file = &parsed.files[0];

        // Collect all changed LineIds.
        let mut changed = Vec::new();
        for (hi, hunk) in file.hunks().iter().enumerate() {
            for (li, line) in hunk.lines.iter().enumerate() {
                if matches!(line.kind, LineKind::Added | LineKind::Removed) {
                    changed.push(LineId { hunk: hi, line: li });
                }
            }
        }
        prop_assume!(!changed.is_empty());

        // 1. Selecting ALL changed lines with Stage applied to `old` yields `new` byte-for-byte.
        let all = LineSelection::all(file);
        let stage_all = selection_patch(file, &all, PatchMode::Stage).expect("non-empty stage patch");
        let check_stage_all = GitCommand::new(repo.path())
            .args(["apply", "--cached", "--check"])
            .stdin(stage_all.clone())
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap();
        prop_assert!(check_stage_all.success(), "stage all check failed: {:?}", check_stage_all.stderr.as_bstr());

        // 2. Random non-empty subset with Stage applies cleanly to the index (`old`).
        let mut subset = LineSelection::new();
        for (i, id) in changed.iter().enumerate() {
            if (mask >> (i % 64)) & 1 == 1 {
                subset.insert(*id);
            }
        }
        if subset.is_empty() {
            subset.insert(changed[0]);
        }
        let stage_sub = selection_patch(file, &subset, PatchMode::Stage).expect("non-empty subset stage patch");
        let check_stage_sub = GitCommand::new(repo.path())
            .args(["apply", "--cached", "--check"])
            .stdin(stage_sub)
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap();
        prop_assert!(check_stage_sub.success(), "stage subset check failed: {:?}", check_stage_sub.stderr.as_bstr());

        // 3. Random non-empty subset with Discard applies cleanly in reverse to the worktree (`new`).
        let discard_sub = selection_patch(file, &subset, PatchMode::Discard).expect("non-empty subset discard patch");
        let check_discard_sub = GitCommand::new(repo.path())
            .args(["apply", "-R", "--check"])
            .stdin(discard_sub)
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap();
        prop_assert!(check_discard_sub.success(), "discard subset check failed: {:?}", check_discard_sub.stderr.as_bstr());

        // 4. Applying all-lines Stage to the index makes staged blob == `new` byte-for-byte.
        let apply_all = GitCommand::new(repo.path())
            .args(["apply", "--cached"])
            .stdin(stage_all)
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap();
        prop_assert!(apply_all.success());
        let staged_bytes = repo.git_output(&["show", ":file.txt"]).stdout;
        prop_assert_eq!(staged_bytes, new);

        // 5. Applying all-lines Discard in reverse to the worktree makes worktree == `old`.
        let discard_all = selection_patch(file, &all, PatchMode::Discard).expect("non-empty discard all");
        let apply_discard_all = GitCommand::new(repo.path())
            .args(["apply", "-R"])
            .stdin(discard_all)
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap();
        prop_assert!(apply_discard_all.success());
        prop_assert_eq!(repo.read("file.txt"), old);
    }
}

fn search_fixture() -> &'static TestRepo {
    static REPO: OnceLock<TestRepo> = OnceLock::new();
    REPO.get_or_init(|| {
        let repo = TestRepo::new();
        let commits = [
            (
                "Ann Lee",
                "ann@example.com",
                "Fix parser crash\n\nBody mentions zebra.",
            ),
            (
                "Bob Stone",
                "bob@example.org",
                "Add cache layer\n\nDetails about parser.",
            ),
            (
                "Cy Young",
                "cy@example.net",
                "Refactor network\n\nNo extra keywords.",
            ),
            (
                "Ann Lee",
                "ann@example.com",
                "Document render pipeline\n\nMulti word phrase here.",
            ),
            (
                "Bob Stone",
                "bob@example.org",
                "Test lexer edge\n\nFixes fix and cache.",
            ),
            (
                "Cy Young",
                "cy@example.net",
                "Fix render flicker\n\nTouches alpha beta.",
            ),
        ];
        for (i, (name, email, msg)) in commits.iter().enumerate() {
            repo.write("f.txt", format!("v{i}\n"));
            repo.git(&["add", "f.txt"]);
            let output = GitCommand::new(repo.path())
                .args([
                    "-c",
                    &format!("user.name={name}"),
                    "-c",
                    &format!("user.email={email}"),
                    "commit",
                    "-q",
                    "-m",
                    msg,
                ])
                .env(&env(&repo))
                .run(&Interrupt::new())
                .unwrap();
            assert!(output.success(), "{:?}", output.stderr.as_bstr());
        }
        repo
    })
}

fn query_atom_strategy() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("fix"),
        Just("parser"),
        Just("zebra"),
        Just("cache"),
        Just("missingword"),
        Just("-fix"),
        Just("-zebra"),
        Just("author:ann"),
        Just("author:bob"),
        Just("-author:cy"),
        Just("author:nobody"),
        Just("committer:ann"),
        Just("before:2030-01-01"),
        Just("after:2020-01-01"),
        Just("\"multi word\""),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// `CommitQuery::decide` is sound with respect to full `search_commits_with`:
    /// `Verdict::Yes` implies the commit is returned; `Verdict::No` implies it is excluded.
    #[test]
    fn commit_query_decide_is_sound(
        g1 in prop::collection::vec(query_atom_strategy(), 1..=3),
        g2 in prop::collection::vec(query_atom_strategy(), 0..=2),
    ) {
        let mut raw = g1.join(" ");
        if !g2.is_empty() {
            raw.push_str(" or ");
            raw.push_str(&g2.join(" "));
        }
        let query = CommitQuery::parse(&raw).unwrap();
        let repo = search_fixture();
        let engine = open(repo);
        let refs = engine.log_refs().unwrap();
        let summaries = engine
            .log(
                &LogQuery {
                    scope: LogScope::Head,
                    offset: 0,
                    limit: 64,
                },
                &Interrupt::new(),
            )
            .unwrap()
            .commits;

        let mut matched = BTreeSet::new();
        engine
            .search_commits_with(
                &query,
                &LogScope::Head,
                refs,
                SearchDates {
                    now: 1_800_000_000,
                    utc_offset_seconds: 0,
                },
                |batch| {
                    for commit in batch.matches {
                        matched.insert(commit.oid);
                    }
                    ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();

        for summary in &summaries {
            match query.decide(summary) {
                Verdict::Yes => {
                    prop_assert!(
                        matched.contains(&summary.oid),
                        "query `{}` decided Yes for {} ({}) but search did not match it",
                        raw,
                        summary.oid,
                        summary.summary
                    );
                }
                Verdict::No => {
                    prop_assert!(
                        !matched.contains(&summary.oid),
                        "query `{}` decided No for {} ({}) but search matched it",
                        raw,
                        summary.oid,
                        summary.summary
                    );
                }
                Verdict::Unknown => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Fixed bugs, as property tests
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum RefCorruption {
    Valid,
    Empty,
    Garbage,
    Dangling,
}

fn ref_corruption_strategy() -> impl Strategy<Value = RefCorruption> {
    prop_oneof![
        Just(RefCorruption::Valid),
        Just(RefCorruption::Empty),
        Just(RefCorruption::Garbage),
        Just(RefCorruption::Dangling),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Arbitrary mixes of valid, empty, garbage, and dangling loose refs
    /// under `refs/heads/` and `refs/tags/` never fail `list_branches` or `list_tags`, always
    /// return every valid ref, and report every broken ref in `.unreadable`.
    #[test]
    fn unreadable_refs_never_fail_branch_or_tag_listing(
        branches in prop::collection::vec(ref_corruption_strategy(), 1..=6),
        tags in prop::collection::vec(ref_corruption_strategy(), 1..=6),
    ) {
        const MISSING: &str = "1111111111111111111111111111111111111111\n";
        let repo = TestRepo::script("write a.txt one\ncommit first");
        let head = format!("{}\n", repo.rev_parse("HEAD").trim());

        let mut valid_branches = BTreeSet::from(["refs/heads/main".to_owned()]);
        let mut bad_branches = BTreeSet::new();
        for (i, kind) in branches.iter().enumerate() {
            let full = format!("refs/heads/br-{i}");
            let rel = format!(".git/{full}");
            match kind {
                RefCorruption::Valid => {
                    repo.write(&rel, &head);
                    valid_branches.insert(full);
                }
                RefCorruption::Empty => {
                    repo.write(&rel, "");
                    bad_branches.insert(full);
                }
                RefCorruption::Garbage => {
                    repo.write(&rel, "not-a-sha\n");
                    bad_branches.insert(full);
                }
                RefCorruption::Dangling => {
                    repo.write(&rel, MISSING);
                    bad_branches.insert(full);
                }
            }
        }

        let mut valid_tags = BTreeSet::new();
        let mut bad_tags = BTreeSet::new();
        for (i, kind) in tags.iter().enumerate() {
            let full = format!("refs/tags/tg-{i}");
            let rel = format!(".git/{full}");
            match kind {
                RefCorruption::Valid => {
                    repo.write(&rel, &head);
                    valid_tags.insert(full);
                }
                RefCorruption::Empty => {
                    repo.write(&rel, "");
                    bad_tags.insert(full);
                }
                RefCorruption::Garbage => {
                    repo.write(&rel, "garbage!!!\n");
                    bad_tags.insert(full);
                }
                RefCorruption::Dangling => {
                    repo.write(&rel, MISSING);
                    bad_tags.insert(full);
                }
            }
        }

        let engine = open(&repo);
        let got_branches = engine.list_branches().unwrap();
        let got_b_valid: BTreeSet<String> = got_branches
            .items
            .iter()
            .map(|b| b.full_name.to_string())
            .collect();
        let got_b_bad: BTreeSet<String> = got_branches
            .unreadable
            .iter()
            .map(|u| u.name.to_string())
            .collect();
        prop_assert_eq!(got_b_valid, valid_branches);
        prop_assert_eq!(got_b_bad, bad_branches);

        let got_tags = engine.list_tags().unwrap();
        let got_t_valid: BTreeSet<String> = got_tags
            .items
            .iter()
            .map(|t| format!("refs/tags/{}", t.name))
            .collect();
        let got_t_bad: BTreeSet<String> = got_tags
            .unreadable
            .iter()
            .map(|u| u.name.to_string())
            .collect();
        prop_assert_eq!(got_t_valid, valid_tags);
        prop_assert_eq!(got_t_bad, bad_tags);
    }
}

#[derive(Clone, Copy, Debug)]
enum FileEdit {
    Keep,
    ModifyWorktree,
    StageModify,
    StageAndModify,
    DeleteWorktree,
    AddUntracked,
}

fn file_edit_strategy() -> impl Strategy<Value = FileEdit> {
    prop_oneof![
        Just(FileEdit::Keep),
        Just(FileEdit::ModifyWorktree),
        Just(FileEdit::StageModify),
        Just(FileEdit::StageAndModify),
        Just(FileEdit::DeleteWorktree),
        Just(FileEdit::AddUntracked),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// When `HEAD` points at an unreadable loose branch,
    /// `Repository::status()` falls back to `git status --porcelain=v2 -z` and matches
    /// git's reported paths across staged, unstaged, deleted, and untracked files (including
    /// filenames with spaces).
    #[test]
    fn porcelain_v2_status_matches_git_with_unreadable_head(
        edits in prop::collection::vec(file_edit_strategy(), 1..=5),
    ) {
        let names = [
            "plain.txt",
            "with space.txt",
            "sub/nested.txt",
            "sub/a b.txt",
            "file-4.txt",
        ];
        let repo = TestRepo::script("write init.txt init\ncommit first");
        for name in &names {
            repo.write(name, "initial\n");
        }
        repo.git(&["add", "."]);
        repo.git(&["commit", "-q", "-m", "tracked"]);

        for (i, edit) in edits.iter().enumerate() {
            let name = names[i];
            match edit {
                FileEdit::Keep => {}
                FileEdit::ModifyWorktree => {
                    repo.write(name, "worktree-edit\n");
                }
                FileEdit::StageModify => {
                    repo.write(name, "staged-edit\n");
                    repo.git(&["add", name]);
                }
                FileEdit::StageAndModify => {
                    repo.write(name, "staged-edit\n");
                    repo.git(&["add", name]);
                    repo.write(name, "worktree-after-stage\n");
                }
                FileEdit::DeleteWorktree => {
                    std::fs::remove_file(repo.path().join(name)).unwrap();
                }
                FileEdit::AddUntracked => {
                    repo.write(&format!("untracked {i}.txt"), "new\n");
                }
            }
        }

        // Corrupt current branch ref so gix status fails and porcelain=v2 fallback runs.
        repo.write(".git/refs/heads/main", "");

        let expected: BTreeSet<String> = porcelain_status(repo.path())
            .into_iter()
            .map(|entry| entry.path.to_str_lossy().into_owned())
            .collect();

        let engine = open(&repo);
        let status = engine.status(&Interrupt::new()).unwrap();
        let got: BTreeSet<String> = status
            .entries
            .iter()
            .map(|entry| entry.path.to_str_lossy().into_owned())
            .collect();

        prop_assert_eq!(got, expected);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// `marker_blocks` finds every real conflict block with its own
    /// independent marker width `7..=14`, even when context lines contain stray `<<<<<<<+`
    /// banners of other lengths.
    #[test]
    fn marker_blocks_handles_per_block_widths_and_stray_banners(
        widths in prop::collection::vec(7usize..=14, 1..=5),
        banner_len in 7usize..=18,
        use_diff3 in any::<bool>(),
    ) {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = Vec::new();

        // Leading stray banner of a length distinct from the first block's width if needed.
        let safe_banner_len = if widths.contains(&banner_len) { 19 } else { banner_len };
        lines.push(format!("{} stray banner before blocks", "<".repeat(safe_banner_len)));
        lines.push("clean context".to_owned());

        for (i, &w) in widths.iter().enumerate() {
            let start = lines.len();
            lines.push(format!("{} ours-{i}", "<".repeat(w)));
            lines.push(format!("ours line {i}"));
            if use_diff3 {
                lines.push(format!("{} base-{i}", "|".repeat(w)));
                lines.push(format!("base line {i}"));
            }
            lines.push("=".repeat(w));
            lines.push(format!("theirs line {i}"));
            let end = lines.len();
            lines.push(format!("{} theirs-{i}", ">".repeat(w)));
            expected.push(start..=end);
            lines.push(format!("{} stray banner between", "<".repeat(safe_banner_len)));
            lines.push("between".to_owned());
        }

        let got = marker_blocks(lines.iter().map(String::as_bytes));
        prop_assert_eq!(got, expected);
    }
}
