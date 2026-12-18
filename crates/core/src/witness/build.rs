//! Witnesses built from a whole engine, as a side of a dispute builds them from its native replay: the lists an
//! honest side posts, from the reads the unit makes, and the witness of their union, which carries the state they need
//! and the part of the tree that proves it.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::machine::{Claim, CommandInput, Continuation, ReadMode, UnitReads};
use crate::merkle::{exit_terms_key, globals_key, market_key, markout_spread_key, trail_peaks_key};
use crate::notes::NOTES_MARKET;
use crate::sub_accounts::MAX_SUB_ACCOUNTS;
use crate::tracked::Missing;
use crate::types::{AccountId, Millis};
use crate::witness::classes::{Class, collection_kind};
use crate::witness::view::Keep;
use crate::witness::{Given, Listed, Outcome, Witness, WitnessError};

/// Builds a unit's witness from a whole engine whose inline tree holds the root of its state as it stands.
pub struct Builder<'a> {
    engine: &'a Engine,
}

impl<'a> Builder<'a> {
    /// A builder over `engine`, whose last state root is of its state as it stands (`Engine::state_root`).
    pub fn new(engine: &'a Engine) -> Self {
        Self { engine }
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
            bets: keep
                .accounts
                .iter()
                .filter(|account| !keep.bets.contains(*account))
                .filter_map(|account| {
                    let count = (*engine.accounts).get(account)?.binaries.count();
                    (count > 0).then(|| (*account, u32::try_from(count).expect("an account's bets are counted")))
                })
                .collect(),
            peaks: keep.peaks.clone(),
        };
        let encoding = engine.witness_encoding(&keep);
        let mut wanted: BTreeSet<B256> = keys.clone();
        wanted.extend([globals_key(), exit_terms_key(), market_key(NOTES_MARKET)]);
        for id in (*engine.markets).keys() {
            wanted.extend([market_key(*id), markout_spread_key(*id)]);
        }
        wanted.extend(keep.peaks.iter().map(|market| trail_peaks_key(*market)));
        // The leaves the witness's engine encodes and those its addresses need, as the step derives them.
        if let Ok(sparse) = crate::witness::state::sparse_engine(&encoding, &given) {
            wanted.extend(sparse.witness_leaves().into_keys());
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
        let claim = Claim { root: version.root(), continuation: continuation.hash() };
        Witness { claim, continuation: continuation.clone(), lists, engine: encoding, given, part }
    }

    /// Proves the unit `continuation` runs next from the witness of `lists` and `keep`, widening the witness until the
    /// step takes it: the part to each key the step finds off its paths, and a bet holding, a market's peaks or the
    /// pending markouts it finds left out. Returns the witness the step took with what it gave.
    /// Error cases:
    /// - the step refuses the witness for anything but a key off its part's paths or an entry it left out of a bet,
    ///   peak or markout, as for an address, a point read or a set its lists leave out
    pub fn prove(
        &self,
        continuation: &Continuation,
        input: &CommandInput,
        lists: [Vec<Listed>; 2],
        mut keep: Keep,
    ) -> Result<(Witness, Outcome), WitnessError> {
        let (mut lists, mut keys) = (lists, BTreeSet::new());
        loop {
            let witness = self.witness(continuation, lists.clone(), &keep, &keys);
            match catch_unwind(AssertUnwindSafe(|| witness.clone().step(input))) {
                Ok(Ok(outcome)) => return Ok((witness, outcome)),
                Ok(Err(WitnessError::Undecided(key) | WitnessError::Unwritable(key))) if keys.insert(key) => {}
                // An account whose count leaf the unit changes, as a markout of it leaves the queue.
                Ok(Err(WitnessError::Unlisted(account))) if !lists[0].contains(&Listed::Account(account)) => {
                    lists[0].push(Listed::Account(account));
                }
                Ok(Err(e)) => return Err(e),
                Err(payload) => match payload.downcast_ref::<Missing>() {
                    Some(Missing::Bets(account)) if keep.bets.insert(*account) => {}
                    Some(Missing::Peaks(market)) if keep.peaks.insert(*market) => {}
                    Some(Missing::Markout) if keep.markouts.len() < (*self.engine.markouts).len() => {
                        let base = self.engine.markout_base;
                        keep.markouts.extend((0..(*self.engine.markouts).len() as u64).map(|at| base + at));
                    }
                    _ => std::panic::resume_unwind(payload),
                },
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
/// engine as it stood before the unit (`engine`), at the command's stamp `now`: each address read, or first or last of a walk; each key of another
/// set read first or last at a walk's head; every member of a set the unit read whole; and the entries read by key.
pub fn honest_lists(engine: &Engine, now: Millis, reads: &UnitReads) -> (Vec<Listed>, Keep) {
    let mut accounts: BTreeSet<AccountId> = BTreeSet::new();
    let mut keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut keep = Keep::default();
    for read in &reads.reads {
        let Some(kind) = collection_kind(read.collection) else { continue };
        let classes = kind.classes();
        let account_keyed = classes.contains(&Class::AccountKeyed) && kind != crate::witness::LeafKind::Markout;
        match (read.mode, &read.key) {
            (ReadMode::Len, _) => {}
            (ReadMode::Iteration, _) => whole_set(engine, read.collection, &mut accounts, &mut keep),
            (_, None) => {
                if read.collection == "markouts" {
                    queue_reads(engine, now, read.mode, &mut keep);
                }
            }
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
                    if matches!(mode, ReadMode::First | ReadMode::Last) && classes.contains(&Class::CountedWalk) {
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
        "held_deposits" => keep.held_deposits.extend((*engine.held_deposits).keys().cloned()),
        "pending_deposits" => keep.pending_deposits.extend((*engine.pending_deposits).keys().cloned()),
        "awards" => keep.awards.extend((*engine.awards).keys()),
        "note_queue" => keep.note_queue.extend(
            engine.notes.as_ref().map(|notes| (*notes.queue).keys().copied().collect::<Vec<_>>()).unwrap_or_default(),
        ),
        "withdrawal_queue" => keep.withdrawal_queue.extend((*engine.withdrawal_queue).keys()),
        "markouts" => keep.markouts.extend((0..(*engine.markouts).len() as u64).map(|at| engine.markout_base + at)),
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
        "deposits" => keep.deposits.extend(text()),
        "deposit_transactions" => keep.deposit_transactions.extend(text()),
        "legacy_deposits" => keep.legacy_deposits.extend(text()),
        "held_deposits" => keep.held_deposits.extend(text()),
        "pending_deposits" => keep.pending_deposits.extend(text()),
        "withdrawal_queue" => keep.withdrawal_queue.extend(number()),
        "withdrawal_approvals" => keep.withdrawal_approvals.extend(serde_json::from_str::<B256>(key).ok()),
        "awards" => keep.awards.extend(number()),
        "note_queue" => keep.note_queue.extend(number()),
        _ => {}
    }
}
