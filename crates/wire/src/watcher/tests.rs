use super::*;
use crate::test_keys::TestKey;

/// The reader's time in each test, in milliseconds since the Unix epoch.
const NOW: u64 = 1_800_000_000_000;

/// A fresh, healthy status that `key` signs, signed at `NOW`.
fn status(key: &TestKey) -> WatcherStatus {
    WatcherStatus {
        version: STATUS_VERSION,
        signer: StatusSigner {
            address: format!("0x{}", hex::encode(key.address())),
            pq_public_key: key.pq_public().to_base64(),
        },
        release: "0.1.0".to_owned(),
        chain_id: 42_161,
        vault: format!("0x{}", "ab".repeat(20)),
        signed_at_ms: NOW - 1_000,
        copy: Some(Position { seq: 120, stamp_ms: NOW - 2_000 }),
        operator_head_seq: Some(121),
        checkpoint: Some(Judged { seq: 100, root: format!("0x{}", "cd".repeat(32)), judged_at_ms: NOW - 9_000 }),
        checks: vec![CheckStatus { name: "follow".to_owned(), working: true, detail: None }],
        providers: Providers { total: 3, majority: true },
        proving: None,
    }
}

fn listed(key: &TestKey) -> ListedWatcher {
    ListedWatcher { address: key.address(), pq_key_id: key.pq_public().key_id(), chain_id: 42_161, vault: [0xab; 20] }
}

/// The body and both signatures of `status`, signed by `key`.
fn signed(key: &TestKey, status: &WatcherStatus) -> (Vec<u8>, String, String) {
    let body = serde_json::to_vec(status).unwrap();
    let digest = status_digest(&body);
    (body, key.sign_ecdsa(digest), key.sign_pq(digest))
}

/// A status that the listed pair signed verifies, and reads back as written.
#[test]
fn a_status_the_listed_pair_signs_verifies() {
    let key = TestKey::new(7);
    let written = status(&key);
    let (body, ecdsa, pq) = signed(&key, &written);
    assert_eq!(verify_status(&body, &ecdsa, &pq, &listed(&key)), Ok(written));
}

/// A status does not verify under another listed address or key id, with either signature from another key, with a
/// byte of its body changed, as another version, or for another chain or vault.
#[test]
fn a_status_that_the_listed_pair_did_not_sign_does_not_verify() {
    let (key, other) = (TestKey::new(7), TestKey::new(8));
    let (body, ecdsa, pq) = signed(&key, &status(&key));
    let (_, other_ecdsa, other_pq) = signed(&other, &status(&key));
    let mut wrong_id = listed(&key);
    wrong_id.pq_key_id = other.pq_public().key_id();
    assert_eq!(verify_status(&body, &ecdsa, &pq, &listed(&other)), Err(StatusError::OtherAddress));
    assert_eq!(verify_status(&body, &ecdsa, &pq, &wrong_id), Err(StatusError::OtherKey));
    assert!(matches!(verify_status(&body, &other_ecdsa, &pq, &listed(&key)), Err(StatusError::Signature(_))));
    assert!(matches!(verify_status(&body, &ecdsa, &other_pq, &listed(&key)), Err(StatusError::Signature(_))));
    let changed = String::from_utf8(body.clone()).unwrap().replace(r#""release":"0.1.0""#, r#""release":"0.1.1""#);
    let changed = changed.into_bytes();
    assert_ne!(changed, body);
    assert!(matches!(verify_status(&changed, &ecdsa, &pq, &listed(&key)), Err(StatusError::Signature(_))));
    let mut later = status(&key);
    later.version = STATUS_VERSION + 1;
    let (body, ecdsa, pq) = signed(&key, &later);
    assert_eq!(verify_status(&body, &ecdsa, &pq, &listed(&key)), Err(StatusError::Version(STATUS_VERSION + 1)));
    assert!(matches!(verify_status(b"{}", &ecdsa, &pq, &listed(&key)), Err(StatusError::Malformed(_))));
    let (body, ecdsa, pq) = signed(&key, &status(&key));
    let (mut other_chain, mut other_vault) = (listed(&key), listed(&key));
    other_chain.chain_id = 1;
    other_vault.vault = [0xcd; 20];
    for elsewhere in [other_chain, other_vault] {
        let refused = verify_status(&body, &ecdsa, &pq, &elsewhere);
        assert!(matches!(refused, Err(StatusError::OtherDeployment { chain_id: 42_161, .. })), "{refused:?}");
    }
}

/// A fresh status from a watcher that keeps up and whose checks work is healthy. An old one is silent. A copy that
/// trails the head, a failing check, providers with no majority, a proving account below its minimum and a clock
/// ahead of the reader's each leave the watcher behind, naming why.
#[test]
fn a_status_is_healthy_behind_or_silent_by_its_tests() {
    let key = TestKey::new(7);
    let fresh = status(&key);
    assert_eq!(health(&fresh, NOW, NOW), Health::Healthy);
    assert!(matches!(health(&fresh, fresh.signed_at_ms + FRESH_WITHIN_MS + 1, NOW), Health::Silent { .. }));
    assert_eq!(health(&fresh, fresh.signed_at_ms + FRESH_WITHIN_MS, NOW), Health::Healthy, "two intervals still count");

    let behind = |change: &dyn Fn(&mut WatcherStatus), head: u64| {
        let mut status = fresh.clone();
        change(&mut status);
        match health(&status, NOW, head) {
            Health::Behind { reasons } => reasons,
            other => panic!("{other:?}"),
        }
    };
    let trailing = behind(&|_| {}, NOW - 2_000 + BEHIND_AFTER_MS + 1);
    assert!(trailing[0].contains("trails the operator's head"), "{trailing:?}");
    assert_eq!(behind(&|s| s.copy = None, NOW), ["its copy of the log holds no command"]);
    let failing = behind(
        &|s| s.checks.push(CheckStatus { name: "prove".into(), working: false, detail: Some("no funds".into()) }),
        NOW,
    );
    assert_eq!(failing, ["its prove check is failing: no funds"]);
    let starved = behind(&|s| s.providers.majority = false, NOW);
    assert_eq!(starved, ["no majority of its 3 chain providers agreed"]);
    let short = behind(
        &|s| s.proving = Some(Proving { account: "0x00".into(), balance_wei: "9".into(), needed_wei: "10".into() }),
        NOW,
    );
    assert!(short[0].contains("holds 9 wei, below its minimum of 10 wei"), "{short:?}");
    let ahead = behind(&|s| s.signed_at_ms = NOW + FRESH_WITHIN_MS + 1, NOW);
    assert_eq!(ahead, ["its clock is ahead of the reader's"]);
}

/// The health of a watcher serialises with its state named, as the trading server's route and the console read it.
#[test]
fn health_serialises_with_its_state() {
    let behind = Health::Behind { reasons: vec!["a reason".into()] };
    assert_eq!(serde_json::to_string(&behind).unwrap(), r#"{"state":"behind","reasons":["a reason"]}"#);
    assert_eq!(serde_json::to_string(&Health::Healthy).unwrap(), r#"{"state":"healthy"}"#);
}
