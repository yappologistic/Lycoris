//! Property tests for keymap TOML parsing and merge invariants:
//!
//! - Arbitrary input never panics `build_bindings`; invalid TOML yields exactly one
//!   whole-file `KeymapIssue` (`source == User`, `entry == None`) and keeps defaults intact.
//! - Mixed valid and invalid `[[binding]]` entries report every invalid entry with its exact
//!   1-based index and keep every valid entry (`valid + issues == total`).
//! - Valid user entries for an action replace all default bindings for that action; invalid
//!   user entries and `action = "none"` never strip default bindings.
//! - `keymap::apply` is idempotent across repeated loads of the same user file.

use std::collections::HashSet;
use std::fmt::Write as _;

use gpui::{App, TestAppContext};
use lycoris_app::keymap::{self, KeymapSource};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestError, TestRunner};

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

/// Real registered actions that appear in the default keymap.
const KNOWN_ACTIONS: &[&str] = &[
    "workspace::ToggleSidebar",
    "workspace::Refresh",
    "navigation::GoBack",
    "navigation::GoForward",
    "palette::Toggle",
    "settings::Show",
    "stashes::Show",
];

const VALID_KEYS: &[&str] = &[
    "f7",
    "f8",
    "f9",
    "ctrl-shift-k",
    "ctrl-alt-j",
    "alt-shift-m",
    "g h",
];

const VALID_CONTEXTS: &[Option<&str>] = &[None, Some("Workspace"), Some("Workspace && !TextInput")];

#[derive(Clone, Debug)]
enum SpecEntry {
    Valid {
        keys: usize,
        action: usize,
        context: usize,
    },
    Disable {
        keys: usize,
        context: usize,
    },
    UnknownAction {
        keys: usize,
    },
    BadContext {
        keys: usize,
        action: usize,
    },
    BadKeys {
        action: usize,
    },
    ExtraField {
        keys: usize,
        action: usize,
    },
}

impl SpecEntry {
    fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. } | Self::Disable { .. })
    }

    fn rebound_action(&self) -> Option<&'static str> {
        match self {
            Self::Valid { action, .. } => Some(KNOWN_ACTIONS[*action]),
            _ => None,
        }
    }

    fn write_toml(&self, out: &mut String) {
        out.push_str("[[binding]]\n");
        match *self {
            Self::Valid {
                keys,
                action,
                context,
            } => {
                let _ = writeln!(out, "keys = {:?}", VALID_KEYS[keys]);
                let _ = writeln!(out, "action = {:?}", KNOWN_ACTIONS[action]);
                if let Some(ctx) = VALID_CONTEXTS[context] {
                    let _ = writeln!(out, "context = {ctx:?}");
                }
            }
            Self::Disable { keys, context } => {
                let _ = writeln!(out, "keys = {:?}", VALID_KEYS[keys]);
                out.push_str("action = \"none\"\n");
                if let Some(ctx) = VALID_CONTEXTS[context] {
                    let _ = writeln!(out, "context = {ctx:?}");
                }
            }
            Self::UnknownAction { keys } => {
                let _ = writeln!(out, "keys = {:?}", VALID_KEYS[keys]);
                out.push_str("action = \"nonexistent::FakeAction\"\n");
            }
            Self::BadContext { keys, action } => {
                let _ = writeln!(out, "keys = {:?}", VALID_KEYS[keys]);
                let _ = writeln!(out, "action = {:?}", KNOWN_ACTIONS[action]);
                out.push_str("context = \"Workspace &&& (\"\n");
            }
            Self::BadKeys { action } => {
                out.push_str("keys = \"not-a-real-modifier-zzzzz\"\n");
                let _ = writeln!(out, "action = {:?}", KNOWN_ACTIONS[action]);
            }
            Self::ExtraField { keys, action } => {
                let _ = writeln!(out, "keys = {:?}", VALID_KEYS[keys]);
                let _ = writeln!(out, "action = {:?}", KNOWN_ACTIONS[action]);
                out.push_str("unexpected_field = true\n");
            }
        }
        out.push('\n');
    }
}

fn spec_entry() -> impl Strategy<Value = SpecEntry> {
    prop_oneof![
        4 => (0..VALID_KEYS.len(), 0..KNOWN_ACTIONS.len(), 0..VALID_CONTEXTS.len())
            .prop_map(|(keys, action, context)| SpecEntry::Valid { keys, action, context }),
        2 => (0..VALID_KEYS.len(), 0..VALID_CONTEXTS.len())
            .prop_map(|(keys, context)| SpecEntry::Disable { keys, context }),
        1 => (0..VALID_KEYS.len()).prop_map(|keys| SpecEntry::UnknownAction { keys }),
        1 => (0..VALID_KEYS.len(), 0..KNOWN_ACTIONS.len())
            .prop_map(|(keys, action)| SpecEntry::BadContext { keys, action }),
        1 => (0..KNOWN_ACTIONS.len()).prop_map(|action| SpecEntry::BadKeys { action }),
        1 => (0..VALID_KEYS.len(), 0..KNOWN_ACTIONS.len())
            .prop_map(|(keys, action)| SpecEntry::ExtraField { keys, action }),
    ]
}

#[gpui::test]
fn arbitrary_user_keymap_text_never_panics_and_preserves_defaults_on_parse_error(
    cx: &mut TestAppContext,
) {
    let default_src = lycoris_assets::default_keymap();
    let baseline_count = cx.update(|cx: &mut App| {
        let (bindings, issues) = keymap::build_bindings(default_src, None, cx);
        assert_eq!(issues, [] as [keymap::KeymapIssue; 0]);
        bindings.len()
    });

    let mut runner = TestRunner::new(config(64));
    let result = runner.run(&"\\PC{0,256}", |garbage| {
        cx.update(|cx: &mut App| {
            let (bindings, issues) = keymap::build_bindings(default_src, Some(&garbage), cx);
            if toml::from_str::<toml::Value>(&garbage).is_err() {
                prop_assert_eq!(issues.len(), 1, "invalid TOML yields one whole-file issue");
                prop_assert_eq!(issues[0].source, KeymapSource::User);
                prop_assert_eq!(issues[0].entry, None);
                prop_assert_eq!(
                    bindings.len(),
                    baseline_count,
                    "invalid TOML must keep all default bindings"
                );
            }
            for issue in &issues {
                prop_assert_eq!(issue.source, KeymapSource::User);
            }
            Ok(())
        })
    });
    if let Err(TestError::Fail(reason, value)) = result {
        panic!("arbitrary keymap text invariant failed on {value:?}: {reason}");
    }
}

#[gpui::test]
fn mixed_valid_and_broken_entries_report_exact_indices_and_merge_rules(cx: &mut TestAppContext) {
    let default_src = lycoris_assets::default_keymap();
    // Count how many times each KNOWN_ACTION appears in the default keymap.
    let default_total = cx.update(|cx: &mut App| {
        let (bindings, issues) = keymap::build_bindings(default_src, None, cx);
        assert_eq!(issues, [] as [keymap::KeymapIssue; 0]);
        bindings.len()
    });
    let default_counts: Vec<usize> = KNOWN_ACTIONS
        .iter()
        .map(|action| {
            default_src
                .lines()
                .filter(|line| line.trim() == format!("action = {action:?}"))
                .count()
        })
        .collect();

    let mut runner = TestRunner::new(config(64));
    let result = runner.run(&prop::collection::vec(spec_entry(), 0..20), |entries| {
        let mut toml = String::new();
        for entry in &entries {
            entry.write_toml(&mut toml);
        }
        cx.update(|cx: &mut App| {
            let (bindings, issues) = keymap::build_bindings(default_src, Some(&toml), cx);

            let expected_bad_indices: Vec<Option<usize>> = entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.is_valid())
                .map(|(i, _)| Some(i + 1))
                .collect();
            let actual_bad_indices: Vec<Option<usize>> =
                issues.iter().map(|issue| issue.entry).collect();
            prop_assert_eq!(
                actual_bad_indices,
                expected_bad_indices,
                "every broken entry must be reported at its exact 1-based index"
            );
            prop_assert!(
                issues
                    .iter()
                    .all(|issue| issue.source == KeymapSource::User)
            );

            let valid_user = entries.iter().filter(|e| e.is_valid()).count();
            let rebound: HashSet<&str> = entries
                .iter()
                .filter_map(SpecEntry::rebound_action)
                .collect();
            let stripped_defaults: usize = KNOWN_ACTIONS
                .iter()
                .zip(&default_counts)
                .filter(|(action, _)| rebound.contains(**action))
                .map(|(_, count)| *count)
                .sum();
            prop_assert_eq!(
                bindings.len(),
                default_total - stripped_defaults + valid_user,
                "valid user actions replace only their defaults; invalid entries and `none` strip nothing"
            );

            // Idempotence: applying the same user file twice yields identical issues.
            let first = keymap::apply(Some(&toml), cx);
            let second = keymap::apply(Some(&toml), cx);
            prop_assert_eq!(first, second);
            Ok(())
        })
    });
    if let Err(TestError::Fail(reason, value)) = result {
        panic!("keymap merge invariant failed on {value:?}: {reason}");
    }
}
