//! `RepositoryModel::read_signatures`: statuses of the rows on screen, read in the background,
//! kept by commit, shown stale (not dropped) when the configuration is read again and then
//! re-read by the model itself, and never verified twice for two requests at once.

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::rc::Rc;

use gpui::TestAppContext;
use lycoris_git::{Interrupt, Oid, SignatureStatus, SignatureVerdict, ToolCommand};
use lycoris_state::{KnownSignature, RefreshScope, RepositoryEvent};
use lycoris_testkit::{EMAIL, TestRepo};

use crate::support::RepoServices;

/// The verdict and staleness of a kept status (`None` for unsigned or unknown).
fn verdict(known: Option<KnownSignature<'_>>) -> Option<(SignatureVerdict, bool)> {
    let known = known?;
    match known.status {
        SignatureStatus::Signed(signature) => Some((signature.verdict, known.stale)),
        SignatureStatus::Unsigned => None,
    }
}

/// A repository with an unsigned commit and an SSH-signed one on top, its signer allowed;
/// `None` when ssh-keygen is not installed. Returns the repository and the signed and plain
/// commits.
fn signed_repository() -> Option<(TestRepo, Oid, Oid)> {
    let repo = TestRepo::script("write a.txt one\ncommit plain");
    let key = repo.home().join("signer");
    let made = ToolCommand::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .run(&Interrupt::new());
    if made.is_err() {
        println!("SKIPPED: ssh-keygen is not installed");
        return None;
    }
    let public = key.with_extension("pub");
    let allowed = repo.home().join("allowed_signers");
    fs::write(
        &allowed,
        format!("{EMAIL} {}", fs::read_to_string(&public).unwrap()),
    )
    .unwrap();
    repo.git(&["config", "gpg.format", "ssh"]);
    repo.git(&["config", "user.signingKey", public.to_str().unwrap()]);
    repo.git(&[
        "config",
        "gpg.ssh.allowedSignersFile",
        allowed.to_str().unwrap(),
    ]);
    repo.git(&["commit", "-q", "-S", "--allow-empty", "-m", "signed"]);
    let signed = repo.rev_parse("HEAD").parse().unwrap();
    let plain = repo.rev_parse("HEAD~1").parse().unwrap();
    Some((repo, signed, plain))
}

#[gpui::test]
async fn a_configuration_change_keeps_verdicts_visible_until_the_model_re_reads_them(
    cx: &mut TestAppContext,
) {
    let Some((repo, signed, plain)) = signed_repository() else {
        return;
    };
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    model.read_with(cx, |model, _| {
        assert_eq!(model.signature_status(signed), None);
    });

    let read = model.update(cx, |model, cx| {
        model.read_signatures(vec![plain, signed], cx)
    });
    read.await;
    model.read_with(cx, |model, _| {
        assert_eq!(
            model.signature_status(plain).map(|known| known.status),
            Some(&SignatureStatus::Unsigned)
        );
        assert_eq!(
            verdict(model.signature_status(signed)),
            Some((SignatureVerdict::Good, false))
        );
    });

    // Known statuses are answered at once, even after the verifier stopped trusting the key:
    // nothing re-reads until the configuration does.
    repo.git(&["config", "--unset", "gpg.ssh.allowedSignersFile"]);
    let again = model.update(cx, |model, cx| model.read_signatures(vec![signed], cx));
    again.await;
    model.read_with(cx, |model, _| {
        assert_eq!(
            verdict(model.signature_status(signed)),
            Some((SignatureVerdict::Good, false))
        );
    });

    // What a view draws when the refresh lands (window focus): the old verdict, marked stale.
    let seen_on_refresh = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update({
        let seen = seen_on_refresh.clone();
        |cx| {
            cx.subscribe(&model, move |model, event, cx| {
                if let RepositoryEvent::SnapshotChanged(scope) = event
                    && scope.contains(RefreshScope::CONFIG)
                {
                    let model = model.read(cx);
                    seen.borrow_mut().push((
                        verdict(model.signature_status(signed)),
                        model.signature_status(plain).map(|known| known.stale),
                    ));
                }
            })
        }
    });
    model.update(cx, |model, cx| model.refresh(RefreshScope::CONFIG, cx));
    cx.run_until_parked();
    assert_eq!(
        *seen_on_refresh.borrow(),
        vec![(Some((SignatureVerdict::Good, true)), Some(false))],
        "the badge stays (stale) and unsigned is never stale"
    );
    // The model re-read it by itself, with the new configuration: no view asked again.
    model.read_with(cx, |model, _| {
        assert_eq!(
            verdict(model.signature_status(signed)),
            Some((SignatureVerdict::Unchecked, false))
        );
    });
}

#[gpui::test]
async fn two_requests_for_the_same_commit_run_the_verifier_once(cx: &mut TestAppContext) {
    let Some((repo, signed, plain)) = signed_repository() else {
        return;
    };
    // An ssh-keygen that logs every call, so verifier runs can be counted.
    let log = repo.home().join("ssh-keygen.log");
    let program = repo.home().join("logging-ssh-keygen.sh");
    fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexec ssh-keygen \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    // The user's own setting: one in the repository's config never runs in a background read.
    repo.git(&[
        "config",
        "--global",
        "gpg.ssh.program",
        program.to_str().unwrap(),
    ]);
    let verifications = || {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("-Y verify"))
            .count()
    };

    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    // The History page and the commit detail ask at the same time.
    let page = model.update(cx, |model, cx| {
        model.read_signatures(vec![plain, signed], cx)
    });
    let detail = model.update(cx, |model, cx| model.read_signatures(vec![signed], cx));
    // The page is left first; the detail's request keeps the shared read alive.
    drop(page);
    detail.await;
    assert_eq!(verifications(), 1);
    model.read_with(cx, |model, _| {
        assert_eq!(
            verdict(model.signature_status(signed)),
            Some((SignatureVerdict::Good, false))
        );
    });
}
