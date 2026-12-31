//! These tests cover the member's reads of a standby key's vouches. They check when the key needs the signer's vouch
//! under the current epoch, and whether the set's keys rest on more than that epoch.

use super::*;
use crate::standby_key::chain::vouches::{Due, add_vouch_calldata, addVouchCall, rest_beyond_epoch, revouch_due};
use crate::standby_key::vouch::StandbyRegistration;

/// A key with no vouch of the current epoch needs the signer's, at the schedule's check. It needs none once it holds
/// one, while the vault has no signer, or on a check deployed before kept vouches.
#[tokio::test]
async fn a_key_needs_the_signers_vouch_until_it_holds_one_of_the_current_epoch() {
    let chain = FakeChain::new();
    let key = AccountId([0x5e; 20]);
    let due = || async { revouch_due(&chain.latest().await.unwrap(), &DOMAIN, key).await.unwrap() };
    assert_eq!(due().await, None, "the key keeps epoch 1's vouch");
    chain.set(|chain| chain.epoch = 2);
    let signer = chain.0.lock().unwrap().signer;
    assert_eq!(due().await, Some(Due { epoch: 2, signer, check: CHECK }));
    chain.set(|chain| chain.signer = Address::ZERO);
    assert_eq!(due().await, None, "no signer to vouch");
    chain.set(|chain| chain.signer = signer);
    chain.set(|chain| chain.legacy_check = true);
    assert_eq!(due().await, None, "a check with no vouchesOf");
    chain.set(|chain| chain.legacy_check = false);
    chain.set(|chain| _ = chain.vouches.insert(address(key), (false, vec![1, 2])));
    assert_eq!(due().await, None, "re-vouched under epoch 2");
}

/// A key rests on more than the current epoch with a root vouch or another unstruck epoch, never with a struck one.
/// A check deployed before kept vouches gives nothing to count.
#[tokio::test]
async fn a_key_rests_beyond_the_current_epoch_on_a_root_vouch_or_another_unstruck_epoch() {
    let chain = FakeChain::new();
    let (one, two) = (AccountId([0x5e; 20]), AccountId([0x5f; 20]));
    let beyond = || async { rest_beyond_epoch(&chain.latest().await.unwrap(), &DOMAIN, &[one, two]).await.unwrap() };
    assert_eq!(beyond().await, Some((1, 0)), "both rest on epoch 1, the current one, alone");
    chain.set(|chain| chain.epoch = 2);
    assert_eq!(beyond().await, Some((2, 2)), "epoch 1 is not struck");
    chain.set(|chain| _ = chain.struck.insert(1));
    assert_eq!(beyond().await, Some((2, 0)), "epoch 1 is struck");
    chain.set(|chain| _ = chain.vouches.insert(address(two), (true, vec![1])));
    assert_eq!(beyond().await, Some((2, 1)), "a root vouch");
    let none = || async { rest_beyond_epoch(&chain.latest().await.unwrap(), &DOMAIN, &[]).await.unwrap() };
    assert_eq!(none().await, Some((2, 0)), "no keys to count on a check that stores vouches");
    chain.set(|chain| chain.legacy_check = true);
    assert_eq!(beyond().await, None, "a check with no vouchesOf");
    assert_eq!(none().await, None, "a check with no vouchesOf, whatever the keys");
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
