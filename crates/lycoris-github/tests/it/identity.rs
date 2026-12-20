//! An account's emails and public signing keys over recorded
//! responses: what each read decodes, and how a token without `user:email` is answered.

use std::sync::Arc;

use http::StatusCode;
use lycoris_github::{AccountEmail, ApiError, Client, Host, ReplayTransport, Secret, is_noreply};

use crate::support::{TOKEN, assert_finished, client, run};

/// A client over a fixture whose addresses are spelt with `{at}` (fixtures hold no email
/// addresses, `fixtures::fixtures_hold_no_email_addresses`), with the `@` put back.
fn client_with_addresses(fixture: &str) -> (Client, Arc<ReplayTransport>) {
    let path = format!(
        "{}/tests/fixtures/{fixture}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let json = std::fs::read_to_string(path).unwrap().replace("{at}", "@");
    let replay = Arc::new(ReplayTransport::from_json(&json).unwrap());
    let host = Host::new("github.com").unwrap();
    let client = Client::new(host, Secret::new(TOKEN.to_owned()), replay.clone());
    (client, replay)
}

#[test]
fn emails_and_signing_keys_decode() {
    let (api, replay) = client_with_addresses("identity_ada");

    let emails = run(api.account_emails()).unwrap();
    let verified: Vec<&str> = emails
        .iter()
        .filter(|email| email.verified)
        .map(|email| email.email.as_str())
        .collect();
    assert_eq!(
        verified,
        ["ada@example.com", "1+ada@users.noreply.github.com"]
    );
    assert_eq!(
        emails[0],
        AccountEmail {
            email: "ada@example.com".to_owned(),
            verified: true,
            primary: true,
        }
    );
    assert!(is_noreply(&emails[2].email, "github.com"));

    let gpg = run(api.gpg_keys("ada")).unwrap();
    assert_eq!(gpg.len(), 1);
    assert_eq!(gpg[0].key_id, "3262EFF25BA0D270");
    assert_eq!(gpg[0].subkey_ids, ["4A595D4C72EE49C7"]);
    assert!(gpg[0].can_sign && !gpg[0].revoked);
    assert!(gpg[0].matches("0x4a595d4c72ee49c7"));

    let ssh = run(api.ssh_signing_keys("ada")).unwrap();
    assert_eq!(ssh.len(), 1);
    assert_eq!(ssh[0].title, "laptop");
    assert!(ssh[0].matches(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGnVL1tuWCX1u8DIFIMEm3Y6aR4cHG6pRNGkSlEKcF0C ada@laptop"
    ));
    assert_finished(&replay);
}

#[test]
fn a_token_without_the_email_scope_is_refused_and_keys_may_be_none() {
    let (api, replay) = client("identity_no_scope");
    assert!(matches!(run(api.account_emails()), Err(ApiError::NotFound)));
    let refused = run(api.account_emails()).unwrap_err();
    assert!(
        matches!(&refused, ApiError::Http { status, .. } if *status == StatusCode::FORBIDDEN),
        "{refused:?}"
    );
    assert_eq!(run(api.gpg_keys("ada")).unwrap(), []);
    assert_eq!(run(api.ssh_signing_keys("ada")).unwrap(), []);
    assert_finished(&replay);
}
