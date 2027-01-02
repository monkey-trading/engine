//! The sequencer's request loop: batches of requests, each written and synced before its replies go out, until every
//! sender is gone or an admitted handover stop ends it, then the drain's final checkpoint.

use engine_core::command::Command;
use engine_core::request_limits::{LOGGED_REISSUES, ReissueRequest};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::sequencer::{
    Batch, HandoverGate, MAX_BATCH, Query, Refused, Reissue, ReissueScreening, Request, SHUTDOWN_CAPTURE_WAIT,
    Sequencer,
};

impl Sequencer {
    /// Sequences requests until every sender is gone or an admitted handover stop ends the loop,
    /// then writes a final checkpoint. Each batch, of at most `MAX_BATCH` requests, is written and
    /// its data synced before its replies, stream messages, and mark reports go out; one that
    /// carries a sync request or a signed withdrawal also syncs the directory entry naming its
    /// segment. With `pipeline_log_syncs` the sync runs on its own thread while the next requests
    /// are sequenced, and batches are released in order as their syncs finish. Queries run on the
    /// sequencer's thread right after the batch is written, so they can see commands whose batch is
    /// still syncing: a view a client sees reads the stats worker's copy instead (`ApiState::read`). A command trusted time
    /// refuses is dropped with its reply, which the API answers as unavailable, as is any command
    /// after a `Freeze`, a detected log rollback. A handover's final
    /// checkpoint, once admitted, is written before the stop's reply and the loop ends, so what the
    /// handover hands over is never behind the last sequenced command.
    /// Error cases:
    /// - the log cannot be written or synced; the node stops rather than acknowledging undurable commands
    /// - the engine rejects a queued required command
    pub async fn run(mut self, mut rx: mpsc::Receiver<Request>) -> anyhow::Result<()> {
        let mut batch = Batch::default();
        let mut queries: Vec<Query> = Vec::new();
        self.refresh_log_check();
        self.start_root_worker()?;
        while let Some(first) = self.next_request(&mut rx).await? {
            let started = self.clock.instant();
            let mut sequenced = false;
            let (mut next, mut taken) = (Some(first), 0);
            let mut handover_stop = None;
            while let Some(req) = next.take() {
                taken += 1;
                match req {
                    Request::Submit { cmd, reply } => {
                        let events = self.sequence(cmd)?;
                        sequenced |= events.is_some();
                        if let (Some(events), Some(reply)) = (events, reply) {
                            batch.replies.push((reply, events.to_vec()));
                        }
                    }
                    Request::Refuse { record, reply } => {
                        if let Some(stamped) = self.sequence(Command::RefusedRequest(record))? {
                            let answer = stamped.refused();
                            // A record past the allowance logs nothing, so it adds no batch to the latency metric.
                            sequenced |= !matches!(answer, Refused::Past { .. });
                            batch.later.push(Box::new(move || _ = reply.send(answer)));
                        }
                    }
                    Request::Quote { cmd, not_after, received, origin } => {
                        sequenced |= self.sequence_quote(cmd, (not_after, received), &origin)?.is_some()
                    }
                    Request::Query(q) => queries.push(q),
                    Request::PrefixAt { seq, reply } => _ = reply.send(self.prefixes.prefix_at(seq)),
                    Request::LogChecked { head, candidate, release, reply } => {
                        _ = reply.send(self.log_checked(head, (candidate, release)))
                    }
                    Request::HouseState(reply) => self.house.wait(reply),
                    Request::TimeSample(sample) => self.take_sample(sample)?,
                    Request::Sync(reply) => batch.syncs.push(reply),
                    Request::WatchBenchmarkSchedule(reply) => batch.watches.push(reply),
                    Request::ReissueWithdrawal { account, nonce, replaces, screening, reply } => {
                        let answer = match screening {
                            // The API may admit a request while the log runs `V127`, and the log may reach `V128`
                            // before the request arrives here. The sequencer then logs the request under `V128`.
                            Some(ReissueScreening { evidence, .. })
                                if self.engine.protocol_version() >= LOGGED_REISSUES =>
                            {
                                let request = ReissueRequest { account, nonce, replaces_expires_at: replaces };
                                self.log_reissue(request, Some(evidence))?
                            }
                            screening => self.request_reissue(account, nonce, replaces, screening.as_ref()),
                        };
                        sequenced |= matches!(answer, Reissue::Logged(_));
                        batch.later.push(Box::new(move || _ = reply.send(answer)));
                    }
                    // Each answer goes out once the batch is synced, so it names nothing that a crash could take back.
                    Request::ReissueView { request, now, reply } => {
                        let answer = self.reissue_view(&request, now);
                        batch.later.push(Box::new(move || _ = reply.send(answer)));
                    }
                    Request::LogReissue { request, evidence, reply } => {
                        let answer = self.log_reissue(request, evidence)?;
                        // A request that logged nothing adds no batch to the latency metric.
                        sequenced |= matches!(answer, Reissue::Logged(_));
                        batch.later.push(Box::new(move || _ = reply.send(answer)));
                    }
                    Request::AccountPayouts { account, after, limit, reply } => {
                        let answer = self.account_payouts(account, after, limit);
                        batch.later.push(Box::new(move || _ = reply.send(answer)));
                    }
                    read @ (Request::AccountProof { .. }
                    | Request::ExitProof { .. }
                    | Request::EntitlementClaim { .. }
                    | Request::DistributionClaim { .. }) => self.forward_read(read)?,
                    Request::CheckpointStatus { posted, latest, health, lifecycle } => {
                        if let Some(latest) = latest {
                            self.roots.worker.accept(latest)?;
                        }
                        self.custody_status(posted, health, lifecycle)?;
                    }
                    Request::CheckpointTimes(times) => self.checkpoint_times(times)?,
                    Request::CheckpointSuperseded { checkpoint, signer } => {
                        self.checkpoint_superseded(&checkpoint, signer)?;
                    }
                    Request::RootWake => self.root_wake()?,
                    Request::JournalWake => self.journal_wake()?,
                    Request::FinalCheckpoint(reply) => {
                        // Stopping for a handover is the checkpoint gate's call: refused, the node
                        // goes on sequencing; admitted, nothing after this request sequences and the
                        // loop ends once the final checkpoint is durable.
                        match self.handover_checkpoint()? {
                            HandoverGate::Admitted => handover_stop = Some(reply),
                            HandoverGate::Waiting => self.park_handover(reply),
                            HandoverGate::Refused(reason) => _ = reply.send(Err(reason)),
                        }
                    }
                    // The poster latched the freeze before sending this; nothing queued behind the
                    // detection is stamped, and the drain writes no final checkpoint.
                    Request::Freeze => {}
                }
                if taken < MAX_BATCH && handover_stop.is_none() {
                    next = self.next_queued(&mut rx);
                }
            }
            // A command, custody evidence or a reissue request can change the turn in effect or the
            // approvals waiting for a signature, and so the check due.
            self.refresh_log_check();
            self.retry_waiting_checkpoints()?;
            handover_stop = handover_stop.or_else(|| self.admitted_handover());
            batch.timing = sequenced.then_some(started);
            if let Some(release) = self.stage_or_hold(std::mem::take(&mut batch))? {
                self.submit(release)?;
            }
            self.root_batch_end()?;
            queries.drain(..).for_each(|q| q(&self.engine));
            self.metrics.latency.busy(self.clock.instant().saturating_duration_since(started));
            if handover_stop.is_some() {
                self.settle_async().await?;
            }
            // `seal_handover_tail` answers a failed seal as the stop's refusal: sequencing goes on.
            if self.seal_handover_tail(handover_stop) {
                break;
            }
        }
        self.settle_async().await?;
        // A frozen sequencer — a detected log rollback — writes no final checkpoint: what it would
        // attest is exactly what must not stand as healthy history.
        if !self.frozen() && (self.last_checkpoint != self.engine.last_seq() || self.captures.uncaptured.is_some()) {
            let final_checkpoint = self.last_checkpoint != self.engine.last_seq();
            if let Some(endpoint) = self.sealing.clone()
                && tokio::time::timeout(SHUTDOWN_CAPTURE_WAIT, endpoint.idle()).await.is_err()
            {
                endpoint.write_alert.failed(|| {
                    warn!(
                        alert = "snapshot_write_failed",
                        "the shutdown checkpoint is not cached: a capture is still in flight"
                    )
                });
            }
            if final_checkpoint {
                self.capture_next_checkpoint();
                self.checkpoint()?;
                if self.checkpoint_waits.is_some() {
                    info!(
                        seq = ?self.engine.last_seq(),
                        "no final checkpoint at shutdown: no member of the turn's set has confirmed holding its seq"
                    );
                }
            } else if let Some(deferred) = self.captures.uncaptured.take() {
                // The last command's checkpoint was not due or found a capture in flight; history
                // accepts a capture of the checkpoint it has just indexed. Its seal is collected like
                // any checkpoint's.
                self.capture(deferred)?;
                self.maintain_catalog();
            }
        }
        self.seal_log_end()?;
        self.flush()?;
        info!(seq = ?self.engine.last_seq(), "sequencer drained");
        Ok(())
    }
}
