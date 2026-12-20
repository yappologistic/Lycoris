//! Remotes: listing (with git's URL rewrites), adding, and recognising hosted repositories.

use lycoris_git::{Remote, RemoteRepo, parse_remote_url};
use lycoris_testkit::TestRepo;

use crate::support::open;

#[test]
fn remotes_report_the_urls_git_uses() {
    let repo = TestRepo::script(
        "git remote add origin https://github.com/octocat/hello.git
         git remote add fork gh:me/hello
         git config url.https://github.com/.insteadOf gh:
         git config remote.origin.pushurl git@github.com:octocat/hello.git",
    );
    let remotes = open(&repo).remotes().unwrap();
    assert_eq!(
        remotes,
        [
            Remote {
                name: "fork".into(),
                fetch_url: "https://github.com/me/hello".into(),
                push_url: "https://github.com/me/hello".into(),
            },
            Remote {
                name: "origin".into(),
                fetch_url: "https://github.com/octocat/hello.git".into(),
                push_url: "git@github.com:octocat/hello.git".into(),
            },
        ]
    );
    // git agrees about every URL.
    for remote in &remotes {
        let name = remote.name.to_string();
        assert_eq!(
            repo.git(&["remote", "get-url", &name]).trim(),
            remote.fetch_url
        );
        assert_eq!(
            repo.git(&["remote", "get-url", "--push", &name]).trim(),
            remote.push_url
        );
    }
}

#[test]
fn a_repository_without_remotes_lists_none() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    assert_eq!(open(&repo).remotes().unwrap(), []);
}

#[test]
fn added_remotes_get_the_default_fetch_refspec() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    engine
        .add_remote("origin", "https://github.com/octocat/new.git")
        .unwrap();
    assert_eq!(
        repo.git(&["config", "--get", "remote.origin.url"]).trim(),
        "https://github.com/octocat/new.git"
    );
    assert_eq!(
        repo.git(&["config", "--get", "remote.origin.fetch"]).trim(),
        "+refs/heads/*:refs/remotes/origin/*"
    );
    assert_eq!(engine.remotes().unwrap().len(), 1);
    assert!(
        engine
            .add_remote("origin", "https://example.com/x.git")
            .is_err(),
        "a second remote with the same name is refused"
    );
}

#[test]
fn a_remote_name_that_looks_like_an_option_stays_a_name() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    // Without `--end-of-options` git would read `--mirror=fetch` as an option and stop at the
    // missing argument; with it, the text is the remote's name and nothing is mirrored.
    engine
        .add_remote("--mirror=fetch", "https://example.com/x.git")
        .unwrap();
    assert_eq!(
        repo.git(&["config", "--get", "remote.--mirror=fetch.url"])
            .trim(),
        "https://example.com/x.git"
    );
    let mirrors = repo.git_output(&["config", "--get-regexp", r"^remote\..*\.mirror$"]);
    assert!(
        mirrors.stdout.is_empty(),
        "no remote is configured as a mirror"
    );
}

#[test]
fn hosted_repositories_are_recognised_in_every_url_form() {
    let repo = |host: &str, owner: &str, name: &str| {
        Some(RemoteRepo {
            host: host.to_owned(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    };
    let cases = [
        (
            "https://github.com/cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        (
            "https://github.com/cli/cli",
            repo("github.com", "cli", "cli"),
        ),
        (
            "https://github.com/cli/cli/",
            repo("github.com", "cli", "cli"),
        ),
        (
            "https://octocat@GitHub.com/cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        (
            "http://github.com/cli/cli",
            repo("github.com", "cli", "cli"),
        ),
        (
            "ssh://git@github.com/cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        (
            "ssh://git@ssh.github.com:443/cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        (
            "ssh://git@ghe.example.com:2222/team/tool.git",
            repo("ghe.example.com", "team", "tool"),
        ),
        (
            "git@github.com:cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        ("github.com:cli/cli", repo("github.com", "cli", "cli")),
        (
            "git@ghe.example.com:team/tool",
            repo("ghe.example.com", "team", "tool"),
        ),
        (
            "https://ghe.example.com:8443/team/tool.git",
            repo("ghe.example.com", "team", "tool"),
        ),
        (
            "git://github.com/cli/cli.git",
            repo("github.com", "cli", "cli"),
        ),
        (
            "  https://github.com/cli/cli.git\n",
            repo("github.com", "cli", "cli"),
        ),
        // Not a hosted owner/name repository.
        ("https://gitlab.com/group/subgroup/project.git", None),
        ("https://github.com/cli", None),
        ("https://github.com/", None),
        ("/home/user/src/project", None),
        ("file:///home/user/src/project.git", None),
        ("../project", None),
        ("not a url at all", None),
        ("", None),
        ("https://github.com/../etc", None),
    ];
    for (url, expected) in cases {
        assert_eq!(parse_remote_url(url.into()), expected, "{url:?}");
    }
}

/// After a fork, `origin` becomes `upstream`. Its tracking branches and the
/// branches' upstream settings follow; a clash changes nothing.
#[test]
fn renaming_a_remote_moves_its_tracking_branches_and_upstream_settings() {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", origin.path().to_str().unwrap(), "main"]);
    let clone = TestRepo::clone_of(&origin);
    let engine = open(&clone);

    engine.rename_remote("origin", "upstream").unwrap();

    assert_eq!(clone.git(&["remote"]), "upstream\n");
    assert_eq!(
        clone.rev_parse("refs/remotes/upstream/main"),
        clone.rev_parse("main")
    );
    assert_eq!(
        clone.git(&["rev-parse", "--abbrev-ref", "main@{u}"]),
        "upstream/main\n"
    );

    engine
        .add_remote("origin", origin.path().to_str().unwrap())
        .unwrap();
    assert!(engine.rename_remote("origin", "upstream").is_err());
    assert!(engine.rename_remote("missing", "elsewhere").is_err());
    assert_eq!(clone.git(&["remote"]), "origin\nupstream\n");
}

/// A stand-in for `ssh -G`: canned output per alias, and the aliases it was asked about.
#[derive(Clone, Default)]
struct FakeSsh {
    answers: std::collections::HashMap<&'static str, &'static str>,
    asked: std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
}

impl FakeSsh {
    fn new(answers: &[(&'static str, &'static str)]) -> FakeSsh {
        FakeSsh {
            answers: answers.iter().copied().collect(),
            asked: std::sync::Arc::default(),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().clone()
    }
}

impl lycoris_git::HostResolver for FakeSsh {
    fn ssh_config(&self, alias: &str, _env: &lycoris_git::GitEnv) -> Option<String> {
        self.asked.lock().push(alias.to_owned());
        self.answers.get(alias).map(|output| (*output).to_owned())
    }
}

#[test]
fn ssh_aliases_ask_ssh_once_per_unknown_ssh_host_and_trust_only_a_plain_host_name() {
    let ssh = FakeSsh::new(&[
        ("github-work", "user git\nhostname github.com\nport 22\n"),
        ("sneaky", "hostname github.com -oProxyCommand=touch\n"),
        ("plain.example.org", "hostname plain.example.org\n"),
    ]);
    let aliases = lycoris_git::SshAliases::new(ssh.clone());
    aliases.add_known_host("GHE.example.com");
    let env = lycoris_git::GitEnv::user();
    for url in [
        "git@github-work:me/repo.git",
        "ssh://git@github-work/me/other.git",
        "git@github-work:me/third.git",
        // Never asked: not SSH, github.com's own names, a known host.
        "https://github-work/me/repo.git",
        "git://github-work/me/repo.git",
        "git@github.com:me/repo.git",
        "ssh://git@ssh.github.com:443/me/repo.git",
        "git@ghe.example.com:me/repo.git",
        // Asked, but ssh's answer is no plain host name, or the host itself.
        "git@sneaky:me/repo.git",
        "git@plain.example.org:me/repo.git",
    ] {
        aliases.resolve(url.into(), &env);
    }
    assert_eq!(ssh.asked(), ["github-work", "sneaky", "plain.example.org"]);
    assert_eq!(
        aliases.resolved("github-work").as_deref(),
        Some("github.com")
    );
    assert_eq!(
        aliases.resolved("GitHub-Work").as_deref(),
        Some("github.com")
    );
    assert_eq!(aliases.resolved("sneaky"), None);
    assert_eq!(aliases.resolved("plain.example.org"), None);
    assert_eq!(aliases.resolved("never-seen"), None);
}

/// Runs alone in its process (nextest), so its resolver is the process-wide one.
#[test]
fn a_remote_through_an_ssh_alias_names_the_host_the_alias_stands_for() {
    let ssh = FakeSsh::new(&[
        ("github-work", "hostname github.com\n"),
        ("gh443", "hostname ssh.github.com\nport 443\n"),
    ]);
    assert!(
        lycoris_git::install_host_resolver(ssh.clone()),
        "the process-wide alias cache existed before the test (run it under nextest)"
    );
    let repo = TestRepo::script(
        "git remote add origin git@github-work:me/repo.git
         git remote add fork ssh://git@gh443/me/fork.git
         git remote add web https://github-work/me/repo.git",
    );
    let hosted = |url: &str| parse_remote_url(url.into()).map(|repo| repo.host);
    // Before the remotes are read, nothing is resolved and nothing has run.
    assert_eq!(
        hosted("git@github-work:me/repo.git").as_deref(),
        Some("github-work")
    );
    assert_eq!(ssh.asked(), Vec::<String>::new());

    let remotes = open(&repo).remotes().unwrap();
    // The URLs stay as git uses them; only their reading changes.
    assert_eq!(remotes[1].fetch_url, "git@github-work:me/repo.git");
    assert_eq!(
        parse_remote_url(remotes[1].fetch_url.as_ref()),
        Some(RemoteRepo {
            host: "github.com".into(),
            owner: "me".into(),
            name: "repo".into(),
        })
    );
    assert_eq!(
        hosted("ssh://git@gh443/me/fork.git").as_deref(),
        Some("github.com")
    );
    assert_eq!(
        hosted("https://github-work/me/repo.git").as_deref(),
        Some("github-work")
    );
    // Reading the remotes again asks ssh nothing new.
    open(&repo).remotes().unwrap();
    assert_eq!(ssh.asked(), ["gh443", "github-work"]);
}
