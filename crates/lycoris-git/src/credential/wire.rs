//! The bytes exchanged over the socket (format in the module docs of `credential`).

use super::{CredentialAction, Prompt, Reply, Request};

/// The first line of every request: names the protocol and its version.
const MAGIC: &str = "LYCORIS-IPC 1";

/// The most either side reads from the other. A credential request is a few hundred bytes and
/// an ssh prompt a few lines; anything larger is not one of ours.
pub(super) const MAX_MESSAGE: u64 = 64 * 1024;

/// The credential attributes forwarded to the app. Everything else git sends (`password` with
/// `store` and `erase`, `capability[]`, `wwwauth[]`, ...) stays in the helper process.
const FORWARDED: [&str; 4] = ["protocol", "host", "path", "username"];

/// A request as read by the listener: the nonce it claims, and what it asks.
#[derive(Debug)]
pub(super) struct Incoming {
    pub(super) nonce: String,
    pub(super) request: Request,
}

/// Why bytes could not be read as a request or a reply.
#[derive(Debug, thiserror::Error)]
pub(super) enum WireError {
    #[error("not a Lycoris IPC message")]
    Magic,
    #[error("the message has no nonce")]
    Nonce,
    #[error("unknown request kind `{0}`")]
    Kind(String),
    #[error("the credential request lacks `{0}`")]
    Missing(&'static str),
    #[error("the reply is neither `ok` nor `cancel`")]
    Reply,
}

/// What the app answered, as the helper reads it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// `ok`: the payload to print (credential lines, or the askpass text).
    Ok(Vec<u8>),
    /// `cancel`.
    Cancel,
}

/// A credential request: the forwarded attributes of git's `key=value` input.
pub(super) fn encode_credential(
    nonce: &str,
    action: CredentialAction,
    git_input: &[u8],
) -> Vec<u8> {
    let mut message = header(nonce, &format!("credential {}", action.as_str()));
    for line in git_input.split(|&byte| byte == b'\n') {
        let Some(position) = line.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        let (key, _) = line.split_at(position);
        if FORWARDED
            .iter()
            .any(|forwarded| forwarded.as_bytes() == key)
        {
            message.extend_from_slice(line);
            message.push(b'\n');
        }
    }
    message
}

/// An askpass request carrying the prompt verbatim.
pub(super) fn encode_askpass(nonce: &str, prompt: &str) -> Vec<u8> {
    let mut message = header(nonce, "askpass");
    message.extend_from_slice(prompt.as_bytes());
    message
}

fn header(nonce: &str, kind: &str) -> Vec<u8> {
    format!("{MAGIC}\nnonce {nonce}\n{kind}\n").into_bytes()
}

/// Reads a request. Askpass prompts are classified here, on the app side.
pub(super) fn decode_request(bytes: &[u8]) -> Result<Incoming, WireError> {
    let mut parts = bytes.splitn(4, |&byte| byte == b'\n');
    if parts.next() != Some(MAGIC.as_bytes()) {
        return Err(WireError::Magic);
    }
    let nonce = parts
        .next()
        .and_then(|line| line.strip_prefix(b"nonce "))
        .map(|nonce| String::from_utf8_lossy(nonce).into_owned())
        .ok_or(WireError::Nonce)?;
    let kind = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    let payload = parts.next().unwrap_or_default();
    let request = match kind.split_once(' ') {
        None if kind == "askpass" => {
            Request::Askpass(Prompt::classify(&String::from_utf8_lossy(payload)))
        }
        Some(("credential", action)) => {
            let action =
                CredentialAction::parse(action).ok_or_else(|| WireError::Kind(kind.clone()))?;
            decode_credential(action, payload)?
        }
        _ => return Err(WireError::Kind(kind)),
    };
    Ok(Incoming { nonce, request })
}

fn decode_credential(action: CredentialAction, payload: &[u8]) -> Result<Request, WireError> {
    let text = String::from_utf8_lossy(payload);
    let value = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, value)| value.to_owned())
    };
    Ok(Request::Credential {
        action,
        protocol: value("protocol").ok_or(WireError::Missing("protocol"))?,
        host: value("host").ok_or(WireError::Missing("host"))?,
        path: value("path"),
        username: value("username"),
    })
}

/// The bytes answering `request` with `reply`. A reply that does not fit the request (text for
/// a credential, a credential for a prompt) or that git could not read (a newline or NUL in a
/// value) is sent as `cancel`, and logged.
pub(super) fn encode_reply(request: &Request, reply: &Reply) -> Vec<u8> {
    let payload = match (request, reply) {
        (_, Reply::Cancel) => None,
        (
            Request::Credential {
                action: CredentialAction::Get,
                ..
            },
            Reply::Credential {
                username,
                password,
                expires_at,
            },
        ) => credential_lines(username, password.expose(), *expires_at),
        // git ignores the output of `store` and `erase`.
        (Request::Credential { .. }, _) => Some(Vec::new()),
        (Request::Askpass(_), Reply::Text(text)) => {
            let text = text.expose();
            is_single_line(text).then(|| text.as_bytes().to_vec())
        }
        (Request::Askpass(_), Reply::Credential { .. }) => {
            tracing::warn!("a credential was offered for an askpass prompt; cancelling it");
            None
        }
    };
    match payload {
        Some(payload) => {
            let mut message = b"ok\n".to_vec();
            message.extend_from_slice(&payload);
            message
        }
        None => b"cancel\n".to_vec(),
    }
}

fn credential_lines(username: &str, password: &str, expires_at: Option<i64>) -> Option<Vec<u8>> {
    if !is_single_line(username) || !is_single_line(password) {
        tracing::warn!("a credential with a newline or NUL cannot be given to git; cancelling it");
        return None;
    }
    let mut lines = format!("username={username}\npassword={password}\n").into_bytes();
    if let Some(expiry) = expires_at {
        lines.extend_from_slice(format!("password_expiry_utc={expiry}\n").as_bytes());
    }
    Some(lines)
}

fn is_single_line(value: &str) -> bool {
    !value.contains(['\n', '\0'])
}

/// Reads the app's answer.
pub(super) fn decode_reply(bytes: &[u8]) -> Result<Answer, WireError> {
    if let Some(payload) = bytes.strip_prefix(b"ok\n") {
        Ok(Answer::Ok(payload.to_vec()))
    } else if bytes == b"cancel\n" {
        Ok(Answer::Cancel)
    } else {
        Err(WireError::Reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credential::SecretString;

    #[test]
    fn credential_requests_forward_only_the_safe_attributes() {
        let git_input = b"capability[]=authtype\nprotocol=https\nhost=github.com\n\
                          username=octocat\npassword=hunter2\nwwwauth[]=Basic realm=\"GitHub\"\n";
        let bytes = encode_credential("abc", CredentialAction::Store, git_input);
        assert!(!bytes.windows(7).any(|window| window == b"hunter2"));
        let incoming = decode_request(&bytes).unwrap();
        assert_eq!(incoming.nonce, "abc");
        assert_eq!(
            incoming.request,
            Request::Credential {
                action: CredentialAction::Store,
                protocol: "https".to_owned(),
                host: "github.com".to_owned(),
                path: None,
                username: Some("octocat".to_owned()),
            }
        );
    }

    #[test]
    fn askpass_prompts_keep_their_newlines() {
        let prompt = "The authenticity of host 'h (1.2.3.4)' can't be established.\n\
                      ED25519 key fingerprint is SHA256:abc.\n\
                      Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        let incoming = decode_request(&encode_askpass("n", prompt)).unwrap();
        let Request::Askpass(Prompt::HostKey { fingerprint, .. }) = incoming.request else {
            panic!("{:?}", incoming.request);
        };
        assert_eq!(fingerprint, "SHA256:abc");
    }

    #[test]
    fn malformed_requests_are_refused() {
        assert!(matches!(
            decode_request(b"GET / HTTP/1.1\n"),
            Err(WireError::Magic)
        ));
        assert!(matches!(
            decode_request(b"LYCORIS-IPC 1\nnonce n\nsurprise\n"),
            Err(WireError::Kind(_))
        ));
        assert!(matches!(
            decode_request(b"LYCORIS-IPC 1\nnonce n\ncredential get\nprotocol=https\n"),
            Err(WireError::Missing("host"))
        ));
    }

    #[test]
    fn replies_are_shaped_for_git() {
        let get = Request::Credential {
            action: CredentialAction::Get,
            protocol: "https".to_owned(),
            host: "github.com".to_owned(),
            path: None,
            username: None,
        };
        let reply = Reply::Credential {
            username: "x-access-token".to_owned(),
            password: SecretString::new("t0ken"),
            expires_at: Some(1_900_000_000),
        };
        assert_eq!(
            decode_reply(&encode_reply(&get, &reply)).unwrap(),
            Answer::Ok(
                b"username=x-access-token\npassword=t0ken\npassword_expiry_utc=1900000000\n"
                    .to_vec()
            )
        );
        let injected = Reply::credential("x", SecretString::new("t\nquit=1"));
        assert_eq!(
            decode_reply(&encode_reply(&get, &injected)).unwrap(),
            Answer::Cancel
        );
        let prompt = Request::Askpass(Prompt::Other {
            text: "PIN: ".to_owned(),
        });
        assert_eq!(
            decode_reply(&encode_reply(&prompt, &reply)).unwrap(),
            Answer::Cancel,
            "a credential does not answer a prompt"
        );
        assert_eq!(
            decode_reply(&encode_reply(
                &prompt,
                &Reply::Text(SecretString::new("1234"))
            ))
            .unwrap(),
            Answer::Ok(b"1234".to_vec())
        );
        assert!(decode_reply(b"maybe\n").is_err());
    }
}
