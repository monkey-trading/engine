use std::fs;

use engine_core::eip712;
use hyper::Uri;

use super::*;
use crate::admin::signer::PqKey;
use crate::test_support::{DEV_CONFIG, dev_config, scratch_dir};

/// The dev operator key, whose public key `config/dev.toml` names.
const DEV_KEY: &str = "0x4242424242424242424242424242424242424242424242424242424242424242";
/// A valid key that is not the dev operator's.
const OTHER_KEY: &str = "0x0101010101010101010101010101010101010101010101010101010101010101";

#[test]
fn the_dev_key_is_the_dev_configs_operator() {
    let key = operator_key(None, Some(HexKey(DEV_KEY.into()))).unwrap();
    assert_eq!(eip712::address(key.verifying_key()), dev_config().operator().unwrap().address);
}

#[test]
fn the_key_comes_from_the_file_before_the_environment() {
    let dir = scratch_dir("admin-key-file");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("operator.key");
    fs::write(&file, format!("{DEV_KEY}\n")).unwrap();
    let from_file = operator_key(Some(&file), Some(HexKey(OTHER_KEY.into()))).unwrap();
    assert_eq!(from_file.to_bytes(), operator_key(None, Some(HexKey(DEV_KEY.into()))).unwrap().to_bytes());
    assert_ne!(from_file.to_bytes(), operator_key(None, Some(HexKey(OTHER_KEY.into()))).unwrap().to_bytes());
}

#[test]
fn the_key_file_flag_wins_over_the_environment_then_its_file_over_its_key() {
    let dir = scratch_dir("admin-key-sources");
    fs::create_dir_all(&dir).unwrap();
    let (flag, env_file) = (dir.join("flag.key"), dir.join("env.key"));
    fs::write(&flag, DEV_KEY).unwrap();
    fs::write(&env_file, OTHER_KEY).unwrap();
    let env = || KeyEnv {
        key_file: Some(env_file.clone()),
        key: Some(HexKey(OTHER_KEY.into())),
        pq_key_file: None,
        pq_passphrase: None,
        pq_passphrase_file: None,
    };
    let dev = operator_key(None, Some(HexKey(DEV_KEY.into()))).unwrap().to_bytes();
    let other = operator_key(None, Some(HexKey(OTHER_KEY.into()))).unwrap().to_bytes();
    assert_eq!(resolve_key(Some(&flag), env()).unwrap().to_bytes(), dev);
    let env_file_only = KeyEnv { key: Some(HexKey(DEV_KEY.into())), ..env() };
    assert_eq!(resolve_key(None, env_file_only).unwrap().to_bytes(), other);
    let key_only = KeyEnv {
        key_file: None,
        key: Some(HexKey(DEV_KEY.into())),
        pq_key_file: None,
        pq_passphrase: None,
        pq_passphrase_file: None,
    };
    assert_eq!(resolve_key(None, key_only).unwrap().to_bytes(), dev);
}

#[test]
fn a_rotated_key_signs_as_its_own_address_on_the_configured_domain() {
    let configured = dev_config().operator().unwrap();
    let other_key = operator_key(None, Some(HexKey(OTHER_KEY.into()))).unwrap();
    let other = AdminSigner::from_key(other_key.clone(), Some(PqKey::twin(&other_key)));
    let config = std::path::Path::new(DEV_CONFIG);
    let rotated = signing_operator(configured, &other, true, config).unwrap();
    assert_eq!(rotated.address, eip712::address(other_key.verifying_key()));
    assert_eq!(rotated.pq_key_id, other.pq_key_id());
    assert_ne!(rotated.address, configured.address);
    assert_eq!((rotated.chain_id, rotated.vault), (configured.chain_id, configured.vault));
    let err = signing_operator(configured, &other, false, config).unwrap_err();
    assert!(err.to_string().contains("is not the operator key"), "{err:#}");
    let dev_key = operator_key(None, Some(HexKey(DEV_KEY.into()))).unwrap();
    let dev = AdminSigner::from_key(dev_key.clone(), configured.pq_key_id.map(|_| PqKey::twin(&dev_key)));
    assert_eq!(signing_operator(configured, &dev, false, config).unwrap(), configured);
    // The dev key with another ML-DSA-65 key is not the configured operator.
    let hybrid = Operator { pq_key_id: Some(PqKey::twin(&dev_key).public_key().key_id()), ..configured };
    let misnamed = AdminSigner::from_key(dev_key, Some(PqKey::twin(&other_key)));
    let err = signing_operator(hybrid, &misnamed, false, config).unwrap_err();
    assert!(err.to_string().contains("is not the operator's ML-DSA-65 key"), "{err:#}");
}

#[test]
fn a_key_never_prints() {
    let key = HexKey(DEV_KEY.into());
    assert!(!format!("{key:?} {key}").contains("4242"));
}

#[test]
fn a_missing_or_malformed_key_is_refused_without_echoing_it() {
    let err = operator_key(None, None).unwrap_err();
    assert!(err.to_string().contains("OPERATOR_KEY"), "{err:#}");
    let short = "0x4242424242";
    for bad in [short, "not hex at all", "0x0000000000000000000000000000000000000000000000000000000000000000"] {
        let err = format!("{:#}", operator_key(None, Some(HexKey(bad.into()))).unwrap_err());
        assert!(err.contains("not a secp256k1 private key") && !err.contains(bad), "{err}");
    }
    let err = operator_key(Some("/nonexistent/operator.key".as_ref()), Some(HexKey(DEV_KEY.into()))).unwrap_err();
    assert!(err.to_string().contains("/nonexistent/operator.key"), "{err:#}");
}

#[test]
fn the_socket_target_drops_ipv6_brackets_and_defaults_to_port_443() {
    let cases = [
        ("https://127.0.0.1:8080", ("127.0.0.1", 8080)),
        ("https://[::1]:8080", ("::1", 8080)),
        ("https://[2001:db8::1]", ("2001:db8::1", 443)),
        ("https://localhost", ("localhost", 443)),
        ("https://node.example:9000", ("node.example", 9000)),
    ];
    for (url, expected) in cases {
        let uri: Uri = url.parse().unwrap();
        assert_eq!(socket_target(uri.authority().unwrap()), expected, "{url}");
    }
}
