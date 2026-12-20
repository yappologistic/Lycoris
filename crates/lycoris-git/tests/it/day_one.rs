//! What a developer meets on the first day: a repository without a commit yet, a conflict in
//! the way, no name to commit with, their own git configuration, a host under another name,
//! no network, a branch name that needs another branch's name as its folder. A write that
//! cannot run says why in plain words and changes nothing.

use bstr::BString;
use lycoris_git::{
    CarryChanges, CheckoutTarget, CommitOutcome, CommitRequest, ExitCode, FetchRequest, GitEnv,
    GitError, IntegrationOutcome, Interrupt, MergeRequest, NewTag, Oid, PullMode, PullOutcome,
    PullRequest, PushOutcome, PushRequest, RefError, Repository, RepositoryOptions, WorktreeBranch,
};
use lycoris_testkit::{TestRepo, porcelain_status};

use crate::sequencer::{DIVERGED, unmerged};
use crate::support::{env, open};

/// A repository with no commit, one staged file and one untracked file.
fn before_the_first_commit() -> TestRepo {
    let repo = TestRepo::new();
    repo.run(
        "write staged.txt one
         add staged.txt
         write loose.txt two",
    );
    repo
}

/// The sentence a refused write carries; panics on any other result.
fn refusal<T: std::fmt::Debug>(result: Result<T, GitError>) -> String {
    match result {
        Err(GitError::Refused { reason }) => reason,
        other => panic!("expected a refusal with a reason, got {other:?}"),
    }
}

#[test]
fn stashing_before_the_first_commit_is_refused_with_the_reason() {
    let repo = before_the_first_commit();
    let engine = open(&repo);
    let before = porcelain_status(repo.path());

    // git itself exits 128 here and, under `--quiet`, prints nothing at all.
    for reason in [
        refusal(engine.stash_push(None, true)),
        refusal(engine.stash_push(Some("wip"), false)),
        refusal(engine.stash_paths(None, &[BString::from("loose.txt")])),
        refusal(engine.stash_staged(None)),
    ] {
        assert!(reason.contains("no commits yet"), "{reason}");
        assert!(reason.contains("first commit"), "{reason}");
    }

    assert_eq!(porcelain_status(repo.path()), before);
    assert_eq!(engine.stashes().unwrap(), []);
    assert_eq!(repo.read("loose.txt"), b"two\n");
}

#[test]
fn stashing_works_from_the_first_commit_on() {
    let repo = before_the_first_commit();
    repo.run("commit first\nwrite staged.txt changed\nwrite new.txt untracked");
    let engine = open(&repo);

    let stash = engine.stash_push(None, true).unwrap();

    assert!(stash.is_some());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_new_branch_before_the_first_commit_is_refused_with_the_reason() {
    let repo = before_the_first_commit();
    let engine = open(&repo);

    let error = engine.create_branch("topic", None).unwrap_err();

    let RefError::Git(GitError::Refused { reason }) = &error else {
        panic!("expected a refusal with a reason, got {error:?}");
    };
    assert!(reason.contains("no commits yet"), "{reason}");
    // Nothing was created, and the name checks still come first.
    assert_eq!(repo.git(&["for-each-ref"]), "");
    assert!(matches!(
        engine.create_branch("bad name", None),
        Err(RefError::InvalidName { .. })
    ));
}

/// A bare remote named `origin` for `repo`.
fn with_origin(repo: &TestRepo) -> TestRepo {
    let origin = TestRepo::new_bare();
    repo.git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    origin
}

fn push(repo: &TestRepo, request: &PushRequest) -> Result<PushOutcome, GitError> {
    open(repo).push(request, &env(repo), |_| {}, &Interrupt::new())
}

#[test]
fn pushing_a_branch_without_a_commit_is_a_failure_not_a_hook_refusal() {
    let repo = before_the_first_commit();
    let origin = with_origin(&repo);

    let result = push(
        &repo,
        &PushRequest {
            remote: "origin".into(),
            branch: Some("main".into()),
            set_upstream: true,
            ..PushRequest::default()
        },
    );

    // No hook ran: offering "Push without hooks" would be a lie. git's own words reach the
    // user instead.
    let Err(GitError::Failed { stderr, .. }) = &result else {
        panic!("expected git's failure, got {result:?}");
    };
    assert!(stderr.contains("src refspec refs/heads/main does not match any"));
    assert_eq!(origin.git(&["for-each-ref"]), "");
}

#[test]
fn pushing_a_tag_that_is_gone_is_a_failure_not_a_hook_refusal() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let origin = with_origin(&repo);

    let result = push(
        &repo,
        &PushRequest {
            remote: "origin".into(),
            tags: vec!["v1".into()],
            ..PushRequest::default()
        },
    );

    let Err(GitError::Failed { stderr, .. }) = &result else {
        panic!("expected git's failure, got {result:?}");
    };
    assert!(stderr.contains("src refspec refs/tags/v1 does not match any"));
    assert_eq!(origin.git(&["for-each-ref"]), "");
}

#[test]
fn stashing_with_unresolved_conflicts_is_refused_with_the_reason() {
    let repo = TestRepo::script(DIVERGED);
    let engine = open(&repo);
    let merge = engine
        .merge(&MergeRequest {
            theirs: "topic".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    assert!(
        matches!(&merge, IntegrationOutcome::Stopped { conflicts, .. } if conflicts == &["f.txt"]),
        "{merge:?}"
    );
    repo.write("h.txt", "edited beside the conflict\n");
    let before = porcelain_status(repo.path());

    // git says only "error: could not write index" here.
    for reason in [
        refusal(engine.stash_push(None, true)),
        refusal(engine.stash_paths(None, &[BString::from("h.txt")])),
    ] {
        assert!(reason.contains("unresolved conflicts"), "{reason}");
    }

    assert_eq!(porcelain_status(repo.path()), before);
    assert_eq!(engine.stashes().unwrap(), []);
    assert_eq!(unmerged(&repo), ["f.txt"]);
}

/// `repo` opened as on a machine where nobody has told git a name or an email, with git's
/// guess from the user and host names switched off so every machine answers alike.
fn without_an_identity(repo: &TestRepo) -> Repository {
    let env = [
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ]
    .into_iter()
    .fold(env(repo), GitEnv::without_var)
    .with_config("user.useConfigOnly", "true");
    Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env,
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn committing_without_a_name_and_email_says_where_to_set_them() {
    let repo = before_the_first_commit();
    let engine = without_an_identity(&repo);
    let before = porcelain_status(repo.path());

    // git answers with "*** Please tell me who you are." and two commands to run.
    let reason = refusal(engine.create_commit(&CommitRequest {
        message: "first".into(),
        ..CommitRequest::default()
    }));

    assert!(reason.contains("name and email"), "{reason}");
    assert!(reason.contains("Settings"), "{reason}");
    assert!(
        !reason.contains("git config"),
        "no commands to run: {reason}"
    );
    assert_eq!(porcelain_status(repo.path()), before, "still staged");
    assert_eq!(repo.git(&["for-each-ref"]), "", "no commit was made");

    // The same commit goes through once git knows who commits.
    repo.git(&["config", "user.name", "Ada"]);
    repo.git(&["config", "user.email", "ada@example.com"]);
    let outcome = without_an_identity(&repo)
        .create_commit(&CommitRequest {
            message: "first".into(),
            ..CommitRequest::default()
        })
        .unwrap();
    assert!(
        matches!(outcome, CommitOutcome::Committed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        repo.git(&["log", "--format=%an <%ae> %s"]),
        "Ada <ada@example.com> first\n"
    );
}

/// A remote copied from the browser with `www` is still a github.com repository: taken as a
/// host of its own, no signed-in account would match it and the repository would show no pull
/// requests or issues.
#[test]
fn a_remote_on_www_github_com_is_a_github_com_repository() {
    for url in [
        "https://www.github.com/octo/hello.git",
        "https://WWW.GitHub.com/octo/hello",
        "git@www.github.com:octo/hello.git",
    ] {
        let repo = lycoris_git::parse_remote_url(url.into());
        let repo = repo.unwrap_or_else(|| panic!("{url} names a repository"));
        assert_eq!(
            (repo.host.as_str(), repo.owner.as_str(), repo.name.as_str()),
            ("github.com", "octo", "hello"),
            "{url}"
        );
    }
    // Another server whose name merely starts alike stays its own host.
    let other =
        lycoris_git::parse_remote_url("https://www.github.com.example.org/octo/hello".into());
    assert_eq!(
        other.map(|repo| repo.host),
        Some("www.github.com.example.org".to_owned())
    );
}

/// With `merge.ff = only` in their configuration, someone whose branch and its upstream both
/// gained commits is asked how to join them, answers "merge", and must get the merge: git
/// would refuse it as "not possible to fast-forward", which reads as the same question again.
#[test]
fn a_merge_pull_merges_even_when_merges_are_configured_fast_forward_only() {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", origin.path().to_str().unwrap(), "main"]);
    let clone = TestRepo::clone_of(&origin);
    seed.run("write theirs.txt theirs\ncommit theirs");
    seed.git(&["push", "-q", origin.path().to_str().unwrap(), "main"]);
    clone.run("write ours.txt ours\ncommit ours");
    clone.git(&["config", "merge.ff", "only"]);
    let pull = |mode| {
        open(&clone)
            .pull(
                &PullRequest { mode },
                &env(&clone),
                |_| {},
                &Interrupt::new(),
            )
            .unwrap()
    };

    // Left to the configuration, the pull stops for the decision and changes nothing.
    let ours = clone.rev_parse("HEAD");
    assert_eq!(pull(PullMode::Configured), PullOutcome::Diverged);
    assert_eq!(clone.rev_parse("HEAD"), ours);

    assert_eq!(pull(PullMode::Merge), PullOutcome::Merged { commits: 1 });
    assert_eq!(clone.rev_parse("HEAD^1"), ours);
    assert_eq!(clone.rev_parse("HEAD^2"), seed.rev_parse("main"));

    // A pull that can fast-forward still does: no merge commit nobody needed.
    clone.git(&["push", "-q", "origin", "main"]);
    let other = TestRepo::clone_of(&origin);
    other.run("write more.txt more\ncommit more");
    other.git(&["push", "-q", "origin", "main"]);
    assert_eq!(
        pull(PullMode::Merge),
        PullOutcome::FastForwarded { commits: 1 }
    );
    assert_eq!(clone.rev_parse("HEAD"), other.rev_parse("main"));
}

/// git's failure for a fetch that printed `stderr`.
fn failed(stderr: &str) -> GitError {
    GitError::Failed {
        command: "git fetch".to_owned(),
        status: ExitCode::Code(128),
        stderr: stderr.to_owned(),
    }
}

/// Without a network every fetch, pull, push and clone fails with git's, curl's or ssh's own
/// sentence. The server they could not reach is read out of each, so the app can say
/// "couldn't reach github.com" instead of a command line.
#[test]
fn a_server_that_cannot_be_reached_is_named() {
    for (stderr, host) in [
        (
            "fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: github.com",
            "github.com",
        ),
        (
            "ssh: Could not resolve hostname github.com: Temporary failure in name resolution\n\
             fatal: Could not read from remote repository.",
            "github.com",
        ),
        (
            "fatal: unable to access 'https://ghe.example.com/o/r.git/': Failed to connect to \
             ghe.example.com port 443 after 21 ms: Couldn't connect to server",
            "ghe.example.com",
        ),
        (
            "fatal: unable to access 'https://ghe.example.com:8443/o/r.git/': Failed to connect \
             to ghe.example.com:8443 after 0 ms: Could not connect to server",
            "ghe.example.com",
        ),
        (
            "ssh: connect to host github.com port 22: Network is unreachable\n\
             fatal: Could not read from remote repository.",
            "github.com",
        ),
        (
            "error: could not fetch origin\n\
             fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: github.com",
            "github.com",
        ),
    ] {
        assert_eq!(
            lycoris_git::unreachable_host(&failed(stderr)).as_deref(),
            Some(host),
            "{stderr}"
        );
    }
    // A server that answered was reached, whatever it said.
    for stderr in [
        "remote: Repository not found.\nfatal: repository 'https://github.com/o/r.git/' not found",
        "fatal: unable to access 'https://github.com/o/r.git/': The requested URL returned error: 403",
        "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
        "fatal: '/srv/git/gone.git' does not appear to be a git repository",
    ] {
        assert_eq!(
            lycoris_git::unreachable_host(&failed(stderr)),
            None,
            "{stderr}"
        );
    }
    assert_eq!(
        lycoris_git::unreachable_host(&GitError::Refused {
            reason: "Failed to connect to nothing".to_owned()
        }),
        None,
        "only git's own failure is read"
    );

    // The installed git and curl, against an address where nothing listens.
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["remote", "add", "origin", "https://127.0.0.1:1/o/r.git"]);
    let error = open(&repo)
        .fetch(&FetchRequest::all(), &env(&repo), |_| {}, &Interrupt::new())
        .expect_err("nothing listens on port 1");
    assert_eq!(
        lycoris_git::unreachable_host(&error).as_deref(),
        Some("127.0.0.1"),
        "{error}"
    );
}

/// Someone stuck in a conflicted merge reaches for another branch. git's answer ends in
/// "Consider "git merge --quit" or "git worktree add""; the refusal says what to do instead.
#[test]
fn switching_branches_during_a_merge_is_refused_with_the_reason() {
    let repo = TestRepo::script(DIVERGED);
    let engine = open(&repo);
    let merge = engine
        .merge(&MergeRequest {
            theirs: "topic".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    assert!(
        matches!(&merge, IntegrationOutcome::Stopped { .. }),
        "{merge:?}"
    );
    let before = porcelain_status(repo.path());
    let head = repo.git(&["symbolic-ref", "HEAD"]);

    for target in [
        CheckoutTarget::Branch("topic".into()),
        CheckoutTarget::Detached(repo.rev_parse("topic").parse().unwrap()),
    ] {
        let reason = refusal(engine.checkout(&target, CarryChanges::Carry));
        assert!(reason.contains("in progress"), "{reason}");
        assert!(reason.contains("Finish or abort"), "{reason}");
        assert!(!reason.contains("git "), "no commands to run: {reason}");
    }

    assert_eq!(porcelain_status(repo.path()), before);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), head);
    assert_eq!(unmerged(&repo), ["f.txt"]);
}

/// The sentence a refused branch or tag write carries; panics on any other result.
fn ref_refusal<T: std::fmt::Debug>(result: Result<T, RefError>) -> String {
    match result {
        Err(RefError::Git(GitError::Refused { reason })) => reason,
        other => panic!("expected a refusal with a reason, got {other:?}"),
    }
}

/// `main` beside the branches `fix` and `topic/a` and the tags `v1` and `rc/1`.
const NAMES_AND_FOLDERS: &str = "
    write a.txt one
    commit first
    git branch fix
    git branch topic/a
    git tag v1
    git tag rc/1
";

#[test]
fn a_name_that_needs_another_names_folder_is_refused_with_the_reason() {
    let repo = TestRepo::script(NAMES_AND_FOLDERS);
    let engine = open(&repo);
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let tag = |name: &str| NewTag {
        name: name.to_owned(),
        target: head,
        message: None,
    };
    repo.run("write a.txt edited");
    engine.stash_push(None, false).unwrap();
    let stash: Oid = repo.rev_parse("stash@{0}").parse().unwrap();
    let refs = repo.git(&["for-each-ref"]);

    // Below a name that exists: the sentence names it and the start it rules out.
    let below = [
        ref_refusal(engine.create_branch("fix/login", None)),
        ref_refusal(engine.rename_branch("main", "fix/login")),
        ref_refusal(engine.stash_branch(stash, "fix/login")),
    ];
    for reason in &below {
        assert!(reason.contains("A branch named “fix”"), "{reason}");
        assert!(reason.contains("“fix/”"), "{reason}");
    }
    let below_a_tag = ref_refusal(engine.create_tag(&tag("v1/rc")));
    assert!(below_a_tag.contains("A tag named “v1”"), "{below_a_tag}");

    // At a name others use as their folder: the sentence names one of them.
    let above = [
        ref_refusal(engine.create_branch("topic", Some(head))),
        ref_refusal(engine.rename_branch("main", "topic")),
        ref_refusal(engine.stash_branch(stash, "topic")),
    ];
    for reason in &above {
        assert!(reason.contains("The branch “topic/a”"), "{reason}");
    }
    let above_a_tag = ref_refusal(engine.create_tag(&tag("rc")));
    assert!(above_a_tag.contains("The tag “rc/1”"), "{above_a_tag}");

    for reason in below
        .iter()
        .chain(&above)
        .chain([&below_a_tag, &above_a_tag])
    {
        assert!(!reason.contains("lock"), "git's own words: {reason}");
        assert!(!reason.contains("refs/"), "a full ref name: {reason}");
    }
    assert_eq!(repo.git(&["for-each-ref"]), refs, "nothing was written");
    assert_eq!(
        repo.git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );

    // Names that only start alike are free, and so is a folder beside the taken ones; a
    // branch and a tag never get in each other's way.
    engine.create_branch("topics", None).unwrap();
    engine.create_branch("topic/b", None).unwrap();
    engine.create_branch("v1/next", None).unwrap();
    engine.create_tag(&tag("fix/1")).unwrap();
    // A branch may move into its own folder and back out of it.
    engine.rename_branch("fix", "fix/login").unwrap();
    engine.rename_branch("fix/login", "fix").unwrap();
}

#[test]
fn a_remote_branch_that_needs_a_local_branchs_folder_is_refused_with_the_reason() {
    let origin = TestRepo::script(
        "
        write a.txt one
        commit first
        git branch fix/login
        ",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.git(&["branch", "fix"]);
    let engine = open(&repo);
    let refs = repo.git(&["for-each-ref"]);

    let reason = refusal(engine.checkout(
        &CheckoutTarget::RemoteBranch {
            remote: BString::from("origin"),
            branch: BString::from("fix/login"),
        },
        CarryChanges::Carry,
    ));

    assert!(reason.contains("A branch named “fix”"), "{reason}");
    assert!(!reason.contains("lock"), "git's own words: {reason}");
    assert_eq!(repo.git(&["for-each-ref"]), refs);
    assert_eq!(
        repo.git(&["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
}

#[test]
fn a_new_worktree_branch_that_needs_another_branchs_folder_is_refused_with_the_reason() {
    let repo = TestRepo::script(NAMES_AND_FOLDERS);
    let engine = open(&repo);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("linked");
    let refs = repo.git(&["for-each-ref"]);

    let reason = refusal(engine.add_worktree(
        &path,
        &WorktreeBranch::New {
            name: "fix/login".into(),
            start: "main".into(),
        },
    ));

    assert!(reason.contains("A branch named “fix”"), "{reason}");
    assert!(!reason.contains("lock"), "git's own words: {reason}");
    assert_eq!(repo.git(&["for-each-ref"]), refs);
    assert!(!path.exists(), "no folder was made");
    assert_eq!(repo.git(&["worktree", "list"]).lines().count(), 1);
}
