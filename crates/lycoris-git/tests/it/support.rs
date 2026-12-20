//! Helpers shared by the integration tests.

use lycoris_git::{GitEnv, Repository, RepositoryOptions};
use lycoris_testkit::TestRepo;

/// The hermetic environment matching `repo`'s fixture configuration.
pub(crate) fn env(repo: &TestRepo) -> GitEnv {
    GitEnv::hermetic(repo.home())
}

/// Opens `repo` with the hermetic environment.
pub(crate) fn open(repo: &TestRepo) -> Repository {
    Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: env(repo),
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}
