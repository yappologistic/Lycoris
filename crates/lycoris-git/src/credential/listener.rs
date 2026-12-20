//! [`Listener`]: the app side of the helper protocol, one per network operation.

use std::fs::{self, DirBuilder, File};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use super::wire::{self, MAX_MESSAGE};
use super::{Reply, Request};
use crate::{GitEnv, GitError};

/// The callback that answers helper requests. It runs on a listener thread and may block.
pub type Answer = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

/// The socket directory under the runtime directory.
const SOCKET_DIR: &str = "lycoris";

/// How long a connected helper may take to send its request. Helpers write it at once; this
/// only stops a stray client from holding a thread forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Sockets created by this process, numbering their file names.
static NEXT_SOCKET: AtomicU64 = AtomicU64::new(0);

/// A Unix socket that answers this operation's credential and askpass requests.
///
/// Bind one per network operation, run git with [`git_env`](Self::git_env), and drop the
/// listener when git has exited: dropping stops the accept thread and deletes the socket.
pub struct Listener {
    socket: PathBuf,
    nonce: String,
    helper: PathBuf,
    shared: Arc<Shared>,
    accept: Option<thread::JoinHandle<()>>,
}

struct Shared {
    nonce: String,
    answer: Answer,
    closing: AtomicBool,
}

impl Listener {
    /// Creates `<runtime_dir>/lycoris/` (mode 0700, refused if it is not a directory owned by
    /// the user) and binds a fresh socket in it with a new random nonce. `answer` is called for
    /// every request that presents the nonce. A missing `runtime_dir` is created with mode
    /// 0700 (the app's `$XDG_RUNTIME_DIR/lycoris` on first use); an existing one is left as
    /// it is.
    ///
    /// The helper program written into the environment is the running executable; tests point
    /// it elsewhere with [`with_helper`](Self::with_helper).
    pub fn bind(runtime_dir: &Path, answer: Answer) -> Result<Listener, GitError> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(runtime_dir)
            .map_err(|source| io_error(runtime_dir, source))?;
        let dir = runtime_dir.join(SOCKET_DIR);
        private_dir(&dir)?;
        let socket = dir.join(format!(
            "op-{}-{}.sock",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
        ));
        // A file left at this name belongs to a dead process with our pid; it is stale.
        if fs::symlink_metadata(&socket).is_ok() {
            fs::remove_file(&socket).map_err(|source| io_error(&socket, source))?;
        }
        let nonce = random_nonce().map_err(|source| io_error(&socket, source))?;
        let helper = std::env::current_exe().map_err(|source| io_error(&socket, source))?;
        let listener = UnixListener::bind(&socket).map_err(|source| io_error(&socket, source))?;

        let shared = Arc::new(Shared {
            nonce: nonce.clone(),
            answer,
            closing: AtomicBool::new(false),
        });
        let accept = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("lycoris-ipc".to_owned())
                .spawn(move || accept_loop(&listener, &shared))
                .map_err(|source| {
                    let _ = fs::remove_file(&socket);
                    io_error(&socket, source)
                })?
        };
        tracing::debug!(socket = %socket.display(), "credential listener bound");
        Ok(Listener {
            socket,
            nonce,
            helper,
            shared,
            accept: Some(accept),
        })
    }

    /// Uses `program` as the credential helper and askpass program instead of the running
    /// executable. It must implement the helper modes (`git-credential <action>`, and a single
    /// prompt argument).
    #[must_use]
    pub fn with_helper(mut self, program: impl Into<PathBuf>) -> Listener {
        self.helper = program.into();
        self
    }

    /// The socket's path (`LYCORIS_IPC`).
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// `base` plus what git needs to reach this listener: `GIT_ASKPASS` and `SSH_ASKPASS`
    /// (with `SSH_ASKPASS_REQUIRE=force`) set to the helper program, `LYCORIS_IPC` and
    /// `LYCORIS_IPC_NONCE`, and for each of `helper_hosts` the reset-then-set pair
    /// `credential.<url>.helper = ""`, `credential.<url>.helper = !'<helper>' git-credential`
    /// through `GIT_CONFIG_COUNT`, so Lycoris is the only credential helper for those hosts and
    /// for this run alone. The leading `!` makes git run the value as a shell command; without
    /// it, a value that is not a bare absolute path is taken as the name of a
    /// `git credential-<name>` helper.
    ///
    /// A host entry is a host name (`github.com`, meaning `https://github.com`) or a URL prefix
    /// with its scheme (`http://127.0.0.1:8080`). Hosts not listed keep the user's own helpers.
    pub fn git_env(&self, base: &GitEnv, helper_hosts: &[&str]) -> GitEnv {
        let helper_command = format!("!{} git-credential", shell_quote(&self.helper));
        let mut env = base
            .clone()
            .with_var("GIT_ASKPASS", &self.helper)
            .with_var("SSH_ASKPASS", &self.helper)
            .with_var("SSH_ASKPASS_REQUIRE", "force")
            .with_var("LYCORIS_IPC", &self.socket)
            .with_var("LYCORIS_IPC_NONCE", &self.nonce);
        for host in helper_hosts {
            let url = if host.contains("://") {
                (*host).to_owned()
            } else {
                format!("https://{host}")
            };
            let key = format!("credential.{url}.helper");
            env = env
                .with_config(key.clone(), "")
                .with_config(key, helper_command.clone());
        }
        env
    }
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("socket", &self.socket)
            .field("helper", &self.helper)
            .finish_non_exhaustive()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        // Wake the accept thread so it sees the flag; it exits without answering.
        let _ = UnixStream::connect(&self.socket);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        if let Err(error) = fs::remove_file(&self.socket)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(socket = %self.socket.display(), %error, "cannot remove the credential socket");
        }
    }
}

fn accept_loop(listener: &UnixListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.closing.load(Ordering::SeqCst) {
            return;
        }
        match stream {
            Ok(stream) => {
                let shared = shared.clone();
                let spawned = thread::Builder::new()
                    .name("lycoris-ipc-request".to_owned())
                    .spawn(move || handle(stream, &shared));
                if let Err(error) = spawned {
                    tracing::warn!(%error, "cannot start a thread for a helper request");
                }
            }
            Err(error) => tracing::warn!(%error, "cannot accept a helper connection"),
        }
    }
}

/// Reads one request, checks its nonce, asks the callback and writes the reply.
fn handle(mut stream: UnixStream, shared: &Shared) {
    let mut bytes = Vec::new();
    let read = stream
        .set_read_timeout(Some(REQUEST_TIMEOUT))
        .and_then(|()| (&mut stream).take(MAX_MESSAGE).read_to_end(&mut bytes));
    if let Err(error) = read {
        tracing::debug!(%error, "a helper connection sent no complete request");
        return;
    }
    let incoming = match wire::decode_request(&bytes) {
        Ok(incoming) => incoming,
        Err(error) => {
            tracing::warn!(%error, "refusing a malformed helper request");
            return;
        }
    };
    if !constant_time_eq(incoming.nonce.as_bytes(), shared.nonce.as_bytes()) {
        tracing::warn!("refusing a helper request with the wrong nonce");
        return;
    }
    let reply = (shared.answer)(incoming.request.clone());
    let message = wire::encode_reply(&incoming.request, &reply);
    if let Err(error) = stream.write_all(&message) {
        tracing::debug!(%error, "the helper went away before the reply");
    }
}

/// Creates `dir` with mode 0700, or checks that an existing one is a real directory owned by
/// this user and tightens it to 0700.
fn private_dir(dir: &Path) -> Result<(), GitError> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(source) => return Err(io_error(dir, source)),
    }
    let metadata = fs::symlink_metadata(dir).map_err(|source| io_error(dir, source))?;
    let ours = metadata.uid() == rustix::process::getuid().as_raw();
    if !metadata.is_dir() || !ours {
        return Err(io_error(
            dir,
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the socket directory is not a directory owned by this user",
            ),
        ));
    }
    if metadata.permissions().mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|source| io_error(dir, source))?;
    }
    Ok(())
}

/// 128 random bits from the kernel, as 32 lowercase hex digits.
fn random_nonce() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    Ok(hex)
}

/// Compares without an early exit, so timing does not reveal how much of a guess was right.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// `path` quoted for `sh`: git runs a helper string that starts with a path through the shell.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

fn io_error(path: &Path, source: std::io::Error) -> GitError {
    GitError::Io {
        command: format!("the credential socket at {}", path.display()),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_spaces_and_quotes() {
        assert_eq!(
            shell_quote(Path::new("/opt/My App/it's/lycoris")),
            r"'/opt/My App/it'\''s/lycoris'"
        );
    }

    #[test]
    fn nonces_are_random_hex() {
        let first = random_nonce().unwrap();
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(first, random_nonce().unwrap());
    }

    #[test]
    fn comparison_needs_every_byte() {
        assert!(constant_time_eq(b"abcd", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abce"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}
