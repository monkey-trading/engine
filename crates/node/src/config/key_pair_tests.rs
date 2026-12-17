//! An Alpaca connection's key pair named as environment variables or delivered secrets.

use super::feeds_tests::{conn_with_secrets, with_alpaca};
use super::*;

pub(super) const ENV_PAIR: &str = "key_id_env = 'ALPACA_KEY_ID'\nsecret_key_env = 'ALPACA_SECRET_KEY'";

/// Alpaca's connection with its key pair replaced by `pair`, a `key_pair` table's body.
pub(super) fn with_alpaca_pair(pair: &str) -> NodeConfig {
    let mut cfg = with_alpaca();
    cfg.feeds.venues.as_mut().unwrap().connections[2].key_pair = Some(toml::from_str(pair).unwrap());
    cfg
}

#[test]
fn an_alpaca_connection_reads_its_key_pair_from_the_environment() {
    let cfg = with_alpaca_pair(ENV_PAIR);
    cfg.validate().unwrap();
    cfg.refuse_environment_secrets_at_load(false).unwrap();
    // Nothing is delivered: the connection names no secret, so it is never withheld.
    assert!(cfg.named_secrets().unwrap().iter().all(|field| !field.field.contains("key_pair")));
    let conn = &cfg.feeds.venues.as_ref().unwrap().connections[2];
    assert!(conn.keyed() && conn.secret_fields().next().is_none());
    let pair = conn.key_pair.as_ref().unwrap();
    let env = |var: &str| match var {
        "ALPACA_KEY_ID" => Some("FAKE-key-id".to_owned()),
        "ALPACA_SECRET_KEY" => Some("FAKE-secret-key".to_owned()),
        _ => None,
    };
    let (id, secret) = pair.from_env(env).unwrap().expect("variables named");
    assert_eq!((id.expose(), secret.expose()), ("FAKE-key-id", "FAKE-secret-key"));
    assert_eq!(format!("{id:?}{secret:?}"), "ApiKey(<redacted>)ApiKey(<redacted>)");
    // A pair that names secrets reads nothing from the environment.
    assert!(conn_with_secrets().from_env(env).unwrap().is_none());
}

#[test]
fn a_missing_alpaca_variable_fails_naming_the_variable_and_not_the_other_key() {
    let pair: KeyPairSection = toml::from_str(ENV_PAIR).unwrap();
    let only_id = |var: &str| (var == "ALPACA_KEY_ID").then(|| "FAKE-key-id".to_owned());
    let err = format!("{:#}", pair.from_env(only_id).unwrap_err());
    assert!(err.contains("key_pair.secret_key_env") && err.contains("ALPACA_SECRET_KEY is not set"), "{err}");
    assert!(!err.contains("FAKE-key-id"), "{err}");
    let only_secret = |var: &str| (var == "ALPACA_SECRET_KEY").then(|| "FAKE-secret-key".to_owned());
    let err = format!("{:#}", pair.from_env(only_secret).unwrap_err());
    assert!(err.contains("key_pair.key_id_env") && err.contains("ALPACA_KEY_ID is not set"), "{err}");
    assert!(!err.contains("FAKE-secret-key"), "{err}");
    let empty = format!("{:#}", pair.from_env(|_| Some(String::new())).unwrap_err());
    assert!(empty.contains("is not set"), "{empty}");
}

#[test]
fn an_alpaca_key_pair_names_one_source_and_each_half_together() {
    let cases = [
        ("key_id_env = 'A'", "key_id_env and secret_key_env together"),
        ("secret_key_env = 'A'", "key_id_env and secret_key_env together"),
        ("key_id_secret = 'a'", "key_id_secret and secret_key_secret together"),
        ("secret_key_secret = 'a'", "key_id_secret and secret_key_secret together"),
        ("", "must name its key ID and secret key"),
        (
            "key_id_env = 'A'\nsecret_key_env = 'B'\nkey_id_secret = 'a'\nsecret_key_secret = 'b'",
            "names both environment variables and delivered secrets",
        ),
        ("key_id_env = 'A'\nsecret_key_secret = 'b'", "key_id_env and secret_key_env together"),
    ];
    for (pair, expected) in cases {
        let err = format!("{:#}", with_alpaca_pair(pair).validate().unwrap_err());
        assert!(err.contains("alpaca key_pair") && err.contains(expected), "{pair:?}: {err}");
    }
}
