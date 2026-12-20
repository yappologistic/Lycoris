//! Askpass prompts recorded from git and OpenSSH (`tests/fixtures/askpass/`) are classified
//! with what the UI needs to show, and the askpass client exchanges them with a listener.

use std::sync::Arc;

use lycoris_git::credential::{
    HelperError, IpcEndpoint, Listener, Prompt, Reply, Request, SecretString, run_askpass,
};
use parking_lot::Mutex;

#[test]
fn recorded_prompts_are_classified() {
    let cases = [
        (
            include_str!("../fixtures/askpass/passphrase.txt"),
            Prompt::Passphrase {
                key: "/home/user/.ssh/id_ed25519".to_owned(),
            },
        ),
        (
            include_str!("../fixtures/askpass/username.txt"),
            Prompt::Username {
                url: "https://example.com".to_owned(),
            },
        ),
        (
            include_str!("../fixtures/askpass/password.txt"),
            Prompt::Password {
                url: "https://octocat@example.com".to_owned(),
            },
        ),
        (
            include_str!("../fixtures/askpass/ssh_password.txt"),
            Prompt::Password {
                url: "git@git.example.com".to_owned(),
            },
        ),
        (
            include_str!("../fixtures/askpass/keyboard_interactive.txt"),
            Prompt::Password {
                url: "git@git.example.com".to_owned(),
            },
        ),
        (
            include_str!("../fixtures/askpass/security_key_pin.txt"),
            Prompt::Other {
                text: include_str!("../fixtures/askpass/security_key_pin.txt").to_owned(),
            },
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(Prompt::classify(text), expected, "{text:?}");
    }
}

#[test]
fn host_key_prompts_carry_the_fingerprint() {
    let text = include_str!("../fixtures/askpass/host_key.txt");
    let Prompt::HostKey {
        host,
        fingerprint,
        message,
    } = Prompt::classify(text)
    else {
        panic!("not classified as a host key prompt");
    };
    assert_eq!(host, "github.com (140.82.121.4)");
    assert_eq!(
        fingerprint,
        "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU"
    );
    assert!(message.starts_with("The authenticity of host"));
    assert!(message.ends_with("(yes/no/[fingerprint])?"));
}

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

fn endpoint(listener: &Listener) -> IpcEndpoint {
    let env = listener.git_env(&lycoris_git::GitEnv::user(), &[]);
    let nonce = env.var("LYCORIS_IPC_NONCE").flatten().unwrap();
    IpcEndpoint {
        socket: listener.socket_path().to_owned(),
        nonce: nonce.to_string_lossy().into_owned(),
    }
}

#[test]
fn the_askpass_client_returns_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, seen) = listener(dir.path(), Reply::Text(SecretString::new("correct horse")));
    let prompt = include_str!("../fixtures/askpass/passphrase.txt");
    let answer = run_askpass(prompt, Some(&endpoint(&listener))).unwrap();
    assert_eq!(
        answer.as_ref().map(SecretString::expose),
        Some("correct horse")
    );
    assert_eq!(*seen.lock(), [Request::Askpass(Prompt::classify(prompt))]);
}

#[test]
fn a_cancelled_prompt_has_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, _) = listener(dir.path(), Reply::Cancel);
    let answer = run_askpass(
        "Password for 'https://example.com': ",
        Some(&endpoint(&listener)),
    );
    assert!(matches!(answer, Ok(None)), "{answer:?}");
}

#[test]
fn askpass_outside_an_operation_fails_with_one_line() {
    let error = run_askpass("Password: ", None).unwrap_err();
    assert!(matches!(error, HelperError::NoEndpoint));
    let message = error.to_string();
    assert!(
        !message.is_empty() && !message.contains('\n'),
        "{message:?}"
    );
}
