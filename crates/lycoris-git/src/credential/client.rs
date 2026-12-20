//! The helper side: what the executable does when git or ssh runs it as a credential helper or
//! as the askpass program.
//!
//! `main` reads `LYCORIS_IPC` and `LYCORIS_IPC_NONCE` into an [`IpcEndpoint`] and calls one of
//! these functions before any other start-up work, so a helper invocation finishes in a few
//! milliseconds.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use super::wire::{self, Answer, MAX_MESSAGE};
use super::{CredentialAction, SecretString};

/// How long a helper waits to connect and to send. Waiting for the answer has no limit: the
/// user may take a while to type a passphrase, and git waits as long as the helper does.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the app listens for this operation: `LYCORIS_IPC` and `LYCORIS_IPC_NONCE`.
#[derive(Clone)]
pub struct IpcEndpoint {
    /// The socket path.
    pub socket: PathBuf,
    /// The operation's nonce.
    pub nonce: String,
}

impl std::fmt::Debug for IpcEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcEndpoint")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// Why a helper invocation could not get an answer. Each message is one line, printed by
/// `main` before it exits unsuccessfully.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    /// Run outside a Lycoris operation: the environment names no socket.
    #[error("LYCORIS_IPC is not set; this mode only works when Lycoris runs git")]
    NoEndpoint,
    /// The socket is gone or refused the connection (the operation ended).
    #[error("cannot reach Lycoris at {}: {source}", socket.display())]
    Connect {
        /// The socket path.
        socket: PathBuf,
        /// The connection error.
        #[source]
        source: std::io::Error,
    },
    /// Reading git's request or talking over the socket failed.
    #[error("cannot exchange the request with Lycoris: {0}")]
    Io(#[from] std::io::Error),
    /// The app closed the connection without a valid answer (for example, a wrong nonce).
    #[error("Lycoris refused the request")]
    Refused,
}

/// `lycoris git-credential <operation>`: reads git's request from `input` and, for `get`,
/// writes the credential to `output` (or `quit=1` when the app has none, so git stops asking).
/// `store` and `erase` are reported to the app, which learns that the credential worked or was
/// rejected; their password is never sent. Any other operation is ignored, as git's helper
/// protocol requires.
pub fn run_credential_helper(
    operation: &str,
    endpoint: Option<&IpcEndpoint>,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<(), HelperError> {
    let Some(action) = CredentialAction::parse(operation) else {
        return Ok(());
    };
    let endpoint = endpoint.ok_or(HelperError::NoEndpoint)?;
    let mut git_input = Vec::new();
    input.take(MAX_MESSAGE).read_to_end(&mut git_input)?;
    let request = wire::encode_credential(&endpoint.nonce, action, &git_input);
    let answer = exchange(endpoint, &request)?;
    if action == CredentialAction::Get {
        match answer {
            Answer::Ok(lines) => output.write_all(&lines)?,
            Answer::Cancel => output.write_all(b"quit=1\n")?,
        }
        output.flush()?;
    }
    Ok(())
}

/// `lycoris "<prompt>"` as `GIT_ASKPASS` or `SSH_ASKPASS`: asks the app and returns the answer
/// to print on stdout, or `None` when the user cancelled (the caller then exits unsuccessfully,
/// which git and ssh read as "no answer").
pub fn run_askpass(
    prompt: &str,
    endpoint: Option<&IpcEndpoint>,
) -> Result<Option<SecretString>, HelperError> {
    let endpoint = endpoint.ok_or(HelperError::NoEndpoint)?;
    let request = wire::encode_askpass(&endpoint.nonce, prompt);
    match exchange(endpoint, &request)? {
        Answer::Ok(text) => Ok(Some(SecretString::new(String::from_utf8_lossy(&text)))),
        Answer::Cancel => Ok(None),
    }
}

/// Sends one request and reads the whole answer.
fn exchange(endpoint: &IpcEndpoint, request: &[u8]) -> Result<Answer, HelperError> {
    let mut stream =
        UnixStream::connect(&endpoint.socket).map_err(|source| HelperError::Connect {
            socket: endpoint.socket.clone(),
            source,
        })?;
    stream.set_write_timeout(Some(SEND_TIMEOUT))?;
    stream.write_all(request)?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply = Vec::new();
    stream.take(MAX_MESSAGE).read_to_end(&mut reply)?;
    wire::decode_reply(&reply).map_err(|_| HelperError::Refused)
}
