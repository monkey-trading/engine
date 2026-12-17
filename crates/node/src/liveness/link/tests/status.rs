//! A status counts only when the member's standby key signed it over the asker's nonce: on both halves where the
//! asker holds the key's ML-DSA-65 key, and on ECDSA alone only where it holds none.

use engine_wire::PqPublicKey;

use super::*;

#[test]
fn a_status_counts_only_from_the_members_standby_key_over_the_askers_nonce() {
    let (key, other) = (crate::tee::EnclaveKey::generate(), crate::tee::EnclaveKey::generate());
    let status = Status { epoch: 3, durable: Some(head(10)), sealer: AccountId([6; 20]), seen: Some(head(11)) };
    let deployment = (42161, Address::repeat_byte(0x7a));
    let nonce = [9; 32];
    let digest = |member: AccountId, nonce: &[u8; 32]| status.digest(deployment.0, deployment.1, member, nonce);
    let signed = |member: AccountId, nonce: &[u8; 32]| {
        let signed = key.sign_hybrid(digest(member, nonce)).unwrap();
        Reply::Status { member, status, signature: signed.ecdsa.parse().unwrap(), pq_signature: Some(signed.pq) }
    };
    let with_pq = |pq_signature: Option<String>| match signed(MEMBER, &nonce) {
        Reply::Status { member, status, signature, .. } => Reply::Status { member, status, signature, pq_signature },
        _ => unreachable!("a status"),
    };
    let identity = (AccountId(key.address()), Some(key.pq_public_key()));
    let verify =
        |reply, key: (AccountId, Option<&PqPublicKey>)| verified_status(reply, deployment, MEMBER, key, &nonce);
    assert_eq!(verify(signed(MEMBER, &nonce), identity).unwrap(), status);
    let replayed = verified_status(signed(MEMBER, &[8; 32]), deployment, MEMBER, identity, &nonce).unwrap_err();
    assert!(format!("{replayed:#}").contains("not signed by"), "{replayed:#}");
    let as_other = verified_status(signed(account(1), &nonce), deployment, MEMBER, identity, &nonce).unwrap_err();
    assert!(format!("{as_other:#}").contains("answered as"), "{as_other:#}");
    let wrong_key = (account(2), Some(key.pq_public_key()));
    assert!(format!("{:#}", verify(signed(MEMBER, &nonce), wrong_key).unwrap_err()).contains("not signed by"));
    // The ML-DSA half another key made, or none, fails under the identity that holds the member's ML-DSA key.
    let replaced = other.sign_hybrid(digest(MEMBER, &nonce)).unwrap().pq;
    for (what, pq) in [("another key's ML-DSA half", Some(replaced)), ("no ML-DSA half", None)] {
        let refused = verify(with_pq(pq), identity).unwrap_err();
        assert!(format!("{refused:#}").contains("not signed by"), "{what}: {refused:#}");
    }
    // While the operator holds no verified ML-DSA key for the member's promotable key, ECDSA alone counts, and only
    // the member's.
    let listed = (AccountId(key.address()), None);
    assert_eq!(verify(with_pq(None), listed).unwrap(), status, "the schedule's ECDSA key alone");
    let unlisted = verify(with_pq(None), (account(2), None)).unwrap_err();
    assert!(format!("{unlisted:#}").contains("not signed by"), "{unlisted:#}");
    let refused = Reply::Refused { reason: "not durable".into() };
    assert!(verify(refused, identity).is_err());
}
