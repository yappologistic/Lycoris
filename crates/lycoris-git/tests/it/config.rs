//! Configuration reads and writes, with `git config` itself as the oracle, and trusting a
//! folder.

use lycoris_git::{
    ConfigScope, GitError, config_get_global, config_get_global_flag, config_set_global,
    trust_directory,
};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

/// What git reads for `key`: in one file (`--global`, `--local`) or, with `None`, the value
/// it uses. `None` when unset.
fn git_get(repo: &TestRepo, scope: Option<&str>, key: &str) -> Option<String> {
    let mut args = vec!["config"];
    args.extend(scope);
    args.extend(["--get", key]);
    let output = repo.git_output(&args);
    output.status.success().then(|| {
        let mut value = String::from_utf8(output.stdout).unwrap();
        value.pop();
        value
    })
}

#[test]
fn reads_one_file_or_the_value_git_uses() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--global", "user.name", "Global Name"]);
    repo.git(&["config", "--global", "commit.template", "~/template.txt"]);
    repo.git(&["config", "user.name", "Local Name"]);
    let engine = open(&repo);

    for key in ["user.name", "commit.template", "does.not-exist"] {
        for (scope, flag) in [
            (ConfigScope::Global, "--global"),
            (ConfigScope::Local, "--local"),
        ] {
            assert_eq!(
                engine.config_get(key, scope).unwrap(),
                git_get(&repo, Some(flag), key),
                "{key} {flag}"
            );
        }
        assert_eq!(
            engine.config_value(key).unwrap(),
            git_get(&repo, None, key),
            "{key}"
        );
    }
    // The local file wins, as in git.
    assert_eq!(
        engine.config_value("user.name").unwrap(),
        Some("Local Name".to_owned())
    );
    assert_eq!(
        engine
            .config_get("commit.template", ConfigScope::Local)
            .unwrap(),
        None,
        "set only in the global file"
    );
}

#[test]
fn the_environment_s_entries_count_for_the_value_git_uses() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    // The hermetic environment fixes `diff.noprefix` through GIT_CONFIG_COUNT.
    assert_eq!(
        open(&repo).config_value("diff.noprefix").unwrap(),
        Some("false".to_owned())
    );
}

#[test]
fn writes_replace_every_value_and_unset_removes_the_key() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--add", "pull.rebase", "true"]);
    repo.git(&["config", "--add", "pull.rebase", "false"]);
    let engine = open(&repo);

    engine
        .config_set("pull.rebase", Some("merges"), ConfigScope::Local)
        .unwrap();
    assert_eq!(
        repo.git(&["config", "--local", "--get-all", "pull.rebase"]),
        "merges\n",
        "both earlier values were replaced"
    );

    engine
        .config_set("pull.rebase", None, ConfigScope::Local)
        .unwrap();
    assert_eq!(git_get(&repo, Some("--local"), "pull.rebase"), None);
    // Unsetting a key that is not set is the state asked for, not an error.
    engine
        .config_set("pull.rebase", None, ConfigScope::Local)
        .unwrap();

    engine
        .config_set("user.email", Some("me@example.com"), ConfigScope::Global)
        .unwrap();
    assert_eq!(
        git_get(&repo, Some("--global"), "user.email"),
        Some("me@example.com".to_owned())
    );
    assert_eq!(git_get(&repo, Some("--local"), "user.email"), None);
}

#[test]
fn values_that_look_like_options_or_span_lines_round_trip() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    for value in [
        "--global",
        "-n",
        "two\nlines",
        "  padded  ",
        "tab\there",
        "",
    ] {
        engine
            .config_set("lycoris.test", Some(value), ConfigScope::Local)
            .unwrap();
        assert_eq!(
            engine
                .config_get("lycoris.test", ConfigScope::Local)
                .unwrap(),
            Some(value.to_owned()),
            "{value:?}"
        );
        let mut raw = repo.git(&["config", "--local", "--get", "lycoris.test"]);
        raw.pop();
        assert_eq!(raw, value, "git reads what was written");
    }
}

#[test]
fn an_invalid_key_is_an_error_not_unset() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    assert!(matches!(
        engine.config_value("no-section"),
        Err(GitError::Failed { .. })
    ));
    assert!(matches!(
        engine.config_set("no-section", Some("x"), ConfigScope::Local),
        Err(GitError::Failed { .. })
    ));
}

#[test]
fn global_reads_and_writes_need_no_repository() {
    let repo = TestRepo::new();
    let env = env(&repo);
    assert_eq!(config_get_global("user.name", &env).unwrap(), None);

    config_set_global("user.name", Some("First Run"), &env).unwrap();
    assert_eq!(
        git_get(&repo, Some("--global"), "user.name"),
        Some("First Run".to_owned())
    );
    assert_eq!(
        config_get_global("user.name", &env).unwrap(),
        Some("First Run".to_owned())
    );

    config_set_global("user.name", None, &env).unwrap();
    assert_eq!(git_get(&repo, Some("--global"), "user.name"), None);
}

#[test]
fn trusting_a_folder_adds_it_to_safe_directory() {
    let repo = TestRepo::new();
    let folder = tempfile::tempdir().unwrap();
    trust_directory(folder.path(), &env(&repo)).unwrap();
    assert_eq!(
        repo.git(&["config", "--global", "--get-all", "safe.directory"])
            .trim_end(),
        folder.path().to_str().unwrap()
    );
}

/// A global file that keeps the identity in an included file (a common dotfiles layout): the
/// global read sees what git uses, so first run and Settings show the identity instead of
/// empty fields that ask for it again.
#[test]
fn a_global_read_follows_the_files_the_global_file_includes() {
    let repo = TestRepo::new();
    let env = env(&repo);
    let identity = repo.home().join("identity.gitconfig");
    std::fs::write(&identity, "[user]\n\tname = Included Name\n").unwrap();
    repo.git(&[
        "config",
        "--global",
        "include.path",
        identity.to_str().unwrap(),
    ]);
    assert_eq!(
        git_get(&repo, Some("--includes"), "user.name"),
        Some("Included Name".to_owned()),
        "git uses the included name"
    );

    assert_eq!(
        config_get_global("user.name", &env).unwrap(),
        Some("Included Name".to_owned())
    );
}

/// A flag read as git reads it: `gpgsign` with no `=` is on (git signs every commit), while
/// `gpgsign =` is off; a word such as `rebase = merges` is kept as written.
#[test]
fn a_global_flag_with_no_value_reads_as_git_reads_it() {
    let repo = TestRepo::new();
    let env = env(&repo);
    // Written by hand: `git config` cannot write a key with no value.
    let mut global = std::fs::OpenOptions::new()
        .append(true)
        .open(repo.home().join(".gitconfig"))
        .unwrap();
    std::io::Write::write_all(
        &mut global,
        b"[commit]\n\tgpgsign\n[pull]\n\trebase = merges\n\tff =\n",
    )
    .unwrap();
    let flag = |key: &str| config_get_global_flag(key, &env).unwrap();

    assert_eq!(
        flag("commit.gpgsign").as_deref(),
        Some("true"),
        "a bare key"
    );
    assert_eq!(flag("pull.ff").as_deref(), Some("false"), "an empty value");
    assert_eq!(flag("pull.rebase").as_deref(), Some("merges"));
    assert_eq!(flag("does.not-exist"), None);
}
