//! Node metrics in Prometheus format. The registry belongs to the node: `main` builds one and hands
//! it to the sequencer, the monitor, and the alert router, and the operator listener serves it.
//! Counters and gauges are atomics. The histogram, and the first use of a label set, take a lock
//! that encoding also takes, so such a write can wait for a scrape to finish encoding that metric.
//! Labels name markets, venues, and reasons, never accounts.

use std::sync::atomic::AtomicU64;

mod archive;
pub(crate) mod latency;
mod listener;
mod reasons;
mod roots;
mod snapshot_archive;
mod storage;
use crate::metrics::reasons::{REJECT_KINDS, prices_reject_reason, reject_kind};
pub use archive::ArchiveMetrics;
pub use latency::{LATENCY_BUCKETS, LatencyMetrics};
pub use listener::router;
pub(crate) use listener::{alongside, bind};
pub use roots::RootMetrics;
pub use snapshot_archive::SnapshotArchiveMetrics;
pub use storage::{StorageMetrics, StoreLabel, VolumeLabel};

use engine_core::Fixed;
use engine_core::deposits::DepositReject;
use engine_core::event::Event;
use engine_core::types::MarketId;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;
/// Every reason a price rejection can have; see `prices_reject_reason`.
const PRICES_REJECT_REASONS: [&str; 7] = [
    "unknown_market",
    "malformed_quote",
    "quote_ahead",
    "market_closed",
    "contract_not_taken",
    "source_not_listed",
    "other",
];
/// Every custody receipt rejection reason; see `deposit_reject_kind`.
const DEPOSIT_REJECT_KINDS: [&str; 8] = [
    "protocol_not_active",
    "invalid_receipt",
    "invalid_amount",
    "arithmetic_overflow",
    "unknown_receipt",
    "conflicting_receipt",
    "settled_receipt",
    "invalid_receipt_event",
];
/// Every delivery outcome of an alert page.
const DELIVERY_OUTCOMES: [&str; 3] = ["sent", "failed", "dropped"];

/// A gauge holding a float: amounts, prices, and timestamps in seconds.
pub type FloatGauge = Gauge<f64, AtomicU64>;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct MarketLabel {
    pub market: MarketId,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct QuoteLabels {
    pub market: MarketId,
    pub venue: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RejectionLabels {
    /// The rejection event's type in the public log, such as `order_rejected`.
    pub event: &'static str,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct SeverityLabel {
    pub severity: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct DeliveryLabels {
    pub severity: &'static str,
    pub outcome: &'static str,
}

pub struct Metrics {
    registry: Registry,
    pub commands: Counter,
    pub trace_counted: Counter,
    pub full_replays: Counter,
    pub batch_seconds: Histogram,
    pub state_root: RootMetrics,
    pub latency: LatencyMetrics,
    pub archive: ArchiveMetrics,
    pub snapshot_archive: SnapshotArchiveMetrics,
    pub queue_depth: Gauge,
    pub prover_instances: Gauge,
    pub access_pending_deposits: Gauge,
    pub withdrawals_paused: Gauge,
    pub log_sync_held: Gauge,
    pub trace_horizon_stalled: Gauge,
    pub withdrawals_verdict_seq: Gauge,
    pub fills: Family<MarketLabel, Counter>,
    pub rejections: Family<RejectionLabels, Counter>,
    pub last_checkpoint_seconds: FloatGauge,
    pub checkpoint_relayer_balance_eth: FloatGauge,
    pub seed_relays: Counter,
    pub seed_relay_failures: Counter,
    pub seed_relayer_balance_eth: FloatGauge,
    pub seed_latest_turn: Gauge,
    pub house_nav: FloatGauge,
    pub house_gross_exposure: FloatGauge,
    pub house_net_exposure: Family<MarketLabel, FloatGauge>,
    pub market_open: Family<MarketLabel, Gauge>,
    pub market_priced: Family<MarketLabel, Gauge>,
    pub quote_timestamp_seconds: Family<QuoteLabels, FloatGauge>,
    pub alerts_dropped: Counter,
    pub alert_outbox_overflows: Counter,
    pub alert_deliveries: Family<DeliveryLabels, Counter>,
    pub alert_attempts_failed: Family<SeverityLabel, Counter>,
    pub alert_pages_pending: Family<SeverityLabel, Gauge>,
    pub alert_route_off: Family<SeverityLabel, Gauge>,
    pub tls_certificate_not_after: FloatGauge,
    pub tls_certificate_pending: Gauge,
    pub storage: StorageMetrics,
}

impl Metrics {
    /// A fresh registry with every node metric registered under the `engine_` prefix, and every
    /// rejection and delivery series a node can produce created at zero, so a rate counts its first
    /// event.
    pub fn new() -> Self {
        let mut metrics = Self {
            registry: Registry::with_prefix("engine"),
            commands: Counter::default(),
            trace_counted: Counter::default(),
            full_replays: Counter::default(),
            // 50µs to about 1.6s.
            batch_seconds: Histogram::new(exponential_buckets(0.000_05, 2.0, 16)),
            state_root: RootMetrics::default(),
            latency: LatencyMetrics::default(),
            archive: ArchiveMetrics::default(),
            snapshot_archive: SnapshotArchiveMetrics::default(),
            queue_depth: Gauge::default(),
            prover_instances: Gauge::default(),
            access_pending_deposits: Gauge::default(),
            withdrawals_paused: Gauge::default(),
            log_sync_held: Gauge::default(),
            trace_horizon_stalled: Gauge::default(),
            withdrawals_verdict_seq: Gauge::default(),
            fills: Family::default(),
            rejections: Family::default(),
            last_checkpoint_seconds: FloatGauge::default(),
            checkpoint_relayer_balance_eth: FloatGauge::default(),
            seed_relays: Counter::default(),
            seed_relay_failures: Counter::default(),
            seed_relayer_balance_eth: FloatGauge::default(),
            seed_latest_turn: Gauge::default(),
            house_nav: FloatGauge::default(),
            house_gross_exposure: FloatGauge::default(),
            house_net_exposure: Family::default(),
            market_open: Family::default(),
            market_priced: Family::default(),
            quote_timestamp_seconds: Family::default(),
            alerts_dropped: Counter::default(),
            alert_outbox_overflows: Counter::default(),
            alert_deliveries: Family::default(),
            alert_route_off: Family::default(),
            alert_attempts_failed: Family::default(),
            alert_pages_pending: Family::default(),
            tls_certificate_not_after: FloatGauge::default(),
            tls_certificate_pending: Gauge::default(),
            storage: StorageMetrics::default(),
        };
        let r = &mut metrics.registry;
        r.register(
            "alert_outbox_overflows",
            "Pages refused by durable outbox size bounds",
            metrics.alert_outbox_overflows.clone(),
        );
        r.register("commands", "Commands sequenced", metrics.commands.clone());
        r.register(
            "trace_counted",
            "Commands the engine counted unit by unit on a copy before applying them, as their bound could reach the \
             dispute's horizon; ordinary commands counted show the bound loosening as the state grows",
            metrics.trace_counted.clone(),
        );
        r.register(
            "full_replays",
            "Replays of the whole log this process ran: a start's recovery, a follower's replica, or a handover's check",
            metrics.full_replays.clone(),
        );
        r.register(
            "sequencer_batch_seconds",
            "Time from taking a batch's first request to its log flush and replies, for batches that sequence a command",
            metrics.batch_seconds.clone(),
        );
        r.register("sequencer_queue_depth", "Requests waiting for the sequencer", metrics.queue_depth.clone());
        r.register(
            "prover_instances",
            "Cloud prover instances that the replay dispute's prover started and has not deleted",
            metrics.prover_instances.clone(),
        );
        metrics.state_root.register(r);
        metrics.latency.register(r);
        metrics.archive.register(r);
        metrics.snapshot_archive.register(r);
        r.register(
            "access_pending_deposits",
            "Deposits awaiting automatic source screening retry",
            metrics.access_pending_deposits.clone(),
        );
        r.register(
            "log_sync_held",
            "1 while the oldest unsynced log batch has waited past the 5 s hold bound and the sequencer takes no \
             request; served from memory, so it reports a hold even while the disk keeps the alert outbox from \
             committing the page",
            metrics.log_sync_held.clone(),
        );
        r.register(
            "trace_horizon_stalled",
            "1 once a catch-up the dispute's horizon stops has halted sequencing, until the node restarts",
            metrics.trace_horizon_stalled.clone(),
        );
        r.register(
            "withdrawals_paused",
            "Whether the custody checkpoint gate pauses withdrawal approvals (1 paused, 0 healthy); paused until the \
             first reconciliation, while the finalized checkpoint's custody prefix is unproven, on a pending or \
             diverged comparison, and while the finalized vault pauses withdrawals or has no signer",
            metrics.withdrawals_paused.clone(),
        );
        r.register(
            "withdrawals_verdict_seq",
            "Sequence number of the finalized checkpoint behind the gate's latest collateral verdict",
            metrics.withdrawals_verdict_seq.clone(),
        );
        r.register("fills", "Fills, by market", metrics.fills.clone());
        r.register("rejections", "Rejection events, by event type and reason", metrics.rejections.clone());
        r.register(
            "last_checkpoint_timestamp_seconds",
            "Sequenced time of the command the last signed checkpoint covers",
            metrics.last_checkpoint_seconds.clone(),
        );
        r.register(
            "checkpoint_relayer_balance_eth",
            "The checkpoint relayer's balance in ether at a block the custody providers agree is final; set only \
             with [checkpoints.relayer_gas], after the first read",
            metrics.checkpoint_relayer_balance_eth.clone(),
        );
        r.register(
            "seed_relays",
            "Seed relays this node sent to Ethereum that the relay accepted",
            metrics.seed_relays.clone(),
        );
        r.register(
            "seed_relay_failures",
            "Seed relay attempts that failed, or whose seed had not reached Arbitrum by seed_relay.resend_after",
            metrics.seed_relay_failures.clone(),
        );
        r.register(
            "seed_relayer_balance_eth",
            "The seed relayer's balance in ether at a block the seed relay's providers agree is final",
            metrics.seed_relayer_balance_eth.clone(),
        );
        r.register(
            "seed_latest_turn",
            "The latest operator turn whose seed the seed receiver holds, of the final turn and the two after it",
            metrics.seed_latest_turn.clone(),
        );
        r.register("house_nav", "House cash minus clients' unrealised PnL", metrics.house_nav.clone());
        r.register(
            "house_gross_exposure",
            "Sum over markets of the house's absolute net notional, in USD",
            metrics.house_gross_exposure.clone(),
        );
        r.register(
            "house_net_exposure",
            "The house's signed net notional in USD, by market",
            metrics.house_net_exposure.clone(),
        );
        r.register("market_open", "1 while the market's session is open", metrics.market_open.clone());
        r.register(
            "market_priced",
            "1 while the market has a usable index at sequenced time",
            metrics.market_priced.clone(),
        );
        r.register(
            "quote_timestamp_seconds",
            "Venue timestamp of the newest quote the engine holds, by market and venue, for the venues this node feeds; \
             the node's start time for one that has not quoted",
            metrics.quote_timestamp_seconds.clone(),
        );
        r.register(
            "alerts_dropped",
            "Alert lines dropped because the router's queue was full",
            metrics.alerts_dropped.clone(),
        );
        r.register(
            "alert_deliveries",
            "Webhook posts of alert pages, by severity and outcome",
            metrics.alert_deliveries.clone(),
        );
        r.register(
            "alert_attempts_failed",
            "Webhook posts of alert pages that failed, each retry counted, by severity",
            metrics.alert_attempts_failed.clone(),
        );
        r.register(
            "alert_route_off",
            "1 while a severity's webhook names a delivered secret this start lacks, so its alerts are only logged",
            metrics.alert_route_off.clone(),
        );
        r.register(
            "alert_pages_pending",
            "Alert pages queued for, or being posted to, their webhook, by severity",
            metrics.alert_pages_pending.clone(),
        );
        r.register(
            "tls_certificate_not_after_seconds",
            "Expiry, in Unix seconds, of the CA certificate the API serves; 0 while it serves only its self-signed one",
            metrics.tls_certificate_not_after.clone(),
        );
        r.register(
            "tls_certificate_pending",
            "1 while [api.tls.acme] is set and the CA has issued no certificate yet; 0 otherwise",
            metrics.tls_certificate_pending.clone(),
        );
        metrics.storage.register(r);
        let typed = [
            "order_rejected",
            "multi_order_rejected",
            "withdrawal_rejected",
            "deposit_rejected",
            "staking_rejected",
            "sub_account_rejected",
            "transfer_rejected",
            "notes_rejected",
            "request_refused",
            "reissue_refused",
        ];
        let rejections = typed
            .iter()
            .flat_map(|event| REJECT_KINDS.map(|reason| (*event, reason)))
            .chain(DEPOSIT_REJECT_KINDS.map(|reason| ("custody_deposit_rejected", reason)))
            .chain(PRICES_REJECT_REASONS.map(|reason| ("prices_rejected", reason)))
            .chain([
                ("admin_rejected", "other"),
                ("corporate_action_failed", "other"),
                ("mirrored_input_refused", "other"),
                ("request_refused", "none"),
                ("reissue_refused", "none"),
            ]);
        rejections.for_each(|(event, reason)| {
            let _ = metrics.rejections.get_or_create(&RejectionLabels { event, reason });
        });
        for severity in ["critical", "warning"] {
            let _ = metrics.alert_attempts_failed.get_or_create(&SeverityLabel { severity });
            let _ = metrics.alert_pages_pending.get_or_create(&SeverityLabel { severity });
            for outcome in DELIVERY_OUTCOMES {
                let _ = metrics.alert_deliveries.get_or_create(&DeliveryLabels { severity, outcome });
            }
        }
        metrics
    }

    /// Counts fills and rejections among a command's events.
    pub fn record(&self, event: &Event) {
        let rejection = |event, reason| self.rejections.get_or_create(&RejectionLabels { event, reason }).inc();
        match event {
            Event::EligibilityRejected { reason, .. } => {
                rejection("eligibility_rejected", reject_kind(reason));
            }
            Event::DepositPending { .. } => {
                rejection("deposit_pending", "access");
            }
            Event::DepositHeld { .. } => {
                rejection("deposit_held", "access");
            }
            Event::Fill(fill) => {
                self.fills.get_or_create(&MarketLabel { market: fill.market }).inc();
            }
            Event::BinaryFilled(fill) => {
                self.fills.get_or_create(&MarketLabel { market: fill.market }).inc();
            }
            Event::OrderRejected { reason, .. } => {
                rejection("order_rejected", reject_kind(reason));
            }
            Event::MultiOrderRejected { reason, .. } => {
                rejection("multi_order_rejected", reject_kind(reason));
            }
            Event::WithdrawalRejected { reason, .. } => {
                rejection("withdrawal_rejected", reject_kind(reason));
            }
            Event::SessionKeyRejected { reason, .. } => {
                rejection("session_key_rejected", reject_kind(reason));
            }
            Event::DepositRejected { reason, .. } => {
                rejection("deposit_rejected", reject_kind(reason));
            }
            Event::StakingRejected { reason, .. } => {
                rejection("staking_rejected", reject_kind(reason));
            }
            Event::ElectionRejected { .. } => {
                rejection("election_rejected", "other");
            }
            Event::TurnRefused { .. } => {
                rejection("turn_refused", "other");
            }
            Event::ElectionRefused { .. } => {
                rejection("election_refused", "other");
            }
            Event::InstallationRefused { .. } => {
                rejection("installation_refused", "other");
            }
            Event::TurnTakenRejected { .. } => {
                rejection("turn_take_refused", "other");
            }
            Event::ProposalRefused { .. } => {
                rejection("proposal_refused", "other");
            }
            Event::OperatorFaultRefused { .. } => {
                rejection("operator_fault_refused", "other");
            }
            Event::MirroredInputRefused { .. } => {
                rejection("mirrored_input_refused", "other");
            }
            Event::CustodyDepositRejected { reason, .. } => {
                rejection("custody_deposit_rejected", deposit_reject_kind(reason));
            }
            Event::PricesRejected { reason, .. } => {
                rejection("prices_rejected", prices_reject_reason(reason));
            }
            Event::AdminRejected { .. } => {
                rejection("admin_rejected", "other");
            }
            Event::CorporateActionFailed { .. } => {
                rejection("corporate_action_failed", "other");
            }
            Event::SubAccountRejected(rejected) => {
                rejection("sub_account_rejected", reject_kind(&rejected.reason));
            }
            Event::TransferRejected(rejected) => {
                rejection("transfer_rejected", reject_kind(&rejected.reason));
            }
            Event::NotesRejected { reason, .. } => {
                rejection("notes_rejected", reject_kind(reason));
            }
            Event::RequestRefused { reason, .. } => {
                rejection("request_refused", reason.as_ref().map_or("none", reject_kind));
            }
            Event::ReissueRefused { reason, .. } => {
                rejection("reissue_refused", reason.as_ref().map_or("none", reject_kind));
            }
            _ => {}
        }
    }

    /// The registry in OpenMetrics text format.
    pub fn encode(&self) -> String {
        let mut text = String::new();
        // Writing into a `String` cannot fail.
        encode(&mut text, &self.registry).expect("metrics encode into a String");
        text
    }
}

/// A custody receipt rejection reason as the public log names it.
fn deposit_reject_kind(reason: &DepositReject) -> &'static str {
    match reason {
        DepositReject::ProtocolNotActive => "protocol_not_active",
        DepositReject::InvalidReceipt => "invalid_receipt",
        DepositReject::InvalidAmount => "invalid_amount",
        DepositReject::ArithmeticOverflow => "arithmetic_overflow",
        DepositReject::UnknownReceipt => "unknown_receipt",
        DepositReject::ConflictingReceipt => "conflicting_receipt",
        DepositReject::SettledReceipt => "settled_receipt",
        DepositReject::InvalidReceiptEvent => "invalid_receipt_event",
    }
}

/// A `Fixed` as a float, for display only.
pub fn to_f64(value: Fixed) -> f64 {
    value.raw() as f64 / Fixed::ONE.raw() as f64
}

#[cfg(test)]
mod tests;
