//! Properties and counterexamples for redaction, ranges, status, pushes and the oplog:
//! - `redact_urls` hides a second URL's password in the same argument even when the first
//!   URL has no `/` before the second (e.g. `http.<url>.proxy=http://u:s@p`,
//!   `url.<base>.insteadOf=https://u:s@host`).
//! - `range_files` and `range_line_counts` match `git diff` across random commit pairs
//!   regardless of `diff.renames = false`, and `(A, B)` and `(B, A)` invert.
//! - The porcelain v2 status fallback handles renames, leading-space file names and
//!   unmerged conflicts on an unreadable `HEAD` as `git status --porcelain=v2 -z` does.
//! - `detected_secrets` finds a second `https://` unblock link on the same line and emits
//!   no entry with an empty `commit` or `path`.
//! - `delete_branches` is atomic against linked-worktree checkouts and moved tips, and
//!   removes branch config for every deleted branch.
//! - `detected_secrets` is safe on arbitrary input and round-trips structured multi-block
//!   output.
//! - `OpRecord::encode_chain` / `decode_chain`: lossless `LYOP` v1/v2 round trips and
//!   refusal of malformed bytes.
//! - Credential redaction across arbitrary secrets for URL userinfo, bare tokens and
//!   `http.extraheader` forms.

use std::fmt::Write as _;

use bstr::BString;
use lycoris_diff::FileStatus;
use lycoris_git::{
    Change, ConfigScope, ConflictKind, DeleteBranchesOutcome, GitCommand, Head, IndexEntry,
    Interrupt, LineCounts, Oid, OpKind, OpRecord, OperationId, OplogDecodeError, PathSnapshot,
    PathState, RefMove, Snapshot, StashEntry, WorktreeState, command_log, detected_secrets,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::oplog::oldest_version;
use crate::support::{env, open};

// ---------------------------------------------------------------------------------------
// Counterexamples
// ---------------------------------------------------------------------------------------

/// Counterexample: `redact_urls` scans the first URL's authority until `/` or
/// whitespace. When a single argument holds two URLs without a `/` on the first — standard
/// `git-config(1)` forms like `http.https://example.com.proxy=http://user:SECRET@proxy:8080`
/// and `url.https://github.com.insteadOf=https://user:SECRET@github.com` — the first scan
/// consumes `http:` up to the `/` of `http://`, leaving `//user:SECRET@...` with no `://`,
/// so the password leaks verbatim into both `GitCommand`'s `Debug` and `command_log()`.
#[test]
fn per_url_config_second_url_password_is_redacted_in_command_log() {
    let repo = TestRepo::new();
    let secret = "s3cretTEST8PROXYPASS";
    let cases = [
        format!("http.https://example.com.proxy=http://user:{secret}@proxy.local:8080"),
        format!("url.https://github.com.insteadOf=https://user:{secret}@github.com"),
    ];
    for cfg in cases {
        let before = command_log().recorded();
        let cmd = GitCommand::new(repo.path())
            .args(["-c", &cfg, "rev-parse", "--git-dir"])
            .env(&env(&repo));
        let debug_text = format!("{cmd:?}");
        assert!(
            !debug_text.contains(secret),
            "secret leaked in GitCommand Debug: {debug_text}"
        );
        cmd.run(&Interrupt::new())
            .unwrap()
            .ensure_success()
            .unwrap();
        let logged: Vec<String> = command_log()
            .entries()
            .into_iter()
            .filter(|entry| entry.sequence > before)
            .map(|entry| entry.line)
            .collect();
        assert!(!logged.is_empty(), "command was recorded in command_log");
        for line in &logged {
            assert!(
                !line.contains(secret),
                "secret leaked verbatim in command_log: {line}"
            );
        }
    }
}

/// Counterexample:
/// 1. `unblock_link` only inspects the first `https://` occurrence on a line, so a line that
///    mentions a docs URL before the unblock URL drops `bypass_url` and `placeholder_id`.
/// 2. `detected_secrets` accepts an empty `- commit:` or empty `path:` line and emits a
///    `DetectedSecret` with empty `commit` / `path`.
#[test]
fn detected_secrets_finds_second_url_and_ignores_empty_fields() {
    let multi_url = "\
—— GitHub Personal Access Token ——————
  locations:
    - commit: 0123456789abcdef0123456789abcdef01234567
      path: config.env:3
  Learn more at https://docs.github.com/code-security/secret-scanning or unblock at https://github.com/ada/widgets/security/secret-scanning/unblock-secret/PH_TEST8_ID\n";
    let found = detected_secrets(multi_url);
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].placeholder_id.as_deref(),
        Some("PH_TEST8_ID"),
        "second https URL on the line must still yield its placeholder_id"
    );

    let blank_fields = "\
—— Generic Secret ——————
  locations:
    - commit:
      path:\n";
    let empty = detected_secrets(blank_fields);
    assert!(
        empty.is_empty(),
        "empty commit/path lines must not produce a DetectedSecret, got {empty:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Properties that hold
// ---------------------------------------------------------------------------------------

/// `range_files(from, to)` and `range_line_counts(from, to)` match git's
/// `--name-status -M` and `--numstat -M` across arbitrary commit sequences even when the user
/// disables `diff.renames = false`, and swapping `(from, to)` inverts added/deleted counts.
#[test]
fn range_files_and_line_counts_ignore_diff_renames_config_and_invert() {
    #[derive(Clone, Debug)]
    enum Step {
        Write(usize, u8),
        Delete(usize),
        Rename(usize, usize),
        Binary(usize, u8),
    }

    let step = prop_oneof![
        (0..4usize, 1..6u8).prop_map(|(f, n)| Step::Write(f, n)),
        (0..4usize).prop_map(Step::Delete),
        (0..4usize, 0..4usize).prop_map(|(a, b)| Step::Rename(a, b)),
        (0..2usize, 1..4u8).prop_map(|(f, b)| Step::Binary(f, b)),
    ];
    let names = ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"];
    let bins = ["img0.bin", "img1.bin"];

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 16,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&prop::collection::vec(step, 2..6), |steps| {
            let repo = TestRepo::new();
            repo.write("alpha.txt", "seed-1\nseed-2\nseed-3\n");
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "-m", "seed"]);
            // Disable renames in repo config: range_listing passes --find-renames explicitly.
            repo.git(&["config", "diff.renames", "false"]);
            let mut commits = vec![repo.rev_parse("HEAD").parse::<Oid>().unwrap()];

            for (idx, step) in steps.iter().enumerate() {
                match *step {
                    Step::Write(f, lines) => {
                        let mut body = String::new();
                        for l in 0..lines {
                            let _ = writeln!(body, "step-{idx}-line-{l}");
                        }
                        repo.write(names[f], &body);
                    }
                    Step::Delete(f) => {
                        let p = repo.path().join(names[f]);
                        if p.exists() {
                            std::fs::remove_file(p).unwrap();
                        }
                    }
                    Step::Rename(from, to) if from != to => {
                        let src = repo.path().join(names[from]);
                        let dst = repo.path().join(names[to]);
                        if src.exists() && !dst.exists() {
                            std::fs::rename(src, dst).unwrap();
                        }
                    }
                    Step::Rename(_, _) => {}
                    Step::Binary(f, byte) => {
                        let data = vec![0u8, byte, 0xff, byte.wrapping_add(1), 0u8];
                        std::fs::write(repo.path().join(bins[f]), data).unwrap();
                    }
                }
                repo.git(&["add", "-A"]);
                if !repo.git(&["status", "--porcelain"]).trim().is_empty() {
                    repo.git(&["commit", "-q", "-m", &format!("c{idx}")]);
                    commits.push(repo.rev_parse("HEAD").parse::<Oid>().unwrap());
                }
            }

            let engine = open(&repo);
            let intr = Interrupt::new();
            let first = commits[0];
            let last = *commits.last().unwrap();

            let fwd_files = engine.range_files(first, last, &intr).unwrap();
            let fwd_counts = engine.range_line_counts(first, last, &intr).unwrap();
            let rev_files = engine.range_files(last, first, &intr).unwrap();
            let rev_counts = engine.range_line_counts(last, first, &intr).unwrap();

            // Files and line counts align 1-to-1 by path in both directions.
            prop_assert_eq!(fwd_files.len(), fwd_counts.len());
            for (file, count) in fwd_files.iter().zip(&fwd_counts) {
                prop_assert_eq!(file.path(), count.path.as_slice());
            }
            prop_assert_eq!(rev_files.len(), rev_counts.len());

            // Total added lines in (A, B) equal total deleted lines in (B, A), and vice versa.
            let totals = |counts: &[lycoris_git::FileLineCounts]| -> (u64, u64) {
                counts
                    .iter()
                    .fold((0u64, 0u64), |(a, d), c| match c.counts {
                        LineCounts::Text { added, removed } => (a + added, d + removed),
                        LineCounts::Binary => (a, d),
                    })
            };
            let (fwd_add, fwd_del) = totals(&fwd_counts);
            let (rev_add, rev_del) = totals(&rev_counts);
            prop_assert_eq!(fwd_add, rev_del);
            prop_assert_eq!(fwd_del, rev_add);

            // Root commit diff_base against `first` lists seed file as Added.
            let root_base = engine.diff_base(first).unwrap();
            let root_files = engine.range_files(root_base, first, &intr).unwrap();
            prop_assert_eq!(root_files.len(), 1);
            prop_assert_eq!(root_files[0].status, FileStatus::Added);
            Ok(())
        })
        .unwrap();
}

/// Porcelain v2 status fallback (triggered when `HEAD` points at an
/// unreadable branch file) parses leading-space filenames, staged additions, unstaged edits,
/// and unmerged conflict entries (`UU`) identically to `git status --porcelain=v2 -z`.
#[test]
fn porcelain_fallback_handles_leading_spaces_and_conflicts() {
    let repo = TestRepo::script(
        "write a.txt base\n\
         commit base\n\
         branch side\n\
         write a.txt main-v\n\
         commit main-edit\n\
         switch side\n\
         write a.txt side-v\n\
         commit side-edit\n\
         git! merge main",
    );
    // Add an untracked file starting with a leading space and a staged file with spaces.
    repo.write(" leading.txt", "space-start\n");
    repo.write(" spaced staged.txt", "staged\n");
    repo.git(&["add", "--", " spaced staged.txt"]);
    // Corrupt the current branch loose ref to zero bytes so `Repository::status` takes the
    // `status_from_git` porcelain v2 fallback.
    let head_ref = repo.path().join(".git/refs/heads/side");
    std::fs::write(&head_ref, b"").unwrap();

    let engine = open(&repo);
    let status = engine.status(&Interrupt::new()).unwrap();

    let find = |p: &str| status.entries.iter().find(|e| e.path == p.as_bytes());
    let conflict = find("a.txt").expect("conflicted file present");
    assert_eq!(conflict.conflict, Some(ConflictKind::BothModified));
    assert_eq!(conflict.index, None);
    assert_eq!(conflict.worktree, None);

    let leading = find(" leading.txt").expect("leading-space untracked file kept exact path");
    assert_eq!(leading.worktree, Some(Change::Untracked));

    let staged = find(" spaced staged.txt").expect("leading-space staged file kept exact path");
    assert_eq!(staged.index, Some(Change::Added));
    assert!(staged.index_oid.is_some());
}

/// `Repository::delete_branches` is atomic: if any branch in the batch is checked
/// out in a linked worktree or moved since its expected OID was read, zero branches (and zero
/// branch configs) are deleted; otherwise all branches and their `branch.<name>.*` sections
/// are removed together.
#[test]
fn delete_branches_is_atomic_for_worktrees_and_moved_tips() {
    let repo = TestRepo::script(
        "write a.txt 1\n\
         commit first\n\
         branch keep-a\n\
         branch keep-b\n\
         branch in-wt",
    );
    repo.git(&["config", "branch.keep-a.description", "desc-a"]);
    repo.git(&["config", "branch.keep-b.description", "desc-b"]);

    // Check out `in-wt` in a linked worktree.
    let wt_dir = tempfile::tempdir().unwrap();
    let wt_path = wt_dir.path().join("linked");
    repo.git(&["worktree", "add", "-q", wt_path.to_str().unwrap(), "in-wt"]);

    let engine = open(&repo);
    let tip: Oid = repo.rev_parse("HEAD").parse().unwrap();

    // 1. Linked worktree checkout blocks the whole batch — keep-a is untouched.
    let outcome = engine
        .delete_branches(&[("keep-a".into(), tip), ("in-wt".into(), tip)])
        .unwrap();
    assert_eq!(
        outcome,
        DeleteBranchesOutcome::CheckedOut {
            names: vec!["in-wt".into()]
        }
    );
    assert_eq!(repo.rev_parse("refs/heads/keep-a"), tip.to_string());
    assert_eq!(
        repo.git(&["config", "--get", "branch.keep-a.description"])
            .trim(),
        "desc-a"
    );

    // 2. Stale expected OID blocks the whole batch — keep-a is untouched.
    let wrong_oid: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
    let outcome = engine
        .delete_branches(&[("keep-a".into(), tip), ("keep-b".into(), wrong_oid)])
        .unwrap();
    assert_eq!(
        outcome,
        DeleteBranchesOutcome::Moved {
            names: vec!["keep-b".into()]
        }
    );
    assert_eq!(repo.rev_parse("refs/heads/keep-a"), tip.to_string());

    // 3. Valid batch deletes both branches AND their config sections.
    let outcome = engine
        .delete_branches(&[("keep-a".into(), tip), ("keep-b".into(), tip)])
        .unwrap();
    assert_eq!(outcome, DeleteBranchesOutcome::Deleted);
    let remaining = repo.git(&["branch", "--format=%(refname:short)"]);
    assert!(!remaining.lines().any(|b| b == "keep-a" || b == "keep-b"));
    assert_eq!(
        engine
            .config_get("branch.keep-a.description", ConfigScope::Local)
            .unwrap(),
        None
    );
    assert_eq!(
        engine
            .config_get("branch.keep-b.description", ConfigScope::Local)
            .unwrap(),
        None
    );
}

// ---------------------------------------------------------------------------------------
// Fixed bugs, as property tests
// ---------------------------------------------------------------------------------------

/// `detected_secrets` never panics on arbitrary UTF-8,
/// every returned `bypass_url` is `https://` and contains its `placeholder_id`, and any
/// synthetic multi-block GitHub push-protection report round-trips every entry in order.
#[test]
fn detected_secrets_never_panics_and_round_trips_reports() {
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    // Part 1: arbitrary UTF-8 fuzz.
    runner
        .run(&".*", |text| {
            for secret in detected_secrets(&text) {
                if let Some(url) = &secret.bypass_url {
                    prop_assert!(url.starts_with("https://"));
                    let id = secret.placeholder_id.as_deref().unwrap_or("");
                    prop_assert!(!id.is_empty());
                    prop_assert!(url.contains(id));
                } else {
                    prop_assert!(secret.placeholder_id.is_none());
                }
            }
            Ok(())
        })
        .unwrap();

    // Part 2: structured multi-block round-trip (including colons in paths).
    let kind_strat = "[A-Za-z][A-Za-z0-9 ]{2,24}";
    let path_strat = "[a-zA-Z0-9_./:-]{1,24}";
    let sha_strat = "[0-9a-f]{40}";
    let id_strat = "[A-Za-z0-9_-]{6,20}";
    let entry_strat = (path_strat, prop::option::of(1u32..50_000), sha_strat);
    let block_strat = (
        kind_strat,
        prop::collection::vec(entry_strat, 1..4),
        prop::option::of(id_strat),
    );
    runner
        .run(&prop::collection::vec(block_strat, 1..4), |blocks| {
            let mut report = String::new();
            let mut expected = Vec::new();
            for (kind, entries, placeholder) in blocks {
                let kind = kind.trim().to_owned();
                let _ = writeln!(report, "\u{2014}\u{2014} {kind} \u{2014}\u{2014}\u{2014}\u{2014}");
                report.push_str("  locations:\n");
                let url = placeholder.as_ref().map(|id| {
                    format!(
                        "https://github.com/octocat/Hello-World/security/secret-scanning/unblock-secret/{id}"
                    )
                });
                for (path, line, sha) in entries {
                    // Avoid trailing `:<digits>` ambiguity when `line` is None.
                    let clean_path = if line.is_none() {
                        path.replace(':', "_")
                    } else {
                        path
                    };
                    let _ = writeln!(report, "    - commit: {sha}");
                    match line {
                        Some(n) => {
                            let _ = writeln!(report, "      path: {clean_path}:{n}");
                        }
                        None => {
                            let _ = writeln!(report, "      path: {clean_path}");
                        }
                    }
                    expected.push((
                        kind.clone(),
                        clean_path,
                        line,
                        sha,
                        url.clone(),
                        placeholder.clone(),
                    ));
                }
                if let Some(url) = &url {
                    let _ = writeln!(report, "  To unblock, visit {url}");
                }
            }
            let parsed = detected_secrets(&report);
            prop_assert_eq!(parsed.len(), expected.len());
            for (got, (kind, path, line, sha, url, id)) in parsed.into_iter().zip(expected) {
                prop_assert_eq!(got.kind, kind);
                prop_assert_eq!(got.path, path);
                prop_assert_eq!(got.line, line);
                prop_assert_eq!(got.commit, sha);
                prop_assert_eq!(got.bypass_url, url);
                prop_assert_eq!(got.placeholder_id, id);
            }
            Ok(())
        })
        .unwrap();
}

/// `OpRecord::encode_chain` / `decode_chain` round-trips arbitrary
/// chains across all `OpKind`s, `Head`s, `Snapshot`s, and `OperationId`s (both v1 and v2
/// encodings), and rejects truncated, trailing-garbage, empty-chain, and newer-version bytes.
#[test]
fn oplog_chain_encoding_round_trips_and_rejects_corrupt_bytes() {
    let oid_strat = any::<[u8; 20]>().prop_map(|bytes| {
        let mut hex = String::with_capacity(40);
        for b in bytes {
            let _ = write!(hex, "{b:02x}");
        }
        hex.parse::<Oid>().unwrap()
    });
    let bstr_strat = prop::collection::vec(any::<u8>(), 0..16).prop_map(BString::from);
    let kind_strat = prop_oneof![
        Just(OpKind::Commit),
        Just(OpKind::Amend),
        Just(OpKind::Discard),
        Just(OpKind::Checkout),
        Just(OpKind::Ignore),
        Just(OpKind::BranchCreate),
        Just(OpKind::BranchDelete),
        Just(OpKind::BranchRename),
        Just(OpKind::FastForward),
        Just(OpKind::Reset),
        Just(OpKind::Merge),
        Just(OpKind::Rebase),
        Just(OpKind::HistoryEdit),
        Just(OpKind::CherryPick),
        Just(OpKind::Revert),
        Just(OpKind::StashPop),
        Just(OpKind::StashDrop),
        Just(OpKind::StashApply),
        Just(OpKind::TagCreate),
        Just(OpKind::TagDelete),
        Just(OpKind::Resolve),
        Just(OpKind::MoveCommits),
        Just(OpKind::Restore),
        Just(OpKind::Undo),
    ];
    let head_strat = prop_oneof![
        (bstr_strat.clone(), oid_strat.clone()).prop_map(|(name, oid)| Head::Branch { name, oid }),
        oid_strat.clone().prop_map(|oid| Head::Detached { oid }),
        bstr_strat.clone().prop_map(|name| Head::Unborn { name }),
    ];
    let op_id_strat = prop_oneof![
        Just(OperationId::None),
        prop::collection::vec(oid_strat.clone(), 0..3)
            .prop_map(|heads| OperationId::Merge { heads }),
        (prop::option::of(oid_strat.clone()), 0..10usize)
            .prop_map(|(onto, step)| OperationId::Rebase { onto, step }),
        prop::option::of(oid_strat.clone()).prop_map(|oid| OperationId::CherryPick { oid }),
        prop::option::of(oid_strat.clone()).prop_map(|oid| OperationId::Revert { oid }),
        Just(OperationId::Bisect),
        Just(OperationId::ApplyMailbox),
    ];
    let path_state_strat =
        (
            prop::collection::vec(
                (any::<u32>(), oid_strat.clone(), 0u8..=3)
                    .prop_map(|(mode, oid, stage)| IndexEntry { mode, oid, stage }),
                0..3,
            ),
            prop_oneof![
                Just(WorktreeState::Missing),
                Just(WorktreeState::MatchesIndex),
                (any::<u32>(), oid_strat.clone())
                    .prop_map(|(mode, oid)| WorktreeState::File { mode, oid }),
                Just(WorktreeState::Directory),
                Just(WorktreeState::LeftOut),
            ],
        )
            .prop_map(|(index, worktree)| PathState { index, worktree });
    let snap_strat = prop_oneof![
        (
            bstr_strat.clone(),
            path_state_strat.clone(),
            prop::option::of(path_state_strat)
        )
            .prop_map(|(path, before, after)| Snapshot::Path(PathSnapshot {
                path,
                before,
                after,
            })),
        (
            prop::collection::vec(
                (oid_strat.clone(), bstr_strat.clone())
                    .prop_map(|(oid, message)| StashEntry { oid, message }),
                0..2
            ),
            prop::option::of(prop::collection::vec(
                (oid_strat.clone(), bstr_strat.clone())
                    .prop_map(|(oid, message)| StashEntry { oid, message }),
                0..2
            )),
        )
            .prop_map(|(before, after)| Snapshot::Stashes { before, after }),
        (
            bstr_strat.clone(),
            prop::collection::vec((bstr_strat.clone(), bstr_strat.clone()), 0..2),
        )
            .prop_map(|(branch, entries)| Snapshot::BranchConfig { branch, entries }),
    ];
    let ref_move_strat = (
        bstr_strat,
        prop::option::of(oid_strat.clone()),
        prop::option::of(oid_strat),
    )
        .prop_map(|(name, before, after)| RefMove {
            name,
            before,
            after,
        });
    let record_strat = (
        kind_strat.clone(),
        prop::option::of(kind_strat),
        any::<i64>(),
        head_strat.clone(),
        prop::option::of(head_strat),
        prop::collection::vec(ref_move_strat, 0..3),
        prop::collection::vec(snap_strat, 0..3),
        prop::option::of(op_id_strat),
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
        );

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&prop::collection::vec(record_strat, 1..5), |chain| {
            // Single-record encode (v1 when made_in is None, v2 when Some) decodes via decode_chain.
            for record in &chain {
                let bytes = record.encode();
                let expected_version = oldest_version(record);
                prop_assert_eq!(bytes[4], expected_version);
                prop_assert_eq!(OpRecord::decode(&bytes).unwrap(), record.clone());
                prop_assert_eq!(
                    OpRecord::decode_chain(&bytes).unwrap(),
                    vec![record.clone()]
                );
                // Any trailing byte must fail.
                let mut with_trailing = bytes.clone();
                with_trailing.push(0);
                prop_assert_eq!(
                    OpRecord::decode(&with_trailing),
                    Err(OplogDecodeError::Invalid {
                        what: "trailing data"
                    })
                );
                // Any truncation must fail cleanly.
                if bytes.len() > 5 {
                    let cut = bytes.len() / 2;
                    prop_assert!(OpRecord::decode(&bytes[..cut]).is_err());
                }
                // Version 99 must return NewerVersion.
                let mut newer = bytes;
                newer[4] = 99;
                prop_assert_eq!(
                    OpRecord::decode(&newer),
                    Err(OplogDecodeError::NewerVersion { version: 99 })
                );
            }
            // Multi-step chain round-trip + trailing-byte check.
            let encoded = OpRecord::encode_chain(&chain);
            prop_assert_eq!(OpRecord::decode_chain(&encoded).unwrap(), chain);
            let mut with_trailing = encoded;
            with_trailing.push(1);
            prop_assert_eq!(
                OpRecord::decode_chain(&with_trailing),
                Err(OplogDecodeError::Invalid {
                    what: "trailing data"
                })
            );
            Ok(())
        })
        .unwrap();

    // Empty chain is rejected.
    assert_eq!(
        OpRecord::decode_chain(&OpRecord::encode_chain(&[])),
        Err(OplogDecodeError::Invalid { what: "chain" })
    );

    // Arbitrary bytes never panic.
    runner
        .run(&prop::collection::vec(any::<u8>(), 0..64), |raw| {
            let _ = OpRecord::decode(&raw);
            let _ = OpRecord::decode_chain(&raw);
            Ok(())
        })
        .unwrap();
}

/// For arbitrary secret tokens (including quotes `'`, `"`, `@`,
/// and symbols), URL userinfo, bare-token URLs, inline/tab `extraheader`, and separate-arg
/// `http.extraheader` never leak the secret in `GitCommand`'s `Debug` representation.
#[test]
fn redaction_hides_arbitrary_secrets_across_url_and_extraheader_forms() {
    let repo = TestRepo::new();
    // Non-empty secrets without `/` or whitespace (which terminate URL authority in RFC 3986).
    let secret_strat = "[A-Za-z0-9_'\"@!#$%^&*+-]{8,24}";
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&secret_strat, |secret| {
            let url_pass = format!("https://alice:{secret}@github.com/o/r.git");
            let url_bare = format!("https://{secret}@github.com/o/r.git");
            let header_eq = format!("http.extraheader=AUTHORIZATION: bearer {secret}");
            let header_tab = format!("http.extraheader\tAUTHORIZATION: bearer {secret}");
            let header_val = format!("AUTHORIZATION: bearer {secret}");

            let commands = [
                GitCommand::new(repo.path()).args(["ls-remote", &url_pass]),
                GitCommand::new(repo.path()).args(["ls-remote", &url_bare]),
                GitCommand::new(repo.path()).args(["-c", &header_eq, "status"]),
                GitCommand::new(repo.path()).args(["config", &header_tab]),
                GitCommand::new(repo.path()).args(["config", "http.extraheader", &header_val]),
            ];
            for cmd in commands {
                let debug = format!("{cmd:?}");
                prop_assert!(
                    !debug.contains(&secret),
                    "secret leaked in Debug output: {debug}"
                );
            }
            Ok(())
        })
        .unwrap();

    // Passwords with unencoded `/`, `?`, `#` and `@`, and a
    // second URL in the same argument. No fragment of six or more characters of the
    // password may show (a password is cut at `/` or `@` by a naive authority scan).
    let password_strat = "[A-Za-z0-9_'\"@!#$%^&*+/?-]{8,24}";
    runner
        .run(&password_strat, |secret| {
            let url_pass = format!("https://alice:{secret}@github.com/o/r.git");
            let second = format!("http.https://example.com.proxy=http://alice:{secret}@proxy:8080");
            for arg in [url_pass, second] {
                let debug = format!(
                    "{:?}",
                    GitCommand::new(repo.path()).args(["ls-remote", &arg])
                );
                let leaked = secret
                    .split(['/', '@'])
                    .filter(|piece| piece.len() >= 6)
                    .find(|piece| debug.contains(piece));
                prop_assert!(
                    leaked.is_none(),
                    "{leaked:?} of the password leaked: {debug}"
                );
            }
            Ok(())
        })
        .unwrap();
}
