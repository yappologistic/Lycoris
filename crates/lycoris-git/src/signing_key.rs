//! The key commits are signed with, as configured: enough to ask whether GitHub
//! knows it, never enough to sign.
//!
//! - `OpenPGP` (`gpg.format` unset or `openpgp`): `user.signingKey` as written, a key id, a
//!   fingerprint or an email address. Unset means gpg picks a key from the committer's
//!   email, which only gpg can tell: [`None`].
//! - SSH (`gpg.format = ssh`): the public key line. `user.signingKey` is a literal key
//!   (`ssh-ed25519 AAAA…`, or with git's `key::` prefix) or a path (expanded as git does,
//!   `--type=path`) to the public key, or to the private key with its `.pub` beside it.
//!   A key from `gpg.ssh.defaultKeyCommand` (an agent) is not looked up: [`None`].
//! - X.509 (`gpg.format = x509`): GitHub verifies those through certificate authorities,
//!   not account keys: [`None`].
//!
//! Reads only: two `git config` reads and at most two small files. Blocks.

use std::path::PathBuf;

use bstr::ByteSlice as _;

use crate::{GitError, Interrupt, Repository};

/// How much of a key file is read: a public key line is well under this.
const KEY_FILE_LIMIT: u64 = 64 * 1024;

/// The key commits are signed with, as configured: enough to ask whether GitHub
/// knows it, never enough to sign.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigningKey {
    /// `user.signingKey` for `OpenPGP`: a key id, a fingerprint or an email address.
    OpenPgp(String),
    /// The SSH public key line (`ssh-ed25519 AAAA… comment`).
    Ssh(String),
}

impl Repository {
    /// The configured signing key: for `OpenPGP` `user.signingKey` as written; for SSH the
    /// public key line, from a literal key or a key file (the private key's `.pub` beside
    /// it). `None` when it cannot be named without asking gpg or an agent (no
    /// `user.signingKey`, `gpg.ssh.defaultKeyCommand`), or for X.509. Whether commits are signed at all is
    /// `commit.gpgSign`'s to say. Blocks.
    pub fn signing_key(&self) -> Result<Option<SigningKey>, GitError> {
        let format = self.config_value("gpg.format")?.unwrap_or_default();
        match format.to_ascii_lowercase().as_str() {
            "" | "openpgp" => Ok(self
                .config_value("user.signingKey")?
                .map(|key| key.trim().to_owned())
                .filter(|key| !key.is_empty())
                .map(SigningKey::OpenPgp)),
            "ssh" => self.ssh_signing_key(),
            _ => Ok(None),
        }
    }

    /// The SSH public key line `user.signingKey` names, if it names one.
    fn ssh_signing_key(&self) -> Result<Option<SigningKey>, GitError> {
        let output = self
            .git()
            .args([
                "config",
                "--type=path",
                "--get",
                "--end-of-options",
                "user.signingKey",
            ])
            .background_read()
            .run(&Interrupt::new())?;
        // Exit 1: not set.
        if output.code() == Some(1) {
            return Ok(None);
        }
        let output = output.ensure_success()?;
        let configured = output.stdout.trim().to_str_lossy().into_owned();
        if configured.is_empty() {
            return Ok(None);
        }
        if let Some(literal) = configured.strip_prefix("key::") {
            return Ok(public_key_line(literal).map(SigningKey::Ssh));
        }
        if let Some(literal) = public_key_line(&configured) {
            return Ok(Some(SigningKey::Ssh(literal)));
        }
        let path = self.work_dir().join(PathBuf::from(&configured));
        let mut public = path.clone().into_os_string();
        public.push(".pub");
        for candidate in [path, PathBuf::from(public)] {
            if let Some(line) = read_small(&candidate).as_deref().and_then(public_key_line) {
                return Ok(Some(SigningKey::Ssh(line)));
            }
        }
        Ok(None)
    }
}

/// The first line of `text` when it is an OpenSSH public key (`<type> <base64> [comment]`).
fn public_key_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut fields = line.split_whitespace();
    let (kind, key) = (fields.next()?, fields.next()?);
    let known = kind.starts_with("ssh-")
        || kind.starts_with("ecdsa-sha2-")
        || kind.starts_with("sk-ssh-")
        || kind.starts_with("sk-ecdsa-");
    let base64 = key
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='));
    (known && base64).then(|| line.to_owned())
}

/// The file at `path` as text, when it exists and is small.
fn read_small(path: &std::path::Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > KEY_FILE_LIMIT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::public_key_line;

    #[test]
    fn public_key_lines_are_recognised() {
        assert_eq!(
            public_key_line("ssh-ed25519 AAAAC3Nza+/= ada@laptop\n").as_deref(),
            Some("ssh-ed25519 AAAAC3Nza+/= ada@laptop")
        );
        assert!(public_key_line("sk-ssh-ed25519@openssh.com AAAA").is_some());
        assert!(public_key_line("-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl\n").is_none());
        assert!(public_key_line("ssh-ed25519").is_none());
        assert!(public_key_line("").is_none());
    }
}
