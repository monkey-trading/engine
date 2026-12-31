//! How a start ends: supervising what it started until one task stops or a signal or handover arrives, then
//! draining the sequencer and finishing history, and answering a successor's handover.

use std::sync::Arc;

use anyhow::Context;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use super::member::{Ended, Handed};
use super::shutdown::{Supervised, answer_then_finish_history, handed_over, sequencer_outcome, supervise};
use super::{KeyStart, SHUTDOWN_GRACE, liveness};
use crate::alerts::Routing;
use crate::config::NodeConfig;
use crate::handover::{DrainReply, Published};
use crate::liveness::Released;
use crate::sequencer::Request;
use crate::tee::sealing::KeyStore;
use crate::trusted_time::TrustedClock;

/// What a start hands the supervision that ends it: the tasks it spawned and what it watches for a handover.
pub(super) struct Running {
    pub supervised: Supervised,
    pub drain_rx: mpsc::Receiver<DrainReply>,
    pub handover_stop_tx: mpsc::Sender<Request>,
    pub replacement: Option<watch::Receiver<bool>>,
    pub history_stopper: Option<crate::history::runtime::Stopper>,
    pub handover_clock: TrustedClock,
    pub released: Option<watch::Receiver<Released>>,
    pub store: Option<Arc<KeyStore>>,
    pub published: Published,
    /// The run's log as handed to the availability responder, which the end of the run takes back.
    pub answering: Option<crate::availability::HandedLog>,
}

/// Supervises `running` until it ends, then drains the sequencer and reports how the start ended; a confirmed handover
/// seals the ML-DSA key it gave away with the standby keys `start` opens (`member::standby::handed::seal_handed`).
/// Error cases:
/// - the sequencer does not drain in time or stopped with an error, or a handover's successor fails to confirm
pub(super) async fn wind_down(
    cfg: &NodeConfig,
    start: &KeyStart,
    routing: &mut Routing,
    running: Running,
) -> anyhow::Result<Ended> {
    let Running {
        supervised,
        mut drain_rx,
        handover_stop_tx,
        replacement,
        history_stopper,
        handover_clock,
        released,
        store,
        published,
        answering,
    } = running;
    // The responder answers from the run's log until the run has wound down, when this drops.
    let _answering = answering;
    let mut supervised = supervise(supervised, routing, (&mut drain_rx, &handover_stop_tx), replacement).await;
    // The sequencer's drain waits for every request sender to drop: this one is spent.
    drop(handover_stop_tx);
    // Stopping the other tasks drops every sender, so the sequencer drains and checkpoints.
    supervised.tasks.shutdown().await;
    let drained =
        timeout(SHUTDOWN_GRACE, &mut supervised.sequencer.outcome).await.context("sequencer did not drain in time")?;
    sequencer_outcome(drained)?;
    let history = (!supervised.history_finished).then_some(supervised.history_task);
    let handing_over =
        answer_then_finish_history(supervised.handing_over, || published.final_head(), history, history_stopper).await;
    let outcome = supervised.outcome;
    let gave = Handed::of(store.as_deref(), handover_clock.reached_ms(), released.map(|last| last.borrow().head));
    match handing_over {
        true => {
            let gave = handed_over(supervised.handover, gave).await?;
            liveness::forget(cfg, store.as_deref());
            // A restart, as of a node that exits now, holds the key again from this record alone.
            crate::node::member::standby::handed::seal_handed(cfg, start, &gave).await;
            Ok(Ended::HandedOver(gave))
        }
        false if supervised.replaced => outcome.map(|()| Ended::Replaced(gave)),
        false => outcome.map(|()| Ended::Stopped),
    }
}
