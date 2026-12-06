//! The alerts the sequencer raises: for engine events an operator must look at, for a house in
//! deficit, and from `V62` for a house that has lost money to its clients over the trailing day.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::command::Command;
use engine_core::deposits::{DepositReceipt, DepositStatus, DepositUpdate, ReceiptMove};
use engine_core::event::Event;
use engine_core::{Engine, Fixed};
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::sequencer::Sequencer;
use crate::throttle::{REALERT_AFTER, Throttle};

pub(crate) mod binary_vol;
mod loss;
mod notes;
pub(super) use binary_vol::{BinaryVolAlert, Levels};
pub(super) use loss::LossAlert;
pub(super) use notes::NotesAlert;

/// Whether house NAV was below zero after the last command, the throttle on the alert for it, and
/// the alerted deficit not yet resolved, with since when NAV has been back at or above zero.
#[derive(Default)]
pub(super) struct DeficitAlert {
    in_deficit: bool,
    throttle: Throttle,
    alerted: bool,
    recovered_since: Option<Instant>,
}

/// Conditions last emitted for benchmarks used by the active catalogue. An undated rate that applies
/// resolves `benchmark_rate_missing`, and a dated one both that and `benchmark_rate_undated`. A
/// benchmark no listed market uses after an accepted market update has its alerts resolved after that
/// command's rollover events, those raised before a restart included.
#[derive(Default)]
pub(super) struct BenchmarkAlerts {
    tracked: BTreeMap<String, BenchmarkConditions>,
}

/// Unknown after restart, firing when false, and resolved when true.
#[derive(Default)]
struct BenchmarkConditions {
    missing: Option<bool>,
    undated: Option<bool>,
    stale: Option<bool>,
}

impl Sequencer {
    /// Takes the house's standing after a command into the alerts that read it: deficit, notes and binary levels.
    pub(super) fn note_alerts(&mut self) {
        self.deficit.note(self.engine.house_nav());
        self.notes_alert.note(self.engine.notes_redemption_held());
        self.binary_vol_alert.note(&Levels::read(&self.engine));
    }
}

impl DeficitAlert {
    /// Alerts when house NAV `nav` falls below zero, at most once per `REALERT_AFTER` while it keeps
    /// crossing zero, as a house that starts with no capital does with every price. Trading carries
    /// on in a deficit, but client balances then exceed what the house can cover, which only the
    /// operator can repair by adding capital. Resolves the alert once NAV has stayed at or above
    /// zero for `REALERT_AFTER`, so a house crossing zero with every price does not churn pages.
    pub(super) fn note(&mut self, nav: Fixed) {
        let now = Instant::now();
        if !nav.is_negative() {
            if self.in_deficit {
                self.in_deficit = false;
                self.recovered_since = Some(now);
                debug!(%nav, "house NAV back at or above zero");
            }
            if self.alerted && self.recovered_since.is_some_and(|since| now.duration_since(since) >= REALERT_AFTER) {
                info!(alert_resolved = "house_deficit", "house NAV has stayed at or above zero: {nav}");
                self.alerted = false;
            }
            return;
        }
        self.recovered_since = None;
        if self.in_deficit {
            return;
        }
        self.in_deficit = true;
        if let Some(suppressed) = self.throttle.ready(now) {
            self.alerted = true;
            // The reading and count change with each crossing, so they go in the message, not the episode key.
            warn!(
                alert = "house_deficit",
                "house NAV below zero at {nav} ({suppressed} more since the last alert); trading continues within \
                 the cap floors"
            );
        }
    }
}

impl BenchmarkAlerts {
    /// Emits firing conditions repeatedly, and each clear once after startup or firing.
    pub(super) fn note(&mut self, event: &Event) {
        match event {
            // The day goes uncharged, and nothing charges it later.
            Event::BenchmarkRateMissing { benchmark, markets } => {
                self.tracked.entry(benchmark.clone()).or_default().missing = Some(false);
                error!(
                    alert = "benchmark_rate_missing",
                    benchmark, "no benchmark rate for markets {markets:?}; no financing charged"
                );
            }
            Event::BenchmarkRateUndated { benchmark } => {
                let conditions = self.tracked.entry(benchmark.clone()).or_default();
                resolve(
                    &mut conditions.missing,
                    "benchmark_rate_missing",
                    benchmark,
                    "benchmark has an effective rate",
                );
                conditions.undated = Some(false);
                error!(
                    alert = "benchmark_rate_undated",
                    benchmark, "legacy benchmark has no publisher date; financing still applies"
                );
            }
            Event::BenchmarkRateObserved { benchmark, effective_date, rollover_date, stale } => {
                let conditions = self.tracked.entry(benchmark.clone()).or_default();
                resolve(&mut conditions.undated, "benchmark_rate_undated", benchmark, "benchmark has a publisher date");
                resolve(
                    &mut conditions.missing,
                    "benchmark_rate_missing",
                    benchmark,
                    "benchmark has an effective rate",
                );
                if *stale {
                    conditions.stale = Some(false);
                    error!(
                        alert = "benchmark_rate_stale",
                        benchmark,
                        "rate effective {effective_date} is older than five business days at {rollover_date}; financing still applies"
                    );
                } else {
                    resolve(&mut conditions.stale, "benchmark_rate_stale", benchmark, "benchmark is current");
                }
            }
            _ => {}
        }
    }

    /// Benchmarks used by at least one current market.
    pub(super) fn listed(engine: &Engine) -> BTreeSet<String> {
        engine.markets().values().map(|market| market.spec.financing.benchmark.clone()).collect()
    }

    /// Resolves retired names after all accepted-command events, including unknown restart state.
    pub(super) fn retain_listed(&mut self, engine: &Engine, previous: &BTreeSet<String>) {
        let listed = Self::listed(engine);
        for benchmark in previous.difference(&listed) {
            let conditions = self.tracked.entry(benchmark.clone()).or_default();
            for (condition, name) in [
                (&mut conditions.missing, "benchmark_rate_missing"),
                (&mut conditions.undated, "benchmark_rate_undated"),
                (&mut conditions.stale, "benchmark_rate_stale"),
            ] {
                resolve(condition, name, benchmark, "benchmark is no longer used by a listed market");
            }
        }
        self.tracked.retain(|benchmark, _| listed.contains(benchmark.as_str()));
    }
}

#[cfg(test)]
mod retirement_tests;

#[cfg(test)]
mod retirement_webhook_tests;

#[cfg(test)]
mod undated_tests;

/// Emits the first unknown clear and subsequent clears only after the condition fired again.
fn resolve(condition: &mut Option<bool>, name: &str, benchmark: &str, message: &str) {
    if condition.replace(true) != Some(true) {
        info!(alert_resolved = name, benchmark, "{message}");
    }
}

/// The references of the receipts a command reinstated after their reversal: an exact reappearance,
/// or a replacement that returns a reversed receipt to the chain, from `V83` each of a reorganisation's.
pub(super) fn reinstated_receipts(cmd: &Command, events: &[Event]) -> Vec<String> {
    let updates = match cmd {
        Command::CustodyDeposit(update) | Command::AccessCustodyReplacement { update, .. } => {
            vec![update.as_ref().clone()]
        }
        Command::CustodyReorganisation { moves } => moves.iter().map(ReceiptMove::update).collect(),
        _ => return Vec::new(),
    };
    let live: BTreeMap<String, &DepositReceipt> = events
        .iter()
        .filter_map(|event| match event {
            Event::CustodyDepositChanged { receipt, status: DepositStatus::Unfinalised, .. } => {
                Some((receipt.reference(), receipt))
            }
            _ => None,
        })
        .collect();
    updates
        .iter()
        .filter_map(|update| match update {
            DepositUpdate::Reinstate { receipt, .. } => Some(receipt),
            DepositUpdate::Replace { replacement, replacement_reversed_at_seq: Some(_), .. } => Some(replacement),
            _ => None,
        })
        .filter(|receipt| live.get(&receipt.reference()).is_some_and(|changed| changed == receipt))
        .map(DepositReceipt::reference)
        .collect()
}

/// Ends the reversal episode of a reinstated receipt; no other transition can have raised it.
pub(super) fn resolve_reversal(chain_ref: &str) {
    info!(alert_resolved = "deposit_reversed", chain_ref, "reversed receipt reinstated on the canonical chain");
}

/// Raises an alert for an engine event an operator must look at.
pub(super) fn alert_on(event: &Event) {
    match event {
        Event::CorporateActionFailed { id: action, market, reason, .. } => {
            error!(alert = "corporate_action_failed", action, market, "corporate action failed: {reason}");
        }
        Event::DepositHeld { chain_ref, reason, .. } => {
            error!(
                alert = "access_deposit_held",
                chain_ref,
                ?reason,
                "collateral held uncredited; operator handling required"
            );
        }
        // A finalised deposit the engine will not credit leaves user funds in the vault and
        // nothing re-examines it.
        Event::DepositRejected { account, amount, chain_ref, reason } => {
            error!(alert = "deposit_rejected", %account, %amount, chain_ref, ?reason, "deposit not credited");
        }
        Event::CustodyDepositChanged { receipt, status: engine_core::deposits::DepositStatus::Reversed, .. } => {
            error!(alert = "deposit_reversed", chain_ref = %receipt.reference(), "quorum proved a credited deposit reversed");
        }
        Event::CustodyDepositRejected { receipt, reason } => {
            error!(alert = "custody_deposit_rejected", chain_ref = %receipt.reference(), ?reason, "custody transition refused");
        }
        // A finalised staking event the engine will not mirror leaves the engine's stake diverged
        // from the contract, and nothing re-examines it.
        Event::StakingRejected { account, amount, chain_ref, reason } => {
            error!(alert = "staking_rejected", %account, %amount, chain_ref, ?reason, "staking event not mirrored");
        }
        // A finalised registry event the engine will not mirror leaves the operator key diverged
        // from the registry, and stalls the staking mirror behind it.
        Event::ElectionRejected { chain_ref, reason } => {
            error!(alert = "election_rejected", chain_ref, "operator registry event not mirrored: {reason}");
        }
        // A credited turn whose key cannot sign leaves the key in effect: the turn's member cannot
        // operate it, and its incumbent earns nothing past its own turn.
        Event::TurnRefused { turn, candidate, reason, .. } => {
            warn!(alert = "turn_refused", turn, %candidate, "the schedule's turn keeps the key in effect: {reason}");
        }
        // A handover the operator's ML-DSA-65 key refuses keeps the key in effect: its member, candidate or key
        // cannot operate until a protocol version carries admin keys' ML-DSA-65 ids.
        Event::ElectionRefused { epoch, candidate, admin_key, reason } => {
            warn!(alert = "election_refused", epoch, %candidate, %admin_key, "an election keeps the key in effect: {reason}");
        }
        Event::InstallationRefused { candidate, admin_key, reason } => {
            warn!(alert = "installation_refused", %candidate, %admin_key, "an installation keeps the key in effect: {reason}");
        }
        Event::RotationRefused { admin_key, reason } => {
            warn!(alert = "rotation_refused", %admin_key, "a signed rotation keeps the key in effect: {reason}");
        }
        Event::TurnTakenRejected { reason } => {
            warn!(alert = "turn_take_refused", "this node's TurnTaken was refused: {reason}");
        }
        // A fault proven before the engine's penalty rules are in force cuts no share.
        Event::OperatorFaultRefused { member, turn, position, reason } => {
            warn!(alert = "operator_fault_refused", %member, turn, position, "a proven fault cuts nothing: {reason}");
        }
        // A passed proposal the rules refuse changes nothing: the members' vote did not take effect.
        Event::ProposalRefused { proposal, reason } => {
            warn!(alert = "proposal_refused", proposal, "a passed proposal changes nothing: {reason}");
        }
        Event::PricesRejected { market, reason } => {
            // The reason can carry a per-quote value, so it goes in the message, not the episode key.
            warn!(alert = "prices_rejected", market, "price update refused: {reason}");
        }
        Event::BadDebt { account, amount } => {
            warn!(alert = "bad_debt", %account, %amount, "loss beyond balance written off against the house");
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trusted_time::tests::logs::Logs;

    #[test]
    fn a_benchmark_with_no_rate_raises_a_critical_alert() {
        let (logs, _guard) = Logs::capture();
        BenchmarkAlerts::default().note(&Event::BenchmarkRateMissing { benchmark: "Sofr".into(), markets: vec![11] });
        assert_eq!(logs.critical("benchmark_rate_missing"), 1);
        assert_eq!(logs.count("benchmark=\"Sofr\""), 1);
    }

    #[test]
    fn corporate_action_failure_raises_a_critical_alert_with_its_identity() {
        let (logs, _guard) = Logs::capture();
        alert_on(&Event::CorporateActionFailed {
            id: "split-input".into(),
            market: 40,
            at: 2000,
            reason: "inexact ratio".into(),
        });
        assert_eq!(logs.critical("corporate_action_failed"), 1);
        assert_eq!(logs.count("action=\"split-input\""), 1);
    }

    #[test]
    fn a_refused_staking_mirror_raises_a_critical_alert() {
        let (logs, _guard) = Logs::capture();
        alert_on(&Event::StakingRejected {
            account: engine_core::types::AccountId([1; 20]),
            amount: engine_core::emissions::TokenUnits(5),
            chain_ref: "0xstake:0".into(),
            reason: engine_core::event::Reject::InsufficientStake,
        });
        assert_eq!(logs.critical("staking_rejected"), 1);
        assert_eq!(logs.count("chain_ref=\"0xstake:0\""), 1);
    }

    #[test]
    fn a_refused_registry_mirror_raises_a_critical_alert() {
        let (logs, _guard) = Logs::capture();
        alert_on(&Event::ElectionRejected { chain_ref: "0xelect:0".into(), reason: "rotation is off".into() });
        assert_eq!(logs.critical("election_rejected"), 1);
        assert_eq!(logs.count("chain_ref=\"0xelect:0\""), 1);
    }
}

#[cfg(test)]
mod benchmark_tests {
    use super::*;

    use std::sync::Arc;

    use engine_core::auth::ClientAuth;
    use engine_core::command::{AdminCommand, Command};
    use engine_core::protocol::ProtocolVersion;
    use tokio::sync::{broadcast, mpsc, watch};

    use crate::log::Manifest;
    use crate::sequencer::Sequencer;
    use crate::tee::EnclaveKey;
    use crate::test_support::{dev_config, scratch_dir, sequencer_config};
    use crate::trusted_time::tests::logs::Logs;

    #[test]
    fn stale_and_undated_rates_raise_critical_alerts_and_current_rates_resolve_them() {
        let (logs, _guard) = Logs::capture();
        let mut alerts = BenchmarkAlerts::default();
        alerts.note(&Event::BenchmarkRateMissing { benchmark: "SOFR".into(), markets: vec![1] });
        alerts.note(&Event::BenchmarkRateUndated { benchmark: "SOFR".into() });
        for _ in 0..3 {
            alerts.note(&observed("SOFR", true));
        }
        assert_eq!(logs.critical("benchmark_rate_missing"), 1);
        assert_eq!(logs.critical("benchmark_rate_undated"), 1);
        assert_eq!(logs.critical("benchmark_rate_stale"), 3);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_undated\""), 1);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_missing\""), 1);
        alerts.note(&observed("SOFR", false));
        alerts.note(&observed("SOFR", false));
        assert_eq!(logs.critical("benchmark_rate_stale"), 3);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_stale\""), 1);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_undated\""), 1);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_missing\""), 1);
        for _ in 0..2 {
            alerts.note(&observed("SOFR", true));
        }
        alerts.note(&observed("SOFR", false));
        assert_eq!(logs.critical("benchmark_rate_stale"), 5);
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_stale\""), 2);
    }

    #[test]
    fn repeated_healthy_benchmark_observations_resolve_each_condition_once() {
        let (logs, _guard) = Logs::capture();
        let mut alerts = BenchmarkAlerts::default();
        for benchmark in ["SOFR", "SONIA"] {
            for _ in 0..100 {
                alerts.note(&observed(benchmark, false));
            }
            assert_eq!(logs.count(&format!("benchmark=\"{benchmark}\"")), 3);
        }
        for condition in ["missing", "undated", "stale"] {
            assert_eq!(logs.count(&format!("alert_resolved=\"benchmark_rate_{condition}\"")), 2);
            assert_eq!(logs.critical(&format!("benchmark_rate_{condition}")), 0);
        }
        assert_eq!(alerts.tracked.len(), 2);
    }

    #[test]
    fn missing_and_undated_benchmark_firings_reopen_their_resolution() {
        let (logs, _guard) = Logs::capture();
        let mut alerts = BenchmarkAlerts::default();
        alerts.note(&observed("SOFR", false));
        for (event, name) in [
            (Event::BenchmarkRateMissing { benchmark: "SOFR".into(), markets: vec![1] }, "benchmark_rate_missing"),
            (Event::BenchmarkRateUndated { benchmark: "SOFR".into() }, "benchmark_rate_undated"),
        ] {
            for _ in 0..2 {
                alerts.note(&event);
                alerts.note(&event);
                alerts.note(&observed("SOFR", false));
                alerts.note(&observed("SOFR", false));
            }
            assert_eq!(logs.critical(name), 4);
            assert_eq!(logs.count(&format!("alert_resolved=\"{name}\"")), 3);
        }
        assert_eq!(logs.count("alert_resolved=\"benchmark_rate_stale\""), 1);
    }

    #[test]
    fn a_fresh_benchmark_tracker_resolves_unknown_conditions_once_again() {
        let (logs, _guard) = Logs::capture();
        for _ in 0..2 {
            let mut alerts = BenchmarkAlerts::default();
            for _ in 0..10 {
                alerts.note(&observed("SOFR", false));
            }
        }
        for condition in ["missing", "undated", "stale"] {
            assert_eq!(logs.count(&format!("alert_resolved=\"benchmark_rate_{condition}\"")), 2);
        }
    }

    #[test]
    fn accepted_market_changes_prune_benchmark_alerts_after_their_rollover_events() {
        const START: i64 = 1_792_504_800_000;
        let dir = scratch_dir("benchmark-alert-pruning");
        let (stream, _) = broadcast::channel(16);
        let (manifest, _) = watch::channel(Manifest::default());
        let (withdrawals, _) = mpsc::unbounded_channel();
        let mut seq =
            Sequencer::recover(sequencer_config(&dir, manifest), Arc::new(EnclaveKey::generate()), stream, withdrawals)
                .unwrap();
        let genesis = dev_config().genesis;
        let mut market = genesis.markets[0].clone();
        assert_eq!(market.financing.benchmark, "SOFR");
        for command in [
            AdminCommand::SetClientAuth(ClientAuth::Unsigned),
            AdminCommand::SetOperator(seq.operator),
            AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST },
            AdminCommand::SetParams(genesis.params),
            AdminCommand::UpsertMarket(market.clone()),
        ] {
            let events = seq.stamp(START, Command::Admin(command)).unwrap().expect("trusted time admits the stamp");
            assert!(events.contains(&Event::AdminApplied), "{events:?}");
        }
        let first = seq.engine.next_rollover().unwrap();
        seq.stamp(first + 1, Command::Tick).unwrap();
        assert_eq!(seq.benchmark_alerts.tracked["SOFR"].missing, Some(false));

        market.financing.benchmark = "SONIA".into();
        let second = seq.engine.next_rollover().unwrap();
        let events = seq
            .stamp(second + 1, Command::Admin(AdminCommand::UpsertMarket(market.clone())))
            .unwrap()
            .expect("trusted time admits the stamp");
        assert!(events.contains(&Event::AdminApplied), "{events:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::BenchmarkRateMissing { benchmark, .. } if benchmark == "SOFR"))
        );
        assert_eq!(seq.engine.markets()[&market.id].spec.financing.benchmark, "SONIA");
        assert!(seq.benchmark_alerts.tracked.is_empty(), "retired names must not be reinserted by old rollover events");

        let third = seq.engine.next_rollover().unwrap();
        seq.stamp(third + 1, Command::Tick).unwrap();
        assert_eq!(seq.benchmark_alerts.tracked.len(), 1);
        assert_eq!(seq.benchmark_alerts.tracked["SONIA"].missing, Some(false));
        market.financing.benchmark = "SOFR".into();
        let events = seq
            .stamp(third + 1, Command::Admin(AdminCommand::UpsertMarket(market)))
            .unwrap()
            .expect("trusted time admits the stamp");
        assert!(events.contains(&Event::AdminApplied), "{events:?}");
        assert!(seq.benchmark_alerts.tracked.is_empty());
        let fourth = seq.engine.next_rollover().unwrap();
        seq.stamp(fourth + 1, Command::Tick).unwrap();
        let returned = &seq.benchmark_alerts.tracked["SOFR"];
        assert_eq!(seq.benchmark_alerts.tracked.len(), 1);
        assert_eq!((returned.missing, returned.undated, returned.stale), (Some(false), None, None));
    }

    /// A current or stale observation for one rollover-local date.
    fn observed(benchmark: &str, stale: bool) -> Event {
        Event::BenchmarkRateObserved {
            benchmark: benchmark.into(),
            effective_date: if stale { "2026-10-20" } else { "2026-10-28" }.parse().unwrap(),
            rollover_date: "2026-10-28".parse().unwrap(),
            stale,
        }
    }
}
