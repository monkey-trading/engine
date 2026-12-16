use alloy::primitives::{Address, B256, b256};

use super::*;
use crate::admin::ledger::typed_digest;

/// The digest `RegistrationCheck.registrationDigest` gives for a registry at `0xaa…` on chain 421614, candidate
/// `0xc1…`, admin key `0xad…` paired with ML-DSA-65 key id `0x33…`, at nonce 7, computed with `cast` from the type and
/// domain the contract hashes.
#[test]
fn the_registration_digest_is_the_contracts() {
    let registry = Address::with_last_byte(0xaa);
    let (candidate, admin_key) = (Address::with_last_byte(0xc1), Address::with_last_byte(0xad));
    let pair = (admin_key, B256::repeat_byte(0x33));
    let (separator, struct_hash) = registration_typed_hashes(421_614, registry, candidate, pair, 7);
    assert_eq!(separator, b256!("5d8d96f3308becb6b1688b14c04c6643f026e51716e067e378d9b5a62dc8d4d3"));
    assert_eq!(struct_hash, b256!("f0af9023d0e39067b2d6db113aeaa865e194e049230b5ac533ba10fc59bc4f19"));
    assert_eq!(
        typed_digest(separator, struct_hash),
        b256!("700768d117b3f49c6ac4dae7f8ad2bb5bf4ef03710e34eab2b44b15c0985cf92")
    );
    // The digest names the ML-DSA-65 key and the nonce.
    let (_, other_key) =
        registration_typed_hashes(421_614, registry, candidate, (admin_key, B256::repeat_byte(0x34)), 7);
    let (_, other_nonce) = registration_typed_hashes(421_614, registry, candidate, pair, 8);
    assert_ne!(other_key, struct_hash);
    assert_ne!(other_nonce, struct_hash);
}

/// A registration needs a registry and the signer's ML-DSA-65 half: without either it signs nothing.
#[tokio::test]
async fn a_registration_needs_a_registry_and_an_ml_dsa_half() {
    let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
    let args = RegistrationArgs { candidate: format!("{:#x}", Address::with_last_byte(0xc1)), nonce: 0 };
    let paired = AdminSigner::from_key(key.clone(), Some(crate::admin::PqKey::twin(&key)));
    let error = sign(&crate::test_support::dev_config(), &paired, &args).await.unwrap_err().to_string();
    assert!(error.contains("names no operator registry"), "{error}");
    let registry = Some(Address::with_last_byte(0xaa));
    let error = sign_for(421_614, registry, &AdminSigner::from_key(key, None), &args).await.unwrap_err().to_string();
    assert!(error.contains("ML-DSA-65 half"), "{error}");
    sign_for(421_614, registry, &paired, &args).await.expect("both halves sign");
}
