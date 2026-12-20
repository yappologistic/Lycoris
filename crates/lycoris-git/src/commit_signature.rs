//! Commit signatures: whether a commit is signed, with what kind of key, and what git's own
//! verification says about it.
//!
//! The verdict is git's, never ours: a signed commit is checked by `git log --format=%G?`, so
//! `gpg.program`, `gpg.ssh.allowedSignersFile`, `gpg.ssh.revocationFile`, the keyring and its
//! trust database decide exactly as `git log --show-signature` does in a terminal.
//!
//! # Cost
//!
//! Reading the signature header is an in-process object read; only commits that carry a
//! signature reach git, in one `git log --no-walk` for the whole batch. git then runs the
//! verifier once per signed commit (`gpg --verify`, `ssh-keygen -Y verify`, `gpgsm`), a few
//! milliseconds each, so a page of signed commits costs a fraction of a second. Callers ask for
//! the visible rows only, off the UI thread, after the page itself is shown; the history walk
//! never waits for it.
//!
//! # A verifier that hangs
//!
//! git starts the verifier itself, with an argument list it builds (`gpg --keyid-format=long
//! --status-fd=1 --verify <file> -`, git 2.56.1 `gpg-interface.c`) and no shell, and no setting
//! adds options to it. So Lycoris cannot pass `--batch` or `--no-auto-key-retrieve`. It does
//! not need `--batch`: verifying never asks for a passphrase, and the verifier's stdin is git's
//! pipe, never a terminal. gpg looks keys up on a keyserver only when the user's `gpg.conf` asks
//! for it (`auto-key-retrieve`; the default is `--no-auto-key-retrieve`, gpg(1)). An unreachable
//! keyserver or a wrapper script that waits would still hold the read, so the whole `git log`
//! has a deadline, [`VERIFY_DEADLINE`]: past it git and the verifier are stopped and every
//! signed commit of the batch is [`SignatureVerdict::TimedOut`] ("couldn't check").
//!
//! # What git reports
//!
//! `%G?` letters map one to one onto [`SignatureVerdict`], with one addition: a commit that
//! carries a signature header for which git reports `N` ("no signature") is
//! [`SignatureVerdict::Unchecked`]. git does that for SSH signatures when
//! `gpg.ssh.allowedSignersFile` is not set, and for a signature its verifier could not read at
//! all; showing such a commit as unsigned would be wrong.
//!
//! # Whose verifier
//!
//! Signatures are read in the background, as soon as a history is shown, so a verifier the
//! repository's own configuration names (`.git/config`, `config.worktree`: they came with the
//! folder) never runs: those keys are set for the run to the user's own value
//! (system, global and their includes, as `git config --show-scope` reports them) or to git's
//! default program ([`VERIFIERS`]). A verdict reached that way says so
//! ([`CommitSignature::repository_verifier_skipped`]), so the app can tell the user that it
//! may differ from what `git log --show-signature` prints in that repository.

use std::collections::HashMap;
use std::time::Duration;

use bstr::{BStr, ByteSlice as _};

use crate::history::find_commit;
use crate::{GitError, Interrupt, Oid, Repository, display_safe};

/// How long one batch of signature checks may take before it is given up
/// ([`SignatureVerdict::TimedOut`]). Far beyond a warm page of signed commits (about 145 ms
/// per 100) and a cold gpg start (about 6.5 s, when its key daemon starts), short enough that
/// a hung verifier does not hold a background thread for long.
pub const VERIFY_DEADLINE: Duration = Duration::from_secs(20);

/// The signature state of one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignatureStatus {
    /// The commit carries no signature.
    Unsigned,
    /// The commit is signed; git's verdict on it.
    Signed(CommitSignature),
}

/// A commit's signature as git verified it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSignature {
    /// The kind of signature, read from the signature itself.
    pub format: SignatureFormat,
    /// git's verdict (`%G?`).
    pub verdict: SignatureVerdict,
    /// Who signed, as the verifier names them (`%GS`): the key's user id for PGP, the
    /// principal from the allowed-signers file for SSH, the subject for X.509. `None` when
    /// the verifier could not tell (unknown key, no allowed-signers entry). Already passed
    /// through [`display_safe`], so it can be drawn as it is.
    pub signer: Option<String>,
    /// The key that made the signature (`%GK`): a PGP key id, or an SSH key fingerprint.
    pub key: Option<String>,
    /// The fingerprint of that key (`%GF`), when the verifier knows the key.
    pub fingerprint: Option<String>,
    /// The repository's own configuration names a verifier for this kind of signature, and
    /// the user's own (or git's default) checked it instead (module docs, "Whose verifier").
    pub repository_verifier_skipped: bool,
}

/// The kind of key a commit was signed with, as git tells them apart (by the armor line that
/// opens the signature).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignatureFormat {
    /// PGP (`gpg.format = openpgp`, the default), checked with `gpg`.
    OpenPgp,
    /// SSH (`gpg.format = ssh`), checked with `ssh-keygen` against
    /// `gpg.ssh.allowedSignersFile`.
    Ssh,
    /// X.509 / S/MIME (`gpg.format = x509`), checked with `gpgsm`.
    X509,
    /// A signature header git cannot attribute to any of its formats.
    Unknown,
}

/// git's verdict on a signed commit: the `%G?` placeholder of `git log --format`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignatureVerdict {
    /// `G`: a good signature by a key the verifier trusts (an allowed signer, for SSH).
    Good,
    /// `B`: a bad signature: the commit was changed after signing, or (SSH) the key is in
    /// `gpg.ssh.revocationFile`.
    Bad,
    /// `U`: a good signature by a key of unknown validity: a PGP key not trusted in the
    /// keyring, or an SSH key that is not an allowed signer for the committer at that time
    /// (including an allowed-signers entry whose validity period has ended).
    UnknownValidity,
    /// `X`: a good signature that has itself expired.
    ExpiredSignature,
    /// `Y`: a good signature made by a key that has since expired.
    ExpiredKey,
    /// `R`: a good signature made by a key that has since been revoked (PGP).
    RevokedKey,
    /// `E`: the signature cannot be checked: the public key is missing, or the verifier failed.
    CannotCheck,
    /// The commit carries a signature but git did not check it (it reports `N`): SSH
    /// signatures while `gpg.ssh.allowedSignersFile` is not set, or a signature the verifier
    /// could not read at all.
    Unchecked,
    /// The verifier did not answer within [`VERIFY_DEADLINE`] and was stopped (a keyserver
    /// that does not answer, a `gpg.program` that waits): the signature could not be checked
    /// this time. Not a letter git prints.
    TimedOut,
}

impl SignatureVerdict {
    /// The verdict for git's `%G?` letter on a commit that carries a signature.
    fn from_letter(letter: u8) -> SignatureVerdict {
        match letter {
            b'G' => SignatureVerdict::Good,
            b'B' => SignatureVerdict::Bad,
            b'U' => SignatureVerdict::UnknownValidity,
            b'X' => SignatureVerdict::ExpiredSignature,
            b'Y' => SignatureVerdict::ExpiredKey,
            b'R' => SignatureVerdict::RevokedKey,
            b'E' => SignatureVerdict::CannotCheck,
            b'N' => SignatureVerdict::Unchecked,
            _ => {
                debug_assert!(false, "git printed an unknown %G? letter {letter:?}");
                SignatureVerdict::CannotCheck
            }
        }
    }
}

impl SignatureFormat {
    /// The format of `signature` (a `gpgsig` header value), by its armor line, as git's
    /// `get_format_by_sig` decides.
    fn of(signature: &BStr) -> SignatureFormat {
        let first_line = signature.lines().next().unwrap_or_default().trim_ascii();
        match first_line {
            b"-----BEGIN PGP SIGNATURE-----" | b"-----BEGIN PGP MESSAGE-----" => {
                SignatureFormat::OpenPgp
            }
            b"-----BEGIN SSH SIGNATURE-----" => SignatureFormat::Ssh,
            b"-----BEGIN SIGNED MESSAGE-----" => SignatureFormat::X509,
            _ => SignatureFormat::Unknown,
        }
    }

    /// The setting that names the program git verifies this kind of signature with, as
    /// [`VERIFIERS`] lists it first; `None` for a signature git cannot attribute.
    fn verifier_key(self) -> Option<&'static str> {
        match self {
            SignatureFormat::OpenPgp => Some("gpg.program"),
            SignatureFormat::X509 => Some("gpg.x509.program"),
            SignatureFormat::Ssh => Some("gpg.ssh.program"),
            SignatureFormat::Unknown => None,
        }
    }
}

impl Repository {
    /// The signature status of each commit in `commits`, keyed by commit.
    ///
    /// Commits without a signature header are [`SignatureStatus::Unsigned`] without running
    /// anything; the signed ones are verified by one `git log --no-walk` (see the module docs
    /// for the cost). A commit missing from the repository is left out of the map. Ask for the
    /// visible rows only: the cost grows with the number of signed commits.
    ///
    /// Blocks for at most about [`VERIFY_DEADLINE`]; run it on a background executor.
    /// `interrupt` stops it with [`GitError::Cancelled`] (the verifier processes are killed).
    pub fn signature_statuses(
        &self,
        commits: &[Oid],
        interrupt: &Interrupt,
    ) -> Result<HashMap<Oid, SignatureStatus>, GitError> {
        self.signature_statuses_within(commits, VERIFY_DEADLINE, interrupt)
    }

    /// [`Repository::signature_statuses`] with `deadline` in place of [`VERIFY_DEADLINE`].
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display(), commits = commits.len()))]
    pub(crate) fn signature_statuses_within(
        &self,
        commits: &[Oid],
        deadline: Duration,
        interrupt: &Interrupt,
    ) -> Result<HashMap<Oid, SignatureStatus>, GitError> {
        let mut statuses = HashMap::with_capacity(commits.len());
        let mut signed: HashMap<Oid, SignatureFormat> = HashMap::new();
        {
            let repo = self.gix();
            for &oid in commits {
                if interrupt.is_interrupted() {
                    return Err(cancelled());
                }
                let commit = match find_commit(&repo, oid) {
                    Ok(commit) => commit,
                    Err(GitError::NotFound { .. }) => continue,
                    Err(error) => return Err(error),
                };
                let decoded = commit
                    .decode()
                    .map_err(|error| GitError::gix(format!("cannot decode commit {oid}"), error))?;
                match decoded.extra_headers().pgp_signature() {
                    Some(signature) => {
                        signed.insert(oid, SignatureFormat::of(signature));
                    }
                    None => {
                        statuses.insert(oid, SignatureStatus::Unsigned);
                    }
                }
            }
        }
        if signed.is_empty() {
            return Ok(statuses);
        }
        let own = self.own_verifiers(interrupt)?;
        let skipped = |format: SignatureFormat| {
            format
                .verifier_key()
                .is_some_and(|key| own.iter().any(|(own_key, _)| own_key == key))
        };
        // `None` when the verifier was given up at the deadline; git's output went with it.
        let verified = match self.verify_signed(signed.keys().copied(), &own, deadline, interrupt) {
            Ok(verified) => Some(verified),
            Err(GitError::TimedOut { command, after }) => {
                tracing::warn!(%command, ?after, "the signature verifier didn't answer in time");
                None
            }
            Err(error) => return Err(error),
        };
        for (oid, format) in signed {
            let signature = match &verified {
                Some(verified) => {
                    let Some(fields) = verified.get(&oid) else {
                        debug_assert!(false, "git log --no-walk printed every commit it was given");
                        continue;
                    };
                    CommitSignature {
                        format,
                        verdict: SignatureVerdict::from_letter(fields.letter),
                        signer: fields.signer.clone(),
                        key: fields.key.clone(),
                        fingerprint: fields.fingerprint.clone(),
                        repository_verifier_skipped: skipped(format),
                    }
                }
                None => CommitSignature {
                    format,
                    verdict: SignatureVerdict::TimedOut,
                    signer: None,
                    key: None,
                    fingerprint: None,
                    repository_verifier_skipped: skipped(format),
                },
            };
            statuses.insert(oid, SignatureStatus::Signed(signature));
        }
        Ok(statuses)
    }

    /// git's verification fields for each commit in `commits`: one `git log --no-walk`, the
    /// commits fed on stdin so a long batch never meets the argument limit, with `own`
    /// ([`Repository::own_verifiers`]) set for the run, stopped with [`GitError::TimedOut`]
    /// if still running after `deadline`.
    fn verify_signed(
        &self,
        commits: impl Iterator<Item = Oid>,
        own: &[(String, String)],
        deadline: Duration,
        interrupt: &Interrupt,
    ) -> Result<HashMap<Oid, VerifyFields>, GitError> {
        let mut stdin = String::new();
        for oid in commits {
            stdin.push_str(&oid.to_string());
            stdin.push('\n');
        }
        let mut command = self.git();
        for (key, program) in own {
            command = command.config(key.clone(), program.clone());
        }
        let output = command
            .args([
                "log",
                "--no-walk=unsorted",
                "--no-show-signature",
                FORMAT,
                "--stdin",
            ])
            .stdin(stdin)
            .background_read()
            .deadline(deadline)
            .run(interrupt)?
            .ensure_success()?;
        Ok(parse_verify_output(&output.stdout))
    }
}

/// The `git log` format [`Repository::signature_statuses`] reads: id, `%G?`, signer, key and
/// fingerprint, each followed by a NUL (signer names never contain one).
const FORMAT: &str = "--format=%H%x00%G?%x00%GS%x00%GK%x00%GF%x00";

/// The settings naming the programs git starts to verify a signature, per format, and the
/// program git runs when none is set. `gpg.program` is the older name of
/// `gpg.openpgp.program`.
const VERIFIERS: [(&[&str], &str); 3] = [
    (&["gpg.program", "gpg.openpgp.program"], "gpg"),
    (&["gpg.x509.program"], "gpgsm"),
    (&["gpg.ssh.program"], "ssh-keygen"),
];

impl Repository {
    /// Configuration entries that put the user's own verifier, or git's default, in place of
    /// one the repository's own configuration names (module docs, "Whose verifier"). Empty,
    /// without starting a process, when the repository's configuration names none.
    fn own_verifiers(&self, interrupt: &Interrupt) -> Result<Vec<(String, String)>, GitError> {
        let repo = self.gix();
        let config = repo.config_snapshot();
        let file = config.plumbing();
        let from_repository = |meta: &gix::config::file::Metadata| {
            matches!(
                meta.source,
                gix::config::Source::Local | gix::config::Source::Worktree
            )
        };
        let mut entries = Vec::new();
        for (keys, default) in VERIFIERS {
            if !keys
                .iter()
                .any(|key| file.string_filter(*key, from_repository).is_some())
            {
                continue;
            }
            let mut own = None;
            for key in keys {
                if let Some(value) = self.value_outside_repository(key, interrupt)? {
                    own = Some(value);
                }
            }
            let program = own.unwrap_or_else(|| default.to_owned());
            entries.extend(keys.iter().map(|key| ((*key).to_owned(), program.clone())));
        }
        Ok(entries)
    }

    /// The value git would use for `key` without the repository's own configuration: the last
    /// one set in the system or global files (or their includes). `None` when only the
    /// repository sets it.
    fn value_outside_repository(
        &self,
        key: &str,
        interrupt: &Interrupt,
    ) -> Result<Option<String>, GitError> {
        let output = self
            .git()
            .args([
                "config",
                "--show-scope",
                "--get-all",
                "--end-of-options",
                key,
            ])
            .background_read()
            .run(interrupt)?;
        // `git config --get-all` exits 1 when the key is not set anywhere.
        if !output.success() {
            return Ok(None);
        }
        Ok(output
            .stdout
            .lines()
            .filter_map(|line| line.split_once_str("\t"))
            .filter(|(scope, _)| !matches!(*scope, b"local" | b"worktree"))
            .map(|(_, value)| value.to_str_lossy().into_owned())
            .next_back())
    }
}

/// How many NUL-terminated fields [`FORMAT`] prints per commit.
const FIELDS: usize = 5;

/// One commit's fields in the output of [`FORMAT`].
#[derive(Debug, PartialEq, Eq)]
struct VerifyFields {
    letter: u8,
    signer: Option<String>,
    key: Option<String>,
    fingerprint: Option<String>,
}

/// Parses the output of [`FORMAT`]: groups of [`FIELDS`] NUL-terminated fields, each group
/// followed by git's newline between log entries. Malformed groups are skipped. Text fields
/// pass through [`display_safe`]: the signer is a user id from the keyring, which anyone who
/// made the key chose.
fn parse_verify_output(stdout: &[u8]) -> HashMap<Oid, VerifyFields> {
    let mut fields: Vec<&[u8]> = stdout.split(|&byte| byte == 0).collect();
    // The text after the last NUL is the final newline.
    fields.pop();
    let mut parsed = HashMap::new();
    for [id, letter, signer, key, fingerprint] in fields.as_chunks::<FIELDS>().0 {
        let Ok(oid) = id.trim_ascii().to_str().unwrap_or_default().parse::<Oid>() else {
            debug_assert!(false, "git log printed a malformed commit id");
            continue;
        };
        let text = |field: &[u8]| {
            (!field.is_empty()).then(|| display_safe(&field.to_str_lossy()).into_owned())
        };
        parsed.insert(
            oid,
            VerifyFields {
                letter: letter.first().copied().unwrap_or(b'E'),
                signer: text(signer),
                key: text(key),
                fingerprint: text(fingerprint),
            },
        );
    }
    parsed
}

fn cancelled() -> GitError {
    GitError::Cancelled {
        what: "reading commit signatures".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_is_read_from_the_armor_line() {
        let cases = [
            (
                "-----BEGIN PGP SIGNATURE-----\n\nabc\n",
                SignatureFormat::OpenPgp,
            ),
            ("-----BEGIN PGP MESSAGE-----\nabc", SignatureFormat::OpenPgp),
            (
                "-----BEGIN SSH SIGNATURE-----\nU1NI\n",
                SignatureFormat::Ssh,
            ),
            (
                "-----BEGIN SIGNED MESSAGE-----\nMIAG\n",
                SignatureFormat::X509,
            ),
            ("garbage\n", SignatureFormat::Unknown),
            ("", SignatureFormat::Unknown),
        ];
        for (signature, format) in cases {
            assert_eq!(
                SignatureFormat::of(signature.into()),
                format,
                "{signature:?}"
            );
        }
    }

    #[test]
    fn every_documented_letter_has_its_verdict() {
        let cases = [
            (b'G', SignatureVerdict::Good),
            (b'B', SignatureVerdict::Bad),
            (b'U', SignatureVerdict::UnknownValidity),
            (b'X', SignatureVerdict::ExpiredSignature),
            (b'Y', SignatureVerdict::ExpiredKey),
            (b'R', SignatureVerdict::RevokedKey),
            (b'E', SignatureVerdict::CannotCheck),
            (b'N', SignatureVerdict::Unchecked),
        ];
        for (letter, verdict) in cases {
            assert_eq!(SignatureVerdict::from_letter(letter), verdict);
        }
    }

    /// A verifier that never answers (the integration tests' `hanging_verifier`) is given up
    /// at the deadline: the signed commit is `TimedOut`, the unsigned one is still read, and
    /// the call returns instead of hanging.
    #[test]
    fn a_verifier_still_running_at_the_deadline_is_given_up() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Instant;

        use lycoris_testkit::TestRepo;

        use crate::{GitEnv, RepositoryOptions};

        let repo = TestRepo::script("write a.txt one\ncommit first");
        let plain: Oid = repo.rev_parse("HEAD").parse().unwrap();
        let raw = repo.git(&["cat-file", "commit", "HEAD"]);
        let (headers, message) = raw.split_once("\n\n").unwrap();
        let with_signature = format!(
            "{headers}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQ\n -----END PGP SIGNATURE-----\n\n{message}"
        );
        let signed: Oid = repo
            .git_with_stdin(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                with_signature.as_bytes(),
            )
            .trim()
            .parse()
            .unwrap();
        let script = repo.home().join("hanging-gpg.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 60 &\nwait\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        repo.git(&[
            "config",
            "--global",
            "gpg.program",
            script.to_str().unwrap(),
        ]);
        let engine = Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap();

        let started = Instant::now();
        let read = engine
            .signature_statuses_within(
                &[plain, signed],
                Duration::from_millis(300),
                &Interrupt::new(),
            )
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(read[&plain], SignatureStatus::Unsigned);
        assert_eq!(
            read[&signed],
            SignatureStatus::Signed(CommitSignature {
                format: SignatureFormat::OpenPgp,
                verdict: SignatureVerdict::TimedOut,
                signer: None,
                key: None,
                fingerprint: None,
                repository_verifier_skipped: false,
            })
        );
    }

    #[test]
    fn a_signer_name_cannot_reorder_or_hide_text() {
        let a = "a".repeat(40);
        let stdout = format!("{a}\0G\0Mallory \u{202E}deifirev\u{202C}\x1b[0m\0K\0F\0\n");
        let parsed = parse_verify_output(stdout.as_bytes());
        assert_eq!(
            parsed[&a.parse::<Oid>().unwrap()].signer.as_deref(),
            Some("Mallory \u{FFFD}deifirev\u{FFFD}\u{FFFD}[0m")
        );
    }

    #[test]
    fn output_groups_are_parsed_and_empty_fields_are_none() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let stdout = format!("{a}\0G\0Ann <a@x>\0KEY1\0FPR1\0\n{b}\0E\0\0KEY2\0\0\n");
        let parsed = parse_verify_output(stdout.as_bytes());
        assert_eq!(
            parsed[&a.parse::<Oid>().unwrap()],
            VerifyFields {
                letter: b'G',
                signer: Some("Ann <a@x>".to_owned()),
                key: Some("KEY1".to_owned()),
                fingerprint: Some("FPR1".to_owned()),
            }
        );
        assert_eq!(
            parsed[&b.parse::<Oid>().unwrap()],
            VerifyFields {
                letter: b'E',
                signer: None,
                key: Some("KEY2".to_owned()),
                fingerprint: None,
            }
        );
    }

    /// Signatures are read in the background, as soon as a history is shown, so a
    /// verifier the repository's own configuration names (`.git/config` came with the folder)
    /// never runs; the user's own verifier does, as in their terminal.
    #[test]
    fn only_the_users_own_verifier_checks_signatures_in_the_background() {
        use std::os::unix::fs::PermissionsExt as _;

        use lycoris_testkit::TestRepo;

        use crate::{GitEnv, RepositoryOptions};

        let repo = TestRepo::script("write a.txt one\ncommit first");
        let raw = repo.git(&["cat-file", "commit", "HEAD"]);
        let (headers, message) = raw.split_once("\n\n").unwrap();
        let with_signature = format!(
            "{headers}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQ\n -----END PGP SIGNATURE-----\n\n{message}"
        );
        let signed = repo
            .git_with_stdin(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                with_signature.as_bytes(),
            )
            .trim()
            .to_owned();
        let verifier = |name: &str| {
            let marker = repo.home().join(format!("{name}-ran"));
            let script = repo.home().join(format!("{name}.sh"));
            let body = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display());
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            (script.to_str().unwrap().to_owned(), marker)
        };
        let (users, users_ran) = verifier("users-gpg");
        let (planted, planted_ran) = verifier("planted-gpg");
        repo.git(&["config", "--global", "gpg.program", &users]);
        repo.git(&["config", "gpg.program", &planted]);
        repo.git(&["config", "gpg.ssh.program", &planted]);

        // Plain git runs the repository's verifier.
        repo.git_output(&["log", "-1", "--format=%G?", &signed]);
        assert!(planted_ran.exists(), "git runs the planted verifier");
        std::fs::remove_file(&planted_ran).unwrap();

        let engine = Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap();
        let read = engine
            .signature_statuses_within(
                &[signed.parse().unwrap()],
                Duration::from_secs(10),
                &Interrupt::new(),
            )
            .unwrap();
        assert_eq!(read.len(), 1);
        assert!(!planted_ran.exists(), "the planted verifier ran");
        assert!(
            users_ran.exists(),
            "the user's own verifier checks the signature"
        );
        // The verdict says whose verifier reached it.
        let skipped = |read: &HashMap<Oid, SignatureStatus>| match read.values().next() {
            Some(SignatureStatus::Signed(signature)) => signature.repository_verifier_skipped,
            other => panic!("expected the signed commit, got {other:?}"),
        };
        assert!(
            skipped(&read),
            "the verdict says the repository's verifier was not used"
        );

        // Without a verifier of the repository's own, nothing was put aside.
        repo.git(&["config", "--unset", "gpg.program"]);
        let engine = Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap();
        let read = engine
            .signature_statuses_within(
                &[signed.parse().unwrap()],
                Duration::from_secs(10),
                &Interrupt::new(),
            )
            .unwrap();
        assert!(
            !skipped(&read),
            "the user's own verifier is the configured one"
        );
    }
}
