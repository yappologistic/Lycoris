//! One Lycoris per user and profile: a second launch hands over to the running instance and
//! exits.
//!
//! # Deciding
//!
//! `main` calls [`start`] right after the helper modes and `--version`/`--help` (which never
//! take part) and before logging, settings or GPUI. Measurement runs (`--exit-after-first-frame`,
//! `--measure-idle`, `--measure-frames`) do not take part either ([`takes_part`]): they measure
//! a start of their own and must not turn into a hand-over while Lycoris is open. Everything
//! else goes through [`claim`]:
//!
//! 1. It tries the primary lock (`leases/primary.lock` beside the app database,
//!    `lycoris_store::take_primary_in`: one exclusive, non-blocking `flock`).
//! 2. **Got it:** this is the primary instance ([`Claim::Primary`]). It keeps the lock for the
//!    whole run and, at once, listens on its socket in the private runtime directory
//!    (`$XDG_RUNTIME_DIR/lycoris`, else `<cache>/run`, both 0700). The socket's name carries a
//!    hash of the data directory ([`socket_path`]), so a second profile in the same session (a
//!    development or portable one with its own `XDG_DATA_HOME`) has a socket of its own, as it
//!    has a lock of its own. A socket file already there belongs to an instance of this
//!    profile that is gone, since the lock was free, so it is replaced.
//! 3. **Taken:** another instance runs. This launch sends it a [`Raise`] (its
//!    `XDG_ACTIVATION_TOKEN` and its arguments, capped so the message stays whole: see
//!    [`Raise::encode`]) and waits for the answer (below); once acknowledged, `main` exits 0
//!    ([`Claim::HandedOff`]): GPUI never starts and no window opens.
//! 4. **Neither** (the lock cannot be created, the running instance does not answer, or it
//!    is quitting and lets the message go): the launch starts normally
//!    ([`Claim::Unguarded`], with the reason for the log). Two instances on one database are
//!    safe (leases); a launch never ends with nothing on screen because of the guard.
//!
//! # The hand-over
//!
//! The primary's listener thread starts inside [`claim`], before logging, the database and
//! GPUI, and blocks in `accept` (no timer, no wake-ups while idle). For each second launch it
//! reads the message (one total deadline of half a second, so a peer that trickles bytes
//! cannot hold it), answers `w` ("queued") at once and queues a [`Handoff`] for the app. The
//! final `ok` is written only when the app has taken it ([`Handoff::take`], done by [`serve`]
//! on the UI thread). A second launch therefore:
//!
//! - learns within half a second whether a live primary got its message (`w`); a primary that
//!   never answers is taken as hung, and the launch starts on its own;
//! - then waits up to [`HANDOFF_TIMEOUT`] for the `ok`, so a launch during the primary's own
//!   start-up (a double click, a session restore, a cold start) waits until the primary's
//!   app is running instead of starting a second instance;
//! - starts on its own when the primary lets the message go without taking it (it is quitting,
//!   or failed to start): the connection closes without the `ok`.
//!
//! # Versions
//!
//! The primary may be an older or a newer Lycoris than the launch (an upgrade without
//! quitting). The message is a list of tagged fields ([`Raise::encode`]), and both directions
//! are covered:
//!
//! - **A newer launch, an older primary.** Primaries before the working-directory field
//!   (`c`) refuse a message that has one: they close the connection without the `w`. The
//!   launch then sends the message once more without that field, which every primary reads.
//!   Such a primary only raises its window, so nothing is lost with the field.
//! - **An older launch, a newer primary.** A field this version does not know is skipped,
//!   not refused, so a later version can add fields without this dance.
//!
//! # Raising the window
//!
//! [`serve`] calls `Window::activate_window` on the main window for each hand-over. On X11
//! that brings the window to the front and focuses it. **On Wayland it marks the window as
//! needing attention instead** (the taskbar entry is highlighted): GPUI 0.3.15 activates a
//! window only with an activation token of its own, and the KDE and GNOME compositors refuse
//! focus without one from a recent user action. The second launch's own
//! `XDG_ACTIVATION_TOKEN` is passed along with the message, but GPUI has no way to use a
//! foreign token, so it is not used yet. This is accepted.
//!
//! # Speed
//!
//! The lock try is one `open` and one `flock` (well under a millisecond); a second launch to
//! a running primary does that, connects, writes one short message and reads three bytes, so
//! it exits within tens of milliseconds of starting.

use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::App;
use lycoris_store::{Paths, PrimaryLock};

use crate::navigation::in_main_window;

/// The start of the primary instance's socket name, in the runtime directory; the rest is a
/// hash of the profile's data directory ([`socket_path`]).
pub const SOCKET_PREFIX: &str = "primary-";

/// The first field of every message, naming the format.
const MAGIC: &[u8] = b"lycoris-raise-1";
/// The primary's first answer: the message arrived and waits for the app.
const QUEUED: &[u8] = b"w";
/// The primary's final answer: the app has the message.
const ACK: &[u8] = b"ok";
/// The largest message: [`Raise::encode`] keeps every message within it, and the primary
/// reads no more.
pub const MAX_MESSAGE: usize = 64 * 1024;
/// How long either side waits on the other for a read or write: a primary that takes longer
/// to say `w` is taken as hung, and a peer that takes longer to send its message is dropped.
const IO_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a second launch waits, after the primary queued its message, for the primary's
/// app to take it (module docs): longer than a cold start, short enough that a primary stuck
/// before its first frame still lets a launch through.
pub const HANDOFF_TIMEOUT: Duration = Duration::from_secs(10);
/// The pause after a failed `accept` (too many open files): the listener never spins.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);
/// Connection attempts, for the moment between a primary taking the lock and listening.
const CONNECT_TRIES: u32 = 5;
/// The pause between connection attempts.
const CONNECT_PAUSE: Duration = Duration::from_millis(5);
/// The flags that start a measurement run (see [`takes_part`]).
const MEASUREMENT_FLAGS: [&str; 3] = [
    "--exit-after-first-frame",
    "--measure-idle",
    "--measure-frames",
];

/// What a second launch hands to the running instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Raise {
    /// The launch's `XDG_ACTIVATION_TOKEN` (Wayland), if it had one (module docs).
    pub activation_token: Option<String>,
    /// The launch's arguments after the program name.
    pub args: Vec<String>,
    /// The launch's working directory, for resolving relative paths and `pr`/`issue` numbers.
    /// Older launches omit it (`None`).
    pub cwd: Option<PathBuf>,
}

impl Raise {
    /// The message for a launch with `args` (after the program name) and `activation_token`.
    pub fn new(args: &[OsString], activation_token: Option<String>) -> Raise {
        Raise {
            activation_token: activation_token.filter(|token| !token.is_empty()),
            args: args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            cwd: None,
        }
    }

    /// Attaches the launch's working directory.
    #[must_use]
    pub fn with_cwd(mut self, cwd: Option<PathBuf>) -> Raise {
        self.cwd = cwd.filter(|dir| !dir.as_os_str().is_empty());
        self
    }

    /// The bytes sent: NUL-terminated fields, the format name first, then `t<token>`,
    /// `c<cwd>` and one `a<argument>` per argument (a NUL inside one ends it there).
    ///
    /// The working directory goes as the bytes the system gave, so one that is not UTF-8
    /// arrives as it is and `lycoris .` typed there names the directory that exists.
    ///
    /// Never longer than [`MAX_MESSAGE`]: fields that would pass it are left out whole, so
    /// the message always decodes and the hand-over still happens; arguments past the cap are
    /// dropped.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.push(0);
        let fields = self
            .activation_token
            .iter()
            .map(|token| (b't', token.as_bytes()))
            .chain(
                self.cwd
                    .iter()
                    .map(|dir| (b'c', dir.as_os_str().as_bytes())),
            )
            .chain(self.args.iter().map(|arg| (b'a', arg.as_bytes())));
        for (tag, text) in fields {
            let text = text.split(|&byte| byte == 0).next().unwrap_or_default();
            if bytes.len() + text.len() + 2 > MAX_MESSAGE {
                break;
            }
            bytes.push(tag);
            bytes.extend_from_slice(text);
            bytes.push(0);
        }
        bytes
    }

    /// Reads [`Raise::encode`]'s bytes; `None` for anything else. Messages written by older
    /// versions (without a `c` working-directory field) decode with `cwd: None`, and a field
    /// with a tag this version does not know is skipped (module docs, "Versions").
    pub fn decode(bytes: &[u8]) -> Option<Raise> {
        let mut fields = bytes.strip_suffix(&[0])?.split(|&byte| byte == 0);
        if fields.next()? != MAGIC {
            return None;
        }
        let mut raise = Raise::default();
        for field in fields {
            let (&tag, text) = field.split_first()?;
            match tag {
                b't' => raise.activation_token = Some(String::from_utf8_lossy(text).into_owned()),
                b'c' => {
                    if !text.is_empty() {
                        raise.cwd = Some(PathBuf::from(OsString::from_vec(text.to_vec())));
                    }
                }
                b'a' => raise.args.push(String::from_utf8_lossy(text).into_owned()),
                _ => {}
            }
        }
        Some(raise)
    }

    /// The message for a primary that predates the working-directory field (module docs,
    /// "Versions"): the same launch without it.
    fn for_older_primary(&self) -> Raise {
        Raise {
            cwd: None,
            ..self.clone()
        }
    }
}

/// A second launch's message, queued by the listener until the app takes it.
///
/// [`take`](Handoff::take) tells the second launch it was handed over (it then exits);
/// dropping it untaken closes the connection without the acknowledgement, and the second
/// launch starts on its own.
#[derive(Debug)]
pub struct Handoff {
    raise: Raise,
    taken: std::sync::mpsc::Sender<()>,
}

impl Handoff {
    /// The second launch's message.
    pub fn raise(&self) -> &Raise {
        &self.raise
    }

    /// The app has the message: acknowledges it to the second launch.
    pub fn take(self) -> Raise {
        // The waiting thread may have given up already; the launch then started on its own.
        self.taken.send(()).ok();
        self.raise
    }
}

/// The hand-overs the listener queued, in arrival order: drained by [`serve`].
pub type Handoffs = mpsc::UnboundedReceiver<Handoff>;

/// What a launch is, decided by [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// The only instance: keep the lock for the whole run and [`serve`] the hand-overs.
    Primary(Primary),
    /// Another instance runs and has the message: exit 0 without starting GPUI.
    HandedOff,
    /// No guard for this run; start normally and log why.
    Unguarded(String),
}

impl Claim {
    /// Whether `main` goes on to start the app; `false` only for [`Claim::HandedOff`].
    pub fn starts_app(&self) -> bool {
        !matches!(self, Claim::HandedOff)
    }
}

/// The primary instance's lock and, when its socket could be bound, the hand-overs its
/// listener (already running) queues.
#[derive(Debug)]
pub struct Primary {
    /// Held for the whole run: dropping it lets the next launch become the primary.
    pub lock: PrimaryLock,
    /// What second launches handed over; `None` when the socket could not be bound or the
    /// listener not started (second launches then start normally).
    pub handoffs: Option<Handoffs>,
}

/// What `main` does with a launch, from [`start`].
#[derive(Debug)]
pub enum Launch {
    /// Another instance has the launch's message: exit 0 without starting anything.
    HandedOff,
    /// Start the app, keeping the guard until `main` returns.
    Run(Guard),
}

/// The single-instance state of a launch that starts the app: the primary lock (when this
/// is the primary), its hand-overs until [`serve`] takes them, and why there is no guard
/// otherwise.
///
/// The lock is released when the guard drops, so `main` keeps it until the app has quit.
#[derive(Debug, Default)]
pub struct Guard {
    lock: Option<PrimaryLock>,
    handoffs: Option<Handoffs>,
    unguarded: Option<String>,
}

impl Guard {
    /// Whether this launch holds the primary lock.
    pub fn is_primary(&self) -> bool {
        self.lock.is_some()
    }

    /// Why this launch runs without the guard, for the log (`None` for the primary and for
    /// launches that do not take part).
    pub fn unguarded_reason(&self) -> Option<&str> {
        self.unguarded.as_deref()
    }

    /// The hand-overs for [`serve`], once; the lock stays in the guard.
    pub fn take_handoffs(&mut self) -> Option<Handoffs> {
        self.handoffs.take()
    }
}

/// Decides what a launch with `args` (after the program name) does: measurement runs and
/// launches without `paths` start unguarded; every other launch goes through [`claim`] with
/// a [`Raise`] of its arguments and `activation_token` (module docs).
pub fn start(paths: Option<&Paths>, args: &[OsString], activation_token: Option<String>) -> Launch {
    start_in(paths, args, activation_token, None)
}

/// Like [`start`], carrying the launch's working directory (`cwd`) so relative paths and
/// `pr`/`issue` numbers resolve against where the second launch was started.
pub fn start_in(
    paths: Option<&Paths>,
    args: &[OsString],
    activation_token: Option<String>,
    cwd: Option<PathBuf>,
) -> Launch {
    let Some(paths) = paths.filter(|_| takes_part(args)) else {
        return Launch::Run(Guard::default());
    };
    let raise = Raise::new(args, activation_token).with_cwd(cwd);
    match claim(paths, &raise) {
        Claim::HandedOff => Launch::HandedOff,
        Claim::Primary(Primary { lock, handoffs }) => Launch::Run(Guard {
            lock: Some(lock),
            handoffs,
            unguarded: None,
        }),
        Claim::Unguarded(reason) => Launch::Run(Guard {
            unguarded: Some(reason),
            ..Guard::default()
        }),
    }
}

/// Whether a launch with `args` takes part in the single-instance guard: every launch except
/// the measurement runs (module docs).
pub fn takes_part(args: &[OsString]) -> bool {
    !args
        .iter()
        .any(|arg| MEASUREMENT_FLAGS.iter().any(|flag| arg == *flag))
}

/// The primary's socket for `paths`: `primary-<hash of the data directory>.sock` in
/// `$XDG_RUNTIME_DIR/lycoris`, else in `<cache>/run`. One per profile, like the lock.
pub fn socket_path(paths: &Paths) -> PathBuf {
    paths
        .runtime
        .clone()
        .unwrap_or_else(|| paths.cache.join("run"))
        .join(format!(
            "{SOCKET_PREFIX}{:016x}.sock",
            fnv1a(paths.data.as_os_str().as_bytes())
        ))
}

/// FNV-1a, 64 bits: a short, stable name for a path (not a security boundary; the directory
/// is private).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Decides what this launch is and, for a second launch, hands `raise` over (module docs).
/// A second launch blocks for half a second at most when the running instance does not
/// answer, and up to [`HANDOFF_TIMEOUT`] while it is starting.
pub fn claim(paths: &Paths, raise: &Raise) -> Claim {
    let socket = socket_path(paths);
    match lycoris_store::take_primary_in(&paths.data) {
        Ok(Some(lock)) => {
            let handoffs = match bind(&socket).and_then(listen) {
                Ok(handoffs) => Some(handoffs),
                Err(error) => {
                    tracing::warn!(%error, socket = %socket.display(), "a second launch can't reach this one");
                    None
                }
            };
            Claim::Primary(Primary { lock, handoffs })
        }
        Ok(None) => match hand_over(&socket, raise) {
            Ok(()) => Claim::HandedOff,
            Err(error) => Claim::Unguarded(format!(
                "Lycoris is already running but did not take over at {} ({error}); starting another instance",
                socket.display()
            )),
        },
        Err(error) => Claim::Unguarded(format!(
            "no single-instance lock ({error}); starting without one"
        )),
    }
}

/// Binds the primary's socket, replacing a file left by an instance that is gone.
fn bind(socket: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = socket.parent() {
        lycoris_store::create_private_dir(dir)?;
    }
    match std::fs::remove_file(socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    UnixListener::bind(socket)
}

/// Sends `raise` to the instance listening on `socket` and waits for it to be taken (module
/// docs). A primary that refuses a message with a working directory is an older one: it gets
/// the message once more without it ("Versions").
fn hand_over(socket: &Path, raise: &Raise) -> io::Result<()> {
    let answer = match send(socket, raise)? {
        Answer::Refused if raise.cwd.is_some() => send(socket, &raise.for_older_primary())?,
        answer => answer,
    };
    match answer {
        Answer::Taken => Ok(()),
        Answer::Refused => Err(no_answer("the message was not queued")),
        Answer::LetGo => Err(no_answer("the running instance let the message go")),
    }
}

/// What the primary did with one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// Queued and taken by the app: the launch is handed over.
    Taken,
    /// The connection closed without the `w`: the primary could not read the message.
    Refused,
    /// Queued, then let go without the `ok`: the primary is quitting or never started.
    LetGo,
}

/// Sends one message to the instance listening on `socket` and reads its answer. An error is
/// a primary that cannot be reached or does not answer in time.
fn send(socket: &Path, raise: &Raise) -> io::Result<Answer> {
    let mut stream = connect(socket)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&raise.encode())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    if read_answer(&mut stream, QUEUED.len())? != QUEUED {
        return Ok(Answer::Refused);
    }
    stream.set_read_timeout(Some(HANDOFF_TIMEOUT))?;
    if read_answer(&mut stream, ACK.len())? != ACK {
        return Ok(Answer::LetGo);
    }
    Ok(Answer::Taken)
}

/// Reads up to `len` bytes of the primary's answer; fewer when it closed the connection.
fn read_answer(stream: &mut UnixStream, len: usize) -> io::Result<Vec<u8>> {
    let mut answer = Vec::with_capacity(len);
    stream
        .take(u64::try_from(len).unwrap_or(u64::MAX))
        .read_to_end(&mut answer)?;
    Ok(answer)
}

fn no_answer(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Connects to `socket`, trying again briefly while the primary is between taking the lock
/// and listening.
fn connect(socket: &Path) -> io::Result<UnixStream> {
    let mut tries = 1;
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(error)
                if tries < CONNECT_TRIES
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
            {
                tries += 1;
                #[expect(
                    clippy::disallowed_methods,
                    reason = "before GPUI starts there is no executor; the pause is 5 ms"
                )]
                std::thread::sleep(CONNECT_PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Serves second launches for the rest of the run: the UI thread brings the main window
/// forward for each hand-over ([`raise_main_window`]) and then takes it, which acknowledges
/// it. Hand-overs queued before the app started are served first, in order.
pub fn serve(mut handoffs: Handoffs, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(handoff) = handoffs.next().await {
            cx.update(|cx| raise_main_window(handoff.raise(), cx));
            handoff.take();
        }
    })
    .detach();
}

/// Starts the thread that answers second launches on `listener`: it blocks in `accept` (no
/// wake-ups while idle), reads each message within one deadline, answers `w` and queues a
/// [`Handoff`]. A short-lived thread per message writes the `ok` once the app takes it, or
/// closes the connection when it is let go or not taken within [`HANDOFF_TIMEOUT`]. The
/// listener ends when the receiver is dropped and the next launch knocks.
pub fn listen(listener: UnixListener) -> io::Result<Handoffs> {
    let (sender, handoffs) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("lycoris-raise".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(error) => {
                        tracing::debug!(%error, "accepting a second launch failed");
                        #[expect(
                            clippy::disallowed_methods,
                            reason = "the listener's own thread; a failing accept must not spin"
                        )]
                        std::thread::sleep(ACCEPT_PAUSE);
                        continue;
                    }
                };
                if sender.is_closed() {
                    // The app is gone or quitting: the launch starts on its own.
                    break;
                }
                let raise = match receive(&mut stream, rustix::process::geteuid().as_raw()) {
                    Ok(raise) => raise,
                    Err(error) => {
                        tracing::debug!(%error, "a second launch's message was unreadable");
                        continue;
                    }
                };
                let (taken, receipt) = std::sync::mpsc::channel();
                if sender.unbounded_send(Handoff { raise, taken }).is_err() {
                    break;
                }
                let waiter = std::thread::Builder::new()
                    .name("lycoris-raise-wait".into())
                    .spawn(move || acknowledge_when_taken(stream, &receipt));
                if let Err(error) = waiter {
                    tracing::debug!(%error, "can't wait for the app to take a hand-over");
                }
            }
        })?;
    Ok(handoffs)
}

/// Reads one message from a second launch, within one deadline for the whole message, and
/// answers that it is queued.
///
/// Only a launch by `user` (the app's own effective user id) is heard: the kernel
/// names the connecting process's user (`SO_PEERCRED`), and anyone else's connection is closed
/// unread and unanswered. The socket's directory is private already; this holds even if that
/// directory were not.
fn receive(stream: &mut UnixStream, user: u32) -> io::Result<Raise> {
    let peer = rustix::net::sockopt::socket_peercred(&*stream)?;
    if peer.uid.as_raw() != user {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a launch by another user",
        ));
    }
    let deadline = Instant::now() + IO_TIMEOUT;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "message too slow"));
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut chunk)? {
            0 => break,
            read => bytes.extend_from_slice(chunk.get(..read).unwrap_or_default()),
        }
        if bytes.len() > MAX_MESSAGE {
            return Err(no_answer("message too long"));
        }
    }
    let raise = Raise::decode(&bytes).ok_or_else(|| no_answer("not a raise message"))?;
    stream.write_all(QUEUED)?;
    Ok(raise)
}

/// Writes the final `ok` once the app took the hand-over; closes without it when the app let
/// it go or did not take it in time.
fn acknowledge_when_taken(mut stream: UnixStream, receipt: &std::sync::mpsc::Receiver<()>) {
    if receipt.recv_timeout(HANDOFF_TIMEOUT).is_ok()
        && let Err(error) = stream.write_all(ACK)
    {
        tracing::debug!(%error, "the second launch left before its acknowledgement");
    }
}

/// Brings the main window forward for a second launch (on Wayland: marks it as needing
/// attention, module docs) and routes its command-line arguments through [`crate::cli`].
///
/// While Lycoris runs in the background (`[background] keep_running`) there is no
/// window to bring forward: a new one opens. A launch with `--background` (the login
/// autostart entry, started while Lycoris already runs) neither opens nor raises anything.
pub fn raise_main_window(raise: &Raise, cx: &mut App) {
    tracing::info!(arguments = raise.args.len(), "a second launch handed over");
    if raise
        .args
        .iter()
        .any(|arg| arg == crate::background::BACKGROUND_FLAG)
    {
        return;
    }
    crate::background::show_main_window(cx);
    in_main_window(cx, |window, _| window.activate_window());
    crate::cli::route_args(&raise.args, raise.cwd.as_deref(), cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message from another user's process is never read or answered; the app's
    /// own user's is.
    #[test]
    fn only_a_launch_by_the_same_user_is_heard() {
        let us = rustix::process::geteuid().as_raw();
        let message = Raise::new(&["src".into()], None).encode();
        for (user, heard) in [(us.wrapping_add(1), false), (us, true)] {
            let (mut launch, mut primary) = UnixStream::pair().unwrap();
            launch.write_all(&message).unwrap();
            launch.shutdown(std::net::Shutdown::Write).unwrap();
            let received = receive(&mut primary, user);
            drop(primary);
            let mut answer = Vec::new();
            // Closed unread, the connection is reset: that too is no answer.
            let _ = launch.read_to_end(&mut answer);
            if heard {
                assert_eq!(received.unwrap(), Raise::decode(&message).unwrap());
                assert_eq!(answer, QUEUED);
            } else {
                let error = received.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
                assert!(answer.is_empty(), "no answer to another user");
            }
        }
    }

    #[test]
    fn a_raise_survives_its_encoding() {
        let raise = Raise::new(
            &["--flag".into(), "a path/with spaces".into()],
            Some("token-1".into()),
        )
        .with_cwd(Some(PathBuf::from("/work/my repo")));
        assert_eq!(Raise::decode(&raise.encode()), Some(raise));
        let bare = Raise::new(&[], Some(String::new()));
        assert_eq!(bare.activation_token, None, "an empty token is no token");
        assert_eq!(bare.cwd, None);
        assert_eq!(Raise::decode(&bare.encode()), Some(bare));
        assert_eq!(Raise::decode(b"something else\0"), None);
        assert_eq!(Raise::decode(b""), None);
    }

    #[test]
    fn old_format_raise_messages_without_cwd_still_decode() {
        let legacy = b"lycoris-raise-1\0ttoken-old\0a/path/to/repo\0";
        assert_eq!(
            Raise::decode(legacy),
            Some(Raise {
                activation_token: Some("token-old".into()),
                args: vec!["/path/to/repo".into()],
                cwd: None,
            })
        );
    }

    /// A working directory that is not UTF-8 arrives byte for byte.
    #[test]
    fn a_working_directory_that_is_not_utf8_arrives_as_it_is() {
        let cwd = PathBuf::from(OsString::from_vec(b"/work/caf\xe9/repo".to_vec()));
        assert!(cwd.to_str().is_none(), "the test path is not UTF-8");
        let raise = Raise::new(&[".".into()], None).with_cwd(Some(cwd.clone()));
        let decoded = Raise::decode(&raise.encode()).expect("it decodes");
        assert_eq!(decoded.cwd, Some(cwd));
        assert_eq!(decoded.args, ["."]);
    }

    /// A later version may add a field: this one skips it and keeps the rest.
    #[test]
    fn a_field_this_version_does_not_know_is_skipped() {
        let newer = b"lycoris-raise-1\0ttoken\0zsomething new\0c/work/repo\0a--flag\0";
        assert_eq!(
            Raise::decode(newer),
            Some(Raise {
                activation_token: Some("token".into()),
                args: vec!["--flag".into()],
                cwd: Some(PathBuf::from("/work/repo")),
            })
        );
    }

    /// The decoder of primaries before the working-directory field: any tag but `t` and `a`
    /// refuses the whole message.
    fn decode_as_the_first_format(bytes: &[u8]) -> Option<Vec<String>> {
        let mut fields = bytes.strip_suffix(&[0])?.split(|&byte| byte == 0);
        if fields.next()? != MAGIC {
            return None;
        }
        let mut args = Vec::new();
        for field in fields {
            let (&tag, text) = field.split_first()?;
            match tag {
                b't' => {}
                b'a' => args.push(String::from_utf8_lossy(text).into_owned()),
                _ => return None,
            }
        }
        Some(args)
    }

    /// Lycoris was upgraded while it runs. The running (older) primary refuses a
    /// message with the working directory; the new launch must still hand over, not start a
    /// second instance.
    #[test]
    fn an_older_primary_still_takes_a_new_launch() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let _lock = lycoris_store::take_primary_in(&paths.data)
            .unwrap()
            .expect("the lock is free");
        let listener = bind(&socket_path(&paths)).unwrap();
        let (seen, messages) = std::sync::mpsc::channel();
        let older = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                let decoded = decode_as_the_first_format(&bytes);
                seen.send(decoded.clone()).unwrap();
                if decoded.is_some() {
                    stream.write_all(QUEUED).unwrap();
                    stream.write_all(ACK).unwrap();
                    break;
                }
                // Refused: the older primary closes the connection without an answer.
            }
        });

        let raise = Raise::new(&["src".into()], None).with_cwd(Some(PathBuf::from("/work/repo")));
        let claimed = claim(&paths, &raise);
        assert!(matches!(claimed, Claim::HandedOff), "{claimed:?}");
        older.join().unwrap();
        assert_eq!(
            messages.try_iter().collect::<Vec<_>>(),
            [None, Some(vec!["src".to_owned()])],
            "refused with the working directory, taken without it"
        );
    }

    #[test]
    fn arguments_past_the_cap_are_left_out_whole_and_the_message_still_decodes() {
        let args: Vec<OsString> = (0..3_000)
            .map(|index| format!("/a/long/enough/path/number-{index:06}/file.txt").into())
            .collect();
        let bytes = Raise::new(&args, Some("token".into())).encode();
        assert!(bytes.len() <= MAX_MESSAGE, "{} bytes", bytes.len());
        let decoded = Raise::decode(&bytes).expect("a capped message decodes");
        assert_eq!(decoded.activation_token.as_deref(), Some("token"));
        let kept = decoded.args.len();
        assert!(kept > 1_000 && kept < 3_000, "{kept} arguments kept");
        let expected: Vec<String> = args
            .iter()
            .take(kept)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(decoded.args, expected, "the first ones, each whole");
    }

    #[test]
    fn measurement_runs_and_only_they_stay_out_of_the_guard() {
        assert!(takes_part(&[]));
        assert!(takes_part(&["--unknown".into()]));
        for flag in MEASUREMENT_FLAGS {
            assert!(!takes_part(&[flag.into(), "5".into()]), "{flag}");
        }
    }

    #[test]
    fn each_profile_has_its_own_socket() {
        let a = Paths::under(Path::new("/profiles/a"));
        let mut b = a.clone();
        b.data = PathBuf::from("/profiles/b/data");
        assert_ne!(socket_path(&a), socket_path(&b));
        assert_eq!(socket_path(&a).parent(), socket_path(&b).parent());
        assert_eq!(socket_path(&a), socket_path(&a.clone()), "stable");
    }

    #[test]
    fn the_second_launch_hands_over_and_never_starts_the_app() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let Claim::Primary(Primary {
            lock: _lock,
            handoffs: Some(mut handoffs),
        }) = claim(&paths, &Raise::default())
        else {
            panic!("the first launch is the primary");
        };
        let raise = Raise::new(&["--x".into()], Some("tok".into()));
        let second = {
            let raise = raise.clone();
            std::thread::spawn(move || claim(&paths, &raise))
        };
        let handoff = futures::executor::block_on(handoffs.next()).expect("queued");
        assert_eq!(handoff.take(), raise);
        let second = second.join().unwrap();
        assert!(matches!(second, Claim::HandedOff), "{second:?}");
        assert!(!second.starts_app());
    }

    #[test]
    fn a_hand_over_the_app_lets_go_is_not_acknowledged() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let Claim::Primary(Primary {
            lock: _lock,
            handoffs: Some(mut handoffs),
        }) = claim(&paths, &Raise::default())
        else {
            panic!("the first launch is the primary");
        };
        let second = {
            let paths = paths.clone();
            std::thread::spawn(move || claim(&paths, &Raise::default()))
        };
        // The app is quitting: it drops the message without taking it.
        drop(futures::executor::block_on(handoffs.next()).expect("queued"));
        let second = second.join().unwrap();
        assert!(matches!(second, Claim::Unguarded(_)), "{second:?}");

        // Once the app is gone, a launch is not queued at all and starts on its own.
        drop(handoffs);
        let claimed = claim(&paths, &Raise::default());
        assert!(matches!(claimed, Claim::Unguarded(_)), "{claimed:?}");
    }

    #[test]
    fn a_socket_left_by_a_crashed_primary_is_replaced_and_a_silent_one_is_not_waited_on() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let socket = socket_path(&paths);
        // A crashed primary left its socket file; nobody holds the lock.
        lycoris_store::create_private_dir(socket.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());
        let Claim::Primary(primary) = claim(&paths, &Raise::default()) else {
            panic!("the lock was free");
        };
        assert!(primary.handoffs.is_some(), "the stale socket was replaced");

        // A primary that holds the lock but never answers (its socket bound, nobody
        // accepting): the launch starts on its own within the read time-out.
        std::fs::remove_file(&socket).unwrap();
        let _silent = UnixListener::bind(&socket).unwrap();
        let started = Instant::now();
        let claimed = claim(&paths, &Raise::default());
        assert!(matches!(claimed, Claim::Unguarded(_)), "{claimed:?}");
        assert!(claimed.starts_app());
        assert!(started.elapsed() < HANDOFF_TIMEOUT, "not waited on");
        drop(primary);
    }

    #[test]
    fn start_keeps_measurement_runs_out_and_the_primary_lock_in_its_guard() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let Launch::Run(measuring) = start(Some(&paths), &["--measure-idle".into()], None) else {
            panic!("a measurement run starts");
        };
        assert!(!measuring.is_primary(), "and takes no part in the guard");
        assert_eq!(measuring.unguarded_reason(), None);

        let Launch::Run(mut primary) = start(Some(&paths), &[], None) else {
            panic!("the first launch starts");
        };
        assert!(primary.is_primary());
        let mut handoffs = primary.take_handoffs().expect("listening");
        assert!(primary.take_handoffs().is_none(), "taken once");
        // While the guard lives, the lock is held even with the hand-overs taken out.
        let second = {
            let paths = paths.clone();
            std::thread::spawn(move || start(Some(&paths), &["x".into()], None))
        };
        let handoff = futures::executor::block_on(handoffs.next()).expect("queued");
        assert_eq!(handoff.take().args, ["x"]);
        assert!(matches!(second.join().unwrap(), Launch::HandedOff));

        drop(handoffs);
        drop(primary);
        let Launch::Run(next) = start(Some(&paths), &[], None) else {
            panic!("the next launch starts");
        };
        assert!(next.is_primary(), "the dropped guard released the lock");
    }
}
