//! A follower takes the signed heads the operator's stream carries, as the API writes them.

use alloy::primitives::{Address, B256};
use engine_wire::Signer;

use super::*;
use crate::log_heads::{Head, HeadV2, Hold, SignedHead};
use crate::standby::follow::signed_head;

/// A head the test key signs under signer epoch 2, as the operator's poster signs one.
fn head_v2() -> HeadV2 {
    HeadV2 {
        head: Head { seq: 7, link: B256::repeat_byte(7) },
        parent: None,
        turn: 20_400,
        position: 1,
        release: B256::repeat_byte(0x5e),
        generation: 3,
        stamp: 1_000,
        signed_at: 2_000,
        hold: Hold::Live,
        confirmer: Address::repeat_byte(0xc1),
        block_number: 0,
        block_hash: B256::ZERO,
    }
}

/// `head` signed with both halves by the test key under signer epoch 2, as the stream's `log_head` message.
fn message(cfg: &NodeConfig, head: HeadV2) -> (SignedHead, serde_json::Value) {
    let vault = Address::from(cfg.custody.vault.parse::<AccountId>().unwrap().0);
    let signature = EnclaveKey::test_key().sign_log_head(head.digest(cfg.custody.chain_id, vault, 2)).unwrap();
    let signed = SignedHead { epoch: 2, head, signature: signature.ecdsa, pq_signature: signature.pq };
    let mut message = serde_json::to_value(&signed).unwrap();
    message.as_object_mut().unwrap().insert("type".into(), "log_head".into());
    (signed, message)
}

/// The identity a member holds for the test key's frames: its address and ML-DSA key.
fn signer() -> Signer {
    let key = EnclaveKey::test_key();
    Signer::hybrid(key.address(), key.pq_public_key().clone())
}

/// A `log_head` message as the signed stream writes it, tagged with its type beside the signed head's
/// fields, is taken once both halves are the followed enclave's: its head is recorded for the member link to
/// relay and check.
#[test]
fn a_tagged_log_head_message_from_the_followed_enclave_is_taken() {
    let cfg = config();
    let (signed, message) = message(&cfg, head_v2());
    let link = crate::liveness::link::Copy::default();
    let followed = Followed::from_standby(&standby_section(1));
    signed_head(&link, message, &cfg, (&followed, &signer())).unwrap();
    assert_eq!(link.signed(), Some(signed), "the stream's head is kept for relaying");
}

/// A head whose ML-DSA half is missing or is another head's is refused, and nothing of it is kept: only an
/// identity configured for the alpha deployment takes a head its release signed with ECDSA alone, with no ML-DSA
/// half.
#[test]
fn a_log_head_whose_ml_dsa_half_is_not_the_followed_enclaves_is_refused() {
    let cfg = config();
    let followed = Followed::from_standby(&standby_section(1));
    let (_, other) = message(&cfg, HeadV2 { signed_at: 3_000, ..head_v2() });
    let (signed, message) = message(&cfg, head_v2());
    for pq in [other["pq_signature"].clone(), "".into()] {
        let mut forged = message.clone();
        forged["pq_signature"] = pq;
        let link = crate::liveness::link::Copy::default();
        let refused = signed_head(&link, forged, &cfg, (&followed, &signer())).unwrap_err();
        assert!(format!("{refused:#}").contains("is not the followed enclave"), "{refused:#}");
        assert_eq!(link.signed(), None, "a refused head is not kept");
    }
    // The alpha's release signs the head's digest with ECDSA alone and sends no ML-DSA half.
    let vault = Address::from(cfg.custody.vault.parse::<AccountId>().unwrap().0);
    let mut classical = message.clone();
    classical["signature"] =
        EnclaveKey::test_key().sign_digest(signed.head.digest(cfg.custody.chain_id, vault, 2)).into();
    classical.as_object_mut().unwrap().remove("pq_signature");
    let link = crate::liveness::link::Copy::default();
    let alpha = Signer::classical_only(EnclaveKey::test_key().address());
    signed_head(&link, classical.clone(), &cfg, (&followed, &alpha)).unwrap();
    assert_eq!(link.signed().map(|kept| kept.head), Some(signed.head), "the alpha's identity reads ECDSA alone");
    assert!(signed_head(&link, classical, &cfg, (&followed, &signer())).is_err(), "a hybrid identity refuses it");
}
