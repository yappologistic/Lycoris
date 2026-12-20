//! The credential protocol over a real socket: the helper client against a [`Listener`], the
//! socket's security properties, and the environment git receives. The full chain through a
//! real `git fetch` and the real executable is tested in `lycoris-app` (`tests/it/helper.rs`).

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use lycoris_git::credential::{
    CredentialAction, HelperError, IpcEndpoint, Listener, Reply, Request, SecretString,
    run_credential_helper,
};
use lycoris_git::{GitCommand, GitEnv, Interrupt};
use parking_lot::Mutex;

const TOKEN: &str = "gho_credentialTestTokenNeverPrinted";

/// A listener that records requests and answers with `reply`.
fn listener(dir: &std::path::Path, reply: Reply) -> (Listener, Arc<Mutex<Vec<Request>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let listener = Listener::bind(
        dir,
        Arc::new(move |request| {
            record.lock().push(request);
            reply.clone()
        }),
    )
    .unwrap();
    (listener, seen)
}

/// What the helper process would read from its environment.
fn endpoint(listener: &Listener) -> IpcEndpoint {
    let env = listener.git_env(&GitEnv::user(), &[]);
    IpcEndpoint {
        socket: env.var("LYCORIS_IPC").flatten().unwrap().into(),
        nonce: env
            .var("LYCORIS_IPC_NONCE")
            .flatten()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    }
}

fn helper(operation: &str, endpoint: &IpcEndpoint, input: &str) -> Result<String, HelperError> {
    let mut output = Vec::new();
    run_credential_helper(
        operation,
        Some(endpoint),
        &mut input.as_bytes(),
        &mut output,
    )?;
    Ok(String::from_utf8(output).unwrap())
}

fn token_reply() -> Reply {
    Reply::credential("x-access-token", SecretString::new(TOKEN))
}

#[test]
fn get_returns_the_credential_in_git_format() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, seen) = listener(dir.path(), token_reply());
    let output = helper(
        "get",
        &endpoint(&listener),
        "protocol=https\nhost=github.com\npath=cli/cli.git\nusername=octocat\n\n",
    )
    .unwrap();
    assert_eq!(
        output,
        format!("username=x-access-token\npassword={TOKEN}\n")
    );
    assert_eq!(
        *seen.lock(),
        [Request::Credential {
            action: CredentialAction::Get,
            protocol: "https".to_owned(),
            host: "github.com".to_owned(),
            path: Some("cli/cli.git".to_owned()),
            username: Some("octocat".to_owned()),
        }]
    );
}

#[test]
fn a_refused_get_tells_git_to_stop_asking() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = listener(dir.path(), Reply::Cancel);
    let output = helper(
        "get",
        &endpoint(&listener),
        "protocol=https\nhost=github.com\n",
    )
    .unwrap();
    assert_eq!(output, "quit=1\n");
}

#[test]
fn store_and_erase_reach_the_app_without_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, seen) = listener(dir.path(), token_reply());
    let input =
        format!("protocol=https\nhost=github.com\nusername=x-access-token\npassword={TOKEN}\n");
    for operation in ["store", "erase"] {
        let output = helper(operation, &endpoint(&listener), &input).unwrap();
        assert_eq!(output, "", "git reads nothing back from {operation}");
    }
    let seen = seen.lock();
    let actions: Vec<CredentialAction> = seen
        .iter()
        .map(|request| match request {
            Request::Credential { action, .. } => *action,
            Request::Askpass(_) => panic!("{request:?}"),
        })
        .collect();
    assert_eq!(actions, [CredentialAction::Store, CredentialAction::Erase]);
    assert!(!format!("{seen:?}").contains(TOKEN));
}

#[test]
fn unknown_operations_are_ignored_without_contacting_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, seen) = listener(dir.path(), token_reply());
    assert_eq!(helper("capability", &endpoint(&listener), "").unwrap(), "");
    assert!(seen.lock().is_empty());
}

#[test]
fn a_wrong_nonce_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, seen) = listener(dir.path(), token_reply());
    let mut forged = endpoint(&listener);
    forged.nonce = "0".repeat(32);
    let result = helper("get", &forged, "protocol=https\nhost=github.com\n");
    assert!(matches!(result, Err(HelperError::Refused)), "{result:?}");
    assert!(seen.lock().is_empty(), "the app was never asked");
}

#[test]
fn the_socket_is_private_and_removed_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = listener(dir.path(), token_reply());
    let socket = listener.socket_path().to_owned();
    let socket_dir = socket.parent().unwrap().to_owned();
    assert_eq!(socket_dir, dir.path().join("lycoris"));
    let mode = std::fs::metadata(&socket_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(socket.exists());
    let endpoint = endpoint(&listener);
    drop(listener);
    assert!(!socket.exists(), "the socket file is deleted");
    let result = helper("get", &endpoint, "protocol=https\nhost=github.com\n");
    assert!(
        matches!(result, Err(HelperError::Connect { .. })),
        "{result:?}"
    );
}

#[test]
fn an_existing_socket_directory_is_tightened_and_a_symlink_refused() {
    let dir = tempfile::tempdir().unwrap();
    let socket_dir = dir.path().join("lycoris");
    std::fs::create_dir(&socket_dir).unwrap();
    std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (listener, _) = listener(dir.path(), Reply::Cancel);
    let mode = std::fs::metadata(&socket_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    drop(listener);

    let elsewhere = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), runtime.path().join("lycoris")).unwrap();
    let result = Listener::bind(runtime.path(), Arc::new(|_| Reply::Cancel));
    assert!(
        result.is_err(),
        "a symlinked socket directory could be someone else's"
    );
}

#[test]
fn a_missing_runtime_directory_is_created_private() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run").join("lycoris");
    let (listener, _) = listener(&runtime, Reply::Cancel);
    for created in [&runtime, &runtime.join("lycoris")] {
        let mode = std::fs::metadata(created).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", created.display());
    }
    assert!(listener.socket_path().starts_with(&runtime));
}

#[test]
fn the_helper_outside_an_operation_fails_with_one_line() {
    let mut output = Vec::new();
    let error = run_credential_helper("get", None, &mut "protocol=https\n".as_bytes(), &mut output)
        .unwrap_err();
    assert!(matches!(error, HelperError::NoEndpoint));
    let message = error.to_string();
    assert!(
        !message.is_empty() && !message.contains('\n'),
        "{message:?}"
    );
    assert_eq!(output, b"", "nothing for git to read");
}

#[test]
fn git_sees_lycoris_as_the_only_helper_for_account_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let repo = lycoris_testkit::TestRepo::new();
    repo.git(&["config", "--global", "credential.helper", "store"]);
    let (listener, _) = listener(dir.path(), Reply::Cancel);
    let helper_program = dir.path().join("bin dir/it's lycoris");
    let listener = listener.with_helper(&helper_program);
    let env = listener.git_env(
        &GitEnv::hermetic(repo.home()),
        &["github.com", "http://127.0.0.1:8080"],
    );

    let config = |url: &str| {
        let output = GitCommand::new(repo.path())
            .env(&env)
            .args(["config", "--get-urlmatch", "credential.helper", url])
            .run(&Interrupt::new())
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let ours = "!'".to_owned()
        + &helper_program.display().to_string().replace('\'', r"'\''")
        + "' git-credential\n";
    assert_eq!(config("https://github.com/cli/cli.git"), ours);
    assert_eq!(config("http://127.0.0.1:8080/repo.git"), ours);
    assert_eq!(
        config("https://gitlab.com/group/project.git"),
        "store\n",
        "other hosts keep the user's helpers"
    );
    let all = GitCommand::new(repo.path())
        .env(&env)
        .args([
            "config",
            "--get-all",
            "credential.https://github.com.helper",
        ])
        .run(&Interrupt::new())
        .unwrap();
    assert_eq!(
        String::from_utf8(all.stdout).unwrap(),
        format!("\n{ours}"),
        "an empty value first resets the helper list"
    );

    let helper_os = helper_program.as_os_str();
    assert_eq!(env.var("GIT_ASKPASS"), Some(Some(helper_os)));
    assert_eq!(env.var("SSH_ASKPASS"), Some(Some(helper_os)));
    assert_eq!(env.var("SSH_ASKPASS_REQUIRE"), Some(Some("force".as_ref())));
    assert_eq!(
        env.var("LYCORIS_IPC"),
        Some(Some(listener.socket_path().as_os_str()))
    );
    assert!(env.config().iter().all(|(_, value)| !value.contains(TOKEN)));
}
