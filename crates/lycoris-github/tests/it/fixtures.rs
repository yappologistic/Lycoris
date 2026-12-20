//! The recorded fixtures are committed, so every one must load and none may carry a credential,
//! an email address or a request's authorization header.

use std::fs;
use std::path::PathBuf;

use lycoris_github::ReplayTransport;

#[expect(
    clippy::unwrap_used,
    reason = "a broken test helper should fail the test loudly"
)]
fn fixture_files() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
}

#[test]
fn every_fixture_loads() {
    let files = fixture_files();
    assert!(files.len() >= 30, "found only {} fixtures", files.len());
    for path in files {
        match ReplayTransport::from_file(&path) {
            Ok(replay) => replay.allow_unused("only verifies every fixture JSON parses cleanly"),
            Err(error) => panic!("{}: {error}", path.display()),
        }
    }
}

/// GitHub token prefixes. A fixture token must be visibly fake: the prefix then `FAKE`.
const TOKEN_PREFIXES: [&str; 6] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];

#[test]
fn fixtures_hold_no_real_tokens() {
    for path in fixture_files() {
        let text = fs::read_to_string(&path).unwrap();
        for prefix in TOKEN_PREFIXES {
            for (at, _) in text.match_indices(prefix) {
                let rest = &text[at + prefix.len()..];
                assert!(
                    rest.starts_with("FAKE"),
                    "{}: a real-looking {prefix} token",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn fixtures_hold_no_email_addresses() {
    for path in fixture_files() {
        let text = fs::read_to_string(&path).unwrap();
        for (at, _) in text.match_indices('@') {
            let local: String = text[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || "._%+-[]".contains(*c))
                .collect();
            let domain: String = text[at + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || ".-".contains(*c))
                .collect();
            let address = format!("{}@{domain}", local.chars().rev().collect::<String>());
            // `git@github.com:owner/repo.git` clone URLs are the only addresses allowed.
            let is_email = !local.is_empty() && domain.contains('.');
            assert!(
                !is_email || address == "git@github.com",
                "{}: {address}",
                path.display()
            );
        }
    }
}

#[test]
fn fixtures_record_no_credentials_or_cookies() {
    for path in fixture_files() {
        let text = fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        for exchange in json["exchanges"].as_array().unwrap() {
            for side in ["request", "response"] {
                let Some(headers) = exchange[side]["headers"].as_object() else {
                    continue;
                };
                for name in headers.keys() {
                    let name = name.to_ascii_lowercase();
                    assert!(
                        !["authorization", "cookie", "set-cookie"].contains(&name.as_str()),
                        "{}: {side} header {name}",
                        path.display()
                    );
                }
            }
        }
    }
}
