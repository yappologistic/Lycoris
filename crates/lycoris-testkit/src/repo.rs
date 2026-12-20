//! `TestRepo`: a git repository in a temporary directory, built from a short script.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, io::Write as _};

use tempfile::TempDir;

use crate::env::{self, EPOCH, GLOBAL_CONFIG, Home};
use crate::script;

/// A git repository in a temporary directory, deleted on drop.
///
/// The directory holds the repository (`path()`) and a fixture home (`home()`) whose
/// `.gitconfig` is the only global configuration git sees. Every git invocation runs with the
/// hermetic environment of this crate and the next tick of the repository's clock (one minute
/// per invocation from [`EPOCH`](crate::EPOCH)), so the same script always produces the same
/// commit ids.
///
/// All methods panic with git's output when a command fails unexpectedly: a broken fixture
/// should fail the test loudly, at the line that broke.
#[derive(Debug)]
pub struct TestRepo {
    root: PathBuf,
    home: PathBuf,
    clock: AtomicU64,
    _dir: TempDir,
}

impl TestRepo {
    /// An empty, non-bare repository on the unborn branch `main`.
    pub fn new() -> TestRepo {
        let repo = TestRepo::empty_dir();
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    /// A bare repository (a remote for push and fetch tests), default branch `main`.
    pub fn new_bare() -> TestRepo {
        let repo = TestRepo::empty_dir();
        repo.git(&["init", "-q", "--bare", "-b", "main"]);
        repo
    }

    /// A new repository built by running `script` (see the crate docs for the commands).
    pub fn script(script: &str) -> TestRepo {
        let repo = TestRepo::new();
        repo.run(script);
        repo
    }

    /// A clone of `origin` (non-bare, remote `origin`) in its own temporary directory.
    pub fn clone_of(origin: &TestRepo) -> TestRepo {
        let repo = TestRepo::empty_dir();
        let source = origin.path().to_string_lossy().into_owned();
        repo.git(&["clone", "-q", &source, "."]);
        repo
    }

    /// Runs more script lines in this repository.
    pub fn run(&self, script: &str) {
        script::run(self, script);
    }

    /// The repository's working directory (the git dir itself for a bare repository), canonical.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The fixture home: `HOME`, and the directory holding the global `.gitconfig`. Pass it to
    /// `GitEnv::hermetic` so the engine under test sees the same configuration as the fixture.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Runs git with `args` in the repository, panics unless it succeeds, and returns stdout.
    pub fn git(&self, args: &[&str]) -> String {
        let output = self.git_output(args);
        expect_success(args, &output);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Runs git with `args`, feeding `stdin`; panics unless it succeeds and returns stdout.
    pub fn git_with_stdin(&self, args: &[&str], stdin: &[u8]) -> String {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("cannot run git {}: {error}", args.join(" ")));
        // Write from another thread: git may fill its stdout pipe before reading all of stdin.
        let mut pipe = child.stdin.take().expect("stdin is piped");
        let input = stdin.to_vec();
        let writer = std::thread::spawn(move || pipe.write_all(&input));
        let output = child
            .wait_with_output()
            .unwrap_or_else(|error| panic!("git {} failed to run: {error}", args.join(" ")));
        writer
            .join()
            .expect("stdin writer panicked")
            .unwrap_or_else(|error| {
                panic!("cannot write stdin of git {}: {error}", args.join(" "))
            });
        expect_success(args, &output);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Runs git with `args` and returns its raw output whatever the exit status (for commands
    /// expected to fail, such as a conflicting merge).
    pub fn git_output(&self, args: &[&str]) -> Output {
        self.command(args)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {}: {error}", args.join(" ")))
    }

    /// Writes `contents` to `path` (relative to the repository), creating parent directories.
    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        let path = self.root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|error| panic!("cannot create {}: {error}", parent.display()));
        }
        fs::write(&path, contents)
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
    }

    /// Reads `path` (relative to the repository).
    pub fn read(&self, path: &str) -> Vec<u8> {
        let path = self.root.join(path);
        fs::read(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
    }

    /// The full object id `rev` resolves to.
    pub fn rev_parse(&self, rev: &str) -> String {
        self.git(&["rev-parse", "--verify", "--end-of-options", rev])
            .trim()
            .to_owned()
    }

    fn empty_dir() -> TestRepo {
        let dir = tempfile::Builder::new()
            .prefix("lycoris-test-")
            .tempdir()
            .unwrap_or_else(|error| panic!("cannot create a temporary directory: {error}"));
        let base = fs::canonicalize(dir.path())
            .unwrap_or_else(|error| panic!("cannot resolve {}: {error}", dir.path().display()));
        let root = base.join("repo");
        let home = base.join("home");
        for path in [&root, &home] {
            fs::create_dir(path)
                .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        }
        fs::write(home.join(".gitconfig"), GLOBAL_CONFIG)
            .unwrap_or_else(|error| panic!("cannot write the fixture git config: {error}"));
        TestRepo {
            root,
            home,
            clock: AtomicU64::new(0),
            _dir: dir,
        }
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut command = env::git(
            &self.root,
            Home::Fixture(&self.home),
            EPOCH + tick * 60,
            self.root.parent(),
        );
        command.args(args);
        command
    }
}

impl Default for TestRepo {
    fn default() -> Self {
        TestRepo::new()
    }
}

fn expect_success(args: &[&str], output: &Output) {
    assert!(
        output.status.success(),
        "git {} failed ({}):\n{}{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
