use super::*;

fn key(byte: u8) -> SigningKey {
    SigningKey::from_slice(&[byte; 32]).unwrap()
}

#[test]
fn a_signature_recovers_to_its_signer_only_for_the_hash_it_signed() {
    let (key, hash) = (key(7), B256::repeat_byte(1));
    let signature = sign(&key, &hash);
    assert_eq!(recover(&hash, &signature), Some(address(key.verifying_key())));
    assert_ne!(recover(&B256::repeat_byte(2), &signature), Some(address(key.verifying_key())));
}

#[test]
fn a_malformed_signature_recovers_nobody() {
    let hash = B256::repeat_byte(1);
    let mut signature = sign(&key(7), &hash);
    signature[64] = 1;
    assert_eq!(recover(&hash, &signature), None);
    assert_eq!(recover(&hash, &Signature::ZERO), None);
}

#[test]
fn the_domain_binds_the_chain_and_vault() {
    let vault = AccountId([9; 20]);
    let base = domain(1, vault).separator();
    assert_ne!(base, domain(2, vault).separator());
    assert_ne!(base, domain(1, AccountId([8; 20])).separator());
}

/// The reissue digest is the EIP-712 digest of `ReissueRequest(address account,uint64 payoutNonce,uint64
/// replacesExpiresAt)`, encoded word by word. Clients sign that digest, so the test fails if the typed struct changes it.
#[test]
fn a_reissue_digest_is_the_typed_encoding_that_clients_sign() {
    let (domain, account) = (domain(42_161, AccountId([9; 20])), AccountId([3; 20]));
    let keccak = |bytes: &[u8]| B256::from_slice(&Keccak256::digest(bytes));
    let word = |value: u64| U256::from(value).to_be_bytes::<32>();
    let mut encoded = keccak(b"ReissueRequest(address account,uint64 payoutNonce,uint64 replacesExpiresAt)").to_vec();
    encoded.extend([0; 12]);
    encoded.extend(account.0);
    encoded.extend(word(7));
    encoded.extend(word(1_792_540_800));
    let signed = [&[0x19, 0x01][..], domain.separator().as_slice(), keccak(&encoded).as_slice()].concat();
    assert_eq!(reissue_hash(&domain, account, 7, 1_792_540_800), keccak(&signed));
    assert_ne!(reissue_hash(&domain, account, 7, 1_792_540_801), keccak(&signed), "the replaced expiry is signed");
}
