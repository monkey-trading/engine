//! From `V110`, a slash: a dispute contract of the vault the operator registry follows took part of an account's
//! stake and pending unstake in the staking contract, which emits `Slashed`. The engine counts the stake and the pending
//! unstake together, as `UnstakeCompleted` alone removes either, so `Slash` lowers the account's mirrored stake and
//! the total by the slash's amount, as `Unstake` does, and the next epoch close distributes on what is left. A carried
//! genesis's stakes, mirrored again from the contract's deployment (`remirror`), take its slashes too, so they reach
//! the source's total.

use serde::{Deserialize, Serialize};

use crate::emissions::TokenUnits;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

/// A staking contract's `Slashed` event as the engine mirrors it: `amount` of MONKEY base units a dispute contract
/// slashed from `account`'s stake and pending unstake, credited once under `chain_ref`, in the finalised `block` the
/// event was mirrored from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StakeSlash {
    pub account: AccountId,
    pub amount: TokenUnits,
    pub block: u64,
    pub chain_ref: String,
}

impl Engine {
    /// Mirrors a staking contract's `Slashed` event: removes its amount from the account's stake under its chain
    /// reference, credited once, as `unstake` does, refusing it before `V110`.
    pub(crate) fn slash_stake(&mut self, slash: &StakeSlash, events: &mut Events) {
        let StakeSlash { account, amount, block, ref chain_ref } = *slash;
        if self.protocol_version < ProtocolVersion::V110 {
            let reason = Reject::SlashUnsupported;
            events.push(Event::StakingRejected { account, amount, chain_ref: chain_ref.clone(), reason });
            return;
        }
        if self.remove_stake(account, amount, block, chain_ref, events) {
            events.push(Event::Slashed { account, amount });
        }
    }
}
