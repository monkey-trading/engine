//! The engine as a witness gives it: every field the remaining state holds, and of each keyed collection only the
//! entries a step needs (`Keep`), with no market, which the witness gives apart (`markets`). It encodes as the engine
//! does, so a step decodes it as an `Engine`. It names every engine field, so a field added to `Engine` does not
//! compile until a witness carries it.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::B256;
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};

use crate::Fixed;
use crate::access::UncreditedReceipt;
use crate::account::Account;
use crate::corporate::holders_of;
use crate::custody_indexes::coverage::{CoverageTotals, Unheld};
use crate::custody_indexes::{BuildCursor, CustodyIndexes, TermsFrontier};
use crate::engine::Engine;
use crate::merkle::Lodging;
use crate::notes::SeniorNotes;
use crate::types::{AccountId, MarketId};

/// The entries of each keyed collection a witness gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keep {
    /// The addresses whose entries are given, closed over their families.
    pub accounts: BTreeSet<AccountId>,
    /// The request nonces given of addresses that hold no account here, such as session keys.
    pub nonces: BTreeSet<AccountId>,
    pub credited_refs: BTreeSet<String>,
    pub staking_refs: BTreeSet<String>,
    pub corporate_refs: BTreeSet<String>,
    /// The corporate actions whose holders are given, each whole.
    pub corporate_holdings: BTreeSet<String>,
    /// The captured holdings a unit reads, writes or removes by key, or a walk of an action's holders reaches: the part
    /// reaches each one's leaf, and the witness gives each one held.
    pub holding_keys: BTreeSet<(String, AccountId)>,
    pub deposits: BTreeSet<String>,
    pub deposit_transactions: BTreeSet<String>,
    pub legacy_deposits: BTreeSet<String>,
    pub withdrawal_queue: BTreeSet<u64>,
    pub withdrawal_approvals: BTreeSet<B256>,
    pub held_deposits: BTreeSet<String>,
    pub pending_deposits: BTreeSet<String>,
    pub awards: BTreeSet<u64>,
    pub note_queue: BTreeSet<u64>,
    /// The pending markouts given, by queue index.
    pub markouts: BTreeSet<u64>,
    /// The markets given, each with its markout spread; every other market is left out, named by the remaining state.
    pub markets: BTreeSet<MarketId>,
    /// The accounts given whole. The witness gives every other account in `accounts` in part, as `witness::entries`
    /// describes. Such an account has all four kinds of entry at each market that `decided` contains. It has them also
    /// at the market of each of its own positions, bets, open times and levels that `entries` contains. Its orders are
    /// those that `entries` contains, or all of them in the cases that `witness::entries` gives.
    pub whole_accounts: BTreeSet<AccountId>,
    /// The markets at which every account given in part has its entries decided. An entry is decided when the witness
    /// gives it or proves it absent. At each of these markets, the unit queries an index built from the accounts
    /// (`hot_indexes::decided`).
    pub decided: BTreeSet<MarketId>,
    /// The entries of accounts given in part a unit reads by key: the account, the kind and the key.
    pub entries: BTreeSet<(AccountId, crate::account::EntryKind, u64)>,
    /// Whether every account given gives all its orders, as a read of a market's resting orders needs.
    pub orders_whole: bool,
    /// The markets whose trailing-stop peaks are given; every other market's are left out.
    pub peaks: BTreeSet<MarketId>,
    /// The markets whose bounds are given, each a leaf of its own; every other market's are left out, proven held
    /// (`Given::bounds_left`).
    pub bounds: BTreeSet<MarketId>,
    /// From `V119`, the committed custody indexes' entries given, each by the name its reads go by (`custody_*`).
    pub custody_pending: BTreeSet<String>,
    pub custody_holds: BTreeSet<String>,
    pub custody_above: BTreeSet<String>,
    pub custody_by_id: BTreeSet<u64>,
    pub custody_missing: BTreeSet<u64>,
    pub custody_unheld: BTreeSet<u64>,
    pub custody_legacy: BTreeSet<B256>,
    pub custody_tickets: BTreeSet<u64>,
    /// The parts with leaves of their own that the witness gives. The witness leaves out every other part whose holder
    /// the state holds.
    pub lodged: BTreeSet<Lodging>,
}

/// A keyed collection's entries whose keys `keep` holds, encoded as the map.
struct Picked<'a, K, V> {
    map: &'a BTreeMap<K, V>,
    keep: &'a BTreeSet<K>,
}

/// A set's values that `keep` holds, encoded as the set.
struct PickedSet<'a, T> {
    set: &'a BTreeSet<T>,
    keep: &'a BTreeSet<T>,
}

impl<K: Ord + Serialize, V: Serialize> Serialize for Picked<'_, K, V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for key in self.keep {
            if let Some(value) = self.map.get(key) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

impl<T: Ord + Serialize> Serialize for PickedSet<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for value in self.keep.iter().filter(|value| self.set.contains(*value)) {
            seq.serialize_element(value)?;
        }
        seq.end()
    }
}

/// The holders of the corporate actions `keep` names, every one of each, and the holdings `singles` names, encoded
/// nested by action as the engine encodes them (`corporate::holdings_encoding`).
struct PickedHolders<'a> {
    holdings: &'a BTreeMap<(String, AccountId), Fixed>,
    keep: &'a BTreeSet<String>,
    singles: &'a BTreeSet<(String, AccountId)>,
}

impl Serialize for PickedHolders<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut nested: BTreeMap<&String, BTreeMap<&AccountId, &Fixed>> = BTreeMap::new();
        for id in self.keep {
            nested.entry(id).or_default().extend(holders_of(self.holdings, id));
        }
        for single in self.singles {
            if let Some(((id, account), quantity)) = self.holdings.get_key_value(single) {
                nested.entry(id).or_default().insert(account, quantity);
            }
        }
        let mut map = serializer.serialize_map(None)?;
        for (id, holders) in nested.iter().filter(|(_, holders)| !holders.is_empty()) {
            map.serialize_entry(id, holders)?;
        }
        map.end()
    }
}

/// The senior notes with the holdings of the accounts given and the redemptions given.
#[derive(Serialize)]
struct NotesView<'a> {
    terms: &'a crate::notes::NoteTerms,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: &'a Option<crate::notes::WaitingTerms>,
    claims: crate::Fixed,
    donated: crate::Fixed,
    next_ticket: u64,
    accrued_epochs: u64,
    holdings: Picked<'a, AccountId, crate::notes::NoteHolding>,
    queue: Picked<'a, u64, crate::notes::NoteRedemption>,
}

/// The committed custody indexes with the entries given and every running value.
#[derive(Serialize)]
struct CustodyView<'a> {
    coverage: CoverageView<'a>,
    legacy: Picked<'a, B256, u64>,
    tickets: Picked<'a, u64, u64>,
    withdrawal_head: u64,
    terms: &'a TermsFrontier,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: &'a Option<BuildCursor>,
}

/// The receipt coverage with the entries given and its running values.
#[derive(Serialize)]
struct CoverageView<'a> {
    pending: PickedSet<'a, String>,
    holds: Picked<'a, String, UncreditedReceipt>,
    above: Picked<'a, String, (u64, Fixed)>,
    by_id: Picked<'a, u64, BTreeSet<String>>,
    missing: Picked<'a, u64, u64>,
    unheld: Picked<'a, u64, Unheld>,
    totals: &'a CoverageTotals,
}

impl CustodyIndexes {
    /// The view of these indexes a witness gives: the entries `keep` names.
    fn witness_view<'a>(&'a self, keep: &'a Keep) -> CustodyView<'a> {
        let coverage = &self.coverage;
        CustodyView {
            coverage: CoverageView {
                pending: PickedSet { set: &coverage.pending, keep: &keep.custody_pending },
                holds: Picked { map: &coverage.holds, keep: &keep.custody_holds },
                above: Picked { map: &coverage.above, keep: &keep.custody_above },
                by_id: Picked { map: &coverage.by_id, keep: &keep.custody_by_id },
                missing: Picked { map: &coverage.missing, keep: &keep.custody_missing },
                unheld: Picked { map: &coverage.unheld, keep: &keep.custody_unheld },
                totals: &coverage.totals,
            },
            legacy: Picked { map: &self.legacy, keep: &keep.custody_legacy },
            tickets: Picked { map: &self.tickets, keep: &keep.custody_tickets },
            withdrawal_head: self.withdrawal_head,
            terms: &self.terms,
            build: &self.build,
        }
    }
}

impl Engine {
    /// Returns the parts with leaves of their own that a witness giving `keep` leaves out. These are the parts whose
    /// holder the state holds and that `keep` does not list. A listing notice of a market whose bounds `keep` does not
    /// name is not among them, since the witness leaves out the market's bounds and its notice together
    /// (`Given::bounds_left`).
    pub(crate) fn lodged_left_out(&self, keep: &Keep) -> BTreeSet<Lodging> {
        let held = self.lodged_parts().into_iter().filter(|(part, value)| value.is_some() && self.is_lodged(part));
        let bounded = |part: &Lodging| !matches!(part, Lodging::ListingNotice(market) if !keep.bounds.contains(market));
        held.map(|(part, _)| part).filter(|part| !keep.lodged.contains(part) && bounded(part)).collect()
    }

    /// The witness's encoding of this engine: the entries `keep` names. Its markets are given apart (`markets`), and
    /// the queue's markouts at their indices (`Witness`). The encoding also takes out each part with a leaf of its own
    /// that the witness leaves out (`lodged_left_out`).
    pub(crate) fn witness_encoding(&self, keep: &Keep) -> Vec<u8> {
        // Every field is named, so a field added to `Engine` fails to compile until a witness carries it.
        let Engine {
            params,
            markets: _,
            // Given whole or in part (`witness::entries`).
            accounts: _,
            house_cash,
            benchmarks,
            credited_refs,
            staking_refs,
            global_stress_floor,
            next_order_id,
            next_rollover,
            markouts: _,
            last_seq,
            now,
            protocol_version,
            client_auth,
            request_nonces,
            request_buckets,
            request_budgets,
            operator,
            global_reduce_only,
            markout_base,
            benchmark_history,
            emissions,
            period_results,
            entitlements,
            corporate_actions,
            corporate_refs,
            corporate_holdings,
            snapshot_split,
            emission_ledgers,
            custody_checkpoint,
            deposits,
            deposit_transactions,
            legacy_deposits,
            unfinalised_house_deposits,
            reversed_deposits,
            withdrawal_cash,
            withdrawal_queue,
            withdrawal_next_ticket,
            withdrawal_approvals,
            staking,
            staked,
            distributions,
            operator_bounds,
            operator_election,
            daily_turns,
            governance,
            operator_faults,
            notice,
            options,
            binaries,
            awards,
            award_cap,
            notes,
            carried_from,
            carry,
            close_spread_ceilings,
            pending_ceiling,
            session_keys,
            toxicity_scores,
            markout_spreads,
            volumes,
            house_loss,
            sub_account_factory,
            sub_accounts,
            rollback,
            sessions_at,
            relayout,
            counts_walk,
            input_counters,
            lodging,
            deposit_receipts_required,
            access_policy,
            eligibility,
            held_deposits,
            pending_deposits,
            custody_indexes,
            // Not encoded.
            changed: _,
            hot_indexes: _,
            closeout_index: _,
            filled_accounts: _,
            migration: _,
            deferred_repayment: _,
            terms_stale: _,
            tree: _,
            command_ms: _,
            derived: _,
            fill_times: _,
            markouts_seq: _,
            admin_walks: _,
            horizon: _,
            restore_states: _,
            emission_weights: _,
            markouts_left: _,
            trace_units: _,
            lodged_held: _,
            lodged_probes: _,
        } = self;
        // Each account whole, or the entries of it `keep` gives (`witness::entries`).
        let given: BTreeMap<AccountId, Account> = keep
            .accounts
            .iter()
            .filter_map(|id| crate::witness::entries::given(self, keep, *id).map(|(acct, _)| (*id, acct)))
            .collect();
        let nonces: BTreeSet<AccountId> = keep.accounts.union(&keep.nonces).copied().collect();
        let all_actions: BTreeSet<String> = corporate_actions.keys().cloned().collect();
        let notes = notes.as_ref().map(|notes: &SeniorNotes| NotesView {
            terms: &notes.terms,
            waiting: &notes.waiting,
            claims: notes.claims,
            donated: notes.donated,
            next_ticket: notes.next_ticket,
            accrued_epochs: notes.accrued_epochs,
            holdings: Picked { map: &notes.holdings, keep: &keep.accounts },
            queue: Picked { map: &notes.queue, keep: &keep.note_queue },
        });
        let mut out = serde_json::Map::new();
        let mut put = |name: &str, value: serde_json::Result<serde_json::Value>| {
            out.insert(name.to_owned(), value.expect("engine state serialises"));
        };
        put("params", serde_json::to_value(params));
        // The witness gives its markets apart (`markets`).
        put("markets", Ok(serde_json::Value::Object(serde_json::Map::new())));
        put("accounts", serde_json::to_value(&given));
        put("house_cash", serde_json::to_value(house_cash));
        put("benchmarks", serde_json::to_value(benchmarks));
        put("credited_refs", serde_json::to_value(PickedSet { set: credited_refs, keep: &keep.credited_refs }));
        put("staking_refs", serde_json::to_value(PickedSet { set: staking_refs, keep: &keep.staking_refs }));
        put("global_stress_floor", serde_json::to_value(global_stress_floor));
        put("next_order_id", serde_json::to_value(next_order_id));
        put("next_rollover", serde_json::to_value(next_rollover));
        put("markouts", Ok(serde_json::Value::Array(Vec::new())));
        put("last_seq", serde_json::to_value(last_seq));
        put("now", serde_json::to_value(now));
        put("protocol_version", serde_json::to_value(protocol_version));
        put("client_auth", serde_json::to_value(client_auth));
        put("request_nonces", serde_json::to_value(Picked { map: request_nonces, keep: &nonces }));
        put("request_buckets", serde_json::to_value(Picked { map: request_buckets, keep: &keep.accounts }));
        put("request_budgets", serde_json::to_value(request_budgets));
        put("operator", serde_json::to_value(operator));
        put("global_reduce_only", serde_json::to_value(global_reduce_only));
        put("markout_base", serde_json::to_value(markout_base));
        put("benchmark_history", serde_json::to_value(benchmark_history));
        put("emissions", serde_json::to_value(emissions));
        put("period_results", serde_json::to_value(Picked { map: period_results, keep: &keep.accounts }));
        put("entitlements", serde_json::to_value(Picked { map: entitlements, keep: &keep.accounts }));
        put("corporate_actions", serde_json::to_value(Picked { map: corporate_actions, keep: &all_actions }));
        put("corporate_refs", serde_json::to_value(PickedSet { set: corporate_refs, keep: &keep.corporate_refs }));
        put(
            "corporate_holdings",
            serde_json::to_value(PickedHolders {
                holdings: corporate_holdings,
                keep: &keep.corporate_holdings,
                singles: &keep.holding_keys,
            }),
        );
        put("snapshot_split", serde_json::to_value(snapshot_split));
        put("emission_ledgers", serde_json::to_value(Picked { map: emission_ledgers, keep: &keep.accounts }));
        put("custody_checkpoint", serde_json::to_value(custody_checkpoint));
        put("deposits", serde_json::to_value(Picked { map: deposits, keep: &keep.deposits }));
        put(
            "deposit_transactions",
            serde_json::to_value(Picked { map: deposit_transactions, keep: &keep.deposit_transactions }),
        );
        put("legacy_deposits", serde_json::to_value(Picked { map: legacy_deposits, keep: &keep.legacy_deposits }));
        put("unfinalised_house_deposits", serde_json::to_value(unfinalised_house_deposits));
        put("reversed_deposits", serde_json::to_value(Picked { map: reversed_deposits, keep: &keep.accounts }));
        put("withdrawal_cash", serde_json::to_value(withdrawal_cash));
        put("withdrawal_queue", serde_json::to_value(Picked { map: withdrawal_queue, keep: &keep.withdrawal_queue }));
        put("withdrawal_next_ticket", serde_json::to_value(withdrawal_next_ticket));
        put(
            "withdrawal_approvals",
            serde_json::to_value(Picked { map: withdrawal_approvals, keep: &keep.withdrawal_approvals }),
        );
        put("staking", serde_json::to_value(staking));
        put("staked", serde_json::to_value(Picked { map: staked, keep: &keep.accounts }));
        put("distributions", serde_json::to_value(Picked { map: distributions, keep: &keep.accounts }));
        put("operator_bounds", bounds_view(operator_bounds, &keep.bounds));
        put("operator_election", serde_json::to_value(operator_election));
        put("daily_turns", serde_json::to_value(daily_turns));
        put("governance", serde_json::to_value(governance));
        put("operator_faults", serde_json::to_value(operator_faults));
        put("notice", serde_json::to_value(notice));
        put("options", serde_json::to_value(options));
        put("binaries", serde_json::to_value(binaries));
        put("awards", serde_json::to_value(Picked { map: awards, keep: &keep.awards }));
        put("award_cap", serde_json::to_value(award_cap));
        put("notes", serde_json::to_value(&notes));
        put("carried_from", serde_json::to_value(carried_from));
        put("carry", serde_json::to_value(carry));
        put("close_spread_ceilings", serde_json::to_value(close_spread_ceilings));
        put("pending_ceiling", serde_json::to_value(pending_ceiling));
        put("session_keys", serde_json::to_value(Picked { map: session_keys, keep: &keep.accounts }));
        put("toxicity_scores", serde_json::to_value(Picked { map: toxicity_scores, keep: &keep.accounts }));
        put("markout_spreads", serde_json::to_value(Picked { map: markout_spreads, keep: &keep.markets }));
        put("volumes", serde_json::to_value(Picked { map: volumes, keep: &keep.accounts }));
        put("house_loss", serde_json::to_value(house_loss));
        put("sub_account_factory", serde_json::to_value(sub_account_factory));
        put("sub_accounts", serde_json::to_value(Picked { map: sub_accounts, keep: &keep.accounts }));
        put("rollback", serde_json::to_value(rollback));
        put("sessions_at", serde_json::to_value(sessions_at));
        put("relayout", serde_json::to_value(relayout));
        put("counts_walk", serde_json::to_value(counts_walk));
        put("input_counters", serde_json::to_value(input_counters));
        put("lodging", serde_json::to_value(lodging));
        put("deposit_receipts_required", serde_json::to_value(deposit_receipts_required));
        put("access_policy", serde_json::to_value(access_policy));
        put("eligibility", serde_json::to_value(Picked { map: eligibility, keep: &keep.accounts }));
        put("held_deposits", serde_json::to_value(Picked { map: held_deposits, keep: &keep.held_deposits }));
        put("pending_deposits", serde_json::to_value(Picked { map: pending_deposits, keep: &keep.pending_deposits }));
        put(
            "custody_indexes",
            serde_json::to_value(custody_indexes.as_ref().map(|custody| custody.witness_view(keep))),
        );
        for part in self.lodged_left_out(keep) {
            take_out(&mut out, &part);
        }
        serde_json::to_vec(&out).expect("engine state serialises")
    }
}

/// Takes `part`'s value out of an engine's encoding. Decoding the encoding then gives the value's default there. For a
/// part of an underlying or a benchmark, it gives no entry.
fn take_out(engine: &mut serde_json::Map<String, serde_json::Value>, part: &Lodging) {
    let (path, key): (&[&str], String) = match part {
        Lodging::ParamsBinaries => (&["params"], "binaries".into()),
        Lodging::ParamsGrid => (&["params"], "portfolio_grid".into()),
        Lodging::ParamsNotice => (&["operator_bounds"], "notice".into()),
        Lodging::LaunchGrid => (&["operator_bounds"], "launch_grid".into()),
        Lodging::CeilingListing => (&["pending_ceiling"], "listing".into()),
        Lodging::Restrictions => (&["governance"], "restrictions".into()),
        Lodging::MarketBaselines => (&["governance"], "market_baselines".into()),
        Lodging::Surfaces(market) => (&["options"], market.to_string()),
        Lodging::Windows(market) => (&["binaries", "windows"], market.to_string()),
        Lodging::Level(market) => (&["binaries", "levels"], market.to_string()),
        Lodging::History(name) => (&["benchmark_history"], name.clone()),
        Lodging::ListingNotice(market) => (&["operator_bounds", "markups"], market.to_string()),
    };
    let (first, rest) = path.split_first().expect("each path names a field");
    let mut holder = engine.get_mut(*first);
    for step in rest {
        holder = holder.and_then(|node| node.get_mut(*step));
    }
    if let Some(serde_json::Value::Object(holder)) = holder {
        holder.remove(&key);
    }
}

/// The operator's bounds with only the markets' bounds `keep` names, each map encoded as the engine encodes it.
/// Error cases:
/// - a bounds map that does not encode
fn bounds_view(
    bounds: &crate::operator_bounds::OperatorBounds,
    keep: &BTreeSet<MarketId>,
) -> serde_json::Result<serde_json::Value> {
    let mut value = serde_json::to_value(bounds)?;
    let Some(fields) = value.as_object_mut() else { return Ok(value) };
    let picked = [
        ("markups", serde_json::to_value(Picked { map: &bounds.markups, keep })?),
        ("launch_bands", serde_json::to_value(Picked { map: &bounds.launch_bands, keep })?),
        ("proposed_listings", serde_json::to_value(Picked { map: &bounds.proposed_listings, keep })?),
    ];
    for (name, map) in picked {
        fields.remove(name);
        if map.as_object().is_some_and(|map| !map.is_empty()) {
            fields.insert(name.to_owned(), map);
        }
    }
    Ok(value)
}
