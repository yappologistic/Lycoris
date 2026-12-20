//! Git LFS: detection without a process, the tool and set-up checks, `git lfs install
//! --local`, the large-file check and tracking a pattern.
//!
//! `git-lfs` is controlled through `lycoris_testkit::ToolPath`: a `PATH` with a stand-in, or
//! one that provably has none. Large files are sparse (`set_len`), so no test writes them.

use std::path::Path;

use lycoris_git::{
    GITHUB_FILE_LIMIT_BYTES, GitEnv, LARGE_FILE_WARN_BYTES, LargeFileVerdict, LfsInstallOutcome,
    LfsState, LfsTrackOutcome, Repository, RepositoryOptions, command_log, lfs_pattern_for,
    lfs_tool_installed,
};
use lycoris_testkit::{TestRepo, ToolPath};

const MIB: u64 = 1024 * 1024;

/// Opens `repo` with `tools` as the whole `PATH` of every git command.
fn open_with(repo: &TestRepo, tools: &ToolPath) -> Repository {
    Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: env_with(repo, tools),
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}

fn env_with(repo: &TestRepo, tools: &ToolPath) -> GitEnv {
    GitEnv::hermetic(repo.home()).with_var("PATH", tools.path_var())
}

/// Creates `path` in the working tree as a sparse file of `len` bytes.
fn sparse(repo: &TestRepo, path: &str, len: u64) {
    let full = repo.path().join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::File::create(full).unwrap().set_len(len).unwrap();
}

/// The command lines recorded since `since` that run `git lfs` or `git-lfs`.
fn lfs_commands_since(since: u64) -> Vec<String> {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since)
        .map(|entry| entry.line)
        .filter(|line| line.contains(" lfs ") || line.contains("git-lfs"))
        .collect()
}

fn hook(repo: &TestRepo) -> std::path::PathBuf {
    repo.path().join(".git/hooks/pre-push")
}

#[test]
fn a_repository_without_the_filter_runs_no_lfs_process() {
    let repo = TestRepo::script("write .gitattributes *.txt text\nwrite a.txt one\ncommit first");
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);
    let since = command_log().recorded();

    let state = engine.lfs_state().unwrap();

    assert_eq!(state, LfsState::default());
    assert!(!state.tool_missing() && !state.needs_install());
    assert_eq!(
        lfs_commands_since(since),
        Vec::<String>::new(),
        "the tool is not probed when no attribute file names the filter"
    );
    assert_eq!(
        command_log().recorded(),
        since,
        "the answer comes from files alone"
    );
}

#[test]
fn the_filter_is_found_wherever_git_reads_attributes() {
    let line = "*.psd filter=lfs diff=lfs merge=lfs -text";
    let top = TestRepo::script(&format!("write .gitattributes {line}\ncommit first"));
    assert!(top.path().join(".gitattributes").exists());
    let nested = TestRepo::script(&format!(
        "write a.txt one\nwrite art/deep/.gitattributes {line}\ncommit first"
    ));
    let info = TestRepo::script("write a.txt one\ncommit first");
    std::fs::create_dir_all(info.path().join(".git/info")).unwrap();
    std::fs::write(info.path().join(".git/info/attributes"), line).unwrap();
    let commented = TestRepo::script(&format!(
        "write .gitattributes # {line}\nappend .gitattributes *.psd -filter\ncommit first"
    ));
    let tools = ToolPath::without_git_lfs();

    assert!(open_with(&top, &tools).uses_lfs().unwrap());
    assert!(open_with(&nested, &tools).uses_lfs().unwrap());
    assert!(open_with(&info, &tools).uses_lfs().unwrap());
    assert!(
        !open_with(&commented, &tools).uses_lfs().unwrap(),
        "a comment and an unset filter do not count"
    );
}

#[test]
fn a_missing_tool_is_a_state_not_an_error() {
    let repo = TestRepo::script("write .gitattributes *.bin filter=lfs\ncommit first");
    let tools = ToolPath::without_git_lfs();
    let engine = open_with(&repo, &tools);

    assert!(!lfs_tool_installed(engine.env()).unwrap());
    let state = engine.lfs_state().unwrap();

    assert_eq!(
        state,
        LfsState {
            uses_lfs: true,
            tool_installed: false,
            hooks_installed: false,
        }
    );
    assert!(state.tool_missing());
    assert!(!state.needs_install(), "nothing to set up without the tool");
    assert_eq!(
        engine.lfs_install().unwrap(),
        LfsInstallOutcome::ToolMissing
    );
    assert!(!hook(&repo).exists(), "nothing was written");
}

#[test]
fn install_sets_up_the_hook_and_the_filter_in_the_repository_only() {
    let repo = TestRepo::script("write .gitattributes *.bin filter=lfs\ncommit first");
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);
    let before = engine.lfs_state().unwrap();
    assert_eq!(
        before,
        LfsState {
            uses_lfs: true,
            tool_installed: true,
            hooks_installed: false,
        }
    );
    assert!(before.needs_install());
    let since = command_log().recorded();

    assert_eq!(engine.lfs_install().unwrap(), LfsInstallOutcome::Installed);

    assert_eq!(
        lfs_commands_since(since),
        ["git lfs version", "git lfs install --local"],
        "exactly the probe and the local install ran"
    );
    let hook_text = std::fs::read_to_string(hook(&repo)).unwrap();
    assert!(hook_text.contains("git lfs pre-push"), "{hook_text}");
    assert_eq!(
        repo.git(&["config", "--local", "--get", "filter.lfs.clean"])
            .trim(),
        "git-lfs clean -- %f"
    );
    assert!(
        !repo
            .git_output(&["config", "--global", "--get", "filter.lfs.clean"])
            .status
            .success(),
        "the global configuration is untouched"
    );
    let after = engine.lfs_state().unwrap();
    assert!(after.hooks_installed, "read afresh, without reopening");
    assert!(!after.needs_install());
}

#[test]
fn install_keeps_a_hook_of_the_users_own() {
    let repo = TestRepo::script("write .gitattributes *.bin filter=lfs\ncommit first");
    let own = "#!/bin/sh\necho mine\n";
    std::fs::create_dir_all(hook(&repo).parent().unwrap()).unwrap();
    std::fs::write(hook(&repo), own).unwrap();
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);

    let outcome = engine.lfs_install().unwrap();

    let LfsInstallOutcome::HookInTheWay { message } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        message
            .to_string()
            .starts_with("Hook already exists: pre-push"),
        "{message}"
    );
    assert_eq!(std::fs::read_to_string(hook(&repo)).unwrap(), own);
    assert!(engine.lfs_state().unwrap().needs_install());
}

#[test]
fn a_hook_without_the_filter_is_not_set_up() {
    let repo = TestRepo::script("write .gitattributes *.bin filter=lfs\ncommit first");
    std::fs::create_dir_all(hook(&repo).parent().unwrap()).unwrap();
    std::fs::write(hook(&repo), "#!/bin/sh\ngit lfs pre-push \"$@\"\n").unwrap();
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);

    assert!(
        !engine.lfs_state().unwrap().hooks_installed,
        "the hook alone commits files whole"
    );

    repo.git(&["config", "filter.lfs.clean", "git-lfs clean -- %f"]);
    assert!(engine.lfs_state().unwrap().hooks_installed);

    repo.git(&["config", "core.hooksPath", "elsewhere"]);
    assert!(
        !engine.lfs_state().unwrap().hooks_installed,
        "git would run the hooks in core.hooksPath, where there is none"
    );
}

#[test]
fn large_files_are_the_big_ones_with_their_lfs_coverage() {
    let repo = TestRepo::script(
        "write .gitattributes *.psd filter=lfs diff=lfs merge=lfs -text
         write a.txt one
         commit first
         mkdir dir
         symlink a.txt link",
    );
    sparse(&repo, "over.bin", GITHUB_FILE_LIMIT_BYTES + 1);
    sparse(&repo, "exact.bin", GITHUB_FILE_LIMIT_BYTES);
    sparse(&repo, "art/cover.psd", 101 * MIB);
    sparse(&repo, "warn.bin", LARGE_FILE_WARN_BYTES);
    sparse(&repo, "small.bin", LARGE_FILE_WARN_BYTES - 1);
    let tools = ToolPath::without_git_lfs();
    let engine = open_with(&repo, &tools);

    let since = command_log().recorded();
    let small = engine
        .large_files(&["a.txt".into(), "small.bin".into(), "gone".into()])
        .unwrap();
    assert_eq!(small, []);
    assert_eq!(
        command_log().recorded(),
        since,
        "no process when nothing is large"
    );

    let large = engine
        .large_files(&[
            "warn.bin".into(),
            "a.txt".into(),
            "art/cover.psd".into(),
            "dir".into(),
            "link".into(),
            "gone".into(),
            "exact.bin".into(),
            "small.bin".into(),
            "over.bin".into(),
        ])
        .unwrap();

    let seen: Vec<(String, u64, LargeFileVerdict)> = large
        .iter()
        .map(|file| (file.path.to_string(), file.size, file.verdict()))
        .collect();
    assert_eq!(
        seen,
        [
            (
                "warn.bin".to_owned(),
                LARGE_FILE_WARN_BYTES,
                LargeFileVerdict::Large
            ),
            (
                "art/cover.psd".to_owned(),
                101 * MIB,
                LargeFileVerdict::Tracked
            ),
            (
                "exact.bin".to_owned(),
                GITHUB_FILE_LIMIT_BYTES,
                LargeFileVerdict::Large
            ),
            (
                "over.bin".to_owned(),
                GITHUB_FILE_LIMIT_BYTES + 1,
                LargeFileVerdict::TooLarge
            ),
        ],
        "in the order asked; small, missing, directory and symlink left out"
    );
    assert_eq!(
        command_log().recorded(),
        since + 1,
        "one check-attr for all of them"
    );
    // git agrees about the attribute.
    assert_eq!(
        repo.git(&["check-attr", "filter", "art/cover.psd", "over.bin"]),
        "art/cover.psd: filter: lfs\nover.bin: filter: unspecified\n"
    );
}

#[test]
fn tracking_a_staged_file_turns_it_into_a_pointer() {
    let repo = TestRepo::script("write a.txt one\nprintf .gitattributes *.txt text\ncommit first");
    let size = LARGE_FILE_WARN_BYTES + 1;
    sparse(&repo, "data/mid.bin", size);
    repo.git(&["add", "--", "data/mid.bin"]);
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);
    let path: &bstr::BStr = "data/mid.bin".into();
    assert_eq!(
        engine.large_files(&[path]).unwrap()[0].verdict(),
        LargeFileVerdict::Large
    );
    let pattern = lfs_pattern_for(path);
    assert_eq!(pattern, "*.bin");

    let outcome = engine.lfs_track(pattern.as_ref(), &[path]).unwrap();

    assert_eq!(outcome, LfsTrackOutcome::Tracked);
    assert_eq!(
        std::fs::read_to_string(repo.path().join(".gitattributes")).unwrap(),
        "*.txt text\n*.bin filter=lfs diff=lfs merge=lfs -text\n",
        "the line is appended after the existing text, which gets its newline"
    );
    assert!(
        hook(&repo).exists(),
        "the repository was set up for LFS first"
    );
    let staged = repo.git(&["cat-file", "-p", ":data/mid.bin"]);
    assert!(
        staged.starts_with("version https://git-lfs.github.com/spec/v1\noid sha256:"),
        "{staged}"
    );
    assert!(staged.ends_with(&format!("size {size}\n")), "{staged}");
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        ".gitattributes\ndata/mid.bin\n",
        "the attribute file is staged with it"
    );
    assert_eq!(
        std::fs::metadata(repo.path().join("data/mid.bin"))
            .unwrap()
            .len(),
        size,
        "the working tree keeps the file"
    );
    assert_eq!(
        engine.large_files(&[path]).unwrap(),
        [],
        "the commit holds a pointer now, which is not large"
    );

    // Tracking the same pattern again adds no second line.
    assert_eq!(
        engine.lfs_track(pattern.as_ref(), &[]).unwrap(),
        LfsTrackOutcome::Tracked
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join(".gitattributes"))
            .unwrap()
            .matches("*.bin")
            .count(),
        1
    );
}

#[test]
fn a_file_staged_whole_is_not_covered_by_an_attribute_added_later() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    sparse(&repo, "mid.bin", LARGE_FILE_WARN_BYTES);
    repo.git(&["add", "--", "mid.bin"]);
    repo.write(".gitattributes", "*.bin filter=lfs");
    let tools = ToolPath::without_git_lfs();
    let engine = open_with(&repo, &tools);

    let large = engine.large_files(&["mid.bin".into()]).unwrap();

    assert!(
        !large[0].lfs_tracked,
        "the commit would hold the whole file whatever the attribute says now"
    );
}

#[test]
fn tracking_without_the_tool_changes_nothing() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let tools = ToolPath::without_git_lfs();
    let engine = open_with(&repo, &tools);

    let outcome = engine.lfs_track("*.bin".into(), &[]).unwrap();

    assert_eq!(outcome, LfsTrackOutcome::ToolMissing);
    assert!(!Path::new(&repo.path().join(".gitattributes")).exists());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn tracking_is_refused_when_lfs_cannot_be_set_up() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::create_dir_all(hook(&repo).parent().unwrap()).unwrap();
    std::fs::write(hook(&repo), "#!/bin/sh\necho mine\n").unwrap();
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);

    let outcome = engine.lfs_track("*.bin".into(), &[]).unwrap();

    assert!(
        matches!(
            outcome,
            LfsTrackOutcome::NotInstalled(LfsInstallOutcome::HookInTheWay { .. })
        ),
        "{outcome:?}"
    );
    assert!(!repo.path().join(".gitattributes").exists());
}

/// The guard is about what the commit will hold, which is the staged blob.
/// A file staged small and grown since is not large; one staged large and shrunk or deleted
/// since still is.
#[test]
fn the_large_file_guard_measures_the_staged_blob_not_the_working_file() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let over = GITHUB_FILE_LIMIT_BYTES + 1;
    repo.write("grown.bin", "small");
    sparse(&repo, "shrunk.bin", over);
    sparse(&repo, "deleted.bin", LARGE_FILE_WARN_BYTES);
    repo.git(&["add", "--", "grown.bin", "shrunk.bin", "deleted.bin"]);
    // After staging: the working files change, the index does not.
    sparse(&repo, "grown.bin", over);
    repo.write("shrunk.bin", "tiny");
    std::fs::remove_file(repo.path().join("deleted.bin")).unwrap();
    let tools = ToolPath::without_git_lfs();
    let engine = open_with(&repo, &tools);
    let since = command_log().recorded();

    let large = engine
        .large_files(&[
            "grown.bin".into(),
            "shrunk.bin".into(),
            "deleted.bin".into(),
        ])
        .unwrap();

    let seen: Vec<(String, u64, LargeFileVerdict)> = large
        .iter()
        .map(|file| (file.path.to_string(), file.size, file.verdict()))
        .collect();
    assert_eq!(
        seen,
        [
            ("shrunk.bin".to_owned(), over, LargeFileVerdict::TooLarge),
            (
                "deleted.bin".to_owned(),
                LARGE_FILE_WARN_BYTES,
                LargeFileVerdict::Large
            ),
        ],
        "sizes are the staged blobs'"
    );
    // git agrees about what is staged.
    assert_eq!(
        repo.git(&["cat-file", "-s", ":shrunk.bin"]).trim(),
        over.to_string()
    );
    assert_eq!(repo.git(&["cat-file", "-s", ":grown.bin"]).trim(), "5");
    assert_eq!(
        command_log().recorded(),
        since,
        "staged sizes are read in process"
    );
}

/// Only the new line is staged. An edit the user left unstaged in
/// `.gitattributes` stays unstaged.
#[test]
fn tracking_leaves_other_gitattributes_edits_unstaged() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.write(".gitattributes", "*.txt text\n");
    repo.git(&["add", "--", ".gitattributes"]);
    repo.git(&["commit", "-q", "-m", "attributes"]);
    // The user's own edit, not staged.
    repo.write(".gitattributes", "*.md text\n*.txt text\n");
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);
    let line = "*.bin filter=lfs diff=lfs merge=lfs -text\n";

    let outcome = engine.lfs_track("*.bin".into(), &[]).unwrap();

    assert_eq!(outcome, LfsTrackOutcome::Tracked);
    assert_eq!(
        std::fs::read_to_string(repo.path().join(".gitattributes")).unwrap(),
        format!("*.md text\n*.txt text\n{line}"),
        "the working file keeps the edit and gets the line"
    );
    assert_eq!(
        repo.git(&["cat-file", "-p", ":.gitattributes"]),
        format!("*.txt text\n{line}"),
        "the staged file is what was staged plus the line"
    );
    let unstaged = repo.git(&["diff", "--", ".gitattributes"]);
    assert!(unstaged.contains("+*.md text"), "{unstaged}");
    assert!(
        !unstaged.contains("+*.bin"),
        "the LFS line is staged, not a pending change: {unstaged}"
    );

    // A second pattern goes on top of the staged text again, and the same one adds nothing.
    engine.lfs_track("*.psd".into(), &[]).unwrap();
    engine.lfs_track("*.bin".into(), &[]).unwrap();
    assert_eq!(
        repo.git(&["cat-file", "-p", ":.gitattributes"]),
        format!("*.txt text\n{line}*.psd filter=lfs diff=lfs merge=lfs -text\n"),
    );
}

/// An attribute file that was never staged is not staged whole either.
#[test]
fn tracking_stages_only_its_line_of_an_untracked_attribute_file() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.write(".gitattributes", "*.md text\n");
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);

    engine.lfs_track("*.bin".into(), &[]).unwrap();

    assert_eq!(
        repo.git(&["cat-file", "-p", ":.gitattributes"]),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join(".gitattributes")).unwrap(),
        "*.md text\n*.bin filter=lfs diff=lfs merge=lfs -text\n"
    );
}

/// A CRLF attribute file stays CRLF, in the working tree and staged, and
/// git reads the new line's attributes without a stray carriage return.
#[test]
fn tracking_keeps_a_crlf_attribute_file_crlf() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::write(repo.path().join(".gitattributes"), "*.txt text\r\n").unwrap();
    repo.git(&["add", "--", ".gitattributes"]);
    repo.git(&["commit", "-q", "-m", "attributes"]);
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);
    let expected = "*.txt text\r\n*.bin filter=lfs diff=lfs merge=lfs -text\r\n";

    engine.lfs_track("*.bin".into(), &[]).unwrap();

    assert_eq!(
        std::fs::read_to_string(repo.path().join(".gitattributes")).unwrap(),
        expected
    );
    assert_eq!(repo.git(&["cat-file", "-p", ":.gitattributes"]), expected);
    assert_eq!(
        repo.git(&["check-attr", "filter", "text", "--", "x.bin"]),
        "x.bin: filter: lfs\nx.bin: text: unset\n"
    );
}

/// Git reads no attributes through a symbolic link, so tracking through
/// one would do nothing; it is refused, and the link is never replaced by a file.
#[test]
fn tracking_never_replaces_a_linked_attribute_file() {
    let repo = TestRepo::script("write shared.attributes *.txt text\ncommit first");
    std::os::unix::fs::symlink("shared.attributes", repo.path().join(".gitattributes")).unwrap();
    let target = std::fs::read_to_string(repo.path().join("shared.attributes")).unwrap();
    let status = repo.git(&["status", "--porcelain"]);
    let tools = ToolPath::with_fake_git_lfs();
    let engine = open_with(&repo, &tools);

    let result = engine.lfs_track("*.bin".into(), &[]);

    let error = result.expect_err("refused");
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert!(
        std::fs::symlink_metadata(repo.path().join(".gitattributes"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "still a link"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("shared.attributes")).unwrap(),
        target
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert!(!hook(&repo).exists(), "nothing was set up either");
}
