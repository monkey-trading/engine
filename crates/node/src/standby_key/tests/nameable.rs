//! These tests cover the count of the set's standby keys that a promotion past a strike of the current signer epoch
//! could install, for Warning `standby_keys_single_epoch`. The count reads the members as the schedule's promotion
//! does.

use std::collections::BTreeSet;

use alloy::primitives::{Address, U256};
use alloy::sol_types::SolCall;

use super::*;
use crate::standby_key::chain::nameable::{Members, Nameable, StruckHolder, nameable_keys};

/// The schedule's log heads contract.
const LOG_HEADS: Address = Address::repeat_byte(0x4d);

/// The current set as the fake chain answers it.
#[derive(Default)]
pub(super) struct SetState {
    /// Each member and the admin key that its set adopted, in the set's order.
    pub members: Vec<(Address, Address)>,
    /// The members that held an assignment of the current turn (`heldTurn`).
    pub assigned: BTreeSet<Address>,
    /// The members that held the current turn's keys (`heldKeys`).
    pub held_keys: BTreeSet<Address>,
    /// The members that the registry does not list (`isListed`).
    pub unlisted: BTreeSet<Address>,
    /// The members that registered another admin key after their set adopted one.
    pub rekeyed: BTreeSet<Address>,
    /// The member that `LogHeads.struckHolder` names. `None` stands for a contract with no `struckHolder`, which
    /// reverts the read.
    pub struck_holder: Option<Address>,
    /// The member that `LogHeads.keyHolder` names.
    pub key_holder: Address,
}

/// The fake chain's answer to a read of the current set, `None` for another call.
pub(super) fn answer(chain: &ChainState, to: Address, data: &[u8]) -> Option<anyhow::Result<Vec<u8>>> {
    answered(chain, to, data).transpose()
}

/// `answer`, with a call it does not answer as `Ok(None)`.
/// Error cases:
/// - the call does not decode, or `struckHolder` is read from a contract with none
fn answered(chain: &ChainState, to: Address, data: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
    fn is<C: SolCall>(data: &[u8]) -> bool {
        data.starts_with(&C::SELECTOR)
    }
    let set = &chain.set;
    Ok(Some(if to == SCHEDULE && is::<Members::logHeadsCall>(data) {
        Members::logHeadsCall::abi_encode_returns(&LOG_HEADS)
    } else if to == SCHEDULE && is::<Members::setOfCall>(data) {
        let candidates = set.members.iter().map(|(candidate, _)| *candidate).collect();
        let weights = Vec::new();
        Members::setOfCall::abi_encode_returns(&Members::setOfReturn { epoch: 0, effectiveAt: 0, candidates, weights })
    } else if to == SCHEDULE && is::<Members::memberOfCall>(data) {
        let index = usize::try_from(Members::memberOfCall::abi_decode(data)?.index)?;
        let (candidate, admin_key) = set.members.get(index).copied().unwrap_or_default();
        Members::memberOfCall::abi_encode_returns(&Members::SetMember {
            candidate,
            adminKey: admin_key,
            cumulative: U256::ZERO,
        })
    } else if to == SCHEDULE && is::<Members::heldTurnCall>(data) {
        Members::heldTurnCall::abi_encode_returns(
            &set.assigned.contains(&Members::heldTurnCall::abi_decode(data)?.candidate),
        )
    } else if to == SCHEDULE && is::<Members::heldKeysCall>(data) {
        Members::heldKeysCall::abi_encode_returns(
            &set.held_keys.contains(&Members::heldKeysCall::abi_decode(data)?.candidate),
        )
    } else if to == REGISTRY && is::<Members::isListedCall>(data) {
        Members::isListedCall::abi_encode_returns(
            &!set.unlisted.contains(&Members::isListedCall::abi_decode(data)?.candidate),
        )
    } else if to == REGISTRY && is::<Members::keyHolderCall>(data) {
        let admin = Members::keyHolderCall::abi_decode(data)?.adminKey;
        let holder = set.members.iter().find(|(_, adopted)| *adopted == admin).map(|(candidate, _)| *candidate);
        Members::keyHolderCall::abi_encode_returns(&holder.filter(|c| !set.rekeyed.contains(c)).unwrap_or_default())
    } else if to == LOG_HEADS && is::<StruckHolder::struckHolderCall>(data) {
        let Some(holder) = set.struck_holder else { bail!("execution reverted") };
        let held = StruckHolder::struckHolderReturn { holder, epoch: chain.epoch };
        StruckHolder::struckHolderCall::abi_encode_returns(&held)
    } else if to == LOG_HEADS && is::<StruckHolder::keyHolderCall>(data) {
        let held = StruckHolder::keyHolderReturn { holder: set.key_holder, epoch: chain.epoch };
        StruckHolder::keyHolderCall::abi_encode_returns(&held)
    } else {
        return Ok(None);
    }))
}

/// Seats `count` members in the set of turn 5, in signer epoch 2. Each has a promotable standby key, which keeps
/// epoch 1's vouch, and the admin key that its set adopted. `LogHeads.struckHolder` names none of them.
fn seat(chain: &FakeChain, count: u8) -> Vec<Address> {
    let members: Vec<Address> = (0..count).map(|i| Address::repeat_byte(0xa0 + i)).collect();
    chain.set(|chain| {
        (chain.turn, chain.epoch) = (5, 2);
        for (i, candidate) in (0u8..).zip(&members) {
            chain.set.members.push((*candidate, Address::repeat_byte(0xc0 + i)));
            chain.promotable.insert(*candidate, Address::repeat_byte(0xb0 + i));
        }
        chain.set.struck_holder = Some(Address::ZERO);
    });
    members
}

/// What the count reads at the latest block.
async fn count(chain: &FakeChain) -> Option<Nameable> {
    nameable_keys(&chain.latest().await.unwrap(), &DOMAIN).await.unwrap()
}

/// The count leaves out each member that a promotion past a strike passes over: one that held an assignment of the
/// turn or its keys, the struck epoch's key holder, one that the registry no longer lists under its adopted admin
/// key, and one with no promotable key. A key rests on more than the epoch with a root vouch or another unstruck
/// epoch, and never with a struck one.
#[tokio::test]
async fn the_count_takes_only_the_keys_a_struck_promotion_could_install() {
    let chain = FakeChain::new();
    let [assigned, held_keys, holder, rekeyed, unlisted, keyless, nameable] = seat(&chain, 7)[..] else { panic!() };
    chain.set(|chain| {
        chain.set.assigned.insert(assigned);
        chain.set.held_keys.insert(held_keys);
        chain.set.struck_holder = Some(holder);
        chain.set.rekeyed.insert(rekeyed);
        chain.set.unlisted.insert(unlisted);
        chain.promotable.remove(&keyless);
    });
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 1 }), "epoch 1 is not struck");
    let key = chain.0.lock().unwrap().promotable[&nameable];
    chain.set(|chain| _ = chain.vouches.insert(key, (false, vec![2])));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 0 }), "the current epoch alone");
    chain.set(|chain| _ = chain.vouches.remove(&key));
    chain.set(|chain| _ = chain.struck.insert(1));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 0 }), "epoch 1 is struck");
    chain.set(|chain| _ = chain.vouches.insert(key, (false, vec![1, 2, 3])));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 1 }), "epoch 3 is not struck");
    chain.set(|chain| _ = chain.vouches.insert(key, (true, vec![2])));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 1 }), "a root vouch");
    chain.set(|chain| _ = chain.set.unlisted.remove(&unlisted));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 2, beyond: 1 }), "listed again");
}

/// A log heads contract with no `struckHolder` leaves out the member that its `keyHolder` names.
#[tokio::test]
async fn a_log_heads_contract_with_no_struck_holder_leaves_out_its_key_holder() {
    let chain = FakeChain::new();
    let [first, _] = seat(&chain, 2)[..] else { panic!() };
    chain.set(|chain| (chain.set.struck_holder, chain.set.key_holder) = (None, first));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 1, beyond: 1 }));
}

/// Nothing is counted before a turn is drawn, or on a check deployed before kept vouches.
#[tokio::test]
async fn nothing_is_counted_before_a_turn_or_on_a_check_with_no_vouches() {
    let chain = FakeChain::new();
    seat(&chain, 2);
    chain.set(|chain| chain.turn = 0);
    assert_eq!(count(&chain).await, None, "no drawn turn");
    chain.set(|chain| (chain.turn, chain.legacy_check) = (5, true));
    assert_eq!(count(&chain).await, None, "a check with no vouchesOf");
}

/// A key whose vouch chain holds the epoch's signing key does not rest beyond the epoch, since a strike of the epoch
/// marks that key struck too. A chain that holds another key, and a check with no lineage, leave the count as it was.
#[tokio::test]
async fn a_key_whose_chain_holds_the_epochs_signer_does_not_rest_beyond_it() {
    let chain = FakeChain::new();
    let [first, _] = seat(&chain, 2)[..] else { panic!() };
    let signer = Address::repeat_byte(0x51);
    let key = chain.0.lock().unwrap().promotable[&first];
    chain.set(|chain| _ = chain.history.insert(2, signer));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 2, beyond: 2 }));
    chain.set(|chain| _ = chain.lineage.chains.insert(key, vec![Address::repeat_byte(0x71), signer]));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 2, beyond: 1 }), "the signer up the chain");
    chain.set(|chain| _ = chain.lineage.chains.insert(key, vec![Address::repeat_byte(0x71)]));
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 2, beyond: 2 }), "another key up the chain");
    chain.set(|chain| _ = chain.lineage.chains.insert(key, vec![signer]));
    chain.set(|chain| chain.lineage.absent = true);
    assert_eq!(count(&chain).await, Some(Nameable { epoch: 2, keys: 2, beyond: 2 }), "a check with no lineage");
}
