//! This module gives the fake chain's answers for the schedule's standby check and its lineage. They are the check's
//! address, each key's kept vouches and exclusion, and each key's vouch chain. The module also tests the member's
//! check of a voucher against the chain's cap.

use std::collections::BTreeMap;

use alloy::primitives::Address;
use alloy::sol_types::SolCall;

use super::*;
use crate::standby_key::chain::lineage::{MAX_DEPTHCall, chainOfCall, lineageCall};
use crate::standby_key::chain::may_vouch;
use crate::standby_key::chain::vouches::{excludedCall, standbyCheckCall, vouchesOfCall, vouchesOfReturn};
use crate::tee::SignerPair;

/// The check's lineage.
const LINEAGE: Address = Address::repeat_byte(0x5f);
/// The most keys a vouch chain holds, as `StandbyLineage.MAX_DEPTH` declares it.
const MAX_DEPTH: u8 = 4;

/// The check's lineage as the fake chain answers it.
#[derive(Default)]
pub(super) struct LineageState {
    /// The check was deployed before lineages, so it reverts `lineage`.
    pub absent: bool,
    /// Each key's vouch chain, its voucher first (`StandbyLineage.chainOf`). A key not here has an empty chain.
    pub chains: BTreeMap<Address, Vec<Address>>,
}

/// Returns the fake chain's answer to a read of the standby check or its lineage, and `None` for another call.
pub(super) fn answer(chain: &ChainState, to: Address, data: &[u8]) -> Option<anyhow::Result<Vec<u8>>> {
    answered(chain, to, data).transpose()
}

/// Returns `answer`'s result, with a call that it does not answer as `Ok(None)`.
/// Error cases:
/// - the call does not decode, or it reads a check deployed before kept vouches, or `lineage` from a check deployed
///   before lineages, which revert
fn answered(chain: &ChainState, to: Address, data: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
    fn is<C: SolCall>(data: &[u8]) -> bool {
        data.starts_with(&C::SELECTOR)
    }
    Ok(Some(if to == SCHEDULE && is::<standbyCheckCall>(data) {
        standbyCheckCall::abi_encode_returns(&CHECK)
    } else if to == CHECK && (chain.legacy_check || chain.lineage.absent && is::<lineageCall>(data)) {
        bail!("execution reverted")
    } else if to == CHECK && is::<excludedCall>(data) {
        let (root, epochs) = chain.vouches_of(excludedCall::abi_decode(data)?.key);
        excludedCall::abi_encode_returns(&(!root && epochs.iter().all(|epoch| chain.struck.contains(epoch))))
    } else if to == CHECK && is::<vouchesOfCall>(data) {
        let (root, epochs) = chain.vouches_of(vouchesOfCall::abi_decode(data)?.key);
        vouchesOfCall::abi_encode_returns(&vouchesOfReturn { root, epochs })
    } else if to == CHECK && is::<lineageCall>(data) {
        lineageCall::abi_encode_returns(&LINEAGE)
    } else if to == LINEAGE && is::<MAX_DEPTHCall>(data) {
        MAX_DEPTHCall::abi_encode_returns(&MAX_DEPTH)
    } else if to == LINEAGE && is::<chainOfCall>(data) {
        let key = chainOfCall::abi_decode(data)?.key;
        chainOfCall::abi_encode_returns(&chain.lineage.chains.get(&key).cloned().unwrap_or_default())
    } else {
        return Ok(None);
    }))
}

/// A promotable standby key vouches for a registration only while its vouch chain holds fewer than `MAX_DEPTH` keys.
/// The vault's signer vouches whatever chains hold, and a check with no lineage caps no chain.
#[tokio::test]
async fn a_standby_key_at_the_chain_cap_vouches_for_no_registration() {
    let chain = FakeChain::new();
    let may = |address: AccountId, pq_key_id| {
        let chain = &chain;
        let voucher = SignerPair { address, pq_key_id };
        async move { may_vouch(&chain.latest().await.unwrap(), &DOMAIN, voucher).await.unwrap() }
    };
    let (standby, standby_pq) = (AccountId([0x55; 20]), B256::repeat_byte(0x5c));
    chain.list_pair(AccountId([0x98; 20]), standby, standby_pq);
    let deepest: Vec<Address> = (0..MAX_DEPTH).map(|i| Address::repeat_byte(0x70 + i)).collect();
    chain.set(|chain| _ = chain.lineage.chains.insert(address(standby), deepest[1..].to_vec()));
    assert!(may(standby, standby_pq).await, "a key one short of the cap");
    chain.set(|chain| _ = chain.lineage.chains.insert(address(standby), deepest.clone()));
    assert!(!may(standby, standby_pq).await, "a key at the cap");
    let signer = chain.0.lock().unwrap().signer;
    chain.set(|chain| _ = chain.lineage.chains.insert(signer, deepest.clone()));
    assert!(may(AccountId(signer.0.0), B256::repeat_byte(0x5b)).await, "the vault's signer");
    chain.set(|chain| chain.lineage.absent = true);
    assert!(may(standby, standby_pq).await, "a check with no lineage");
}
