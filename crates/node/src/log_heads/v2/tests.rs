use super::*;

/// A head with every field set apart, so a field out of place changes the digest.
fn head() -> HeadV2 {
    HeadV2 {
        head: Head { seq: 9, link: B256::repeat_byte(0x11) },
        parent: Some(Head { seq: 7, link: B256::repeat_byte(0x22) }),
        turn: 20_400,
        position: 3,
        release: B256::repeat_byte(0x33),
        generation: 5,
        stamp: 1_800_000_000_123,
        signed_at: 1_800_000_000_456,
        hold: Hold::TimeHalt,
        confirmer: Address::repeat_byte(0x44),
        block_number: 77,
        block_hash: B256::repeat_byte(0x55),
    }
}

#[test]
fn the_digest_packs_every_field_in_the_contracts_order() {
    let h = head();
    let vault = Address::repeat_byte(0x7a);
    let mut packed = b"engine.log-head.v2".to_vec();
    for part in [
        &42161u64.to_be_bytes()[..],
        vault.as_slice(),
        &4u64.to_be_bytes(),
        &9u64.to_be_bytes(),
        &[0x11; 32],
        &7u64.to_be_bytes(),
        &[0x22; 32],
        &20_400u64.to_be_bytes(),
        &3u16.to_be_bytes(),
        &[0x33; 32],
        &5u64.to_be_bytes(),
        &1_800_000_000_123u64.to_be_bytes(),
        &1_800_000_000_456u64.to_be_bytes(),
        &[2],
        &[0x44; 20],
        &77u64.to_be_bytes(),
        &[0x55; 32],
    ] {
        packed.extend_from_slice(part);
    }
    assert_eq!(h.digest(42161, vault, 4), keccak256(packed).0);
    // A first post names no parent: both parent fields are zero.
    let first = HeadV2 { parent: None, ..h };
    assert_ne!(first.digest(42161, vault, 4), h.digest(42161, vault, 4));
}

/// `LogHeadsV2.t.sol`'s known-answer vector: the same head, signed by key 0x1234, gives the
/// signature the contract's test fixes, so the digest's field order is the contract's.
#[test]
fn the_digest_signs_to_the_contracts_known_answer_vector() {
    let word = |value: u64| B256::from(alloy::primitives::U256::from(value));
    let head = HeadV2 {
        head: Head { seq: 42, link: word(0x2a) },
        parent: Some(Head { seq: 41, link: word(0x29) }),
        turn: 20_765,
        position: 3,
        release: word(0x72),
        generation: 9,
        stamp: 1_794_123_456_000,
        signed_at: 1_794_123_456_789,
        hold: Hold::BenchmarkSync,
        confirmer: Address::repeat_byte(0x22),
        block_number: 300_000_000,
        block_hash: word(0xb10c),
    };
    let mut secret = [0u8; 32];
    secret[30..].copy_from_slice(&[0x12, 0x34]);
    let key = crate::tee::EnclaveKey::from_secret(&secret);
    let signature = key.sign_digest(head.digest(31_337, Address::repeat_byte(0x11), 7));
    let expected = concat!(
        "0xb1e55c9eee77638ce7547af58836fd069aacffd71ebc73b46a128b33b4fe0265",
        "77009055603c1d79cc1952e5a78119e2cab2c3d4ed30000581b9627694eb2357",
        "1c"
    );
    assert_eq!(signature, expected);
}

#[test]
fn the_call_carries_the_head_and_both_halves() {
    let h = head();
    let signature = format!("0x{}", "ab".repeat(65));
    let pq = engine_wire::encode_pq_signature(&[0xcd; engine_wire::PQ_SIGNATURE_BYTES]);
    let call = postV2Call::abi_decode(&h.calldata(&signature, &pq).unwrap()).unwrap();
    assert_eq!((call.head.seq, call.head.parentSeq, call.head.hold), (9, 7, 2));
    assert_eq!((call.head.turn, call.head.position, call.head.generation), (20_400, 3, 5));
    assert_eq!(call.head.confirmer, Address::repeat_byte(0x44));
    assert_eq!(call.signature.len(), 65);
    assert_eq!(call.pqSignature.as_ref(), [0xcd; engine_wire::PQ_SIGNATURE_BYTES]);
    assert!(h.calldata(&signature, "not base64!").is_err(), "an ML-DSA half that does not decode is refused");
}
