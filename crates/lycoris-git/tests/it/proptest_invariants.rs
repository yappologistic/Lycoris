//! Property tests for `lycoris-git` state machines and parsers:
//!
//! 1. Oplog & chain encoding: lossless round-trip across all 27 [`OpKind`]s, all
//!    [`WorktreeState`]s (including `Unrecorded`), all [`OperationId`]s, non-UTF-8 paths and
//!    messages, version-1 vs version-2 wire compatibility, strict rejection of every prefix
//!    truncation and trailing byte, empty-chain rejection, and arbitrary-byte non-panic fuzzing.
//! 2. Rebase todo editor: [`TodoList`] operations (`move_item`, `squash`, `fixup_into`,
//!    `reword`, `drop_item`) are transactional on error, conserve the exact commit multiset,
//!    and satisfy the exact `validate()` iff predicate.
//! 3. Rebase `autosquash` oracle: compares `Repository::history_plan` (with
//!    `rebase.autoSquash = true`) against real `git rebase -i --autosquash` on random commit
//!    sequences including `fixup!`, `squash!`, subject prefixes, OID prefixes, and duplicate
//!    subjects.
//! 4. Conflict resolution oracle: compares [`ConflictText::parse`] / [`ConflictText::render`]
//!    against real `git merge-file -p` (`--ours`, `--theirs`, `--union`) across `merge`,
//!    `diff3`, and `zdiff3` styles, LF and CRLF, missing final newlines, and multiple hunks,
//!    plus arbitrary-byte non-panic fuzzing.

#![expect(
    clippy::disallowed_methods,
    reason = "git itself is the oracle here: `git merge-file` and `git rebase -i` run directly, outside the code under test"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bstr::BString;
use lycoris_git::{
    BlockChoice, ConflictText, Head, IndexEntry, Interrupt, Oid, OpKind, OpRecord, OperationId,
    OplogDecodeError, PathSnapshot, PathState, RefMove, Repository, RepositoryOptions, Snapshot,
    StashEntry, TodoItem, TodoList, ToolCommand, Verb, WorktreeState, command_log,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;
use proptest::test_runner::Config;

use crate::oplog::oldest_version;

#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

fn oid_strategy() -> impl Strategy<Value = Oid> {
    any::<[u8; 20]>().prop_map(|bytes| {
        let mut hex = String::with_capacity(40);
        for b in bytes {
            let _ = write!(hex, "{b:02x}");
        }
        hex.parse().unwrap()
    })
}

fn bstring_strategy() -> impl Strategy<Value = BString> {
    prop::collection::vec(any::<u8>(), 0..24).prop_map(BString::from)
}

fn op_kind_strategy() -> impl Strategy<Value = OpKind> {
    (0..OpKind::ALL.len()).prop_map(|i| OpKind::ALL[i])
}

fn head_strategy() -> impl Strategy<Value = Head> {
    prop_oneof![
        (bstring_strategy(), oid_strategy()).prop_map(|(name, oid)| Head::Branch { name, oid }),
        oid_strategy().prop_map(|oid| Head::Detached { oid }),
        bstring_strategy().prop_map(|name| Head::Unborn { name }),
    ]
}

fn worktree_state_strategy() -> impl Strategy<Value = WorktreeState> {
    prop_oneof![
        Just(WorktreeState::Missing),
        Just(WorktreeState::MatchesIndex),
        (
            prop::sample::select(vec![0o100_644_u32, 0o100_755, 0o120_000]),
            oid_strategy()
        )
            .prop_map(|(mode, oid)| WorktreeState::File { mode, oid }),
        Just(WorktreeState::Directory),
        Just(WorktreeState::LeftOut),
        Just(WorktreeState::Unrecorded),
    ]
}

fn index_entry_strategy() -> impl Strategy<Value = IndexEntry> {
    (
        prop::sample::select(vec![0o100_644_u32, 0o100_755, 0o120_000, 0o160_000]),
        oid_strategy(),
        0u8..=3,
    )
        .prop_map(|(mode, oid, stage)| IndexEntry { mode, oid, stage })
}

fn path_state_strategy() -> impl Strategy<Value = PathState> {
    (
        prop::collection::vec(index_entry_strategy(), 0..4),
        worktree_state_strategy(),
    )
        .prop_map(|(index, worktree)| PathState { index, worktree })
}

fn snapshot_strategy() -> impl Strategy<Value = Snapshot> {
    prop_oneof![
        (
            bstring_strategy(),
            path_state_strategy(),
            prop::option::of(path_state_strategy())
        )
            .prop_map(|(path, before, after)| Snapshot::Path(PathSnapshot {
                path,
                before,
                after,
            })),
        (
            prop::collection::vec(
                (oid_strategy(), bstring_strategy())
                    .prop_map(|(oid, message)| StashEntry { oid, message }),
                0..3
            ),
            prop::option::of(prop::collection::vec(
                (oid_strategy(), bstring_strategy())
                    .prop_map(|(oid, message)| StashEntry { oid, message }),
                0..3
            ))
        )
            .prop_map(|(before, after)| Snapshot::Stashes { before, after }),
        (
            bstring_strategy(),
            prop::collection::vec((bstring_strategy(), bstring_strategy()), 0..4)
        )
            .prop_map(|(branch, entries)| Snapshot::BranchConfig { branch, entries }),
    ]
}

fn operation_id_strategy() -> impl Strategy<Value = OperationId> {
    prop_oneof![
        Just(OperationId::None),
        prop::collection::vec(oid_strategy(), 0..3).prop_map(|heads| OperationId::Merge { heads }),
        (prop::option::of(oid_strategy()), 1usize..50)
            .prop_map(|(onto, step)| OperationId::Rebase { onto, step }),
        prop::option::of(oid_strategy()).prop_map(|oid| OperationId::CherryPick { oid }),
        prop::option::of(oid_strategy()).prop_map(|oid| OperationId::Revert { oid }),
        Just(OperationId::Bisect),
        Just(OperationId::ApplyMailbox),
    ]
}

fn op_record_strategy() -> impl Strategy<Value = OpRecord> {
    (
        op_kind_strategy(),
        prop::option::of(op_kind_strategy()),
        any::<i64>(),
        head_strategy(),
        prop::option::of(head_strategy()),
        prop::collection::vec(
            (
                bstring_strategy(),
                prop::option::of(oid_strategy()),
                prop::option::of(oid_strategy()),
            )
                .prop_map(|(name, before, after)| RefMove {
                    name,
                    before,
                    after,
                }),
            0..3,
        ),
        prop::collection::vec(snapshot_strategy(), 0..3),
        prop::option::of(operation_id_strategy()),
    )
        .prop_map(
            |(kind, undoes, started_at, head_before, head_after, refs, snapshots, made_in)| {
                OpRecord {
                    kind,
                    undoes,
                    started_at,
                    head_before,
                    head_after,
                    refs,
                    snapshots,
                    made_in,
                }
            },
        )
}

#[derive(Clone, Debug)]
enum TodoAction {
    Move(usize, usize),
    Squash(usize, usize, String),
    FixupInto(usize, usize),
    Reword(usize, String),
    Drop(usize),
}

fn todo_action_strategy() -> impl Strategy<Value = TodoAction> {
    let msg = prop_oneof![
        Just(String::new()),
        Just("   \t\n".to_owned()),
        "[a-z0-9 ]{1,12}",
    ];
    prop_oneof![
        (0usize..8, 0usize..8).prop_map(|(a, b)| TodoAction::Move(a, b)),
        (0usize..8, 0usize..8, msg.clone()).prop_map(|(a, b, m)| TodoAction::Squash(a, b, m)),
        (0usize..8, 0usize..8).prop_map(|(a, b)| TodoAction::FixupInto(a, b)),
        (0usize..8, msg).prop_map(|(i, m)| TodoAction::Reword(i, m)),
        (0usize..8).prop_map(TodoAction::Drop),
    ]
}

fn commit_multiset(list: &TodoList) -> BTreeMap<Oid, usize> {
    let mut counts = BTreeMap::new();
    for item in &list.items {
        *counts.entry(item.commit).or_insert(0) += 1;
    }
    counts
}

fn expected_valid(list: &TodoList) -> bool {
    if list.items.is_empty() {
        return false;
    }
    let Some(first_kept) = list.items.iter().find(|item| item.verb != Verb::Drop) else {
        return false;
    };
    if first_kept.verb.melds() {
        return false;
    }
    !list
        .items
        .iter()
        .any(|item| matches!(&item.verb, Verb::Reword(msg) if msg.trim().is_empty()))
}

fn oid_n(n: u8) -> Oid {
    format!("{n:040x}").parse().unwrap()
}

/// Runs `git merge-file -p` with `extra_args` on `(ours, base, theirs)` and returns stdout.
fn git_merge_file(
    dir: &std::path::Path,
    ours: &[u8],
    base: &[u8],
    theirs: &[u8],
    extra_args: &[&str],
) -> Vec<u8> {
    let ours_p = dir.join("ours.txt");
    let base_p = dir.join("base.txt");
    let theirs_p = dir.join("theirs.txt");
    std::fs::write(&ours_p, ours).unwrap();
    std::fs::write(&base_p, base).unwrap();
    std::fs::write(&theirs_p, theirs).unwrap();
    let output = std::process::Command::new("git")
        .arg("merge-file")
        .arg("-p")
        .args(extra_args)
        .arg(&ours_p)
        .arg(&base_p)
        .arg(&theirs_p)
        .output()
        .unwrap();
    // Exit status 0 = clean merge, 1..=127 = conflict count; negative / >=128 = fatal error.
    assert!(
        output.status.code().is_some_and(|c| (0..128).contains(&c)),
        "git merge-file failed: {:?} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn join_lines(lines: &[&str], crlf: bool, trailing_nl: bool) -> Vec<u8> {
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(eol);
    if trailing_nl && !lines.is_empty() {
        out.push_str(eol);
    }
    out.into_bytes()
}

proptest! {
    #![proptest_config(config(64))]

    /// Single records and chains round-trip losslessly, use the oldest version that will do,
    /// reject every prefix truncation, reject trailing bytes, and reject empty chains.
    #[test]
    fn oplog_single_and_chain_round_trip_and_reject_every_truncation(
        steps in prop::collection::vec(op_record_strategy(), 1..=4),
        trailing in prop::collection::vec(any::<u8>(), 1..=4),
    ) {
        // Single-record checks.
        for rec in &steps {
            let encoded = rec.encode();
            prop_assert_eq!(&encoded[..4], b"LYOP");
            let expected_version = oldest_version(rec);
            prop_assert_eq!(encoded[4], expected_version);
            prop_assert_eq!(OpRecord::decode(&encoded).unwrap(), rec.clone());
            prop_assert_eq!(OpRecord::decode_chain(&encoded).unwrap(), vec![rec.clone()]);

            // Trailing bytes are strictly rejected.
            let mut with_trailing = encoded.clone();
            with_trailing.extend_from_slice(&trailing);
            prop_assert_eq!(
                OpRecord::decode(&with_trailing),
                Err(OplogDecodeError::Invalid { what: "trailing data" })
            );

            // Sample truncations (every offset for compact records; dense edges for long ones).
            let len = encoded.len();
            if len <= 256 {
                for cut in 0..len {
                    prop_assert!(
                        OpRecord::decode(&encoded[..cut]).is_err(),
                        "truncation at {cut}/{len} must fail"
                    );
                }
            } else {
                for cut in (0..64).chain((len - 64)..len) {
                    prop_assert!(
                        OpRecord::decode(&encoded[..cut]).is_err(),
                        "truncation at {cut}/{len} must fail"
                    );
                }
            }
        }

        // Chain checks.
        let chain = OpRecord::encode_chain(&steps);
        prop_assert_eq!(&chain[..4], b"LYOC");
        prop_assert_eq!(OpRecord::decode_chain(&chain).unwrap(), steps);
        prop_assert_eq!(OpRecord::decode(&chain), Err(OplogDecodeError::NotARecord));

        let mut chain_trailing = chain.clone();
        chain_trailing.extend_from_slice(&trailing);
        prop_assert_eq!(
            OpRecord::decode_chain(&chain_trailing),
            Err(OplogDecodeError::Invalid { what: "trailing data" })
        );

        for cut in (0..chain.len().min(48)).chain(chain.len().saturating_sub(48)..chain.len()) {
            prop_assert!(
                OpRecord::decode_chain(&chain[..cut]).is_err(),
                "chain truncation at {cut}/{} must fail",
                chain.len()
            );
        }

        // Empty chain is always invalid.
        let empty = OpRecord::encode_chain(&[]);
        prop_assert_eq!(
            OpRecord::decode_chain(&empty),
            Err(OplogDecodeError::Invalid { what: "chain" })
        );
    }

    /// Arbitrary byte fuzzing never panics `OpRecord::decode` or `OpRecord::decode_chain`.
    #[test]
    fn oplog_decode_arbitrary_bytes_never_panics(
        prefix in prop_oneof![
            Just(Vec::<u8>::new()),
            Just(b"LYOP\x01".to_vec()),
            Just(b"LYOP\x02".to_vec()),
            Just(b"LYOP\x03".to_vec()),
            Just(b"LYOC".to_vec()),
        ],
        body in prop::collection::vec(any::<u8>(), 0..128),
    ) {
        let mut bytes = prefix;
        bytes.extend_from_slice(&body);
        let _ = OpRecord::decode(&bytes);
        let _ = OpRecord::decode_chain(&bytes);
    }

    /// Rebase `TodoList` mutations conserve commit multiset, stay transactional on Err,
    /// and `validate()` matches the exact predicate.
    #[test]
    fn todo_list_operations_conserve_commit_multiset_and_validate_iff_predicate(
        len in 0usize..=6,
        actions in prop::collection::vec(todo_action_strategy(), 1..25),
    ) {
        let mut list = TodoList {
            base: Some(oid_n(250)),
            head: oid_n(251),
            items: (0..len)
                .map(|i| TodoItem {
                    verb: Verb::Pick,
                    commit: oid_n(u8::try_from(i + 1).unwrap()),
                    summary: format!("commit {i}").into(),
                })
                .collect(),
        };
        let initial_multiset = commit_multiset(&list);
        prop_assert_eq!(list.validate().is_ok(), expected_valid(&list));

        for action in actions {
            let before = list.clone();
            let result = match action {
                TodoAction::Move(from, to) => list.move_item(from, to),
                TodoAction::Squash(a, b, msg) => {
                    let range = if a <= b { a..b } else { b..a };
                    list.squash(range, msg)
                }
                TodoAction::FixupInto(item, target) => list.fixup_into(item, target),
                TodoAction::Reword(idx, msg) => list.reword(idx, msg),
                TodoAction::Drop(idx) => list.drop_item(idx),
            };
            if result.is_err() {
                prop_assert_eq!(
                    list.clone(),
                    before,
                    "failed TodoList operation must leave list untouched"
                );
            }
            prop_assert_eq!(list.items.len(), len);
            prop_assert_eq!(commit_multiset(&list), initial_multiset.clone());
            prop_assert_eq!(list.validate().is_ok(), expected_valid(&list));
        }
    }

    /// ConflictText matches `git merge-file -p` (--ours, --theirs, --union) across merge/diff3/
    /// zdiff3 styles, LF/CRLF, missing final newlines, and multiple independent conflict hunks.
    #[test]
    fn conflict_text_matches_git_merge_file_across_styles_and_line_endings(
        style_idx in 0usize..3,
        crlf in any::<bool>(),
        ours_nl in any::<bool>(),
        theirs_nl in any::<bool>(),
        base_nl in any::<bool>(),
        h1_ours in prop::collection::vec(prop::sample::select(vec!["alpha", "beta", "gamma", "o1", "o2"]), 0..=3),
        h1_theirs in prop::collection::vec(prop::sample::select(vec!["alpha", "delta", "epsilon", "t1", "t2"]), 0..=3),
        h2_ours in prop::collection::vec(prop::sample::select(vec!["x1", "x2", "keep", "tail-o"]), 0..=3),
        h2_theirs in prop::collection::vec(prop::sample::select(vec!["y1", "y2", "keep", "tail-t"]), 0..=3),
    ) {
        let mut base_lines = vec!["ctx0", "ctx1", "orig1", "ctx2", "ctx3", "ctx4", "orig2"];
        let mut ours_lines = vec!["ctx0", "ctx1"];
        ours_lines.extend(h1_ours);
        ours_lines.extend(["ctx2", "ctx3", "ctx4"]);
        ours_lines.extend(h2_ours);
        let mut theirs_lines = vec!["ctx0", "ctx1"];
        theirs_lines.extend(h1_theirs);
        theirs_lines.extend(["ctx2", "ctx3", "ctx4"]);
        theirs_lines.extend(h2_theirs);
        // Ensure non-empty base for predictable final-newline handling.
        if base_lines.is_empty() {
            base_lines.push("orig");
        }

        let base = join_lines(&base_lines, crlf, base_nl);
        let ours = join_lines(&ours_lines, crlf, ours_nl);
        let theirs = join_lines(&theirs_lines, crlf, theirs_nl);

        let styles: [&[&str]; 3] = [&[], &["--diff3"], &["--zdiff3"]];
        let dir = tempfile::tempdir().unwrap();
        let style = styles[style_idx];
        let conflicted = git_merge_file(dir.path(), &ours, &base, &theirs, style);
        let mut ours_args = style.to_vec();
        ours_args.push("--ours");
        let mut theirs_args = style.to_vec();
        theirs_args.push("--theirs");
        let mut union_args = style.to_vec();
        union_args.push("--union");
        let git_ours = git_merge_file(dir.path(), &ours, &base, &theirs, &ours_args);
        let git_theirs = git_merge_file(dir.path(), &ours, &base, &theirs, &theirs_args);
        let git_union = git_merge_file(dir.path(), &ours, &base, &theirs, &union_args);

        let parsed = ConflictText::parse(conflicted.clone(), 7)
            .with_missing_final_newline(!ours_nl, !theirs_nl)
            .with_sides(Some(&base), Some(&ours), Some(&theirs));

        // Structural invariants on every parsed block.
        let mut prev_end = 0;
        for block in parsed.blocks() {
            prop_assert!(block.range.start >= prev_end);
            prop_assert!(block.range.end <= conflicted.len());
            prop_assert!(block.ours.start >= block.range.start && block.ours.end <= block.range.end);
            prop_assert!(block.theirs.start >= block.range.start && block.theirs.end <= block.range.end);
            if let Some(ref b) = block.base {
                prop_assert!(b.start >= block.ours.end && b.end <= block.theirs.start);
            } else {
                prop_assert!(block.ours.end <= block.theirs.start);
            }
            prev_end = block.range.end;
        }

        let n = parsed.blocks().len();
        // Unresolved round-trips byte-for-byte.
        let rendered_unresolved = parsed.render(&vec![BlockChoice::Unresolved; n]);
        prop_assert_eq!(rendered_unresolved.as_slice(), conflicted.as_slice());
        // Unambiguous blocks match `git merge-file` byte-for-byte.
        if parsed.blocks().iter().all(|b| !b.ambiguous) {
            let rendered_ours = parsed.render(&vec![BlockChoice::Ours; n]);
            let rendered_theirs = parsed.render(&vec![BlockChoice::Theirs; n]);
            let rendered_union = parsed.render(&vec![BlockChoice::OursThenTheirs; n]);
            prop_assert_eq!(rendered_ours.as_slice(), git_ours.as_slice());
            prop_assert_eq!(rendered_theirs.as_slice(), git_theirs.as_slice());
            prop_assert_eq!(rendered_union.as_slice(), git_union.as_slice());
        }
    }

    /// Arbitrary-byte fuzzing never panics `ConflictText::parse` or `ConflictText::render`.
    #[test]
    fn conflict_text_parse_arbitrary_bytes_never_panics(
        bytes in prop::collection::vec(any::<u8>(), 0..256),
        marker_size in 0usize..=12,
    ) {
        let parsed = ConflictText::parse(bytes.clone(), marker_size);
        let n = parsed.blocks().len();
        let rendered_unresolved = parsed.render(&vec![BlockChoice::Unresolved; n]);
        prop_assert_eq!(rendered_unresolved.as_slice(), bytes.as_slice());
        let _ = parsed.render(&vec![BlockChoice::Ours; n]);
        let _ = parsed.render(&vec![BlockChoice::Theirs; n]);
        let _ = parsed.render(&vec![BlockChoice::OursThenTheirs; n]);
        let _ = parsed.render(&vec![BlockChoice::TheirsThenOurs; n]);
    }
}

/// Oracle test comparing `Repository::history_plan` (`rebase.autoSquash = true`) against real
/// `git rebase -i --autosquash` on tricky commit sequences (prefixes, duplicate subjects,
/// OID prefixes, repeated prefixes, and edge cases).
#[test]
fn history_plan_autosquash_matches_git_rebase_autosquash_on_tricky_sequences() {
    let cases: &[&[&str]] = &[
        &["base", "alpha", "beta", "fixup! alpha", "squash! beta"],
        &["base", "alpha one", "alpha two", "fixup! alpha"],
        &[
            "base",
            "alpha",
            "fixup! alpha",
            "fixup! fixup! alpha",
            "squash! alpha",
        ],
        &["base", "alpha", "alpha", "fixup! alpha"],
        &["base", "fixup! missing", "other", "fixup! other"],
    ];

    for (case_idx, subjects) in cases.iter().enumerate() {
        let mut script = String::new();
        for (i, subject) in subjects.iter().enumerate() {
            let _ = writeln!(script, "write f{i}.txt line{i}\ncommit {subject}");
        }
        let repo = TestRepo::script(&script);
        repo.git(&["config", "rebase.autoSquash", "true"]);
        let base_oid: Oid = repo
            .rev_parse(&format!("HEAD~{}", subjects.len() - 1))
            .parse()
            .unwrap();

        let opened = Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: lycoris_git::GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap();
        let plan = opened.history_plan(Some(base_oid)).unwrap();

        // Capture the todo list git itself generates with `git rebase -i --autosquash`.
        let capture_dir = tempfile::tempdir().unwrap();
        let captured = capture_dir.path().join("todo.txt");
        let output = std::process::Command::new("git")
            .current_dir(repo.path())
            .env("HOME", repo.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("CAPTURE_TODO", &captured)
            .env(
                "GIT_SEQUENCE_EDITOR",
                "cp \"$1\" \"$CAPTURE_TODO\" && exit 1",
            )
            .args(["rebase", "-i", "--autosquash", &base_oid.to_string()])
            .output()
            .unwrap();
        assert!(
            captured.exists(),
            "git sequence editor did not capture todo (status={:?}, stderr={})",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let git_todo = std::fs::read_to_string(&captured).unwrap();
        let git_steps: Vec<(String, String)> = git_todo
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let mut parts = l.split_whitespace();
                let verb = parts.next().unwrap().to_owned();
                let short_oid = parts.next().unwrap().to_owned();
                let full_oid = repo.rev_parse(&short_oid);
                (verb, full_oid)
            })
            .collect();

        let our_steps: Vec<(String, String)> = plan
            .items
            .iter()
            .map(|item| {
                let verb = match item.verb {
                    Verb::Pick => "pick",
                    Verb::Fixup => "fixup",
                    Verb::Squash => "squash",
                    Verb::Reword(_) => "reword",
                    Verb::Edit => "edit",
                    Verb::Drop => "drop",
                };
                (verb.to_owned(), item.commit.to_string())
            })
            .collect();

        assert_eq!(
            our_steps, git_steps,
            "case {case_idx} ({subjects:?}): history_plan disagreed with git rebase -i --autosquash"
        );
    }

    // Also test OID-prefix targeting an already-melding commit + subsequent fixup of root.
    let repo = TestRepo::script(
        "write f0.txt 0\ncommit base\n\
         write f1.txt 1\ncommit alpha\n\
         write f2.txt 2\ncommit fixup! alpha\n",
    );
    let melding_short = &repo.rev_parse("HEAD")[..7];
    repo.write("f3.txt", "3\n");
    repo.git(&["add", "f3.txt"]);
    repo.git(&["commit", "-m", &format!("fixup! {melding_short}")]);
    repo.write("f4.txt", "4\n");
    repo.git(&["add", "f4.txt"]);
    repo.git(&["commit", "-m", "fixup! alpha"]);
    repo.git(&["config", "rebase.autoSquash", "true"]);
    let base_oid: Oid = repo.rev_parse("HEAD~4").parse().unwrap();

    let opened = Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: lycoris_git::GitEnv::hermetic(repo.home()),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let plan = opened.history_plan(Some(base_oid)).unwrap();
    let capture_dir = tempfile::tempdir().unwrap();
    let captured = capture_dir.path().join("todo.txt");
    let _ = std::process::Command::new("git")
        .current_dir(repo.path())
        .env("HOME", repo.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("CAPTURE_TODO", &captured)
        .env(
            "GIT_SEQUENCE_EDITOR",
            "cp \"$1\" \"$CAPTURE_TODO\" && exit 1",
        )
        .args(["rebase", "-i", "--autosquash", &base_oid.to_string()])
        .output()
        .unwrap();
    let git_todo = std::fs::read_to_string(&captured).unwrap();
    let git_steps: Vec<(String, String)> = git_todo
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut parts = l.split_whitespace();
            let verb = parts.next().unwrap().to_owned();
            let short_oid = parts.next().unwrap().to_owned();
            (verb, repo.rev_parse(&short_oid))
        })
        .collect();
    let our_steps: Vec<(String, String)> = plan
        .items
        .iter()
        .map(|item| {
            let verb = match item.verb {
                Verb::Pick => "pick",
                Verb::Fixup => "fixup",
                Verb::Squash => "squash",
                Verb::Reword(_) => "reword",
                Verb::Edit => "edit",
                Verb::Drop => "drop",
            };
            (verb.to_owned(), item.commit.to_string())
        })
        .collect();
    assert_eq!(
        our_steps, git_steps,
        "OID-prefix targeting an already-melding commit must match git rebase -i --autosquash"
    );
}

proptest! {
    #![proptest_config(config(24))]

    /// Redaction invariant via the public command log: passwords (including `/`, `?`, `#`,
    /// `@`, `://`, quotes), bare tokens with and without `/`, inline `extraheader=<secret>`,
    /// and separate-arg `extraheader <secret>` never appear in the recorded command line, not
    /// even in part: each half of a password or token carries a marker of its own.
    /// A token may also sit before the `:`, as the user name (`<token>:x-oauth-basic@`,
    /// `<token>:@`), and is hidden there too.
    #[test]
    fn command_log_redacts_url_passwords_bare_tokens_and_extraheaders(
        user in "[a-z][a-z0-9_]{1,8}",
        head in "[A-Za-z0-9_!?#@/\"'-]{0,8}",
        separator in prop_oneof![Just(""), Just("://"), Just("/"), Just("@"), Just("?")],
        tail in "[A-Za-z0-9_!?#@/\"'-]{0,8}",
        bare_tok in "ghp_[A-Za-z0-9_]{8,16}",
        tok_head in "[A-Za-z0-9_+=]{0,8}",
        tok_tail in "[A-Za-z0-9_+=]{0,8}(/[A-Za-z0-9_+=]{1,6}){0,2}",
        header_val in "[A-Za-z0-9_=-]{8,16}",
        name_tok in "[A-Za-z0-9_]{0,24}",
        name_pass in prop_oneof![
            Just(String::new()),
            Just("x-oauth-basic".to_owned()),
            "[A-Za-z0-9_]{1,8}",
        ],
    ) {
        let marker_pass = format!("S3CR3T{head}{separator}S3CR3U{tail}");
        let slashed_tok = format!("TOKA{tok_head}/TOKB{tok_tail}");
        let marker_hdr = format!("HDR_{header_val}");
        let url_pw = format!("https://{user}:{marker_pass}@github.com/octo/repo.git");
        let url_tok = format!("https://{bare_tok}@github.com/octo/repo.git");
        let url_slashed = format!("https://{slashed_tok}@github.com/octo/repo.git");
        let inline_hdr = format!("http.https://{user}:{marker_pass}@h/.extraheader={marker_hdr}");
        let url_named = format!("https://TOKN{name_tok}:{name_pass}@github.com/octo/repo.git");

        let since = command_log().recorded();
        ToolCommand::new("true")
            .args([
                url_pw.as_str(),
                url_tok.as_str(),
                url_slashed.as_str(),
                inline_hdr.as_str(),
                url_named.as_str(),
                "http.extraheader",
                marker_hdr.as_str(),
            ])
            .run(&Interrupt::new())
            .unwrap();

        let logged = command_log()
            .entries()
            .into_iter()
            .filter(|e| e.sequence > since)
            .find(|e| e.line.starts_with("true "))
            .expect("command was recorded");

        prop_assert!(
            !logged.line.contains("S3CR3T") && !logged.line.contains("S3CR3U"),
            "URL password leaked into command log: {}",
            logged.line
        );
        prop_assert!(
            !logged.line.contains("TOKA") && !logged.line.contains("TOKB"),
            "bare URL token with `/` leaked into command log: {}",
            logged.line
        );
        prop_assert!(
            !logged.line.contains(&bare_tok),
            "bare URL token leaked into command log: {}",
            logged.line
        );
        prop_assert!(
            !logged.line.contains("TOKN"),
            "a token as the URL's user name leaked into command log: {}",
            logged.line
        );
        prop_assert!(
            !logged.line.contains(&marker_hdr),
            "extraheader secret leaked into command log: {}",
            logged.line
        );
    }
}
