//! A commit's signature as History shows it.
//!
//! The model verifies signatures off the UI thread when a view asks for them
//! (`RepositoryModel::read_signatures`) and keeps the verdicts; this module only turns a kept
//! [`SignatureStatus`] into words and a tone.
//!
//! **Quiet rows**: a row shows a small lock for the two verdicts that say something
//! about the commit, with the words in its tooltip ([`mark`]):
//!
//! - a verified signature, in the row's quiet metadata colour. On a repository where every
//!   commit is signed this puts a lock on every row, deliberately: the locks are drawn as
//!   quietly as the row's time, so a fully signed history reads as calm, and a row without
//!   one stands out as the commit that isn't verified;
//! - a signature that is wrong or no longer holds (bad, expired, revoked), in `warning`, the
//!   one lock meant to catch the eye.
//!
//! Every other verdict (a key of unknown validity, a signature that can't be or wasn't
//! checked, a verifier that timed out) and an unsigned commit show nothing in the row: a
//! mark there would only say "we don't know", which is noise on every row. The commit
//! detail always shows the words for a signed commit, whatever the verdict.
//!
//! A verdict read before the latest configuration change ("stale") is drawn exactly like a
//! fresh one in rows, so the re-read that follows a refresh never flickers them; the detail
//! adds a muted " · rechecking" until it lands.
//!
//! A repository whose own configuration names a signature verifier is never trusted to run
//! it (`lycoris_git`'s "Whose verifier"), so its verdict can differ from the terminal's: the
//! detail says so, once, after the verdict ([`VERIFIER_NOTE`]).

use gpui::SharedString;
use lycoris_git::{SignatureFormat, SignatureStatus, SignatureVerdict};
use lycoris_state::KnownSignature;

/// How a row's signature lock is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    /// Verified: the row's quiet metadata colour, so a fully signed history stays calm.
    Verified,
    /// Bad, expired or revoked: `warning`.
    Warning,
}

/// What a row shows for a commit whose signature is worth noticing: the tone of its lock and
/// the words in its tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignatureMark {
    /// The words, as [`describe`] gives them.
    pub(crate) text: SharedString,
    /// The lock's colour.
    pub(crate) tone: Tone,
}

/// The row's mark for a kept status: verified, or bad, expired or revoked; `None` for any
/// other verdict and for an unsigned commit (see the module docs). A stale verdict looks the
/// same.
pub(crate) fn mark(known: KnownSignature<'_>) -> Option<SignatureMark> {
    let SignatureStatus::Signed(signature) = known.status else {
        return None;
    };
    let tone = match signature.verdict {
        SignatureVerdict::Good => Tone::Verified,
        SignatureVerdict::Bad
        | SignatureVerdict::ExpiredKey
        | SignatureVerdict::ExpiredSignature
        | SignatureVerdict::RevokedKey => Tone::Warning,
        SignatureVerdict::UnknownValidity
        | SignatureVerdict::CannotCheck
        | SignatureVerdict::Unchecked
        | SignatureVerdict::TimedOut => return None,
    };
    Some(SignatureMark {
        text: describe(known.status)?.into(),
        tone,
    })
}

/// Added to the detail's line when the repository names its own verifier and the user's
/// own checked the signature instead.
pub(crate) const VERIFIER_NOTE: &str = " · checked by your verifier, not this repository's";

/// The detail's line for a kept status: [`describe`], then [`VERIFIER_NOTE`] when the
/// repository's own verifier was put aside, and whether a re-read of a stale verdict is on
/// its way (drawn as " · rechecking"). `None` for an unsigned commit.
pub(crate) fn detail_text(known: KnownSignature<'_>) -> Option<(String, bool)> {
    let mut text = describe(known.status)?;
    if let SignatureStatus::Signed(signature) = known.status
        && signature.repository_verifier_skipped
    {
        text.push_str(VERIFIER_NOTE);
    }
    Some((text, known.stale))
}

/// A signature in words; `None` for an unsigned commit.
pub(crate) fn describe(status: &SignatureStatus) -> Option<String> {
    let SignatureStatus::Signed(signature) = status else {
        return None;
    };
    let text = match signature.verdict {
        SignatureVerdict::Good => match &signature.signer {
            Some(signer) => format!("Signed · verified · {signer}"),
            None => "Signed · verified".to_owned(),
        },
        SignatureVerdict::UnknownValidity => "Signed · unverified key".to_owned(),
        SignatureVerdict::Bad => "Signature doesn't match".to_owned(),
        SignatureVerdict::ExpiredKey => "Signed · key expired".to_owned(),
        SignatureVerdict::ExpiredSignature => "Signed · signature expired".to_owned(),
        SignatureVerdict::RevokedKey => "Signed · key revoked".to_owned(),
        SignatureVerdict::CannotCheck => "Signed · can't check (key not found)".to_owned(),
        SignatureVerdict::Unchecked if signature.format == SignatureFormat::Ssh => {
            "SSH-signed · set gpg.ssh.allowedSignersFile to verify".to_owned()
        }
        SignatureVerdict::Unchecked => "Signed · couldn't be checked".to_owned(),
        SignatureVerdict::TimedOut => {
            "Signed · couldn't be checked (verifier didn't answer)".to_owned()
        }
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use lycoris_git::CommitSignature;

    use super::*;

    fn signed(format: SignatureFormat, verdict: SignatureVerdict) -> SignatureStatus {
        SignatureStatus::Signed(CommitSignature {
            format,
            verdict,
            signer: None,
            key: None,
            fingerprint: None,
            repository_verifier_skipped: false,
        })
    }

    #[test]
    fn each_verdict_has_its_own_words() {
        use SignatureVerdict as V;
        let cases = [
            (V::Good, "Signed · verified"),
            (V::UnknownValidity, "Signed · unverified key"),
            (V::Bad, "Signature doesn't match"),
            (V::ExpiredKey, "Signed · key expired"),
            (V::ExpiredSignature, "Signed · signature expired"),
            (V::RevokedKey, "Signed · key revoked"),
            (V::CannotCheck, "Signed · can't check (key not found)"),
            (V::Unchecked, "Signed · couldn't be checked"),
            (
                V::TimedOut,
                "Signed · couldn't be checked (verifier didn't answer)",
            ),
        ];
        for (verdict, words) in cases {
            let status = signed(SignatureFormat::OpenPgp, verdict);
            assert_eq!(describe(&status).as_deref(), Some(words), "{verdict:?}");
        }
        assert_eq!(
            describe(&signed(SignatureFormat::Ssh, V::Unchecked)).as_deref(),
            Some("SSH-signed · set gpg.ssh.allowedSignersFile to verify")
        );
        assert_eq!(describe(&SignatureStatus::Unsigned), None);
    }

    #[test]
    fn a_verified_signature_names_its_signer() {
        let status = SignatureStatus::Signed(CommitSignature {
            format: SignatureFormat::Ssh,
            verdict: SignatureVerdict::Good,
            signer: Some("ada@example.com".to_owned()),
            key: None,
            fingerprint: None,
            repository_verifier_skipped: false,
        });
        assert_eq!(
            describe(&status).as_deref(),
            Some("Signed · verified · ada@example.com")
        );
    }

    /// The detail says when the repository's own verifier was put aside; the
    /// row's tooltip stays as short as ever.
    #[test]
    fn the_detail_says_whose_verifier_checked_the_signature() {
        let mut status = signed(SignatureFormat::OpenPgp, SignatureVerdict::Good);
        let known = |status: &SignatureStatus| {
            detail_text(KnownSignature {
                status,
                stale: false,
            })
            .map(|(text, _)| text)
        };
        assert_eq!(known(&status).as_deref(), Some("Signed · verified"));
        if let SignatureStatus::Signed(signature) = &mut status {
            signature.repository_verifier_skipped = true;
        }
        assert_eq!(
            known(&status).as_deref(),
            Some("Signed · verified · checked by your verifier, not this repository's")
        );
        let row = mark(KnownSignature {
            status: &status,
            stale: false,
        });
        assert_eq!(
            row.map(|mark| mark.text.to_string()).as_deref(),
            Some("Signed · verified")
        );
    }

    #[test]
    fn a_stale_verdict_marks_a_row_like_a_fresh_one() {
        let status = signed(SignatureFormat::OpenPgp, SignatureVerdict::Bad);
        let fresh = KnownSignature {
            status: &status,
            stale: false,
        };
        let stale = KnownSignature {
            status: &status,
            stale: true,
        };
        assert_eq!(mark(fresh), mark(stale));
        assert_eq!(mark(fresh).map(|mark| mark.tone), Some(Tone::Warning));
        assert_eq!(detail_text(stale).map(|(_, stale)| stale), Some(true));
    }

    #[test]
    fn rows_mark_only_verified_and_failing_signatures() {
        use SignatureVerdict as V;
        let tone = |verdict| {
            let status = signed(SignatureFormat::OpenPgp, verdict);
            mark(KnownSignature {
                status: &status,
                stale: false,
            })
            .map(|mark| mark.tone)
        };
        assert_eq!(tone(V::Good), Some(Tone::Verified));
        for verdict in [V::Bad, V::ExpiredKey, V::ExpiredSignature, V::RevokedKey] {
            assert_eq!(tone(verdict), Some(Tone::Warning), "{verdict:?}");
        }
        for verdict in [
            V::UnknownValidity,
            V::CannotCheck,
            V::Unchecked,
            V::TimedOut,
        ] {
            assert_eq!(tone(verdict), None, "{verdict:?}: quiet in the row");
            // The detail still says it in words.
            let status = signed(SignatureFormat::OpenPgp, verdict);
            assert!(describe(&status).is_some(), "{verdict:?}");
        }
        let unsigned = SignatureStatus::Unsigned;
        assert_eq!(
            mark(KnownSignature {
                status: &unsigned,
                stale: false
            }),
            None
        );
    }
}
