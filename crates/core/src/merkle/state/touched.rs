//! What changed since the last state root: the tracked-map keys and the untracked sets.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::custody_indexes::CustodyTouched;
use crate::merkle::Relaid;
use crate::types::{AccountId, MarketId, OrderId};

/// Changes since the last root that no tracked map records. Positions change only in `book`,
/// and resting orders only where `place_order` rests one and `remove_order` takes one out; each
/// records what it changed here.
#[derive(Debug, Default)]
pub(crate) struct Changed {
    pub(crate) markouts: BTreeSet<u64>,
    pub(crate) positions: BTreeSet<(AccountId, MarketId)>,
    pub(crate) orders: BTreeSet<(AccountId, OrderId)>,
    /// From `V114`, the entries of the collections in leaves of their own, which wait for the root.
    pub(crate) relaid: BTreeSet<Relaid>,
    /// From `V116`, the accounts whose resting orders, pending markouts or open bet holdings may have changed in
    /// number (`merkle::counts`).
    pub(crate) counts: BTreeSet<AccountId>,
    /// From `V116`, the markets whose trailing-stop peaks changed (`merkle::peaks`).
    pub(crate) peaks: BTreeSet<MarketId>,
}

/// What computing a state root hashed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RootWork {
    /// Leaves re-encoded: those changed since the previous root, and the remaining-state leaf.
    pub leaves: usize,
    /// Tree nodes rehashed above the leaves whose hash changed.
    pub nodes: usize,
}

/// The keys of entries changed since the last root.
#[derive(Debug, Default)]
pub(crate) struct Touched {
    pub(crate) eligibility: BTreeSet<AccountId>,
    pub(crate) holds: BTreeSet<String>,
    pub(crate) pending: BTreeSet<String>,
    pub(crate) accounts: BTreeSet<AccountId>,
    pub(crate) markets: BTreeSet<MarketId>,
    pub(crate) nonces: BTreeSet<AccountId>,
    pub(crate) buckets: BTreeSet<AccountId>,
    pub(crate) refs: BTreeSet<String>,
    pub(crate) staking_refs: BTreeSet<String>,
    pub(crate) period_results: BTreeSet<AccountId>,
    pub(crate) entitlements: BTreeSet<AccountId>,
    pub(crate) emission_ledgers: BTreeSet<AccountId>,
    pub(crate) staked: BTreeSet<AccountId>,
    pub(crate) distributions: BTreeSet<AccountId>,
    pub(crate) session_keys: BTreeSet<AccountId>,
    pub(crate) toxicity_scores: BTreeSet<AccountId>,
    pub(crate) markout_spreads: BTreeSet<MarketId>,
    pub(crate) volumes: BTreeSet<AccountId>,
    pub(crate) reversed_deposits: BTreeSet<AccountId>,
    pub(crate) awards: BTreeSet<u64>,
    pub(crate) sub_accounts: BTreeSet<AccountId>,
    pub(crate) deposits: BTreeSet<String>,
    pub(crate) deposit_transactions: BTreeSet<String>,
    pub(crate) legacy_deposits: BTreeSet<String>,
    pub(crate) withdrawal_queue: BTreeSet<u64>,
    pub(crate) withdrawal_approvals: BTreeSet<B256>,
    pub(crate) corporate_actions: BTreeSet<String>,
    pub(crate) corporate_refs: BTreeSet<String>,
    pub(crate) corporate_holdings: BTreeSet<(String, AccountId)>,
    pub(crate) note_holdings: BTreeSet<AccountId>,
    pub(crate) note_queue: BTreeSet<u64>,
    /// From `V119`, the committed custody indexes' keys.
    pub(crate) custody: CustodyTouched,
    pub(crate) changed: Changed,
}

impl crate::engine::Engine {
    /// Commits only changed staking identities under the protocol that authenticates them.
    pub(super) fn staking_reference_leaves(&self, refs: &BTreeSet<String>) -> Vec<(B256, Option<B256>)> {
        if self.protocol_version < crate::protocol::ProtocolVersion::V27 {
            return Vec::new();
        }
        refs.iter()
            .map(|reference| {
                (
                    crate::merkle::leaf::staking_reference_key(reference),
                    self.staking_refs.contains(reference).then(|| crate::merkle::leaf::credited_ref_hash(reference)),
                )
            })
            .collect()
    }
}

impl crate::engine::Engine {
    /// The keys of everything changed since the last root, clearing the record.
    pub(super) fn take_touched(&mut self) -> Touched {
        // Before `V119` the receipt coverage is derived, and no root commits what it records.
        if let Some(indexes) = &mut self.hot_indexes {
            indexes.coverage.forget_touched();
        }
        Touched {
            accounts: self.accounts.take_touched(),
            markets: self.markets.take_touched(),
            nonces: self.request_nonces.take_touched(),
            buckets: self.request_buckets.take_touched(),
            refs: self.credited_refs.take_touched(),
            staking_refs: self.staking_refs.take_touched(),
            period_results: self.period_results.take_touched(),
            entitlements: self.entitlements.take_touched(),
            emission_ledgers: self.emission_ledgers.take_touched(),
            staked: self.staked.take_touched(),
            distributions: self.distributions.take_touched(),
            session_keys: self.session_keys.take_touched(),
            toxicity_scores: self.toxicity_scores.take_touched(),
            markout_spreads: self.markout_spreads.take_touched(),
            volumes: self.volumes.take_touched(),
            reversed_deposits: self.reversed_deposits.take_touched(),
            awards: self.awards.take_touched(),
            sub_accounts: self.sub_accounts.take_touched(),
            deposits: self.deposits.take_touched(),
            deposit_transactions: self.deposit_transactions.take_touched(),
            legacy_deposits: self.legacy_deposits.take_touched(),
            withdrawal_queue: self.withdrawal_queue.take_touched(),
            withdrawal_approvals: self.withdrawal_approvals.take_touched(),
            corporate_actions: self.corporate_actions.take_touched(),
            corporate_refs: self.corporate_refs.take_touched(),
            corporate_holdings: self.corporate_holdings.take_touched(),
            eligibility: self.eligibility.take_touched(),
            holds: self.held_deposits.take_touched(),
            pending: self.pending_deposits.take_touched(),
            note_holdings: self.notes.as_mut().map(|notes| notes.holdings.take_touched()).unwrap_or_default(),
            note_queue: self.notes.as_mut().map(|notes| notes.queue.take_touched()).unwrap_or_default(),
            custody: self.custody_indexes.as_mut().map(|custody| custody.take_touched()).unwrap_or_default(),
            changed: std::mem::take(&mut self.changed),
        }
    }

    /// How many changed keys the engine holds for the next root. Grows with every applied command
    /// until a root is computed or the record is discarded.
    #[must_use]
    pub fn changed_key_count(&self) -> usize {
        self.accounts.touched_len()
            + self.markets.touched_len()
            + self.request_nonces.touched_len()
            + self.request_buckets.touched_len()
            + self.credited_refs.touched_len()
            + self.staking_refs.touched_len()
            + self.period_results.touched_len()
            + self.entitlements.touched_len()
            + self.emission_ledgers.touched_len()
            + self.staked.touched_len()
            + self.distributions.touched_len()
            + self.session_keys.touched_len()
            + self.toxicity_scores.touched_len()
            + self.markout_spreads.touched_len()
            + self.volumes.touched_len()
            + self.reversed_deposits.touched_len()
            + self.awards.touched_len()
            + self.sub_accounts.touched_len()
            + self.deposits.touched_len()
            + self.deposit_transactions.touched_len()
            + self.legacy_deposits.touched_len()
            + self.withdrawal_queue.touched_len()
            + self.withdrawal_approvals.touched_len()
            + self.corporate_actions.touched_len()
            + self.corporate_refs.touched_len()
            + self.corporate_holdings.touched_len()
            + self.eligibility.touched_len()
            + self.held_deposits.touched_len()
            + self.pending_deposits.touched_len()
            + self.notes.as_ref().map_or(0, |notes| notes.holdings.touched_len() + notes.queue.touched_len())
            + self.custody_indexes.as_ref().map_or(0, |custody| custody.touched_len())
            + self.changed.markouts.len()
            + self.changed.positions.len()
            + self.changed.orders.len()
            + self.changed.relaid.len()
            + self.changed.counts.len()
            + self.changed.peaks.len()
    }

    /// Drops the record of what changed since the last root, for an engine that never computes a
    /// root, such as a read-only copy: with no root to drain it, the record would grow with every
    /// applied command. The next root then hashes every leaf, as for an engine rebuilt from its encoding.
    pub fn discard_changed_keys(&mut self) {
        self.tree = crate::merkle::state::Tree::None;
        self.clear_touched();
    }

    /// The key of every entry, for a root with no tree to update.
    pub(super) fn every_key(&self) -> Touched {
        let accounts = || self.accounts.iter();
        Touched {
            accounts: self.accounts.keys().copied().collect(),
            markets: self.markets.keys().copied().collect(),
            nonces: self.request_nonces.keys().copied().collect(),
            buckets: self.request_buckets.keys().copied().collect(),
            refs: self.credited_refs.iter().cloned().collect(),
            staking_refs: self.staking_refs.iter().cloned().collect(),
            period_results: self.period_results.keys().copied().collect(),
            entitlements: self.entitlements.keys().copied().collect(),
            emission_ledgers: self.emission_ledgers.keys().copied().collect(),
            staked: self.staked.keys().copied().collect(),
            distributions: self.distributions.keys().copied().collect(),
            session_keys: self.session_keys.keys().copied().collect(),
            toxicity_scores: self.toxicity_scores.keys().copied().collect(),
            markout_spreads: self.markout_spreads.keys().copied().collect(),
            volumes: self.volumes.keys().copied().collect(),
            reversed_deposits: self.reversed_deposits.keys().copied().collect(),
            awards: self.awards.keys().copied().collect(),
            sub_accounts: self.sub_accounts.keys().copied().collect(),
            deposits: self.deposits.keys().cloned().collect(),
            deposit_transactions: self.deposit_transactions.keys().cloned().collect(),
            legacy_deposits: self.legacy_deposits.keys().cloned().collect(),
            withdrawal_queue: self.withdrawal_queue.keys().copied().collect(),
            withdrawal_approvals: self.withdrawal_approvals.keys().copied().collect(),
            corporate_actions: self.corporate_actions.keys().cloned().collect(),
            corporate_refs: self.corporate_refs.iter().cloned().collect(),
            corporate_holdings: self.corporate_holdings.keys().cloned().collect(),
            eligibility: self.eligibility.keys().copied().collect(),
            holds: self.held_deposits.keys().cloned().collect(),
            pending: self.pending_deposits.keys().cloned().collect(),
            note_holdings: self
                .notes
                .as_ref()
                .map(|notes| notes.holdings.keys().copied().collect())
                .unwrap_or_default(),
            note_queue: self.notes.as_ref().map(|notes| notes.queue.keys().copied().collect()).unwrap_or_default(),
            custody: self.custody_indexes.as_ref().map(|custody| custody.every_key()).unwrap_or_default(),
            changed: Changed {
                // A place a micro-step's witness left empty is no leaf it gives (`witness`).
                markouts: (*self.markouts)
                    .iter()
                    .enumerate()
                    .filter(|(_, markout)| !markout.elided)
                    .map(|(position, _)| self.markout_base + position as u64)
                    .collect(),
                positions: accounts()
                    .flat_map(|(id, acct)| {
                        acct.positions.keys().chain(acct.binaries.keys()).map(|market| (*id, *market))
                    })
                    .collect(),
                orders: accounts().flat_map(|(id, acct)| acct.orders.keys().map(|order_id| (*id, *order_id))).collect(),
                relaid: self.every_relaid(),
                counts: self.counted_accounts(),
                peaks: self.peaked_markets(),
            },
        }
    }
}

impl Touched {
    /// Adds `other`'s keys to these. Every set is named, so a kind added to `Touched` fails to compile
    /// until it is absorbed.
    pub(crate) fn absorb(&mut self, other: Touched) {
        let Touched {
            eligibility,
            holds,
            pending,
            accounts,
            markets,
            nonces,
            buckets,
            refs,
            staking_refs,
            period_results,
            entitlements,
            emission_ledgers,
            staked,
            distributions,
            session_keys,
            toxicity_scores,
            markout_spreads,
            volumes,
            reversed_deposits,
            awards,
            sub_accounts,
            deposits,
            deposit_transactions,
            legacy_deposits,
            withdrawal_queue,
            withdrawal_approvals,
            corporate_actions,
            corporate_refs,
            corporate_holdings,
            note_holdings,
            note_queue,
            custody,
            changed: Changed { markouts, positions, orders, relaid, counts, peaks },
        } = other;
        self.eligibility.extend(eligibility);
        self.holds.extend(holds);
        self.pending.extend(pending);
        self.accounts.extend(accounts);
        self.markets.extend(markets);
        self.nonces.extend(nonces);
        self.buckets.extend(buckets);
        self.refs.extend(refs);
        self.staking_refs.extend(staking_refs);
        self.period_results.extend(period_results);
        self.entitlements.extend(entitlements);
        self.emission_ledgers.extend(emission_ledgers);
        self.staked.extend(staked);
        self.distributions.extend(distributions);
        self.session_keys.extend(session_keys);
        self.toxicity_scores.extend(toxicity_scores);
        self.markout_spreads.extend(markout_spreads);
        self.volumes.extend(volumes);
        self.reversed_deposits.extend(reversed_deposits);
        self.awards.extend(awards);
        self.sub_accounts.extend(sub_accounts);
        self.deposits.extend(deposits);
        self.deposit_transactions.extend(deposit_transactions);
        self.legacy_deposits.extend(legacy_deposits);
        self.withdrawal_queue.extend(withdrawal_queue);
        self.withdrawal_approvals.extend(withdrawal_approvals);
        self.corporate_actions.extend(corporate_actions);
        self.corporate_refs.extend(corporate_refs);
        self.corporate_holdings.extend(corporate_holdings);
        self.note_holdings.extend(note_holdings);
        self.note_queue.extend(note_queue);
        self.custody.absorb(custody);
        self.changed.markouts.extend(markouts);
        self.changed.positions.extend(positions);
        self.changed.orders.extend(orders);
        self.changed.relaid.extend(relaid);
        self.changed.counts.extend(counts);
        self.changed.peaks.extend(peaks);
    }
}

impl crate::engine::Engine {
    /// Up to `budget` keys from the record of what changed since the last root, and fewer once it
    /// runs out, taken kind by kind in a fixed order, positions first; the markets, which every
    /// price changes, stay for the root.
    pub(super) fn take_touched_part(&mut self, budget: usize) -> Touched {
        let mut left = budget;
        let positions = take_first(&mut self.changed.positions, &mut left);
        let accounts = take_first(self.accounts.touched_mut(), &mut left);
        let nonces = take_first(self.request_nonces.touched_mut(), &mut left);
        let buckets = take_first(self.request_buckets.touched_mut(), &mut left);
        let refs = take_first(self.credited_refs.touched_mut(), &mut left);
        let staking_refs = take_first(self.staking_refs.touched_mut(), &mut left);
        let period_results = take_first(self.period_results.touched_mut(), &mut left);
        let entitlements = take_first(self.entitlements.touched_mut(), &mut left);
        let emission_ledgers = take_first(self.emission_ledgers.touched_mut(), &mut left);
        let staked = take_first(self.staked.touched_mut(), &mut left);
        let distributions = take_first(self.distributions.touched_mut(), &mut left);
        let session_keys = take_first(self.session_keys.touched_mut(), &mut left);
        let toxicity_scores = take_first(self.toxicity_scores.touched_mut(), &mut left);
        let markout_spreads = take_first(self.markout_spreads.touched_mut(), &mut left);
        let volumes = take_first(self.volumes.touched_mut(), &mut left);
        let reversed_deposits = take_first(self.reversed_deposits.touched_mut(), &mut left);
        let awards = take_first(self.awards.touched_mut(), &mut left);
        let sub_accounts = take_first(self.sub_accounts.touched_mut(), &mut left);
        let deposits = take_first(self.deposits.touched_mut(), &mut left);
        let deposit_transactions = take_first(self.deposit_transactions.touched_mut(), &mut left);
        let legacy_deposits = take_first(self.legacy_deposits.touched_mut(), &mut left);
        let withdrawal_queue = take_first(self.withdrawal_queue.touched_mut(), &mut left);
        let withdrawal_approvals = take_first(self.withdrawal_approvals.touched_mut(), &mut left);
        let corporate_actions = take_first(self.corporate_actions.touched_mut(), &mut left);
        let corporate_refs = take_first(self.corporate_refs.touched_mut(), &mut left);
        let corporate_holdings = take_first(self.corporate_holdings.touched_mut(), &mut left);
        let eligibility = take_first(self.eligibility.touched_mut(), &mut left);
        let holds = take_first(self.held_deposits.touched_mut(), &mut left);
        let pending = take_first(self.pending_deposits.touched_mut(), &mut left);
        let (note_holdings, note_queue) = match &mut self.notes {
            Some(notes) => {
                (take_first(notes.holdings.touched_mut(), &mut left), take_first(notes.queue.touched_mut(), &mut left))
            }
            None => Default::default(),
        };
        let custody =
            self.custody_indexes.as_mut().map(|custody| custody.take_touched_part(&mut left)).unwrap_or_default();
        let markouts = take_first(&mut self.changed.markouts, &mut left);
        let orders = take_first(&mut self.changed.orders, &mut left);
        let counts = take_first(&mut self.changed.counts, &mut left);
        let peaks = take_first(&mut self.changed.peaks, &mut left);
        // Every set is named, so a kind added to `Touched` fails to compile until a part takes it.
        Touched {
            eligibility,
            holds,
            pending,
            accounts,
            nonces,
            buckets,
            refs,
            staking_refs,
            period_results,
            entitlements,
            emission_ledgers,
            staked,
            distributions,
            session_keys,
            toxicity_scores,
            markout_spreads,
            volumes,
            reversed_deposits,
            awards,
            sub_accounts,
            deposits,
            deposit_transactions,
            legacy_deposits,
            withdrawal_queue,
            withdrawal_approvals,
            corporate_actions,
            corporate_refs,
            corporate_holdings,
            note_holdings,
            note_queue,
            custody,
            markets: BTreeSet::new(),
            changed: Changed { markouts, positions, orders, relaid: BTreeSet::new(), counts, peaks },
        }
    }

    /// Puts `touched` back in the record of what changed since the last root, so the next root
    /// computes those leaves again.
    pub(crate) fn record_touched(&mut self, touched: Touched) {
        let Touched {
            eligibility,
            holds,
            pending,
            accounts,
            markets,
            nonces,
            buckets,
            refs,
            staking_refs,
            period_results,
            entitlements,
            emission_ledgers,
            staked,
            distributions,
            session_keys,
            toxicity_scores,
            markout_spreads,
            volumes,
            reversed_deposits,
            awards,
            sub_accounts,
            deposits,
            deposit_transactions,
            legacy_deposits,
            withdrawal_queue,
            withdrawal_approvals,
            corporate_actions,
            corporate_refs,
            corporate_holdings,
            note_holdings,
            note_queue,
            custody,
            changed: Changed { markouts, positions, orders, relaid, counts, peaks },
        } = touched;
        self.eligibility.touched_mut().extend(eligibility);
        self.held_deposits.touched_mut().extend(holds);
        self.pending_deposits.touched_mut().extend(pending);
        self.accounts.touched_mut().extend(accounts);
        self.markets.touched_mut().extend(markets);
        self.request_nonces.touched_mut().extend(nonces);
        self.request_buckets.touched_mut().extend(buckets);
        self.credited_refs.touched_mut().extend(refs);
        self.staking_refs.touched_mut().extend(staking_refs);
        self.period_results.touched_mut().extend(period_results);
        self.entitlements.touched_mut().extend(entitlements);
        self.emission_ledgers.touched_mut().extend(emission_ledgers);
        self.staked.touched_mut().extend(staked);
        self.distributions.touched_mut().extend(distributions);
        self.session_keys.touched_mut().extend(session_keys);
        self.toxicity_scores.touched_mut().extend(toxicity_scores);
        self.markout_spreads.touched_mut().extend(markout_spreads);
        self.volumes.touched_mut().extend(volumes);
        self.reversed_deposits.touched_mut().extend(reversed_deposits);
        self.awards.touched_mut().extend(awards);
        self.sub_accounts.touched_mut().extend(sub_accounts);
        self.deposits.touched_mut().extend(deposits);
        self.deposit_transactions.touched_mut().extend(deposit_transactions);
        self.legacy_deposits.touched_mut().extend(legacy_deposits);
        self.withdrawal_queue.touched_mut().extend(withdrawal_queue);
        self.withdrawal_approvals.touched_mut().extend(withdrawal_approvals);
        self.corporate_actions.touched_mut().extend(corporate_actions);
        self.corporate_refs.touched_mut().extend(corporate_refs);
        self.corporate_holdings.touched_mut().extend(corporate_holdings);
        if let Some(notes) = &mut self.notes {
            notes.holdings.touched_mut().extend(note_holdings);
            notes.queue.touched_mut().extend(note_queue);
        }
        if let Some(indexes) = &mut self.custody_indexes {
            indexes.record_touched(custody);
        }
        self.changed.markouts.extend(markouts);
        self.changed.positions.extend(positions);
        self.changed.orders.extend(orders);
        self.changed.relaid.extend(relaid);
        self.changed.counts.extend(counts);
        self.changed.peaks.extend(peaks);
    }
}

/// The first `left` keys of `set`, or all of it when it holds no more, counted off `left`.
pub(crate) fn take_first<T: Ord + Clone>(set: &mut BTreeSet<T>, left: &mut usize) -> BTreeSet<T> {
    if *left >= set.len() {
        *left -= set.len();
        return std::mem::take(set);
    }
    let Some(first_kept) = set.iter().nth(*left).cloned() else { unreachable!("`left` is below the set's length") };
    let kept = set.split_off(&first_kept);
    *left = 0;
    std::mem::replace(set, kept)
}
