//! Witnesses built from a whole engine, as a side of a dispute builds them from its native replay: the lists an
//! honest side posts, from the reads the unit makes, and the witness of their union, which carries the state they need
//! and the part of the tree that proves it.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::account::{EntryKind, Probe, ProbedRead};
use crate::engine::Engine;
use crate::machine::{Claim, CommandInput, Continuation, ReadMode, UnitReads};
use crate::merkle::Lodging;
use crate::merkle::{
    Relaid, corporate_holding_key, exit_terms_key, globals_key, market_key, markout_spread_key, trail_peaks_key,
};
use crate::notes::NOTES_MARKET;
use crate::protocol::ProtocolVersion;
use crate::sub_accounts::MAX_SUB_ACCOUNTS;
use crate::types::{AccountId, MarketId, Millis};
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
                point(&mut keep, collection, key, engine.protocol_version);
            }
        }
        // The step tells a position from a bet by its market's spec, so the witness gives the market of each position
        // and bet it gives: every one of an account given whole, and those of the entries named of one given in part.
        // An account given whole gives its pending markouts too; one given in part, those the unit reads by place.
        for account in keep.accounts.clone() {
            let Some(acct) = (*engine.accounts).get(&account) else { continue };
            if keep.whole_accounts.contains(&account) {
                keep.markouts.extend(engine.markouts_of(account));
                keep.markets.extend(acct.positions.given().chain(acct.binaries.given()).map(|(market, _)| *market));
            }
        }
        let named = keep.entries.iter().filter(|(_, kind, _)| *kind != crate::account::EntryKind::Order);
        let named: Vec<u32> = named.filter_map(|(_, _, key)| u32::try_from(*key).ok()).collect();
        keep.markets.extend(named);
        keep.markets.extend(keep.decided.iter().copied());
        // A trailing stop's index entry reads its market's peaks as the step rebuilds the indexes: those of the levels
        // given, each at a market given.
        let mut entries = std::collections::BTreeMap::new();
        for account in &keep.accounts {
            let Some((acct, left)) = crate::witness::entries::given(engine, &keep, *account) else { continue };
            let trailed = acct.levels.given().filter(|(_, levels)| levels.trail.is_some()).map(|(market, _)| *market);
            keep.peaks.extend(trailed);
            entries.extend(left.map(|left| (*account, left)));
        }
        let given = Given {
            sets: engine.set_counts(),
            markouts: keep
                .markouts
                .iter()
                .filter_map(|index| {
                    let place = usize::try_from(index.checked_sub(engine.markout_base)?).ok()?;
                    Some((*index, engine.markouts.whole().get(place)?.clone()))
                })
                .collect(),
            peaks: keep.peaks.clone(),
            weight: GivenWeight::next(engine, continuation),
            filled: GivenFilled::new(engine, continuation, &keep.accounts),
            terms: engine.custody_indexes.as_ref().and(tree.exit_terms_proof(version)).map(|proof| proof.terms),
            entries,
            notes_mark: engine.notes_market_leaf().and_then(|leaf| leaf.mark),
            bounds_left: engine.bounded_markets().difference(&keep.bounds).copied().collect(),
            lodged_left: engine.lodged_left_out(&keep),
        };
        let encoding = engine.witness_encoding(&keep);
        let markets: std::sync::Arc<[u8]> = crate::witness::markets::encode(engine, &keep.markets, &keep.peaks).into();
        let mut wanted: BTreeSet<B256> = keys.clone();
        wanted.extend([globals_key(), exit_terms_key(), market_key(NOTES_MARKET)]);
        for id in &keep.markets {
            wanted.extend([market_key(*id), markout_spread_key(*id)]);
        }
        wanted.extend(keep.peaks.iter().map(|market| trail_peaks_key(*market)));
        wanted.extend(given.bounds_left.iter().map(|market| Relaid::MarketBounds(*market).key()));
        wanted.extend(keep.holding_keys.iter().map(|(id, account)| corporate_holding_key(id, *account)));
        // The leaves the witness's engine encodes and those its addresses need, as the step derives them.
        if let Ok((sparse, _)) = crate::witness::state::sparse_engine(&encoding, &markets, &given) {
            wanted.extend(sparse.witness_leaves(given.notes_mark).unwrap_or_default().into_keys());
            for account in &keep.accounts {
                wanted.extend(crate::witness::state::account_keys(&sparse, *account));
            }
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

    /// Proves the unit that `continuation` runs next, and returns the witness and the step's outcome.
    ///
    /// The builder starts from the witness of `lists` and `keep`, and widens it until the step accepts it. It adds:
    ///
    /// - the part of the tree to each key that the step finds off its paths;
    /// - each account whose count leaf the unit changes, to the first list;
    /// - each account entry that the unit reads (`witness::entries`).
    ///
    /// No record of reads names the account entries that a unit reads, so a trial finds them. The trial runs the unit
    /// on a witness that gives every account whole. It records each read that would end a step whose witness gave the
    /// account in part (`account::Probe`). The builder then gives each recorded entry. An honest witness gives every
    /// bet, peak, markout and part that its unit reads (`honest_lists`), so the step never ends on one. The builder
    /// never relies on catching a panic, because a release build aborts on a panic.
    ///
    /// The parts with leaves of their own that `keep` gives are those that the unit read on the whole engine. A step
    /// rebuilds its derived indexes before its unit runs, and that rebuild reads no part. Every read inside the unit
    /// sets its part's flag, inside `Engine::untracked` too. The unit's record on the whole engine therefore lists every
    /// part that the step reads, as the tests that prove every unit of every reference log from its witness show. A
    /// read that the record missed would end the honest step with no claim, which costs liveness, not soundness.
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
        let (mut lists, mut keys, mut keep) = (lists, BTreeSet::new(), keep);
        // Whether a trial has added to `keep` the entries that the unit reads of each account the lists give.
        let mut probed = false;
        loop {
            let trial = (!probed).then(|| (Probe::default(), self.whole(&lists, &keep)));
            let given = trial.as_ref().map_or(&keep, |(_, whole)| whole);
            let witness = self.witness(continuation, lists.clone(), given, &keys);
            let probe = trial.as_ref().map(|(probe, _)| probe);
            match witness.clone().step_probed(input, self.engine.horizon, probe) {
                Ok(outcome) => match trial {
                    Some((probe, whole)) => {
                        self.name_reads(&mut keep, &whole.whole_accounts, probe.reads());
                        self.name_markouts(&mut keep, &outcome.report.reads.reads);
                        probed = true;
                    }
                    None => return Ok((witness, outcome)),
                },
                Err(WitnessError::Undecided(key) | WitnessError::Unwritable(key)) if keys.insert(key) => {}
                // An account whose count leaf the unit changes, as a markout of it leaves the queue.
                Err(WitnessError::Unlisted(account)) if !lists[0].contains(&Listed::Account(account)) => {
                    lists[0].push(Listed::Account(account));
                    probed = false;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Returns `keep` changed to give whole each account that a witness of `lists` gives, with every account's orders.
    fn whole(&self, lists: &[Vec<Listed>; 2], keep: &Keep) -> Keep {
        let mut whole = keep.clone();
        let listed = lists.iter().flatten().filter_map(|listed| match listed {
            Listed::Account(account) => Some(*account),
            Listed::Key { .. } => None,
        });
        whole.accounts.extend(family(self.engine, listed));
        whole.whole_accounts.extend(whole.accounts.iter().copied());
        whole.orders_whole = true;
        whole
    }

    /// Adds to `keep` what a trial read that would end a step whose witness gave the account in part. The trial gave
    /// each account in `whole` whole, and records of any other account are ignored.
    ///
    /// - A read of one entry gives that entry. For a position, bet, open time or levels, `witness::entries` then gives
    ///   every kind of the account's entries at its market.
    /// - A read of every entry of a kind gives the whole account.
    /// - A read of an account's pending markouts gives all of them.
    /// - A read of a market's resting orders gives every account's orders.
    /// - A query of an index built from the accounts decides every account's entries at the query's market
    ///   (`hot_indexes::decided`).
    fn name_reads(&self, keep: &mut Keep, whole: &BTreeSet<AccountId>, reads: Vec<ProbedRead>) {
        for read in reads {
            match read {
                (None, _, Some(market)) => keep.decided.extend(MarketId::try_from(market).ok()),
                (None, _, None) => keep.orders_whole = true,
                (Some(account), ..) if !whole.contains(&account) => {}
                (Some(account), EntryKind::Markout, _) => keep.markouts.extend(self.engine.markouts_of(account)),
                (Some(account), kind, Some(key)) => drop(keep.entries.insert((account, kind, key))),
                (Some(account), _, None) => drop(keep.whole_accounts.insert(account)),
            }
        }
    }

    /// Adds to `keep` each pending markout that a trial read by its place in the queue, such as a split's check of
    /// each markout. A read records the place relative to the queue's front when the unit began. The whole replay's
    /// reads cannot give that place, because its queue counts places from when its engine was built. The trial's
    /// engine is decoded from the witness at the unit's start, so its places are exact. A place outside the queue as
    /// the unit found it is a markout the unit put in, which no witness gives.
    fn name_markouts(&self, keep: &mut Keep, reads: &[crate::machine::Read]) {
        let len = self.engine.markouts.whole().len() as u64;
        for read in reads.iter().filter(|read| read.collection == "markouts" && read.mode == ReadMode::Key) {
            let place = read.key.as_deref().and_then(|key| key.parse::<u64>().ok()).filter(|place| *place < len);
            keep.markouts.extend(place.map(|place| self.engine.markout_base + place));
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
                    point(&mut keep, read.collection, key, engine.protocol_version);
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
        "markets" | "markout_spreads" => keep.markets.extend((*engine.markets).keys()),
        "markups" | "launch_bands" | "proposed_listings" => keep.bounds.extend(engine.bounded_markets()),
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
        "markouts" => {
            keep.markouts.extend((0..engine.markouts.whole().len() as u64).map(|at| engine.markout_base + at))
        }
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
    let (queue, base) = (engine.markouts.whole(), engine.markout_base);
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

/// Gives the entry a unit read by `key` of a set it looks entries up in, under the rules of protocol `version`.
fn point(keep: &mut Keep, collection: &str, key: &str, version: ProtocolVersion) {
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
        // A read by key may change the receipt. A root writes the held and pending deposit leaves at a changed receipt's
        // reference again (`Engine::deposit_leaf_references`). This applies in `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`
        // and later. The witness therefore gives the held and pending deposits at each receipt the unit reads by key.
        "deposits" => {
            keep.deposits.extend(text());
            if version.checks_deposit_receipts() {
                keep.held_deposits.extend(text());
                keep.pending_deposits.extend(text());
            }
        }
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
        "markets" => {
            let id = number().and_then(|id| u32::try_from(id).ok());
            keep.markets.extend(id);
            keep.peaks.extend(id);
        }
        "markout_spreads" => keep.markets.extend(number().and_then(|id| u32::try_from(id).ok())),
        "markups" | "launch_bands" | "proposed_listings" => {
            keep.bounds.extend(number().and_then(|id| u32::try_from(id).ok()))
        }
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
