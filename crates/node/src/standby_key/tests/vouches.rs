//! The vouches a standby key keeps, as the member reads them: whether it needs the signer's vouch under the epoch in
//! force, and whether the set's keys rest on something besides that epoch.

use super::*;
use crate::standby_key::chain::vouches::{Due, add_vouch_calldata, addVouchCall, rest_beyond_epoch, revouch_due};
use crate::standby_key::vouch::StandbyRegistration;

/// A key that keeps no vouch of the epoch in force needs the signer's, at the schedule's check, and needs none once it
/// keeps one.
#[tokio::test]
async fn a_key_needs_the_signers_vouch_until_it_keeps_one_of_the_epoch_in_force() {
    let chain = FakeChain::new();
    let key = AccountId([0x5e; 20]);
    let due = || async { revouch_due(&chain.latest().await.unwrap(), &DOMAIN, key).await.unwrap() };
    assert_eq!(due().await, None, "the key keeps epoch 1's vouch");
    chain.set(|chain| chain.epoch = 2);
    let signer = chain.0.lock().unwrap().signer;
    assert_eq!(due().await, Some(Due { epoch: 2, signer, check: CHECK }));
    chain.set(|chain| _ = chain.vouches.insert(address(key), (false, vec![1, 2])));
    assert_eq!(due().await, None, "re-vouched under epoch 2");
}

/// A key rests beyond the epoch in force on a root vouch or on another epoch no strike marked, not on a struck one.
#[tokio::test]
async fn a_key_rests_beyond_the_epoch_in_force_on_a_root_vouch_or_another_unstruck_epoch() {
    let chain = FakeChain::new();
    let (one, two) = (AccountId([0x5e; 20]), AccountId([0x5f; 20]));
    let beyond = || async { rest_beyond_epoch(&chain.latest().await.unwrap(), &DOMAIN, &[one, two]).await.unwrap() };
    assert_eq!(beyond().await, (1, 0), "both rest on epoch 1, the epoch in force, alone");
    chain.set(|chain| chain.epoch = 2);
    assert_eq!(beyond().await, (2, 2), "epoch 1 is not struck");
    chain.set(|chain| _ = chain.struck.insert(1));
    assert_eq!(beyond().await, (2, 0), "epoch 1 is struck");
    chain.set(|chain| _ = chain.vouches.insert(address(two), (true, vec![1])));
    assert_eq!(beyond().await, (2, 1), "a root vouch");
}

/// The member's vouch goes to the check as `addVouch(candidate, nonce, expiry, signature, pqSignature)`.
#[test]
fn the_vouch_is_sent_as_add_vouch_with_both_halves() {
    let key = crate::tee::EnclaveKey::generate();
    let registration = StandbyRegistration {
        key: AccountId(key.address()),
        pq_public_key: key.pq_public_key().clone(),
        code_hashes: engine_wire::pq_blob::code_hashes(key.pq_public_key()),
        nonce: 7,
        expiry: 1_800_000_000,
        vouch: engine_core::eip712::Signature::repeat_byte(0x1b),
        pq_vouch: vec![0x5a; engine_wire::PQ_SIGNATURE_BYTES],
        voucher: crate::tee::SignerPair { address: AccountId([0x51; 20]), pq_key_id: B256::repeat_byte(0x5b) },
    };
    let call = addVouchCall::abi_decode(&add_vouch_calldata(CANDIDATE, &registration)).unwrap();
    assert_eq!(call.candidate, address(CANDIDATE));
    assert_eq!((call.nonce, call.expiry), (7, 1_800_000_000));
    assert_eq!(call.signature.as_ref(), registration.vouch.as_slice());
    assert_eq!(call.pqSignature.as_ref(), registration.pq_vouch.as_slice());
}
