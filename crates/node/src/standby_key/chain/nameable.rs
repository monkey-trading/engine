//! This module counts the standby keys of the current set that a promotion past a strike of the current signer epoch
//! could install, for Warning `standby_keys_single_epoch` (`node/member/standby/revouch.rs`). It reads the members
//! as the schedule's promotion does (`OperatorSchedule.promote`), with the epoch and its signing key read as struck.

use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::AccountId;
use futures_util::{StreamExt, TryStreamExt, stream};

use crate::liveness::chain::{LivenessDomain, turn_set};
use crate::standby_key::chain::lineage::{chain_of, lineage_of};
use crate::standby_key::chain::vouches::{KEY_READS, check_address, rest_beyond, vouches};
use crate::standby_key::chain::{AgreedBlock, StandbyDomain, call, signerAtEpochCall};

// As the schedule and the registry declare them.
sol! {
    interface Members {
        struct SetMember {
            address candidate;
            address adminKey;
            uint256 cumulative;
        }
        function logHeads() external view returns (address);
        function setOf(uint32 setId)
            external
            view
            returns (uint64 epoch, uint64 effectiveAt, address[] candidates, uint256[] weights);
        function memberOf(uint32 setId, uint256 index) external view returns (SetMember member);
        function heldTurn(uint64 turn, address candidate) external view returns (bool);
        function heldKeys(uint64 turn, address candidate) external view returns (bool);
        function promotable(address candidate) external view returns (address key);
        function isListed(address candidate) external view returns (bool);
        function keyHolder(address adminKey) external view returns (address candidate);
    }
}

// As `LogHeads` declares them. A log heads contract deployed before `struckHolder` reverts that read.
sol! {
    interface StruckHolder {
        function keyHolder() external view returns (address holder, uint64 epoch);
        function struckHolder() external view returns (address holder, uint64 epoch);
    }
}

/// The keys that a promotion past a strike of the current signer epoch could install, as `nameable_keys` counts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Nameable {
    /// The current signer epoch.
    pub epoch: u64,
    /// The number of promotable standby keys in the current set that such a promotion could install.
    pub keys: usize,
    /// The number of those keys that rest on more than the epoch (`vouches::rest_beyond`) and whose vouch chain does not
    /// hold the epoch's signing key.
    pub beyond: usize,
}

/// Returns the count at `block` of the keys that a promotion past a strike could install (`Nameable`). These are the
/// promotable standby keys of the current set, with the current signer epoch read as struck. The count leaves out
/// the members that such a promotion passes over:
/// - each member that held an assignment of the current turn, or that held the turn's keys;
/// - the member that the promotion treats as holding the struck epoch's key (`LogHeads.struckHolder`);
/// - each member that the registry does not list under the admin key that its set adopted.
///
/// A key counts as resting beyond the epoch only when its vouch chain does not hold the epoch's signing key, since a
/// strike of the epoch marks that key struck too. Against a check with no lineage, no key's chain is read.
///
/// Against a log heads contract with no `struckHolder`, it leaves out the member that `keyHolder` names. It returns
/// `None` before a turn is drawn, and when the check has no `vouchesOf`. It reads members `KEY_READS` at a time.
/// Error cases:
/// - a read fails, or its return does not decode
pub(crate) async fn nameable_keys(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
) -> anyhow::Result<Option<Nameable>> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    if vouches(block, check, AccountId([0; 20])).await?.is_none() {
        return Ok(None);
    }
    let liveness = LivenessDomain { standby: *domain, log_heads: Address::ZERO };
    let Some((set, turn, ..)) = turn_set(block, &liveness).await? else { return Ok(None) };
    let holder = struck_holder(block, domain).await?;
    let listed = call(block, "standby_set", domain.schedule, Members::setOfCall { setId: set }).await?;
    let member = |(index, candidate): (usize, Address)| async move {
        if candidate == holder {
            return anyhow::Ok(None);
        }
        let place = Members::memberOfCall { setId: set, index: U256::from(index) };
        let adopted = call(block, "standby_set_member", domain.schedule, place).await?.adminKey;
        let (assigned, held_keys, registered, key_holder, key) = futures_util::try_join!(
            call(block, "standby_held_turn", domain.schedule, Members::heldTurnCall { turn, candidate }),
            call(block, "standby_held_keys", domain.schedule, Members::heldKeysCall { turn, candidate }),
            call(block, "standby_listed", domain.registry, Members::isListedCall { candidate }),
            call(block, "standby_admin_holder", domain.registry, Members::keyHolderCall { adminKey: adopted }),
            call(block, "standby_nameable", domain.schedule, Members::promotableCall { candidate }),
        )?;
        let named = !assigned && !held_keys && registered && key_holder == candidate && !key.is_zero();
        Ok(named.then_some(AccountId(key.0.0)))
    };
    let members: Vec<Option<AccountId>> =
        stream::iter(listed.candidates.into_iter().enumerate()).map(member).buffered(KEY_READS).try_collect().await?;
    let keys: Vec<AccountId> = members.into_iter().flatten().collect();
    let lineage = lineage_of(block, check).await?;
    let signer = call(block, "standby_epoch_signer", domain.vault, signerAtEpochCall { epoch }).await?;
    let rests = |key: AccountId| async move {
        let held = vouches(block, check, key).await?.unwrap_or_default();
        if !rest_beyond(block, domain, &held, epoch).await? {
            return anyhow::Ok(false);
        }
        let Some(lineage) = lineage else { return Ok(true) };
        Ok(!chain_of(block, lineage, Address::from(key.0)).await?.contains(&signer))
    };
    let read: Vec<bool> = stream::iter(keys.iter().copied()).map(rests).buffered(KEY_READS).try_collect().await?;
    Ok(Some(Nameable { epoch, keys: keys.len(), beyond: read.into_iter().filter(|rests| *rests).count() }))
}

/// Returns the candidate that a promotion past a strike of the current signer epoch treats as holding that epoch's
/// key (`LogHeads.struckHolder`). It reads the schedule's log heads contract at `block`. Against a contract with no
/// `struckHolder`, it returns the contract's `keyHolder`.
/// Error cases:
/// - a read fails for another reason, or its return does not decode
async fn struck_holder(block: &impl AgreedBlock, domain: &StandbyDomain) -> anyhow::Result<Address> {
    let log_heads = call(block, "standby_log_heads", domain.schedule, Members::logHeadsCall {}).await?;
    let data = StruckHolder::struckHolderCall {}.abi_encode().into();
    if let Some(out) = block.call_or_revert("standby_struck_holder", log_heads, data).await? {
        let held =
            StruckHolder::struckHolderCall::abi_decode_returns(&out).context("decoding standby_struck_holder")?;
        return Ok(held.holder);
    }
    Ok(call(block, "standby_epoch_holder", log_heads, StruckHolder::keyHolderCall {}).await?.holder)
}
