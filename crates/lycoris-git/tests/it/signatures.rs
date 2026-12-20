//! `Repository::signature_statuses` against git's own verification, on commits really signed
//! with throwaway SSH and PGP keys made in the fixture's home.
//!
//! Each test states the verdict the case must produce and also checks it against `git log
//! --format=%G?` run by the fixture (the oracle), so the mapping can never drift from git's.
//! The PGP tests need `gpg`; they print `SKIPPED` and pass when it is not installed. All
//! keys are made without a passphrase and with loopback pinentry, so nothing ever prompts.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lycoris_git::{
    CommitSignature, Interrupt, Oid, SignatureFormat, SignatureStatus, SignatureVerdict,
    ToolCommand,
};
use lycoris_testkit::{EMAIL, TestRepo};

use crate::support::open;

/// Runs `program` with `args` (and `vars`), panicking with its output unless it succeeds.
fn tool(program: &str, args: &[&str], vars: &[(&str, &Path)]) -> String {
    let mut command = ToolCommand::new(program).args(args);
    for (name, value) in vars {
        command = command.var(*name, *value);
    }
    let output = command
        .run(&Interrupt::new())
        .unwrap_or_else(|error| panic!("cannot run {program}: {error}"));
    assert!(
        output.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Whether `program` can be run at all (whatever `probe` makes it exit with).
fn installed(program: &str, probe: &[&str]) -> bool {
    ToolCommand::new(program)
        .args(probe)
        .run(&Interrupt::new())
        .is_ok()
}

/// git's `%G?` letter for each commit: the oracle.
fn oracle(repo: &TestRepo, commits: &[&str]) -> HashMap<String, char> {
    let mut args = vec!["log", "--no-walk=unsorted", "--format=%H %G?"];
    args.extend_from_slice(commits);
    repo.git(&args)
        .lines()
        .map(|line| {
            let (id, letter) = line.split_once(' ').unwrap();
            (id.to_owned(), letter.chars().next().unwrap())
        })
        .collect()
}

/// The `%G?` letter a verdict stands for (the reverse of the engine's mapping).
fn letter(status: &SignatureStatus) -> char {
    match status {
        SignatureStatus::Unsigned => 'N',
        SignatureStatus::Signed(signature) => match signature.verdict {
            SignatureVerdict::Good => 'G',
            SignatureVerdict::Bad => 'B',
            SignatureVerdict::UnknownValidity => 'U',
            SignatureVerdict::ExpiredSignature => 'X',
            SignatureVerdict::ExpiredKey => 'Y',
            SignatureVerdict::RevokedKey => 'R',
            SignatureVerdict::CannotCheck => 'E',
            SignatureVerdict::Unchecked => 'N',
            SignatureVerdict::TimedOut => panic!("no verifier compared with git may hang"),
        },
    }
}

/// Reads the statuses of `commits` through a freshly opened engine (so it sees the current
/// config) and checks every one against the oracle.
fn statuses(repo: &TestRepo, commits: &[&str]) -> HashMap<String, SignatureStatus> {
    let oids: Vec<Oid> = commits.iter().map(|id| id.parse().unwrap()).collect();
    let read = open(repo)
        .signature_statuses(&oids, &Interrupt::new())
        .unwrap();
    let expected = oracle(repo, commits);
    let read: HashMap<String, SignatureStatus> = read
        .into_iter()
        .map(|(oid, status)| (oid.to_string(), status))
        .collect();
    for id in commits {
        assert_eq!(
            letter(&read[*id]),
            expected[*id],
            "commit {id} disagrees with git"
        );
    }
    read
}

fn signed(status: &SignatureStatus) -> &CommitSignature {
    match status {
        SignatureStatus::Signed(signature) => signature,
        SignatureStatus::Unsigned => panic!("expected a signed commit"),
    }
}

/// Writes a copy of `commit` whose message is changed but whose signature is kept: a commit
/// altered after signing. `from`/`to` may also rewrite the signature's armor lines.
fn tampered(repo: &TestRepo, commit: &str, replacements: &[(&str, &str)]) -> String {
    let mut raw = repo.git(&["cat-file", "commit", commit]);
    for (from, to) in replacements {
        assert!(raw.contains(from), "{from:?} not in commit {commit}");
        raw = raw.replace(from, to);
    }
    repo.git_with_stdin(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        raw.as_bytes(),
    )
    .trim()
    .to_owned()
}

/// Makes an ed25519 SSH key pair without a passphrase at `home/name`; returns the public key
/// file.
fn ssh_key(home: &Path, name: &str) -> PathBuf {
    let private = home.join(name);
    tool(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            name,
            "-f",
            private.to_str().unwrap(),
        ],
        &[],
    );
    home.join(format!("{name}.pub"))
}

#[test]
fn ssh_signatures_follow_the_allowed_signers_and_revocation_files() {
    if !installed("ssh-keygen", &["-?"]) {
        println!("SKIPPED: ssh-keygen is not installed");
        return;
    }
    let repo = TestRepo::script("write a.txt one\ncommit plain");
    let home = repo.home();
    let signer = ssh_key(home, "signer");
    let stranger = ssh_key(home, "stranger");
    repo.git(&["config", "gpg.format", "ssh"]);
    repo.git(&["config", "user.signingKey", signer.to_str().unwrap()]);
    repo.git(&["commit", "-q", "-S", "--allow-empty", "-m", "good"]);
    let good = repo.rev_parse("HEAD");
    repo.git(&[
        "-c",
        &format!("user.signingKey={}", stranger.display()),
        "commit",
        "-q",
        "-S",
        "--allow-empty",
        "-m",
        "stranger",
    ]);
    let by_stranger = repo.rev_parse("HEAD");
    let plain = repo.rev_parse("HEAD~2");
    let bad = tampered(&repo, &good, &[("\n\ngood\n", "\n\nchanged\n")]);
    let x509 = tampered(
        &repo,
        &good,
        &[
            ("BEGIN SSH SIGNATURE", "BEGIN SIGNED MESSAGE"),
            ("END SSH SIGNATURE", "END SIGNED MESSAGE"),
        ],
    );
    let all = [&*plain, &*good, &*by_stranger, &*bad, &*x509];

    // Without an allowed-signers file git checks nothing, but the commits are still signed.
    let read = statuses(&repo, &all);
    assert_eq!(read[&plain], SignatureStatus::Unsigned);
    for id in [&good, &by_stranger, &bad] {
        assert_eq!(signed(&read[id]).format, SignatureFormat::Ssh);
        assert_eq!(signed(&read[id]).verdict, SignatureVerdict::Unchecked);
    }
    assert_eq!(signed(&read[&x509]).format, SignatureFormat::X509);
    assert_ne!(signed(&read[&x509]).verdict, SignatureVerdict::Good);

    // The signer is allowed for the committer's address: good; a stranger's key is valid
    // but not an allowed signer: unknown validity; the altered commit: bad.
    let public = fs::read_to_string(&signer).unwrap();
    let allowed = home.join("allowed_signers");
    fs::write(&allowed, format!("{EMAIL} {public}")).unwrap();
    repo.git(&[
        "config",
        "gpg.ssh.allowedSignersFile",
        allowed.to_str().unwrap(),
    ]);
    let read = statuses(&repo, &all);
    let good_signature = signed(&read[&good]);
    assert_eq!(good_signature.verdict, SignatureVerdict::Good);
    assert_eq!(good_signature.signer.as_deref(), Some(EMAIL));
    let key = good_signature.key.as_deref().unwrap();
    assert!(key.starts_with("SHA256:"), "{key}");
    let stranger_signature = signed(&read[&by_stranger]);
    assert_eq!(
        stranger_signature.verdict,
        SignatureVerdict::UnknownValidity
    );
    assert_eq!(stranger_signature.signer, None);
    assert_ne!(stranger_signature.key.as_deref(), Some(key));
    assert_eq!(signed(&read[&bad]).verdict, SignatureVerdict::Bad);
    assert_eq!(read[&plain], SignatureStatus::Unsigned);

    // An allowed-signers entry that expired before the commit was made.
    fs::write(&allowed, format!("{EMAIL} valid-before=20000101 {public}")).unwrap();
    let read = statuses(&repo, &[&*good]);
    assert_eq!(
        signed(&read[&good]).verdict,
        SignatureVerdict::UnknownValidity
    );

    // A revoked key.
    fs::write(&allowed, format!("{EMAIL} {public}")).unwrap();
    let revoked = home.join("revoked_keys");
    fs::write(&revoked, &public).unwrap();
    repo.git(&[
        "config",
        "gpg.ssh.revocationFile",
        revoked.to_str().unwrap(),
    ]);
    let read = statuses(&repo, &[&*good]);
    assert_eq!(signed(&read[&good]).verdict, SignatureVerdict::Bad);
}

#[test]
fn unsigned_and_unknown_commits() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let first = repo.rev_parse("HEAD~1");
    let second = repo.rev_parse("HEAD");
    let missing: Oid = "0123456789012345678901234567890123456789".parse().unwrap();
    let read = open(&repo)
        .signature_statuses(
            &[first.parse().unwrap(), missing, second.parse().unwrap()],
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(read.len(), 2, "a missing commit is left out");
    assert_eq!(read[&first.parse().unwrap()], SignatureStatus::Unsigned);
    assert_eq!(read[&second.parse().unwrap()], SignatureStatus::Unsigned);
}

#[test]
fn an_interrupted_read_is_cancelled() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let error = open(&repo)
        .signature_statuses(&[repo.rev_parse("HEAD").parse().unwrap()], &interrupt)
        .unwrap_err();
    assert!(
        matches!(error, lycoris_git::GitError::Cancelled { .. }),
        "{error:?}"
    );
}

/// A copy of `repo`'s `HEAD` that carries a PGP signature header (made up: no key ever
/// signed it), so `git log --format=%G?` hands it to `gpg.program`.
fn with_made_up_signature(repo: &TestRepo) -> Oid {
    let raw = repo.git(&["cat-file", "commit", "HEAD"]);
    let (headers, message) = raw.split_once("\n\n").unwrap();
    let signed = format!(
        "{headers}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQ\n -----END PGP SIGNATURE-----\n\n{message}"
    );
    repo.git_with_stdin(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        signed.as_bytes(),
    )
    .trim()
    .parse()
    .unwrap()
}

/// Points `gpg.program` at a script that never answers: it writes the id of its `sleep` to
/// the returned file once it runs, then waits for it.
fn hanging_verifier(repo: &TestRepo) -> PathBuf {
    let started = repo.home().join("verifier.pid");
    let script = repo.home().join("hanging-gpg.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n",
            started.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    // The user's own setting: one in the repository's config never runs in a background read.
    repo.git(&[
        "config",
        "--global",
        "gpg.program",
        script.to_str().unwrap(),
    ]);
    started
}

/// Waits up to `limit` for `done`, checking every 10 ms.
fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if done() {
            return true;
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "the test waits for a real subprocess, outside any executor"
        )]
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

#[test]
fn a_verifier_that_hangs_is_killed_when_the_read_is_interrupted() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let signed = with_made_up_signature(&repo);
    let started = hanging_verifier(&repo);
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    let trigger = interrupt.clone();
    let read = std::thread::spawn(move || engine.signature_statuses(&[signed], &trigger));

    assert!(
        wait_for(Duration::from_secs(10), || fs::read_to_string(&started)
            .is_ok_and(|pid| !pid.trim().is_empty())),
        "git never started the verifier"
    );
    let verifier = fs::read_to_string(&started).unwrap().trim().to_owned();
    let interrupted_at = Instant::now();
    interrupt.interrupt();
    let error = read.join().unwrap().unwrap_err();
    assert!(
        matches!(error, lycoris_git::GitError::Cancelled { .. }),
        "{error:?}"
    );
    assert!(
        interrupted_at.elapsed() < Duration::from_secs(3),
        "{:?}",
        interrupted_at.elapsed()
    );
    // The verifier git started was killed with it (same process group), not left to run.
    let process = PathBuf::from("/proc").join(&verifier);
    assert!(
        wait_for(Duration::from_secs(3), || !process.exists()
            || fs::read_to_string(process.join("stat"))
                .is_ok_and(|stat| stat.contains(") Z "))),
        "the verifier {verifier} is still running"
    );
}

/// A throwaway gpg home, its agent stopped when dropped.
struct GnupgHome {
    dir: PathBuf,
}

impl GnupgHome {
    fn new(parent: &Path, name: &str) -> GnupgHome {
        let dir = parent.join(name);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        GnupgHome { dir }
    }

    fn gpg(&self, args: &[&str]) -> String {
        let mut all = vec!["--batch", "--quiet", "--pinentry-mode", "loopback"];
        all.extend_from_slice(args);
        tool("gpg", &all, &[("GNUPGHOME", &self.dir)])
    }

    /// Makes a signing key without a passphrase; `faked` makes it at 2020-01-01 instead of
    /// now. Returns its fingerprint.
    fn key(&self, uid: &str, expire: &str, faked: bool) -> String {
        let mut args = vec!["--passphrase", ""];
        if faked {
            args.extend(["--faked-system-time", "20200101T000000!"]);
        }
        args.extend(["--quick-gen-key", uid, "ed25519", "sign", expire]);
        self.gpg(&args);
        let listing = self.gpg(&["--with-colons", "--list-keys", uid]);
        listing
            .lines()
            .find_map(|line| line.strip_prefix("fpr:::::::::"))
            .map(|rest| rest.trim_end_matches(':').to_owned())
            .unwrap()
    }

    /// A `gpg.program` wrapper using this home, with `extra` arguments before git's.
    fn program(&self, name: &str, extra: &str) -> PathBuf {
        let path = self.dir.with_file_name(format!("{name}.sh"));
        let script = format!(
            "#!/bin/sh\nGNUPGHOME='{}' exec gpg {extra} \"$@\"\n",
            self.dir.display()
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for GnupgHome {
    fn drop(&mut self) {
        // Stop the agent gpg started for this home; the directory is deleted with the fixture.
        ToolCommand::new("gpgconf")
            .args(["--kill", "all"])
            .var("GNUPGHOME", &self.dir)
            .run(&Interrupt::new())
            .ok();
    }
}

#[test]
fn openpgp_verdicts_match_git() {
    if !installed("gpg", &["--version"]) {
        println!("SKIPPED: gpg is not installed");
        return;
    }
    let repo = TestRepo::script("write a.txt one\ncommit plain");
    let main = GnupgHome::new(repo.home(), "gnupg");
    let elsewhere = GnupgHome::new(repo.home(), "gnupg-elsewhere");
    let good = main.key("Good <good@example.com>", "never", false);
    let old = main.key("Old <old@example.com>", "1d", true);
    let past = main.key("Past <past@example.com>", "never", true);
    let revoked = main.key("Revoked <revoked@example.com>", "never", false);
    let untrusted = elsewhere.key("Untrusted <untrusted@example.com>", "never", false);
    let unknown = elsewhere.key("Unknown <unknown@example.com>", "never", false);
    // The untrusted key's public half is known here but not trusted; the unknown key is not
    // known at all.
    let exported = elsewhere.gpg(&["--armor", "--export", &untrusted]);
    let imported = main.dir.with_file_name("untrusted.asc");
    fs::write(&imported, exported).unwrap();
    main.gpg(&["--import", imported.to_str().unwrap()]);

    let program = main.program("gpg-main", "");
    let in_2020 = main.program("gpg-2020", "--faked-system-time 20200101T000000!");
    let expiring = main.program(
        "gpg-expiring",
        "--faked-system-time 20200101T000000! --default-sig-expire 1d",
    );
    let other = elsewhere.program("gpg-elsewhere", "");
    // The user's own setting: one in the repository's config never runs in a background read.
    repo.git(&[
        "config",
        "--global",
        "gpg.program",
        program.to_str().unwrap(),
    ]);
    let commit = |message: &str, key: &str, program: &Path| {
        repo.git(&[
            "-c",
            &format!("user.signingKey={key}"),
            "-c",
            &format!("gpg.program={}", program.display()),
            "commit",
            "-q",
            "-S",
            "--allow-empty",
            "-m",
            message,
        ]);
        repo.rev_parse("HEAD")
    };
    let c_good = commit("good", &good, &program);
    let c_expired_key = commit("expired key", &old, &in_2020);
    let c_expired_signature = commit("expired signature", &past, &expiring);
    let c_revoked = commit("revoked", &revoked, &program);
    let c_untrusted = commit("untrusted", &untrusted, &other);
    let c_unknown = commit("unknown", &unknown, &other);
    let c_bad = tampered(&repo, &c_good, &[("\n\ngood\n", "\n\nchanged\n")]);

    // gpg stored a revocation certificate for each key it made; importing one revokes it.
    let certificate = main
        .dir
        .join("openpgp-revocs.d")
        .join(format!("{revoked}.rev"));
    let certificate = fs::read_to_string(certificate)
        .unwrap()
        .replace(":-----BEGIN", "-----BEGIN");
    let revocation = main.dir.with_file_name("revocation.asc");
    fs::write(&revocation, certificate).unwrap();
    main.gpg(&["--import", revocation.to_str().unwrap()]);

    let cases = [
        (&c_good, SignatureVerdict::Good),
        (&c_expired_key, SignatureVerdict::ExpiredKey),
        (&c_expired_signature, SignatureVerdict::ExpiredSignature),
        (&c_revoked, SignatureVerdict::RevokedKey),
        (&c_untrusted, SignatureVerdict::UnknownValidity),
        (&c_unknown, SignatureVerdict::CannotCheck),
        (&c_bad, SignatureVerdict::Bad),
    ];
    let ids: Vec<&str> = cases.iter().map(|(id, _)| id.as_str()).collect();
    let read = statuses(&repo, &ids);
    for (id, verdict) in cases {
        let signature = signed(&read[id]);
        assert_eq!(signature.format, SignatureFormat::OpenPgp, "{id}");
        assert_eq!(signature.verdict, verdict, "{id}");
    }
    let good_signature = signed(&read[&c_good]);
    assert_eq!(
        good_signature.signer.as_deref(),
        Some("Good <good@example.com>")
    );
    assert_eq!(good_signature.fingerprint.as_deref(), Some(good.as_str()));
    assert!(good.ends_with(good_signature.key.as_deref().unwrap()));
    let unknown_signature = signed(&read[&c_unknown]);
    assert_eq!(unknown_signature.signer, None);
    assert!(unknown.ends_with(unknown_signature.key.as_deref().unwrap()));
}
