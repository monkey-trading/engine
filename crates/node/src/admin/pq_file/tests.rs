use super::*;

/// A key file opens under its passphrase to the key whose seed it holds, and under another passphrase, or altered,
/// does not.
#[test]
fn a_key_file_opens_under_its_passphrase_alone() {
    let dir = crate::test_support::scratch_dir("pq-file-open");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_for_test(dir.as_path(), [0x42; 32], "a dev passphrase");
    let key = read(&path, &Passphrase::new("a dev passphrase".into())).unwrap();
    assert_eq!(key.public_key(), PqKey::from_seed(&[0x42; 32]).unwrap().public_key());
    let err = read(&path, &Passphrase::new("another passphrase".into())).err().unwrap();
    assert!(format!("{err:#}").contains("the passphrase is wrong, or the file was altered"), "{err:#}");

    let text = std::fs::read_to_string(&path).unwrap();
    let mut file: KeyFile = serde_json::from_str(&text).unwrap();
    let mut sealed = hex::decode(&file.ciphertext).unwrap();
    sealed[0] ^= 1;
    file.ciphertext = hex::encode(sealed);
    let altered = dir.as_path().join("altered.json");
    std::fs::write(&altered, serde_json::to_string(&file).unwrap()).unwrap();
    let err = read(&altered, &Passphrase::new("a dev passphrase".into())).err().unwrap();
    assert!(format!("{err:#}").contains("the passphrase is wrong, or the file was altered"), "{err:#}");
}

/// A file whose public key was replaced by another key's does not open: the tag covers the public key, and the
/// recorded id must be the key's.
#[test]
fn a_file_naming_another_public_key_does_not_open() {
    let dir = crate::test_support::scratch_dir("pq-file-swap");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_for_test(dir.as_path(), [0x42; 32], "a dev passphrase");
    let other = PqKey::from_seed(&[0x43; 32]).unwrap();
    let mut file: KeyFile = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    file.public_key = BASE64.encode(other.public_key().as_bytes());
    std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let err = read(&path, &Passphrase::new("a dev passphrase".into())).err().unwrap();
    assert!(format!("{err:#}").contains("does not have the id it records"), "{err:#}");
    file.key_id = other.public_key().key_id();
    std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let err = read(&path, &Passphrase::new("a dev passphrase".into())).err().unwrap();
    assert!(format!("{err:#}").contains("the passphrase is wrong, or the file was altered"), "{err:#}");
}

/// A file asking for more memory or work than the bounds is refused before any is spent.
#[test]
fn a_file_asking_for_more_than_the_bounds_is_refused() {
    let dir = crate::test_support::scratch_dir("pq-file-bounds");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_for_test(dir.as_path(), [0x42; 32], "a dev passphrase");
    let mut file: KeyFile = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    file.kdf.log_n = MAX_LOG_N + 1;
    std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let err = read(&path, &Passphrase::new("a dev passphrase".into())).err().unwrap();
    assert!(format!("{err:#}").contains("past 2^20"), "{err:#}");
}

/// `pq-keygen` writes an owner-only file that opens to the key it prints, refuses a short passphrase, and never
/// overwrites a file.
#[test]
fn keygen_writes_an_owner_only_file_and_never_overwrites() {
    let dir = crate::test_support::scratch_dir("pq-file-keygen");
    std::fs::create_dir_all(&dir).unwrap();
    let (out, passphrase) = (dir.as_path().join("operator-pq.json"), dir.as_path().join("passphrase"));
    std::fs::write(&passphrase, "short\n").unwrap();
    let err = keygen(&out, Some(&passphrase)).unwrap_err();
    assert!(format!("{err:#}").contains("fewer than 12 characters"), "{err:#}");
    assert!(!out.exists());
    std::fs::write(&passphrase, "a long enough passphrase\n").unwrap();
    keygen(&out, Some(&passphrase)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let key = read(&out, &Passphrase::from_file(&passphrase).unwrap()).unwrap();
    assert_eq!(read_public_key(&out).unwrap(), *key.public_key());
    let file: KeyFile = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!((file.kdf.log_n, file.kdf.r, file.kdf.p), (KEYGEN_LOG_N, KEYGEN_R, KEYGEN_P));
    let err = keygen(&out, Some(&passphrase)).unwrap_err();
    assert!(format!("{err:#}").contains("never overwrites"), "{err:#}");
}

/// `rotate-operator --new-pq-key-file` names the key a key file holds, without its passphrase, and proves the operator
/// holds it by opening it and signing: a file of the public key alone, or a wrong passphrase, proves nothing.
#[test]
fn a_rotation_names_a_key_file_that_opens_and_signs() {
    let dir = crate::test_support::scratch_dir("pq-file-public");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_for_test(dir.as_path(), [0x42; 32], "a dev passphrase");
    let expected = PqKey::from_seed(&[0x42; 32]).unwrap().public_key().clone();
    assert_eq!(read_public_key(&path).unwrap(), expected);
    let passphrase = dir.as_path().join("passphrase");
    std::fs::write(&passphrase, "a dev passphrase\n").unwrap();
    assert_eq!(prove_possession(&path, Some(&passphrase)).unwrap(), expected.key_id());
    std::fs::write(&passphrase, "another passphrase\n").unwrap();
    assert!(format!("{:#}", prove_possession(&path, Some(&passphrase)).unwrap_err()).contains("passphrase is wrong"));
    let text = dir.as_path().join("key.pub");
    std::fs::write(&text, format!("{}\n", BASE64.encode(expected.as_bytes()))).unwrap();
    assert!(read_public_key(&text).is_err());
    assert!(prove_possession(&text, Some(&passphrase)).is_err());
}

/// The published dev key file opens under its published passphrase to the ML-DSA-65 key whose seed is 32 bytes of
/// 0x42, the key `config/dev.toml` names, and the twin of the dev operator's ECDSA key.
#[test]
fn the_published_dev_key_file_holds_the_dev_configs_ml_dsa_key() {
    let env = crate::test_support::dev_operator_env();
    let passphrase = env.pq_passphrase.expect("the published passphrase");
    let key = read(&env.pq_key_file.expect("the published file"), &passphrase).unwrap();
    assert_eq!(key.public_key(), PqKey::from_seed(&[0x42; 32]).unwrap().public_key());
    let configured = crate::test_support::dev_config().operator_pq_key().unwrap().expect("dev.toml names the key");
    assert_eq!(*key.public_key(), configured);
}

/// The line `pq-keygen` prints, put inside a config's `[operator]` table in place of the key there, loads and names the
/// new key; the dotted `operator.pq_public_key` there would name a table the section does not have, and does not load.
#[test]
fn the_printed_config_line_loads_inside_the_operator_table() {
    let key = PqKey::from_seed(&[7; 32]).unwrap();
    let line = config_line(key.public_key());
    let dev = std::fs::read_to_string(crate::test_support::DEV_CONFIG).unwrap();
    let named = dev.lines().find(|text| text.starts_with("pq_public_key = ")).expect("the dev config names a key");
    let dir = crate::test_support::scratch_dir("pq-keygen-config-line");
    std::fs::create_dir_all(&dir).unwrap();
    for (what, pasted, loads) in
        [("the printed line", line.clone(), true), ("a dotted key", format!("operator.{line}"), false)]
    {
        let path = dir.join(format!("{loads}.toml"));
        std::fs::write(&path, dev.replace(named, &pasted)).unwrap();
        let loaded = crate::config::NodeConfig::load(&path);
        assert_eq!(loaded.is_ok(), loads, "{what}: {:?}", loaded.as_ref().err());
        if let Ok(cfg) = loaded {
            assert_eq!(cfg.operator().unwrap().pq_key_id, Some(key.public_key().key_id()), "{what}");
        }
    }
}
