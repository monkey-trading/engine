//! Every engine field the state root leaves out, classed by how a micro-step treats it: committed in the
//! continuation, rebuilt from the state the root commits, or irrelevant to a unit's roots, events and continuation.
//! `Engine::rebuild_transients` names every engine field in one pattern, so a field added to `Engine` does not
//! compile until it is classed here; the reference logs' replay unit by unit drops every transient field between
//! units and shows each class holds. The classes are the latest version's, whose root binds every other part of the
//! engine's encoding (`tests/root_coverage.rs`) and under which a disputed log runs from its genesis; an older
//! version's root leaves out more, such as a period result's gross losses before `V43`, so a claim under it commits
//! less than the state a later activation reads.

use crate::engine::Engine;
use crate::merkle::state::Tree;

/// How a micro-step treats a field the state root leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransientClass {
    /// The continuation commits it: a unit takes it from there and hands it back.
    Committed,
    /// Rebuilt from the state the root commits, as a step rebuilds it over the accounts it lists.
    Rebuilt,
    /// No unit's roots, events or continuation depend on it.
    Irrelevant,
    /// A constant of the release, which a step's program holds: the horizon.
    Release,
    /// What the continuation commits by a hash and a step takes from its witness: the state at a horizon restore
    /// point, by its root, the weight a period close's allocation takes next, by the close's accumulator, and the
    /// accounts a fill touched, by their trees' roots.
    Witnessed,
}

/// Every engine field the root leaves out, with its class: the engine's own and the derived parts of its maps. It
/// names every engine field in one pattern, as `Engine::rebuild_transients` does, so neither compiles with a field
/// unclassed.
pub fn classify_transients() -> Vec<(&'static str, TransientClass)> {
    use TransientClass::{Committed, Irrelevant, Rebuilt, Release, Witnessed};
    let Engine {
        // The state the root commits.
        params: _,
        markets: _,
        accounts: _,
        house_cash: _,
        benchmarks: _,
        credited_refs: _,
        staking_refs: _,
        global_stress_floor: _,
        next_order_id: _,
        next_rollover: _,
        markouts: _,
        last_seq: _,
        now: _,
        protocol_version: _,
        client_auth: _,
        request_nonces: _,
        request_buckets: _,
        request_budgets: _,
        operator: _,
        global_reduce_only: _,
        markout_base: _,
        benchmark_history: _,
        emissions: _,
        period_results: _,
        entitlements: _,
        corporate_actions: _,
        corporate_refs: _,
        corporate_holdings: _,
        snapshot_split: _,
        emission_ledgers: _,
        custody_checkpoint: _,
        deposits: _,
        deposit_transactions: _,
        legacy_deposits: _,
        unfinalised_house_deposits: _,
        reversed_deposits: _,
        withdrawal_cash: _,
        withdrawal_queue: _,
        withdrawal_next_ticket: _,
        withdrawal_approvals: _,
        staking: _,
        staked: _,
        distributions: _,
        operator_bounds: _,
        operator_election: _,
        daily_turns: _,
        governance: _,
        operator_faults: _,
        notice: _,
        options: _,
        binaries: _,
        awards: _,
        award_cap: _,
        notes: _,
        carried_from: _,
        carry: _,
        close_spread_ceilings: _,
        pending_ceiling: _,
        session_keys: _,
        toxicity_scores: _,
        markout_spreads: _,
        volumes: _,
        house_loss: _,
        sub_account_factory: _,
        sub_accounts: _,
        rollback: _,
        sessions_at: _,
        relayout: _,
        counts_walk: _,
        input_counters: _,
        lodging: _,
        deposit_receipts_required: _,
        access_policy: _,
        eligibility: _,
        held_deposits: _,
        pending_deposits: _,
        custody_indexes: _,
        filled_accounts: _,
        migration: _,
        deferred_repayment: _,
        terms_stale: _,
        command_ms: _,
        changed: _,
        tree: _,
        derived: _,
        fill_times: _,
        markouts_seq: _,
        admin_walks: _,
        hot_indexes: _,
        closeout_index: _,
        horizon: _,
        restore_states: _,
        emission_weights: _,
        markouts_left: _,
        trace_units: _,
        lodged_held: _,
        lodged_probes: _,
    } = &Engine::default();
    vec![
        ("filled_accounts", Witnessed),
        ("migration", Committed),
        ("deferred_repayment", Committed),
        ("terms_stale", Committed),
        ("command_ms", Committed),
        ("changed", Irrelevant),
        ("tree", Irrelevant),
        ("derived", Irrelevant),
        ("fill_times", Irrelevant),
        ("markouts_seq", Irrelevant),
        // Held only while an admin command's action applies, within one unit.
        ("admin_walks", Irrelevant),
        ("hot_indexes", Rebuilt),
        ("closeout_index", Rebuilt),
        ("markets.resting", Rebuilt),
        ("markets.binary_holders", Rebuilt),
        ("tracked records", Irrelevant),
        ("horizon", Release),
        ("restore_states", Witnessed),
        // The weights a period close has weighed, which the continuation commits and the witness gives.
        ("emission_weights", Witnessed),
        // The count of each account's pending markouts the witness leaves out, which its count leaf commits.
        ("markouts_left", Witnessed),
        ("trace_units", Irrelevant),
        // The parts in the tree at the last root. A root without a tree builds the tree afresh.
        ("lodged_held", Irrelevant),
        // The flags for one unit's reads of the parts with leaves of their own. `Engine::step` attaches new ones.
        ("lodged_probes", Irrelevant),
    ]
}

impl Engine {
    /// Drops every field the root leaves out and rebuilds the rebuilt ones from the state, as a micro-step's proof
    /// starts from the root and a continuation: what tests run between units to show a unit reads nothing else.
    /// The fields the continuation commits must be with it, not here.
    #[doc(hidden)]
    pub fn rebuild_transients(&mut self) {
        let Engine {
            // The state the root commits.
            params: _,
            markets: _,
            accounts: _,
            house_cash: _,
            benchmarks: _,
            credited_refs: _,
            staking_refs: _,
            global_stress_floor: _,
            next_order_id: _,
            next_rollover: _,
            markouts: _,
            last_seq: _,
            now: _,
            protocol_version: _,
            client_auth: _,
            request_nonces: _,
            request_buckets: _,
            request_budgets: _,
            operator: _,
            global_reduce_only: _,
            markout_base: _,
            benchmark_history: _,
            emissions: _,
            period_results: _,
            entitlements: _,
            corporate_actions: _,
            corporate_refs: _,
            corporate_holdings: _,
            snapshot_split: _,
            emission_ledgers: _,
            custody_checkpoint: _,
            deposits: _,
            deposit_transactions: _,
            legacy_deposits: _,
            unfinalised_house_deposits: _,
            reversed_deposits: _,
            withdrawal_cash: _,
            withdrawal_queue: _,
            withdrawal_next_ticket: _,
            withdrawal_approvals: _,
            staking: _,
            staked: _,
            distributions: _,
            operator_bounds: _,
            operator_election: _,
            daily_turns: _,
            governance: _,
            operator_faults: _,
            notice: _,
            options: _,
            binaries: _,
            awards: _,
            award_cap: _,
            notes: _,
            carried_from: _,
            carry: _,
            close_spread_ceilings: _,
            pending_ceiling: _,
            session_keys: _,
            toxicity_scores: _,
            markout_spreads: _,
            volumes: _,
            house_loss: _,
            sub_account_factory: _,
            sub_accounts: _,
            rollback: _,
            sessions_at: _,
            relayout: _,
            counts_walk: _,
            input_counters: _,
            lodging: _,
            deposit_receipts_required: _,
            access_policy: _,
            eligibility: _,
            held_deposits: _,
            pending_deposits: _,
            custody_indexes: _,
            // Committed: between units they are the continuation's.
            migration,
            deferred_repayment,
            terms_stale,
            command_ms,
            // Irrelevant.
            changed,
            tree,
            derived,
            fill_times,
            markouts_seq,
            admin_walks,
            // Rebuilt below.
            hot_indexes,
            closeout_index: _,
            // The release's, or the test's that set it.
            horizon: _,
            // The witness of a restore point's root, which the continuation commits.
            restore_states: _,
            // The weights a period close weighed, which the continuation commits by their accumulator.
            emission_weights: _,
            // The accounts a fill touched, which the continuation commits by their trees' roots.
            filled_accounts: _,
            // What a witness left out of an account's markouts, which its count leaf commits.
            markouts_left: _,
            // Irrelevant: only `apply` sets it.
            trace_units,
            // Irrelevant. With no tree, a root builds the tree afresh, and each unit attaches new flags to the parts.
            lodged_held,
            lodged_probes,
        } = self;
        assert!(migration.is_none(), "an activation under way is the continuation's between units");
        assert!(deferred_repayment.is_none(), "a repayment under way is the continuation's between units");
        assert!(!*terms_stale, "a refresh under way is the continuation's between units");
        *command_ms = 0;
        // A detached tree is its owner's; tests keep theirs inline.
        assert!(!matches!(tree, Tree::Detached(_)), "only an engine that computes its own roots drops its tree");
        *tree = Tree::None;
        *changed = Default::default();
        *derived = Default::default();
        fill_times.clear();
        *markouts_seq = None;
        assert!(admin_walks.is_none(), "an admin command's walks are the continuation's between units");
        *trace_units = None;
        lodged_held.clear();
        lodged_probes.clear();
        *hot_indexes = None;
        self.clear_touched();
        self.rebuild_resting();
        self.clear_touched();
        self.restore_indexes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transients_are_classed_as_the_continuation_holds_them() {
        let classes = classify_transients();
        let class = |field: &str| classes.iter().find(|(name, _)| *name == field).map(|(_, class)| *class);
        assert_eq!(class("filled_accounts"), Some(TransientClass::Witnessed));
        assert_eq!(class("migration"), Some(TransientClass::Committed));
        assert_eq!(class("hot_indexes"), Some(TransientClass::Rebuilt));
        assert_eq!(class("closeout_index"), Some(TransientClass::Rebuilt));
        for irrelevant in ["changed", "fill_times", "markouts_seq", "admin_walks"] {
            assert_eq!(class(irrelevant), Some(TransientClass::Irrelevant), "{irrelevant}");
        }
        let names: std::collections::BTreeSet<&str> = classes.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), classes.len(), "each field is classed once");
    }
}
