//! The state a witness gives, as an engine, and its checks before a step runs: that its part of the tree gives the
//! claim's root and holds every leaf the engine encodes, and that it decides every leaf its lists' addresses, closed
//! over their families, and every market need.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::B256;

use crate::engine::{Engine, Markout};
use crate::merkle::state::Unwritten;
use crate::merkle::{
    Relaid, account_key, binary_holding_key, counts_key, custody_state_key, distribution_key, eligibility_key,
    emission_ledger_key, entitlement_key, exit_terms_key, globals_key, held_deposit_key, levels_bound, levels_key,
    market_key, markout_spread_key, note_holding_key, open_time_key, period_result_key, position_key,
    request_bucket_key, request_budgets_key, request_nonce_key, reversed_deposits_key, session_key_key, staked_key,
    sub_account_key, toxicity_score_key, trail_peaks_key, volume_key, withdrawal_queue_key,
};
use crate::notes::NOTES_MARKET;
use crate::protocol::ProtocolVersion;
use crate::sub_accounts::MAX_SUB_ACCOUNTS;
use crate::tracked::{TrackedMap, TrackedQueue};
use crate::types::{AccountId, MarketId};
use crate::witness::part::{Hashes, OffPath, Part};
use crate::witness::{Given, Listed, Witness, WitnessError};

/// What the checks before a step establish: every leaf the given engine encodes, the addresses its lists' union
/// closes over, each side's weight, and the pending corporate actions of which it leaves out any holder, which a unit
/// then may not read (`reads`).
pub(super) struct Checked {
    /// The part's subtree hashes, from which its hash after the unit's writes is taken (`Part::rehash`).
    pub(super) hashes: Hashes,
    pub(super) leaves: BTreeMap<B256, B256>,
    pub(super) closure: BTreeSet<AccountId>,
    pub(super) weights: [u64; 2],
    pub(super) holders_left_out: BTreeSet<String>,
    /// The leaf keys of the held deposits and of the queued withdrawals that the witness gives. A held read and a
    /// queued read whose leaf the witness gives as the other kind are refused (`reads::keyed`).
    pub(super) held: BTreeSet<B256>,
    pub(super) queued: BTreeSet<B256>,
}

/// The engine a witness gives, with its markets' leaves by key: its encoding with the markets it gives apart
/// (`markets`), with the pending markouts at their places in a queue as long as the committed one, the peaks it leaves
/// out marked so a read of them ends the step, each set's committed size, and the resting orders and binary holders of
/// each market rebuilt from what it holds. Nothing here decodes a market's spec or quotes, whose JSON its leaf proves
/// only in the check (`check`). The one member of a spec that it reads is whether the spec contains a binary
/// (`LazySpec::is_binary`).
/// Error cases:
/// - an encoding that is not an engine's, under a version before `V116` or after the latest, or that holds custody
///   indexes under a version before `V119`, or none under `V119` or later
/// - markets in the encoding, or markets apart that do not decode (`markets::decode`)
/// - markouts in the encoding, or one outside the committed queue or given twice; a set holding more than its size
/// - a position at a binary or the senior notes' market, a bet at any other market, an account's levels or open time
///   in a market it holds no position in, or levels whose leaf leaves a field out
/// - peaks left out of a market whose encoding holds some, or of a market where a given account trails
/// - waiting elections out of their epochs' order, which their leaves, keyed by epoch, do not bind; or two records in
///   leaves of their own under one key, of which only one would be bound while both counted
/// - a part left out that is not in a leaf of its own, has no holder, or is also given (`Engine::leave_out_lodged`)
/// - a market's listing notice left out on its own while the witness also leaves out the market's bounds
///   (`Engine::leave_out_lodged`)
pub(super) fn sparse_engine(
    encoding: &[u8],
    markets: &crate::lazy::Shared,
    given: &Given,
) -> Result<(Engine, BTreeMap<B256, B256>), WitnessError> {
    let malformed = |what: &str| WitnessError::Malformed(what.to_owned());
    let mut engine: Engine = serde_json::from_slice(encoding).map_err(|e| WitnessError::Malformed(e.to_string()))?;
    if engine.protocol_version < ProtocolVersion::V116 || engine.protocol_version > ProtocolVersion::LATEST {
        return Err(WitnessError::Version(format!("{:?}", engine.protocol_version)));
    }
    if !(*engine.markets).is_empty() {
        return Err(malformed("markets in the engine's encoding"));
    }
    let given_markets = crate::witness::markets::decode(markets)?;
    // The remaining state names every market's id, which its leaf binds (`merkle::SetCounts`): the witness gives some,
    // each with its markout spread, and a read of any other ends the step (`TrackedMap::left_out`).
    let named: BTreeSet<MarketId> = given.sets.market_ids.iter().copied().collect();
    if named.len() != given.sets.market_ids.len() || given_markets.markets.keys().any(|id| !named.contains(id)) {
        return Err(malformed("a market the remaining state does not name, or names twice"));
    }
    if (*engine.markout_spreads).keys().any(|id| !given_markets.markets.contains_key(id)) {
        return Err(malformed("a markout spread of a market the witness does not give"));
    }
    let left_out: BTreeSet<MarketId> = named.into_iter().filter(|id| !given_markets.markets.contains_key(id)).collect();
    engine.markets = TrackedMap::from(given_markets.markets);
    engine.markets.set_left_out(left_out.clone());
    engine.markout_spreads.set_left_out(left_out);
    if !engine.markouts.whole().is_empty() {
        return Err(malformed("markouts in the engine's encoding"));
    }
    // From `V119` the custody indexes are state the root commits: every engine under it holds them, so their state
    // leaf binds them, and one decoded without them would run the queue and the build under the rules before it.
    if engine.custody_indexes.is_some() != (engine.protocol_version >= ProtocolVersion::V119) {
        return Err(malformed("custody indexes that do not match the version"));
    }
    // The queue holds the markouts given at their places in one of the committed length, and no other (`TrackedQueue`).
    let len = usize::try_from(given.sets.markouts).map_err(|_| malformed("the queue's length"))?;
    let mut queue: BTreeMap<usize, Markout> = BTreeMap::new();
    for (index, markout) in &given.markouts {
        let place = index.checked_sub(engine.markout_base).and_then(|at| usize::try_from(at).ok());
        let place = place.filter(|at| *at < len).ok_or_else(|| malformed("a markout outside the queue"))?;
        if queue.insert(place, markout.clone()).is_some() {
            return Err(malformed("a markout given twice"));
        }
    }
    engine.markouts = TrackedQueue::given(len, queue);
    crate::witness::entries::apply(&mut engine, &given.entries)?;
    // A CFD position and a bet share the position leaf, which the account leaf counts across both, so each must name
    // a market of its own kind; an account's levels and open times are leaves of its positions; and a levels leaf binds
    // every field only in the forms the engine keeps (`levels_bound`). The witness gives no other entries.
    // A witness is rejected when the pass over a spec's members cannot walk the spec's JSON and the JSON does not decode
    // as a spec. A witness gives such JSON when it ends a spec inside its sources, at a contract named `quotes`.
    let binary = |market: &MarketId| match (*engine.markets).get(market) {
        Some(held) => held.spec.is_binary().ok_or_else(|| malformed("a market's spec that is no spec")),
        // The kind of a market left out is not shown, so the witness gives the market of each position and bet.
        None if engine.markets.left_out().contains(market) => Err(malformed("a position or bet at a market left out")),
        None => Ok(false),
    };
    // An account given in part gives its levels and open times only beside the positions they are of.
    for acct in (*engine.accounts).values() {
        let mut misplaced = false;
        for (market, _) in acct.positions.given() {
            misplaced |= *market == NOTES_MARKET || binary(market)?;
        }
        for (market, _) in acct.binaries.given() {
            misplaced |= !binary(market)?;
        }
        let bound_to = |market: &MarketId| acct.positions.given_get(market).is_some();
        let levels = acct.levels.given().map(|(market, _)| market);
        let unbound = levels.chain(acct.opened_at.given().map(|(market, _)| market)).any(|market| !bound_to(market));
        if misplaced || unbound || !acct.levels.given().all(|(_, levels)| levels_bound(levels)) {
            return Err(malformed("a position, bet, levels or open time that no leaf binds"));
        }
    }
    // A waiting election's leaf is keyed by its epoch, which orders them (`merkle::relaid`).
    let waiting = &engine.operator_election.waiting;
    if !waiting.windows(2).all(|pair| pair[0].epoch < pair[1].epoch) {
        return Err(malformed("waiting elections out of their epochs' order"));
    }
    // Each record in a leaf of its own writes the leaf its key names, and the remaining state counts them: a record
    // repeated under one key, which one leaf binds, could stand in for one left out (`merkle::SetCounts::relaid`).
    let keyed: BTreeSet<Relaid> =
        engine.relaid_entries().into_iter().filter(|entry| !matches!(entry, Relaid::Reversed(..))).collect();
    if keyed.len() as u64 != engine.relaid_count() {
        return Err(malformed("two records in leaves of their own under one key"));
    }
    // A market's bounds given or left out, never both, those left out counted with the records given (`check`).
    if keyed.iter().any(|entry| matches!(entry, Relaid::MarketBounds(id) if given.bounds_left.contains(id))) {
        return Err(malformed("a market's bounds both given and left out"));
    }
    engine.operator_bounds.set_left_out(given.bounds_left.clone());
    for (id, market) in engine.markets.given_mut() {
        if !given.peaks.contains(id) {
            let (highs, lows) = market.trail_peaks.sides();
            if !highs.is_empty() || !lows.is_empty() {
                return Err(malformed("peaks both given and left out"));
            }
            market.trail_peaks.elide(*id);
        }
    }
    // A trailing stop's index entry reads its market's peaks.
    let trailed = (*engine.accounts)
        .values()
        .flat_map(|acct| acct.levels.given().filter(|(_, levels)| levels.trail.is_some()).map(|(market, _)| *market))
        .find(|market| !given.peaks.contains(market));
    if let Some(market) = trailed {
        return Err(WitnessError::Undecided(trail_peaks_key(market)));
    }
    fill_sets(&mut engine, given)?;
    // The witness may leave out parts that have leaves of their own. Any read of a part left out ends the step.
    engine.lodged_held = engine.leave_out_lodged(&given.lodged_left).map_err(WitnessError::Malformed)?;
    engine.rebuild_resting();
    engine.clear_touched();
    Ok((engine, given_markets.leaves))
}

/// Sets each counted set's members the witness leaves out, so its size is the committed one.
/// Error cases:
/// - a set that holds more members than its committed size
fn fill_sets(engine: &mut Engine, given: &Given) -> Result<(), WitnessError> {
    let sets = &given.sets;
    let left = |committed: u64, held: usize, name: &str| {
        usize::try_from(committed)
            .ok()
            .and_then(|committed| committed.checked_sub(held))
            .ok_or_else(|| WitnessError::Malformed(format!("{name} holds more than its committed size")))
    };
    let missing = left(sets.accounts, (*engine.accounts).len(), "accounts")?;
    engine.accounts.set_missing(missing);
    let missing = left(sets.awards, (*engine.awards).len(), "awards")?;
    engine.awards.set_missing(missing);
    let missing = left(sets.corporate_actions, (*engine.corporate_actions).len(), "corporate actions")?;
    engine.corporate_actions.set_missing(missing);
    let missing = left(sets.credited_refs, (*engine.credited_refs).len(), "credited references")?;
    engine.credited_refs.set_missing(missing);
    let missing = left(sets.deposits, (*engine.deposits).len(), "receipts")?;
    engine.deposits.set_missing(missing);
    let missing = left(sets.distributions, (*engine.distributions).len(), "distributions")?;
    engine.distributions.set_missing(missing);
    let missing = left(sets.entitlements, (*engine.entitlements).len(), "entitlements")?;
    engine.entitlements.set_missing(missing);
    let missing = left(sets.held_deposits, (*engine.held_deposits).len(), "held deposits")?;
    engine.held_deposits.set_missing(missing);
    let missing = left(sets.legacy_deposits, (*engine.legacy_deposits).len(), "legacy principals")?;
    engine.legacy_deposits.set_missing(missing);
    let missing = left(sets.pending_deposits, (*engine.pending_deposits).len(), "pending deposits")?;
    engine.pending_deposits.set_missing(missing);
    let missing = left(sets.period_results, (*engine.period_results).len(), "period results")?;
    engine.period_results.set_missing(missing);
    let missing = left(sets.staked, (*engine.staked).len(), "stakes")?;
    engine.staked.set_missing(missing);
    let missing = left(sets.staking_refs, (*engine.staking_refs).len(), "staking references")?;
    engine.staking_refs.set_missing(missing);
    if let Some(notes) = engine.notes.as_mut() {
        let missing = left(sets.note_queue, (*notes.queue).len(), "queued redemptions")?;
        notes.queue.set_missing(missing);
    } else if sets.note_queue != 0 {
        return Err(WitnessError::Malformed("queued redemptions with no notes".into()));
    }
    Ok(())
}

/// Checks a witness's engine, with the leaves of the markets it gives (`markets::decode`), against its part of the
/// tree, which gives `root`, and its lists.
/// Error cases:
/// - the part does not give `root`, or does not hold a leaf the engine encodes
/// - a leaf a list's address, a market or the remaining state needs is off the part's paths, or in the root but not
///   the engine
/// - the engine holds an address's entry that no list names, closed over families
pub(super) fn check(
    engine: &Engine,
    markets: BTreeMap<B256, B256>,
    witness: &Witness,
    root: B256,
) -> Result<Checked, WitnessError> {
    let part = &witness.part;
    let hashes = part.hashes();
    if hashes.hash() != root {
        return Err(WitnessError::Root);
    }
    let twice = |key| WitnessError::Malformed(format!("two entries the witness gives write leaf {key}"));
    let mut leaves = engine.witness_leaves(witness.given.notes_mark).map_err(twice)?;
    for (key, value) in markets {
        if leaves.insert(key, value).is_some() {
            return Err(twice(key));
        }
    }
    for (key, value) in &leaves {
        match part.get(key) {
            Ok(Some(held)) if held == *value => {}
            Err(_) => return Err(WitnessError::Undecided(*key)),
            _ => return Err(WitnessError::LeafMismatch(*key)),
        }
    }
    let need = |key: B256| decided(part, &leaves, key).map(drop);
    need(globals_key())?;
    need(market_key(NOTES_MARKET))?;
    // From `V119` the custody state, which every root writes, as it does the remaining state.
    if engine.protocol_version >= ProtocolVersion::V119 {
        need(custody_state_key())?;
    }
    // In protocol version `V126` and later, the witness needs the request budgets that every account shares. Every root
    // writes them once a budget is spent.
    if engine.protocol_version >= crate::request_limits::LOGGED_REFUSALS {
        need(request_budgets_key())?;
    }
    // In protocol versions up to `V118` the step carries the exit terms forward as the part holds them. In `V119` and
    // later it writes them after a unit that changes them (`witness::terms`).
    part.get(&exit_terms_key()).map_err(|OffPath(key)| WitnessError::Undecided(key))?;
    let addresses = |list: &[Listed]| {
        list.iter()
            .filter_map(|listed| if let Listed::Account(account) = listed { Some(*account) } else { None })
            .collect::<Vec<_>>()
    };
    let mut weights = [0; 2];
    for (weight, list) in weights.iter_mut().zip(&witness.lists) {
        let keys = list.iter().filter(|listed| matches!(listed, Listed::Key { .. })).count();
        *weight = (closure(engine, part, &leaves, addresses(list))?.len() + keys) as u64;
    }
    let every: Vec<AccountId> = witness.lists.iter().flat_map(|list| addresses(list)).collect();
    let closure = closure(engine, part, &leaves, every)?;
    for &account in &closure {
        account_keys(engine, account).into_iter().try_for_each(need)?;
    }
    for id in (*engine.markets).keys() {
        need(market_key(*id))?;
        need(markout_spread_key(*id))?;
    }
    for market in &witness.given.peaks {
        need(trail_peaks_key(*market))?;
    }
    // The root holds each market's bounds the witness leaves out, so the count of the records in leaves of their own,
    // which the remaining state commits, leaves room for no record the witness omits.
    for market in &witness.given.bounds_left {
        match part.get(&Relaid::MarketBounds(*market).key()) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(WitnessError::Malformed(format!("bounds of market {market} the root does not hold")));
            }
            Err(OffPath(key)) => return Err(WitnessError::Undecided(key)),
        }
    }
    for listed in witness.lists.iter().flatten() {
        if let Listed::Key { collection, key } = listed {
            let leaf = crate::witness::reads::leaf_key(collection, key)
                .ok_or_else(|| WitnessError::Malformed(format!("a listed key of {collection}")))?;
            need(leaf)?;
        }
    }
    if let Some(stray) = given_addresses(engine).into_iter().find(|account| !closure.contains(account)) {
        return Err(WitnessError::Unlisted(stray));
    }
    let held = (*engine.held_deposits).keys().map(|reference| held_deposit_key(reference)).collect();
    let queued = (*engine.withdrawal_queue).keys().map(|seq| withdrawal_queue_key(*seq)).collect();
    Ok(Checked { hashes, leaves, closure, weights, holders_left_out: engine.holders_left_out(), held, queued })
}

/// Whether the part holds a leaf at `key`, which the engine must then hold.
/// Error cases:
/// - `key` is off the part's paths, or in the part but not among the engine's leaves
pub(super) fn decided(part: &Part, leaves: &BTreeMap<B256, B256>, key: B256) -> Result<bool, WitnessError> {
    match part.get(&key) {
        Err(_) => Err(WitnessError::Undecided(key)),
        Ok(Some(_)) if !leaves.contains_key(&key) => Err(WitnessError::Omitted(key)),
        Ok(held) => Ok(held.is_some()),
    }
}

/// `addresses` closed over their families: each with its owner, named by its sub-account leaf, and the owner's
/// sub-accounts, derived from the factory in index order to the first the part shows absent.
/// Error cases:
/// - a sub-account leaf off the part's paths, or in the root but not given
fn closure(
    engine: &Engine,
    part: &Part,
    leaves: &BTreeMap<B256, B256>,
    addresses: impl IntoIterator<Item = AccountId>,
) -> Result<BTreeSet<AccountId>, WitnessError> {
    let (mut family, mut owners) = (BTreeSet::new(), BTreeSet::new());
    for account in addresses {
        let link = decided(part, leaves, sub_account_key(account))?.then(|| (*engine.sub_accounts).get(&account));
        let owner = link.flatten().map_or(account, |link| link.owner);
        family.insert(account);
        family.insert(owner);
        if !owners.insert(owner) {
            continue;
        }
        let Some(factory) = engine.sub_account_factory else { continue };
        for index in 0..MAX_SUB_ACCOUNTS {
            let sub = factory.address(owner, index);
            if !decided(part, leaves, sub_account_key(sub))? {
                break;
            }
            family.insert(sub);
        }
    }
    Ok(family)
}

/// The key of every leaf keyed by `account`, and of each leaf keyed by it and a market it holds a position or a bet
/// in, as the account given holds them.
pub(super) fn account_keys(engine: &Engine, account: AccountId) -> Vec<B256> {
    let mut keys = vec![
        account_key(account),
        request_nonce_key(account),
        request_bucket_key(account),
        entitlement_key(account),
        period_result_key(account),
        distribution_key(account),
        staked_key(account),
        session_key_key(account),
        emission_ledger_key(account),
        toxicity_score_key(account),
        volume_key(account),
        eligibility_key(account),
        reversed_deposits_key(account),
        sub_account_key(account),
        note_holding_key(account),
        counts_key(account),
        position_key(account, NOTES_MARKET),
    ];
    if let Some(acct) = (*engine.accounts).get(&account) {
        for (market, _) in acct.positions.given() {
            keys.extend([
                position_key(account, *market),
                open_time_key(account, *market),
                levels_key(account, *market),
            ]);
        }
        for (market, _) in acct.binaries.given() {
            keys.extend([position_key(account, *market), binary_holding_key(account, *market)]);
        }
        // The leaves of the entries a witness proves the account holds none of (`witness::entries`).
        keys.extend(crate::witness::entries::absent_keys(acct, account));
    }
    keys
}

/// Every address the engine given holds an entry keyed by alone: an account's own sets, but not a request nonce,
/// which a session key's address holds too.
fn given_addresses(engine: &Engine) -> BTreeSet<AccountId> {
    let mut held: BTreeSet<AccountId> = BTreeSet::new();
    held.extend((*engine.accounts).keys());
    held.extend((*engine.period_results).keys());
    held.extend((*engine.entitlements).keys());
    held.extend((*engine.emission_ledgers).keys());
    held.extend((*engine.staked).keys());
    held.extend((*engine.distributions).keys());
    held.extend((*engine.session_keys).keys());
    held.extend((*engine.toxicity_scores).keys());
    held.extend((*engine.volumes).keys());
    held.extend((*engine.eligibility).keys());
    held.extend((*engine.reversed_deposits).keys());
    held.extend((*engine.sub_accounts).keys());
    if let Some(notes) = &engine.notes {
        held.extend((*notes.holdings).keys());
    }
    held
}

/// The refusal of a change a step cannot write.
pub(super) fn unwritten(unwritten: Unwritten) -> WitnessError {
    match unwritten {
        Unwritten::Markout(index) => WitnessError::MarkoutMoved(index),
        Unwritten::Custody => WitnessError::Custody,
        Unwritten::Counts(account) => WitnessError::Unlisted(account),
    }
}
