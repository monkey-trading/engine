//! Witnesses built from a whole engine, as a side of a dispute builds them from its native replay: the lists an
//! honest side posts, from the reads the unit makes, and the witness of their union, which carries the state they need
//! and the part of the tree that proves it.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::machine::{Claim, CommandInput, Continuation, ReadMode, UnitReads};
use crate::merkle::Lodging;
use crate::merkle::{
    corporate_holding_key, exit_terms_key, globals_key, market_key, markout_spread_key, trail_peaks_key,
};
use crate::notes::NOTES_MARKET;
use crate::sub_accounts::MAX_SUB_ACCOUNTS;
use crate::types::{AccountId, Millis};
use crate::witness::classes::{Class, collection_kind};
use crate::witness::filled::GivenFilled;
use crate::witness::view::Keep;
use crate::witness::weight::GivenWeight;
use crate::witness::{Given, Listed, Outcome, Witness, WitnessError};

/// Builds a unit's witness from a whole engine whose inline tree holds the root of its state as it stands.
pub struct Builder<'a> {
    engine: &'a Engine,
    /// The claim's root, where the engine stands at the restore point the unit returns to and not at the claim.
    claim_root: Option<B256>,
}

impl<'a> Builder<'a> {
    /// A builder over `engine`, whose last state root is of its state as it stands (`Engine::state_root`).
    pub fn new(engine: &'a Engine) -> Self {
        Self { engine, claim_root: None }
    }

    /// A builder for a unit that returns to a restore point (`machine::horizon`), over `engine` standing at that point
    /// (`Engine::return_state`), for the claim at `claim_root`.
    pub fn returning(engine: &'a Engine, claim_root: B256) -> Self {
        Self { engine, claim_root: Some(claim_root) }
    }

    /// The witness of the unit `continuation` runs next, for `lists`, giving what `keep` names and the state the
    /// lists' addresses close over, with the part of the tree on the paths to every leaf it gives and to `keys`.
    pub fn witness(
        &self,
        continuation: &Continuation,
        lists: [Vec<Listed>; 2],
        keep: &Keep,
        keys: &BTreeSet<B256>,
    ) -> Witness {
        let engine = self.engine;
        let (tree, version) = engine.committed().expect("a builder's engine holds its root");
        let mut keep = keep.clone();
        let addresses = lists.iter().flatten().filter_map(|listed| match listed {
            Listed::Account(account) => Some(*account),
            Listed::Key { .. } => None,
        });
        keep.accounts.extend(family(engine, addresses));
        // A listed key's leaf, which the step needs decided whether or not the unit reads it.
        for listed in lists.iter().flatten() {
            if let Listed::Key { collection, key } = listed {
                point(&mut keep, collection, key);
            }
        }
        for account in keep.accounts.clone() {
            keep.markouts.extend(engine.markouts_of(account));
            // A trailing stop's index entry reads its market's peaks as the step rebuilds the indexes.
            let trailed = (*engine.accounts).get(&account).into_iter().flat_map(|acct| {
                acct.levels.iter().filter(|(_, levels)| levels.trail.is_some()).map(|(market, _)| *market)
            });
            keep.peaks.extend(trailed);
        }
        let given = Given {
            sets: engine.set_counts(),
            markouts: keep
                .markouts
                .iter()
                .filter_map(|index| {
                    let place = usize::try_from(index.checked_sub(engine.markout_base)?).ok()?;
                    Some((*index, (*engine.markouts).get(place)?.clone()))
                })
                .collect(),
            peaks: keep.peaks.clone(),
            weight: GivenWeight::next(engine, continuation),
            filled: GivenFilled::new(engine, continuation, &keep.accounts),
            terms: engine.custody_indexes.as_ref().and(tree.exit_terms_proof(version)).map(|proof| proof.terms),
            lodged_left: engine.lodged_left_out(&keep),
        };
        let encoding = engine.witness_encoding(&keep);
        let markets: std::sync::Arc<[u8]> = crate::witness::markets::encode(engine, &keep.peaks).into();
        let mut wanted: BTreeSet<B256> = keys.clone();
        wanted.extend([globals_key(), exit_terms_key(), market_key(NOTES_MARKET)]);
        for id in (*engine.markets).keys() {
            wanted.extend([market_key(*id), markout_spread_key(*id)]);
        }
        wanted.extend(keep.peaks.iter().map(|market| trail_peaks_key(*market)));
        wanted.extend(keep.holding_keys.iter().map(|(id, account)| corporate_holding_key(id, *account)));
        // The leaves the witness's engine encodes and those its addresses need, as the step derives them.
        if let Ok((sparse, _)) = crate::witness::state::sparse_engine(&encoding, &markets, &given) {
            wanted.extend(sparse.witness_leaves().unwrap_or_default().into_keys());
            for account in &keep.accounts {
                wanted.extend(crate::witness::state::account_keys(&sparse, *account));
            }
        }
        for account in &keep.accounts {
            wanted.extend(crate::witness::state::account_keys(engine, *account));
        }
        for listed in lists.iter().flatten() {
            if let Listed::Key { collection, key } = listed {
                wanted.extend(crate::witness::reads::leaf_key(collection, key));
            }
        }
        let wanted: Vec<B256> = wanted.into_iter().collect();
        let part = tree.part(version, &wanted);
        let claim = Claim { root: self.claim_root.unwrap_or(version.root()), continuation: continuation.hash() };
        Witness { claim, continuation: continuation.clone(), lists, engine: encoding, markets, given, part }
    }

    /// Proves the unit `continuation` runs next from the witness of `lists` and `keep`, widening the witness until the
    /// step takes it: the part to each key the step finds off its paths, and the list to each account whose count leaf
    /// the unit changes. Returns the witness the step took with what it gave. It catches no panic. An honest witness
    /// gives every bet, peak, markout and part that its unit reads (`honest_lists`), so the step never ends on one it
    /// left out. The parts with leaves of their own that `keep` gives are those that the unit read on the whole engine.
    ///
    /// A step rebuilds its derived indexes before its unit runs, and that rebuild reads no part. Every read inside the
    /// unit sets its part's flag, inside `Engine::untracked` too. The unit's record on the whole engine therefore lists
    /// every part that the step reads, as the tests that prove every unit of every reference log from its witness show.
    /// A read that the record missed would end the honest step with no claim, which costs liveness, not soundness.
    /// Error cases:
    /// - the step refuses the witness for anything but a key off its part's paths or an account it reads unlisted, as
    ///   for a point read or a set its lists leave out, an activation's unit or a custody change in protocol versions
    ///   up to `V118`
    pub fn prove(
        &self,
        continuation: &Continuation,
        input: &CommandInput,
        lists: [Vec<Listed>; 2],
        keep: Keep,
    ) -> Result<(Witness, Outcome), WitnessError> {
        let (mut lists, mut keys) = (lists, BTreeSet::new());
        loop {
            let witness = self.witness(continuation, lists.clone(), &keep, &keys);
            match witness.clone().step_under(input, self.engine.horizon) {
                Ok(outcome) => return Ok((witness, outcome)),
                Err(WitnessError::Undecided(key) | WitnessError::Unwritable(key)) if keys.insert(key) => {}
                // An account whose count leaf the unit changes, as a markout of it leaves the queue.
                Err(WitnessError::Unlisted(account)) if !lists[0].contains(&Listed::Account(account)) => {
                    lists[0].push(Listed::Account(account));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// `addresses` closed over their families, from a whole engine.
fn family(engine: &Engine, addresses: impl IntoIterator<Item = AccountId>) -> BTreeSet<AccountId> {
    let mut family = BTreeSet::new();
    for account in addresses {
        let owner = (*engine.sub_accounts).get(&account).map_or(account, |link| link.owner);
        family.insert(account);
        family.insert(owner);
        let Some(factory) = engine.sub_account_factory else { continue };
        family.extend(
            (0..MAX_SUB_ACCOUNTS)
                .map(|index| factory.address(owner, index))
                .take_while(|sub| (*engine.sub_accounts).contains_key(sub)),
        );
    }
    family
}

/// The list an honest side posts for a unit, and what else its witness gives, from the unit's reads on the whole
/// engine as it stood before the unit (`engine`), at the command's stamp `now`: each address read, or first, last or
/// next of a walk; each key of another set read first, last or next at a walk's head; every member of a set the unit
/// read whole; and the entries read by key, with the trailing-stop peaks of each market read.
pub fn honest_lists(engine: &Engine, now: Millis, reads: &UnitReads) -> (Vec<Listed>, Keep) {
    let mut accounts: BTreeSet<AccountId> = BTreeSet::new();
    let mut keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut keep = Keep::default();
    for read in &reads.reads {
        let Some(kind) = collection_kind(read.collection) else { continue };
        let classes = kind.classes();
        let account_keyed = classes.contains(&Class::AccountKeyed) && kind != crate::witness::LeafKind::Markout;
        if kind == crate::witness::LeafKind::Markout && matches!(read.mode, ReadMode::First | ReadMode::Last) {
            // A read at the queue's front or back, whatever place it names, reaches the markouts `queue_reads` gives.
            queue_reads(engine, now, read.mode, &mut keep);
            continue;
        }
        match (read.mode, &read.key) {
            (ReadMode::Len, _) => {}
            // A walk's step names the member it reached (`TrackedMap::next_after`), and one that reached none, like a
            // read of every member of an empty set, needs none.
            (ReadMode::Iteration, None) if read.entries == 0 => {}
            (ReadMode::Iteration, None) => whole_set(engine, read.collection, &mut accounts, &mut keep),
            (_, None) => {}
            (mode, Some(key)) => {
                if read.collection == "request_nonces" {
                    if let Ok(address) = serde_json::from_str::<AccountId>(key) {
                        if (*engine.accounts).contains_key(&address) {
                            accounts.insert(address);
                        } else {
                            keep.nonces.insert(address);
                        }
                    }
                } else if account_keyed {
                    if let Ok(account) = serde_json::from_str::<AccountId>(key) {
                        accounts.insert(account);
                    }
                } else {
                    point(&mut keep, read.collection, key);
                    let walked = matches!(mode, ReadMode::First | ReadMode::Last | ReadMode::Iteration);
                    // A group's read names its group, no leaf, and lists nothing (`Class::CountedGroup`).
                    let names_leaf = crate::witness::reads::leaf_key(read.collection, key).is_some();
                    if walked && names_leaf && classes.contains(&Class::CountedWalk) {
                        keys.insert((read.collection.to_owned(), key.clone()));
                    }
                }
            }
        }
    }
    let mut list: Vec<Listed> = accounts.into_iter().map(Listed::Account).collect();
    list.extend(keys.into_iter().map(|(collection, key)| Listed::Key { collection, key }));
    (list, keep)
}

/// Gives every member of a set a unit read whole.
fn whole_set(engine: &Engine, collection: &str, accounts: &mut BTreeSet<AccountId>, keep: &mut Keep) {
    match collection {
        "accounts" => accounts.extend((*engine.accounts).keys()),
        "period_results" => accounts.extend(ids_of(&engine.period_results)),
        "entitlements" => accounts.extend(ids_of(&engine.entitlements)),
        "staked" => accounts.extend(ids_of(&engine.staked)),
        "session_keys" => accounts.extend(ids_of(&engine.session_keys)),
        "sub_accounts" => accounts.extend(ids_of(&engine.sub_accounts)),
        "note_holdings" => {
            accounts.extend(engine.notes.as_ref().map(|notes| ids_of(&notes.holdings)).unwrap_or_default())
        }
        "credited_refs" => keep.credited_refs.extend((*engine.credited_refs).iter().cloned()),
        "staking_refs" => keep.staking_refs.extend((*engine.staking_refs).iter().cloned()),
        "deposits" => keep.deposits.extend((*engine.deposits).keys().cloned()),
        "legacy_deposits" => keep.legacy_deposits.extend((*engine.legacy_deposits).keys().cloned()),
        // The witness gives each held or pending deposit with its receipt, on which the deposit's leaf depends.
        "held_deposits" => {
            keep.held_deposits.extend((*engine.held_deposits).keys().cloned());
            keep.deposits.extend((*engine.held_deposits).keys().cloned());
        }
        "pending_deposits" => {
            keep.pending_deposits.extend((*engine.pending_deposits).keys().cloned());
            keep.deposits.extend((*engine.pending_deposits).keys().cloned());
        }
        "awards" => keep.awards.extend((*engine.awards).keys()),
        "note_queue" => keep.note_queue.extend(
            engine.notes.as_ref().map(|notes| (*notes.queue).keys().copied().collect::<Vec<_>>()).unwrap_or_default(),
        ),
        "withdrawal_queue" => keep.withdrawal_queue.extend((*engine.withdrawal_queue).keys()),
        "markouts" => keep.markouts.extend((0..(*engine.markouts).len() as u64).map(|at| engine.markout_base + at)),
        // A read of every holding, which no step makes, gives every action's, so it records as many as there are and
        // the step refuses it rather than pass a witness that gives none (`reads::group`).
        "corporate_holdings" => {
            keep.corporate_holdings.extend((*engine.corporate_holdings).keys().map(|(id, _)| id.clone()))
        }
        collection => whole_custody(engine, collection, keep),
    }
}

/// Gives every entry of a committed custody index a unit read whole.
fn whole_custody(engine: &Engine, collection: &str, keep: &mut Keep) {
    let Some(custody) = &engine.custody_indexes else { return };
    let coverage = &custody.coverage;
    match collection {
        "custody_pending" => keep.custody_pending.extend((*coverage.pending).iter().cloned()),
        "custody_holds" => keep.custody_holds.extend((*coverage.holds).keys().cloned()),
        "custody_above" => keep.custody_above.extend((*coverage.above).keys().cloned()),
        "custody_by_id" => keep.custody_by_id.extend((*coverage.by_id).keys()),
        "custody_missing" => keep.custody_missing.extend((*coverage.missing).keys()),
        "custody_unheld" => keep.custody_unheld.extend((*coverage.unheld).keys()),
        "custody_legacy" => keep.custody_legacy.extend((*custody.legacy).keys()),
        "custody_tickets" => keep.custody_tickets.extend((*custody.tickets).keys()),
        _ => {}
    }
}

/// The keys of an address-keyed map.
fn ids_of<V>(map: &crate::tracked::TrackedMap<AccountId, V>) -> Vec<AccountId> {
    (**map).keys().copied().collect()
}

/// Gives the pending markouts a read of the queue's front or back reaches: from the front, every one due by the
/// command's stamp and the first after them; at the back, the last.
fn queue_reads(engine: &Engine, now: Millis, mode: ReadMode, keep: &mut Keep) {
    let (queue, base) = (&*engine.markouts, engine.markout_base);
    match mode {
        ReadMode::First => {
            let due = queue.iter().take_while(|markout| markout.due <= now).count();
            keep.markouts.extend((0..(due + 1).min(queue.len())).map(|at| base + at as u64));
        }
        ReadMode::Last if !queue.is_empty() => {
            keep.markouts.insert(base + queue.len() as u64 - 1);
        }
        _ => {}
    }
}

/// Gives the entry a unit read by `key` of a set it looks entries up in.
fn point(keep: &mut Keep, collection: &str, key: &str) {
    let text = || serde_json::from_str::<String>(key).ok();
    let number = || serde_json::from_str::<u64>(key).ok();
    match collection {
        "credited_refs" => keep.credited_refs.extend(text()),
        "staking_refs" => keep.staking_refs.extend(text()),
        "corporate_refs" => keep.corporate_refs.extend(text()),
        // A group's read names the corporate action, whose holders are then given whole; a read by key, or a walk's
        // step, names a holding that a capture or the activation's split writes, a walk reaches or a removal takes,
        // whose leaf the part reaches and which the witness gives when it is held.
        "corporate_holdings" => match serde_json::from_str::<(String, AccountId)>(key) {
            Ok(holding) => {
                keep.holding_keys.insert(holding);
            }
            Err(_) => keep.corporate_holdings.extend(text()),
        },
        "deposits" => keep.deposits.extend(text()),
        "deposit_transactions" => keep.deposit_transactions.extend(text()),
        "legacy_deposits" => keep.legacy_deposits.extend(text()),
        // A held or pending deposit's leaf depends on whether its receipt is recorded, so the receipt goes with it.
        "held_deposits" | "pending_deposits" => {
            let deposits =
                if collection == "held_deposits" { &mut keep.held_deposits } else { &mut keep.pending_deposits };
            deposits.extend(text());
            keep.deposits.extend(text());
        }
        "withdrawal_queue" => keep.withdrawal_queue.extend(number()),
        "withdrawal_approvals" => keep.withdrawal_approvals.extend(serde_json::from_str::<B256>(key).ok()),
        "awards" => keep.awards.extend(number()),
        "note_queue" => keep.note_queue.extend(number()),
        "lodged" => keep.lodged.extend(serde_json::from_str::<Lodging>(key).ok()),
        // A market's state, its trailing-stop peaks among it, is read through the market's entry.
        "markets" => keep.peaks.extend(number().and_then(|id| u32::try_from(id).ok())),
        "custody_pending" => keep.custody_pending.extend(text()),
        "custody_holds" => keep.custody_holds.extend(text()),
        "custody_above" => keep.custody_above.extend(text()),
        "custody_by_id" => keep.custody_by_id.extend(number()),
        "custody_missing" => keep.custody_missing.extend(number()),
        "custody_unheld" => keep.custody_unheld.extend(number()),
        "custody_legacy" => keep.custody_legacy.extend(serde_json::from_str::<B256>(key).ok()),
        "custody_tickets" => keep.custody_tickets.extend(number()),
        _ => {}
    }
}
