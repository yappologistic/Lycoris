//! Properties of settings and store migrations:
//! - Comment-preserving `save_settings` / `load_settings` round trips over arbitrary
//!   sequences of `github.hosts`, `github.saved_views`, `github.saved_queries` and
//!   `appearance.density`.
//! - Store migration steps 6 and 7 (`alias`, `sort_order`, `branch_sort`, `branch_pins`,
//!   `contribution_target`), `AUTOINCREMENT` monotonicity, `remove_repo` cascades, and
//!   `DraftChange` newer-wins / `up_to` merge semantics.

use std::path::PathBuf;

use chrono::{DateTime, TimeDelta, Utc};
use lycoris_store::{
    AccountKey, BranchSort, ContributionTarget, DataDb, DensitySetting, DraftChange, DraftRowKey,
    GitHubHost, ItemDraftKey, NewOplogEntry, NewPendingWrite, Paths, SavedQuery, SavedView,
    clean_alias, load_settings, save_settings,
};
use proptest::prelude::*;

/// Arbitrary sequences of updates to `github.hosts` (including clearing to
/// empty and re-adding), `github.saved_views` (including foreign `list` names and clearing),
/// `github.saved_queries`, and `appearance.density` round-trip losslessly over an existing
/// commented `settings.toml`, preserve comments, and are idempotent on a second save.
#[test]
fn settings_hosts_saved_views_and_queries_round_trip_losslessly() {
    let host_strat = ("[a-z]{3,8}\\.example\\.com", "[a-z0-9]{0,10}").prop_map(|(h, cid)| {
        let mut host = GitHubHost::default();
        host.host = h;
        host.client_id = cid;
        host
    });
    let view_strat = (
        prop_oneof![
            Just(SavedView::PULLS.to_owned()),
            Just(SavedView::ISSUES.to_owned()),
            Just("future_list".to_owned()),
        ],
        "[A-Za-z0-9 _-]{1,20}",
        "[a-zA-Z0-9:_@\" -]{0,40}",
    )
        .prop_map(|(list, name, query)| SavedView::new(&list, name, query));
    let query_strat = ("[A-Za-z0-9 _-]{1,20}", "[a-zA-Z0-9:_@ -]{1,40}")
        .prop_map(|(name, query)| SavedQuery::new(name, query));
    let density_strat = prop_oneof![
        Just(DensitySetting::Compact),
        Just(DensitySetting::Default),
        Just(DensitySetting::Comfortable),
    ];
    let step_strat = (
        prop::collection::vec(host_strat, 0..=2),
        prop::collection::vec(view_strat, 0..=3),
        prop::collection::vec(query_strat, 0..=2),
        density_strat,
    );

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&prop::collection::vec(step_strat, 2..=4), |steps| {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::under(dir.path());
            // Seed with a user-commented file.
            std::fs::create_dir_all(paths.settings_file().parent().unwrap()).unwrap();
            std::fs::write(
                paths.settings_file(),
                "# user header comment\nversion = 1\n\n[[github.hosts]]\nhost = \"github.com\"\n",
            )
            .unwrap();

            for (hosts, views, queries, density) in steps {
                let (mut settings, _) = load_settings(&paths);
                settings.github.hosts = hosts;
                settings.github.saved_views = views;
                settings.github.saved_queries = queries;
                settings.appearance.density = density;

                save_settings(&paths, &settings).unwrap();
                let first_text = std::fs::read_to_string(paths.settings_file()).unwrap();
                prop_assert!(
                    first_text.contains("# user header comment"),
                    "comment lost on save"
                );
                let (reloaded, warnings) = load_settings(&paths);
                prop_assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
                prop_assert_eq!(&reloaded, &settings);

                // Second save is byte-for-byte idempotent.
                save_settings(&paths, &reloaded).unwrap();
                let second_text = std::fs::read_to_string(paths.settings_file()).unwrap();
                prop_assert_eq!(second_text, first_text);
            }
            Ok(())
        })
        .unwrap();
}

/// `DataDb` step 6/7 fields (`alias`, `sort_order`, `branch_sort`, `branch_pins`,
/// `contribution_target`), `AUTOINCREMENT` monotonicity, `remove_repo` cascades, and
/// `DraftChange` newer-wins / `up_to` merge rules hold across random sequences.
#[test]
fn store_v6_v7_fields_cascades_and_draft_merges() {
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    let draft_op = prop_oneof![
        (0i64..20, prop::collection::vec(any::<u8>(), 1..12)).prop_map(|(t, data)| (true, t, data)),
        (0i64..20).prop_map(|t| (false, t, Vec::new())),
    ];

    runner
        .run(
            &(
                "[a-zA-Z0-9 _é]{0,100}",
                any::<bool>(),
                any::<bool>(),
                prop::collection::vec(draft_op, 1..8),
            ),
            |(raw_alias, date_sort, fork_target, ops)| {
                let dir = tempfile::tempdir().unwrap();
                let paths = Paths::under(dir.path());
                let db = DataDb::open(&paths).unwrap();
                let base_time = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap();

                let r1 = db.add_repo(&PathBuf::from("/tmp/r1"), base_time).unwrap();
                let r2 = db.add_repo(&PathBuf::from("/tmp/r2"), base_time).unwrap();
                let alias = clean_alias(&raw_alias);
                if let Some(a) = &alias {
                    prop_assert!(a.chars().count() <= lycoris_store::MAX_ALIAS_CHARS);
                }
                db.set_alias(r1, alias.as_deref()).unwrap();
                db.set_repo_order(&[r2, r1]).unwrap();
                let sort = if date_sort {
                    BranchSort::Date
                } else {
                    BranchSort::Name
                };
                db.set_branch_sort(r1, sort).unwrap();
                let target = if fork_target {
                    ContributionTarget::Fork
                } else {
                    ContributionTarget::Parent
                };
                db.set_contribution_target(r1, target).unwrap();
                db.set_branch_pinned(r1, "refs/heads/main", Some(base_time))
                    .unwrap();
                db.record_op(&NewOplogEntry {
                    repo: r1,
                    kind: "commit",
                    recorded_at: base_time,
                    record: b"rec",
                })
                .unwrap();
                let account = AccountKey::new("github.com", "ada");
                let pw_id = db
                    .queue_write(&NewPendingWrite {
                        account: &account,
                        repo: Some(r1),
                        kind: "comment",
                        created_at: base_time,
                        record: b"pw",
                    })
                    .unwrap();

                // Draft newer-wins / up_to model check on both Commit(r1) and Item drafts.
                let commit_key = DraftRowKey::Commit(r1);
                let item_key = DraftRowKey::Item(ItemDraftKey {
                    account,
                    host: "github.com".into(),
                    owner: "ada".into(),
                    name: "widgets".into(),
                    item: "pull/1".into(),
                    thread: String::new(),
                });
                let mut model: Option<(i64, Vec<u8>)> = None;
                for (is_save, secs, payload) in ops {
                    let at = base_time + TimeDelta::seconds(secs);
                    if is_save {
                        db.write_drafts(&[
                            DraftChange::Save {
                                key: &commit_key,
                                record: &payload,
                                updated_at: at,
                            },
                            DraftChange::Save {
                                key: &item_key,
                                record: &payload,
                                updated_at: at,
                            },
                        ])
                        .unwrap();
                        if model.as_ref().is_none_or(|(cur, _)| secs >= *cur) {
                            model = Some((secs, payload));
                        }
                    } else {
                        db.write_drafts(&[
                            DraftChange::Delete {
                                key: &commit_key,
                                up_to: at,
                            },
                            DraftChange::Delete {
                                key: &item_key,
                                up_to: at,
                            },
                        ])
                        .unwrap();
                        if model.as_ref().is_some_and(|(cur, _)| *cur <= secs) {
                            model = None;
                        }
                    }
                }

                // Reopen database to verify persistence of step 6/7 fields + drafts.
                drop(db);
                let db = DataDb::open(&paths).unwrap();
                let entry1 = db.repo(r1).unwrap().unwrap();
                prop_assert_eq!(entry1.alias, alias);
                prop_assert_eq!(entry1.branch_sort, sort);
                prop_assert_eq!(db.contribution_target(r1).unwrap(), target);
                let ordered: Vec<_> = db.repos().unwrap().into_iter().map(|r| r.id).collect();
                prop_assert_eq!(ordered, vec![r2, r1]);
                let drafts = db.drafts().unwrap();
                let commit_draft = drafts.iter().find(|d| d.key == commit_key);
                let item_draft = drafts.iter().find(|d| d.key == item_key);
                if let Some((_, bytes)) = &model {
                    prop_assert_eq!(commit_draft.map(|d| &d.record), Some(bytes));
                    prop_assert_eq!(item_draft.map(|d| &d.record), Some(bytes));
                } else {
                    prop_assert!(commit_draft.is_none());
                    prop_assert!(item_draft.is_none());
                }

                // Removing r1 cascades branch_pins, commit_drafts, oplog, unlinks pending_writes,
                // keeps item_drafts, and never reuses r1's id.
                prop_assert!(db.remove_repo(r1).unwrap());
                prop_assert!(!db.branch_pins().unwrap().contains_key(&r1));
                prop_assert!(db.oplog(r1, 10).unwrap().is_empty());
                let remaining_drafts = db.drafts().unwrap();
                prop_assert!(remaining_drafts.iter().all(|d| d.key != commit_key));
                prop_assert_eq!(
                    remaining_drafts.iter().any(|d| d.key == item_key),
                    model.is_some()
                );
                let pws = db.pending_writes().unwrap();
                let pw = pws.iter().find(|p| p.id == pw_id).unwrap();
                prop_assert_eq!(pw.repo, None);

                let r3 = db.add_repo(&PathBuf::from("/tmp/r3"), base_time).unwrap();
                prop_assert!(r3.get() > r2.get());
                Ok(())
            },
        )
        .unwrap();
}
