//! The directories git ignores as a whole, as the watcher asks for them.

use std::collections::HashSet;
use std::path::PathBuf;

use lycoris_git::{GitError, Interrupt, ignored_dirs};
use lycoris_testkit::TestRepo;

use crate::support::env;

#[test]
fn lists_wholly_ignored_directories_only() {
    let repo = TestRepo::script(
        "write .gitignore target/\\nnode_modules/\\n*.log\\nbuild/
         write src/main.rs fn main() {}
         write build/kept.txt tracked despite the rule
         commit first
         git add -f build/kept.txt
         git commit -q -m force
         write target/debug/app binary
         write web/node_modules/pkg/index.js x
         write web/app.js untracked, not ignored
         write debug.log ignored file, not a directory
         write build/out.o object",
    );
    let found = ignored_dirs(repo.path(), &env(&repo), &Interrupt::new()).unwrap();
    let expected: HashSet<PathBuf> = ["target", "web/node_modules"]
        .into_iter()
        .map(|dir| repo.path().join(dir))
        .collect();
    // `build/` holds a tracked file, so git lists only its ignored file inside it.
    assert_eq!(found, expected);
}

#[test]
fn paths_are_relative_to_the_directory_asked_about() {
    let repo = TestRepo::script(
        "write .gitignore cache/
         write sub/cache/x one
         write sub/a.txt two
         commit first",
    );
    let sub = repo.path().join("sub");
    let found = ignored_dirs(&sub, &env(&repo), &Interrupt::new()).unwrap();
    assert_eq!(found, HashSet::from([sub.join("cache")]));
}

#[test]
fn an_interrupted_read_is_cancelled() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    assert!(matches!(
        ignored_dirs(repo.path(), &env(&repo), &interrupt),
        Err(GitError::Cancelled { .. })
    ));
}
