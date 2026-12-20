//! The executable's helper modes, end to end: a real `git fetch` over HTTP gets its credential
//! from a test `Listener` through the `lycoris` binary acting as git's credential helper, and
//! the token never appears in any process's command line or environment.
//!
//! The HTTP server is a minimal HTTP/1.1 loop in this file that demands Basic authentication
//! and hands authenticated requests to `git http-backend` (CGI), all on 127.0.0.1.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;

use lycoris_git::credential::{CredentialAction, Listener, Reply, Request, SecretString};
use lycoris_git::{
    FetchRequest, GitCommand, GitEnv, Interrupt, Repository, RepositoryOptions, ToolCommand,
};
use lycoris_testkit::TestRepo;

const USERNAME: &str = "x-access-token";
const TOKEN: &str = "gho_E2EtokenThatMustNeverLeakAnywhere";
const HELPER: &str = env!("CARGO_BIN_EXE_lycoris");

/// Serves `root` (a folder of bare repositories) over smart HTTP until the test ends. Returns
/// the base URL.
fn serve(root: PathBuf, home: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (root, home) = (root.clone(), home.clone());
            thread::spawn(move || handle(stream, &root, &home));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn handle(stream: TcpStream, root: &Path, home: &Path) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let length: usize = header("content-length").map_or(0, |value| value.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();

    let mut stream = stream;
    let expected = format!("Basic {}", base64(format!("{USERNAME}:{TOKEN}").as_bytes()));
    if header("authorization").as_deref() != Some(expected.as_str()) {
        let response = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\n\
                        Content-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(response.as_bytes()).unwrap();
        return;
    }

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut env = GitEnv::hermetic(home)
        .with_var("GIT_PROJECT_ROOT", root)
        .with_var("GIT_HTTP_EXPORT_ALL", "1")
        .with_var("REQUEST_METHOD", &method)
        .with_var("PATH_INFO", path)
        .with_var("QUERY_STRING", query)
        .with_var("REMOTE_USER", USERNAME)
        .with_var("CONTENT_LENGTH", length.to_string());
    for (header_name, variable) in [
        ("content-type", "CONTENT_TYPE"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
        ("git-protocol", "GIT_PROTOCOL"),
    ] {
        if let Some(value) = header(header_name) {
            env = env.with_var(variable, value);
        }
    }
    let output = GitCommand::new(root)
        .env(&env)
        .arg("http-backend")
        .stdin(body)
        .run(&Interrupt::new())
        .unwrap();

    // CGI output: headers (with an optional `Status:`), a blank line, the body.
    let split = output
        .stdout
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| {
            output
                .stdout
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|at| (at, 2))
        })
        .unwrap();
    let cgi_headers = String::from_utf8_lossy(&output.stdout[..split.0]).into_owned();
    let cgi_body = &output.stdout[split.0 + split.1..];
    let mut status = "200 OK".to_owned();
    let mut response = String::new();
    for line in cgi_headers.lines() {
        if let Some(value) = line.strip_prefix("Status:") {
            status = value.trim().to_owned();
        } else {
            response.push_str(line);
            response.push_str("\r\n");
        }
    }
    let head = format!(
        "HTTP/1.1 {status}\r\n{response}Content-Length: {}\r\nConnection: close\r\n\r\n",
        cgi_body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(cgi_body).unwrap();
}

fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let bytes = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> shift & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One process that belongs to the operation (its environment names our socket).
#[derive(Debug)]
struct Seen {
    cmdline: String,
    leaks_token: bool,
}

/// Every process of this user whose environment contains `marker`, with whether the token is in
/// its command line or environment.
fn processes_with(marker: &[u8]) -> Vec<Seen> {
    let mut seen = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let dir = entry.path();
        let is_pid = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()));
        if !is_pid {
            continue;
        }
        let (Ok(environ), Ok(cmdline)) =
            (fs::read(dir.join("environ")), fs::read(dir.join("cmdline")))
        else {
            continue; // Another user's process, or one that just exited.
        };
        if !environ.windows(marker.len()).any(|window| window == marker) {
            continue;
        }
        let token = TOKEN.as_bytes();
        let leaks = |bytes: &[u8]| bytes.windows(token.len()).any(|window| window == token);
        seen.push(Seen {
            cmdline: String::from_utf8_lossy(&cmdline).replace('\0', " "),
            leaks_token: leaks(&environ) || leaks(&cmdline),
        });
    }
    seen
}

#[test]
fn a_real_fetch_gets_its_credential_through_the_helper_without_exposing_the_token() {
    let origin = TestRepo::script("write a.txt one\ncommit first");
    let bare_root = tempfile::tempdir().unwrap();
    origin.git(&[
        "clone",
        "-q",
        "--bare",
        origin.path().to_str().unwrap(),
        bare_root.path().join("hello.git").to_str().unwrap(),
    ]);
    let base = serve(bare_root.path().to_owned(), origin.home().to_owned());

    let runtime = tempfile::tempdir().unwrap();
    let (scan_tx, scan_rx) = mpsc::channel();
    // The socket path is known once the listener is bound; the answer closure needs it.
    let socket_path = Arc::new(OnceLock::<PathBuf>::new());
    let socket_for_answer = Arc::clone(&socket_path);
    let (asked_tx, asked_rx) = mpsc::channel();
    let listener = Listener::bind(
        runtime.path(),
        Arc::new(move |request: Request| {
            let _ = asked_tx.send(format!("{request:?}"));
            match request {
                Request::Credential {
                    action: CredentialAction::Get,
                    ..
                } => Reply::credential(USERNAME, SecretString::new(TOKEN)),
                Request::Credential { .. } => {
                    // `store`: git and the helper are both waiting on this answer right now.
                    let socket = socket_for_answer.get().unwrap();
                    let mut marker = b"LYCORIS_IPC=".to_vec();
                    marker.extend_from_slice(socket.as_os_str().as_encoded_bytes());
                    let _ = scan_tx.send(processes_with(&marker));
                    Reply::Cancel
                }
                Request::Askpass(_) => Reply::Cancel,
            }
        }),
    )
    .unwrap()
    .with_helper(HELPER);
    let socket = listener.socket_path().to_owned();
    socket_path.set(socket.clone()).unwrap();
    let socket_dir = socket.parent().unwrap().to_owned();

    let clone = TestRepo::new();
    clone.git(&["remote", "add", "origin", &format!("{base}/hello.git")]);
    let repo = Repository::discover_with(
        clone.path(),
        RepositoryOptions {
            env: GitEnv::hermetic(clone.home()),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let net = listener.git_env(&GitEnv::hermetic(clone.home()), &[&base]);
    repo.fetch(&FetchRequest::all(), &net, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(
        clone.rev_parse("refs/remotes/origin/main"),
        origin.rev_parse("main")
    );

    let seen = scan_rx.recv().unwrap();
    assert!(
        seen.iter().all(|process| !process.leaks_token),
        "the token is in a command line or environment: {seen:#?}"
    );
    assert!(
        seen.iter()
            .any(|process| process.cmdline.contains("git-credential store")
                && process.cmdline.starts_with(HELPER)),
        "the helper process was inspected: {seen:#?}"
    );
    assert!(
        seen.iter()
            .any(|process| process.cmdline.starts_with("git ")
                || process.cmdline.contains("git-remote-http")),
        "the git child was inspected: {seen:#?}"
    );

    let asked: Vec<String> = asked_rx.try_iter().collect();
    assert!(
        asked.iter().any(|request| request.contains("Get")),
        "{asked:?}"
    );
    assert!(
        asked.iter().all(|request| !request.contains(TOKEN)),
        "store and erase never carry the password: {asked:?}"
    );

    let mode = fs::metadata(&socket_dir).unwrap().permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o700
    );
    drop(listener);
    assert!(!socket.exists(), "the socket is removed with the listener");
}

fn run_helper(args: &[&str]) -> lycoris_git::Output {
    ToolCommand::new(HELPER)
        .args(args)
        .var("LYCORIS_IPC", "")
        .run(&Interrupt::new())
        .unwrap()
}

#[test]
fn helper_modes_outside_an_operation_fail_with_one_line() {
    for args in [
        &["git-credential", "get"][..],
        &["Password for 'https://github.com': "][..],
    ] {
        let output = run_helper(args);
        assert!(!output.success(), "{args:?} must fail");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr}");
        assert!(stderr.contains("LYCORIS_IPC"), "{stderr}");
        assert_eq!(output.stdout, b"", "{args:?} prints nothing on stdout");
    }
}

#[test]
fn an_unknown_credential_operation_is_ignored() {
    let output = run_helper(&["git-credential", "capability"]);
    assert!(output.success());
    assert_eq!(output.stdout, b"");
}

/// Runs the executable with `args` where it can reach no display and no user data, stopping
/// it after 30 s: the app, if it started instead of answering, would wait for a window.
fn run_without_display(args: &[&str]) -> lycoris_git::Output {
    let home = tempfile::tempdir().unwrap();
    let interrupt = Interrupt::new();
    let (done, finished) = mpsc::channel::<()>();
    let watchdog = {
        let interrupt = interrupt.clone();
        thread::spawn(move || {
            if finished
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_err()
            {
                interrupt.interrupt();
            }
        })
    };
    let output = ToolCommand::new(HELPER)
        .args(args)
        .var("LYCORIS_IPC", "")
        .var("DISPLAY", "")
        .var("WAYLAND_DISPLAY", "")
        .var("HOME", home.path())
        .var("XDG_RUNTIME_DIR", home.path())
        .var("XDG_CONFIG_HOME", home.path().join("config"))
        .var("XDG_DATA_HOME", home.path().join("data"))
        .var("XDG_CACHE_HOME", home.path().join("cache"))
        .var("XDG_STATE_HOME", home.path().join("state"))
        .run(&interrupt);
    let _ = done.send(());
    watchdog.join().unwrap();
    output.expect("answered before the 30 s watchdog stopped it")
}

#[test]
fn version_and_help_print_and_exit_without_starting_the_app() {
    let version = format!("lycoris {}\n", env!("CARGO_PKG_VERSION"));
    let output = run_without_display(&["--version"]);
    assert!(output.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), version);

    let output = run_without_display(&["--help"]);
    assert!(output.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.starts_with(&version), "{help}");
    assert_eq!(
        help,
        lycoris_app::cli::text(&lycoris_app::cli::Request::Help),
        "the binary prints the library's help text, whatever its wording"
    );
    assert_eq!(
        output.stderr, b"",
        "nothing is logged: the app never started"
    );
}
