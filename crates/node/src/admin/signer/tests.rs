use engine_core::event::Reject;

use super::*;

/// An admin command both halves sign passes the engine's check for the operator whose id is the ML-DSA-65 key's,
/// and fails it with either half missing or swapped, or for another id.
#[tokio::test]
async fn both_halves_pass_the_engines_check_and_neither_alone_does() {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let pq = PqKey::from_seed(&[0x42; 32]).unwrap();
    let id = pq.public_key().key_id();
    let signer = AdminSigner::from_key(key.clone(), Some(pq));
    let operator = Operator {
        address: signer.address(),
        chain_id: 31337,
        vault: AccountId([7; 20]),
        pq_key_id: signer.pq_key_id(),
    };
    assert_eq!(operator.pq_key_id, Some(id));
    let command = AdminCommand::SetNotice { text: "maintenance at noon".into() };
    let req = signer.sign_admin(&operator, command.clone(), 3, 1_000).await.unwrap();
    assert_eq!(operator.check(&req.command, &req.auth), Ok(()));

    let ecdsa_only = RequestAuth { pq: None, ..req.auth.clone() };
    assert_eq!(operator.check(&command, &ecdsa_only), Err(Reject::InvalidSignature));
    let other = AdminSigner::from_key(key.clone(), Some(PqKey::from_seed(&[0x43; 32]).unwrap()));
    let swapped = RequestAuth {
        pq: other.sign_admin(&operator, command.clone(), 3, 1_000).await.unwrap().auth.pq,
        ..req.auth.clone()
    };
    assert_eq!(operator.check(&command, &swapped), Err(Reject::InvalidSignature));
    let elsewhere = Operator { pq_key_id: other.pq_key_id(), ..operator };
    assert_eq!(elsewhere.check(&command, &req.auth), Err(Reject::InvalidSignature));
    let classical = Operator { pq_key_id: None, ..operator };
    assert_eq!(classical.check(&command, &req.auth), Err(Reject::InvalidSignature), "a part no operator expects");
    let classical_signer = AdminSigner::from_key(key, None);
    let plain = classical_signer.sign_admin(&classical, command.clone(), 3, 1_000).await.unwrap();
    assert_eq!(classical.check(&command, &plain.auth), Ok(()));
}

/// AWS-LC signs hedged, so two signatures over one digest differ, and both verify.
#[test]
fn signing_is_hedged_and_each_signature_verifies() {
    let pq = PqKey::from_seed(&[0x42; 32]).unwrap();
    let digest = B256::repeat_byte(9);
    let (first, second) = (pq.sign(digest).unwrap(), pq.sign(digest).unwrap());
    assert_ne!(first.signature, second.signature);
    let id = pq.public_key().key_id();
    assert!(first.verifies(id, digest) && second.verifies(id, digest));
}
