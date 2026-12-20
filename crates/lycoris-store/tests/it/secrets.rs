//! The `SecretStore` contract, run against every implementation.
//!
//! `MemoryStore` runs by default. `KeyringStore` talks to the desktop's real Secret Service,
//! so its run is ignored and additionally needs `LYCORIS_TEST_SECRET_SERVICE=1`:
//!
//! ```sh
//! LYCORIS_TEST_SECRET_SERVICE=1 cargo nextest run -p lycoris-store --run-ignored only -E 'test(/keyring/)'
//! ```
//!
//! It only creates and deletes items for the reserved host `lycoris-contract-test.invalid`.

use lycoris_store::{AccountKey, KeyringStore, MemoryStore, SecretStore, StoredToken};

/// A host no real account can have (`.invalid` is reserved by RFC 2606).
const TEST_HOST: &str = "lycoris-contract-test.invalid";

fn token(value: &str) -> StoredToken {
    StoredToken::new(value.to_owned())
}

fn test_accounts(store: &dyn SecretStore) -> Vec<AccountKey> {
    let mut accounts = store.accounts().unwrap();
    accounts.retain(|account| account.host == TEST_HOST);
    accounts
}

/// The behaviour every `SecretStore` promises, using only keys on `TEST_HOST`.
fn check_contract(store: &dyn SecretStore) {
    let octo = AccountKey::new(TEST_HOST, "octo");
    let cat = AccountKey::new(TEST_HOST, "cat");
    for account in [&octo, &cat] {
        store.delete(account).unwrap();
    }

    assert_eq!(store.get(&octo).unwrap(), None);
    assert_eq!(test_accounts(store), []);

    store.set(&octo, &token("first")).unwrap();
    assert_eq!(store.get(&octo).unwrap(), Some(token("first")));
    assert_eq!(
        store.get(&cat).unwrap(),
        None,
        "keys do not leak into each other"
    );

    store.set(&octo, &token("second")).unwrap();
    assert_eq!(
        store.get(&octo).unwrap(),
        Some(token("second")),
        "set replaces"
    );

    store
        .set(&cat, &token("{\"token\":\"x\",\"refresh\":\"y\"}"))
        .unwrap();
    assert_eq!(
        test_accounts(store),
        [cat.clone(), octo.clone()],
        "sorted by login"
    );

    assert!(store.delete(&octo).unwrap());
    assert!(!store.delete(&octo).unwrap(), "second delete is a no-op");
    assert_eq!(store.get(&octo).unwrap(), None);
    assert_eq!(
        store.get(&cat).unwrap(),
        Some(token("{\"token\":\"x\",\"refresh\":\"y\"}"))
    );

    assert!(store.delete(&cat).unwrap());
    assert_eq!(test_accounts(store), []);
}

#[test]
fn memory_store_meets_the_contract() {
    check_contract(&MemoryStore::new());
}

#[test]
fn same_login_on_different_hosts_are_different_accounts() {
    let store = MemoryStore::new();
    let public = AccountKey::new("github.com", "octo");
    let enterprise = AccountKey::new("github.example.com", "octo");

    store.set(&public, &token("public")).unwrap();
    store.set(&enterprise, &token("enterprise")).unwrap();

    assert_eq!(store.get(&public).unwrap(), Some(token("public")));
    assert_eq!(store.get(&enterprise).unwrap(), Some(token("enterprise")));
    assert_eq!(
        store.accounts().unwrap(),
        [public, enterprise],
        "sorted by host"
    );
}

#[test]
fn stored_tokens_never_print_their_value() {
    let secret = token("ghp_live_value");

    assert_eq!(format!("{secret}"), "***");
    assert_eq!(format!("{secret:?}"), "***");
    assert_eq!(format!("{:?}", Some(&secret)), "Some(***)");
    assert_eq!(secret.expose(), "ghp_live_value");
}

#[test]
#[ignore = "talks to the desktop's real Secret Service; see the module docs"]
fn keyring_store_meets_the_contract() {
    #[expect(clippy::disallowed_methods, reason = "this test's own opt-in variable")]
    let opted_in =
        std::env::var_os("LYCORIS_TEST_SECRET_SERVICE").is_some_and(|value| value == "1");
    if !opted_in {
        return;
    }
    check_contract(&KeyringStore::new());
}
