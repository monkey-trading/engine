//! On-chain log-head commitments (#541). The enclave signs its newest released `(seq, link)` —
//! the cumulative command-prefix digest after the log's last command — and a relayer posts it to
//! the LogHeads companion contract, chained to the last head a quorum read confirmed on chain. A
//! node restarting from a log the posted head does not hold refuses to start, naming the range, so
//! a host that truncates the log cannot resume the node unnoticed past the posting interval plus
//! inclusion. A detected rollback at runtime freezes sequencing. Head reads go through the custody
//! RPC quorum at a strict-majority latest block; the single posting endpoint is the operator's.

pub(crate) mod prefix;
mod read;
pub(crate) use read::PostedHeads;
mod rollback;
pub(crate) use rollback::check_rollback;
mod rpc;
pub(crate) use rpc::StartupHeads;
#[cfg(test)]
pub(crate) use rpc::{HeadsRpc, posted, startup_heads};
mod chain;
pub(crate) mod setup;
mod submission;
#[cfg(test)]
mod tests;
pub(crate) use chain::{HeadsChain, PostOutcome};
mod hybrid;
use hybrid::{sign_v1, sign_v2};
pub(crate) mod pq;
pub(crate) use hybrid::{hybrid_head_digest, pq_bytes, pq_hash, verify as verify_head_pair};
pub(crate) mod v2;
pub(crate) use v2::{HEAD_GAS_FLOOR, HeadV2, Heartbeat, Hold, SignedHead, TurnHeads, is_v2_head_call};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use alloy::primitives::B256;
use anyhow::bail;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, interval, interval_at};
use tracing::{error, info, warn};

use crate::log::CheckpointDomain;
use crate::sequencer::Request;
use crate::tee::EnclaveKey;

/// With the v2 heartbeat's inputs, as wherever the liveness rule runs, the longest between the poster's
/// reads, each reading whether a turn names the operator, beside its reads from each turn's boundary
/// (`v2::BoundaryReads`), which find a new turn at its start. In a turn it reads the turn before each post.
const TURN_READ_EVERY: Duration = Duration::from_secs(30);

/// A rollback freeze latch shared between the log-head poster and the sequencer. The poster sets
/// it the moment it detects a rollback, before its `Freeze` request dequeues behind work already
/// queued, so nothing is stamped after the detection — the ordinary request queue cannot delay it.
#[derive(Clone, Debug, Default)]
pub(crate) struct FreezeLatch(Arc<AtomicBool>);

impl FreezeLatch {
    /// Latches sequencing frozen: everything queued behind the detection is refused.
    pub(crate) fn freeze(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether a rollback froze sequencing.
    pub(crate) fn frozen(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What the sequencer hands the on-chain head poster: the released-head watch and the rollback
/// freeze latch the poster shares with it, so the poster's detection refuses what is queued at
/// once, before its `Freeze` request travels the ordinary queue.
pub(crate) struct Publisher {
    pub tx: watch::Sender<Head>,
    pub freeze: FreezeLatch,
    /// The released head with the stamp at it, which the liveness rule matches confirmations against.
    pub released: watch::Sender<crate::liveness::Released>,
    /// What the sequencer is held by, which a v2 head is signed under.
    pub hold: watch::Sender<Hold>,
    /// The liveness gate the sequencer admits commands through: open unless the rule runs.
    pub gate: crate::liveness::Gate,
}

impl Publisher {
    /// A publish end over `tx` and `freeze`, with no liveness rule.
    #[cfg(test)]
    pub(crate) fn for_test(tx: watch::Sender<Head>, freeze: FreezeLatch) -> Self {
        Self {
            tx,
            freeze,
            released: watch::channel(Default::default()).0,
            hold: watch::channel(Hold::Live).0,
            gate: Default::default(),
        }
    }
}

/// The newest released log head: the seq of the last durable entry and the cumulative
/// command-prefix digest after it — a running hash over every command's sealed bytes that
/// checkpoints do not reset, so a posted head commits to the whole history. The default is never
/// posted: seq 0 is the unattested empty log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub seq: u64,
    pub link: B256,
}

/// Posts the newest released head at the configured interval and freezes sequencing on a rollback.
pub(crate) struct Poster<R> {
    pub chain: R,
    pub key: Arc<EnclaveKey>,
    pub domain: CheckpointDomain,
    pub interval: Duration,
    /// How often it reads the posted head back outside a turn: `[log_heads] read_interval`, at most
    /// `interval`.
    pub retry: Duration,
    /// Set the moment a rollback is detected, before the `Freeze` request dequeues.
    pub freeze: FreezeLatch,
    /// The startup-quorum-authenticated posted head and the epoch it was read under: the seed for
    /// the poster's per-epoch confirmed head — the parent the first post after a restart names.
    pub confirmed: Option<(u64, Head)>,
    /// Whether `confirmed` is the head startup checked the log against, which the poster then takes as
    /// one this log holds. A forged current head, which startup passed over for the epoch's verified
    /// head, is only the parent the first post names: it is no evidence, and no head to stand on.
    pub confirmed_checked: bool,
    /// The seq of the head startup checked the log against (0 with none posted), and its command's
    /// stamp, or, with none posted, the vault-finalized checkpoint's: the stall alarm's starting
    /// point, so a restart neither counts that head as an advance nor resets the time since it.
    pub anchored: Option<(u64, Option<engine_core::types::Millis>)>,
    /// Trusted time, which the stall alarm measures the time since the anchored command against;
    /// `None` measures this process's time only.
    pub trusted: Option<crate::trusted_time::TrustedClock>,
    /// Each command's cumulative prefix from the authenticated replay, the highest seqs kept:
    /// evidence that this log holds an on-chain head. `setup` seeds it from the replayed log; the
    /// poster records every released head into it.
    pub prefix_ring: crate::log::PrefixRing,
    /// Posting intervals without the on-chain head advancing, past which the stall alert fires:
    /// 3, or 2 under rotation, where a successor checks the tail's head against the posted one.
    pub stall_intervals: u32,
    /// The v2 heartbeat's inputs, with rotation on.
    pub heartbeat: Option<Heartbeat>,
}

impl<R: HeadsChain> Poster<R> {
    /// Records each released head as it changes, and reads the chain on the retry timer, or, if that is
    /// sooner, every `TURN_READ_EVERY` with the heartbeat's inputs and at least every sixth of the heartbeat
    /// interval while a turn names the operator, and from each turn's boundary while none does or a turn it
    /// found has had no head yet; posts at most once per interval, or per half heartbeat interval in a turn, its
    /// v2 heads paced apart from its v1 heads, once the head moves. A rollback — an on-chain head past this
    /// node's released head, or one naming another prefix at a seq this node retains — logs Critical
    /// `log_rollback` naming it, freezes the sequencer, and returns, which stops the node.
    /// Error cases:
    /// - a rollback is detected (the alert names the range)
    pub(crate) async fn run(
        self,
        mut released: watch::Receiver<Head>,
        sequencer: mpsc::Sender<Request>,
    ) -> anyhow::Result<()> {
        // With the heartbeat's inputs, no read has yet shown whether a turn names the operator.
        let mut retry = interval(self.heartbeat.as_ref().map_or(self.retry, |_| self.retry.min(TURN_READ_EVERY)));
        retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // Gates posts, not reads: a moved head posts once the interval since the last send has
        // passed. The gate advances on every send attempt, before the result: a lost response still paced the
        // relayer, and the read-back confirms inclusion on later ticks.
        let mut posted_at: Option<tokio::time::Instant> = None;
        // When this process first sent a post: the carried stall time counts from one posting
        // interval after it, the bound the post had to be included in.
        let mut first_post: Option<tokio::time::Instant> = None;
        // Anchoring progress: the last time a quorum read observed the on-chain head advance, and,
        // until one does, trusted time since startup's anchor was stamped — the checked head's,
        // which neither a restart nor a log cut back to it resets, or, with no head posted, the
        // newest finalized checkpoint's. That carried time counts once this process's
        // first post has had a posting interval to be included, so a restart after a long stop
        // does not page before its first post lands. Past `stall_intervals` intervals with a newer
        // released head, the stall alert fires once per episode. Acceptance proves no inclusion, so it
        // never moves this clock.
        let mut progressed_at = tokio::time::Instant::now();
        let (mut on_chain_seq, mut anchor_ts) = self.anchored.unwrap_or_default();
        let mut stalled = false;
        // The last quorum-confirmed head of the current epoch: what the next post extends. Seeded
        // from the startup-authenticated posted head; a read adopts a head only when its link is
        // the cumulative prefix this log holds at its seq. A same-key fork signs correctly too, so
        // the key proves nothing here: a mismatch freezes, and no evidence keeps the parent.
        let (mut confirmed, mut confirmed_epoch) =
            self.confirmed.map_or((None, 0), |(epoch, head)| (Some(head), epoch));
        // The retained ancestry, two bounded sets of this log's (seq, prefix) pairs. The anchors
        // are the heads a reorg or a late inclusion can put on chain as ours: the
        // startup-authenticated head and every head this process signs. The released ring is
        // seeded from the replay and extended with every released head, so it also covers a head
        // the previous process signed shortly before it stopped.
        let mut anchors = crate::log::PrefixRing::default();
        if let Some(startup) = confirmed.filter(|_| self.confirmed_checked) {
            anchors.record(startup.seq, startup.link);
        }
        let mut released_ring = self.prefix_ring;
        // Whether the no-evidence warning for the currently observed head has been logged.
        let mut unfamiliar = false;
        // The forged on-chain head last reported, if any (`pq::Checks`).
        let mut checks = pq::Checks::default();
        // Transport failure episodes: each warns once and resolves on the next success, with the
        // changing seqs in the message so the episode key stays stable.
        let mut read_failed = false;
        // Whether the read episode holds a failed turn read, which only a turn read that goes through ends.
        let mut turn_failed = false;
        let mut post_failed = false;
        // The v2 heartbeat's state: the assignment whose keys this enclave holds, once a read shows
        // it, and the newest signing time of a head it signed.
        let mut bound: Option<v2::Assignment> = None;
        let mut last_signed = 0_u64;
        // The last read of the turn naming the operator, and when it was made: read again at least
        // every `TURN_READ_EVERY`, and before each post.
        let mut turn: Option<TurnHeads> = None;
        let mut turn_read: Option<tokio::time::Instant> = None;
        // The reads from each turn's boundary, made while no turn names the operator and until the first head of
        // a turn they found goes out (`first_head_due`).
        let trusted = self.heartbeat.as_ref().map(|heartbeat| &heartbeat.trusted);
        let (mut boundary, mut first_head_due) = (v2::BoundaryReads::default(), false);
        // When the last v2 head was sent, which alone paces the next: a v1 head sent just before a turn's start
        // holds none back by this pace, only at the relayer until its send lands (`PostOutcome::Waiting`).
        let mut posted_v2_at: Option<tokio::time::Instant> = None;
        loop {
            // A release only extends the evidence; reads run on the retry cadence, whatever the
            // release rate, so the poster never adds more than one quorum read per tick to the
            // custody providers' load.
            // Paces count from each read's tick, so a slow read does not push the next post a tick later.
            let mut at_boundary = false;
            let tick = tokio::select! {
                // Not before the first release, as on an empty log: a tick then would push the first read a period on.
                tick = retry.tick(), if released.borrow().seq != 0 => Some(tick),
                changed = released.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    None
                }
                tick = boundary.next(trusted), if turn.is_none() || first_head_due => {
                    at_boundary = true;
                    Some(tick)
                }
            };
            let head = *released.borrow();
            if head.seq == 0 {
                continue;
            }
            released_ring.record(head.seq, head.link);
            let Some(tick) = tick else { continue };
            let (epoch, on_chain) = match self.chain.posted().await {
                Ok(posted) => posted,
                Err(cause) => {
                    warn!(alert = "log_head_read_failed", "reading the posted log head failed: {cause:#}");
                    read_failed = true;
                    continue;
                }
            };
            if epoch != confirmed_epoch {
                // A signer rotation starts a new chain: the epoch's first post names no parent.
                // The retained ancestry stays: a cumulative prefix commits to log history, not to
                // a signer epoch.
                confirmed_epoch = epoch;
                confirmed = None;
            }
            checks.read(epoch, on_chain);
            if on_chain.is_none() {
                checks.stands(epoch);
            }
            if let Some(posted) = on_chain {
                if posted.seq > on_chain_seq {
                    on_chain_seq = posted.seq;
                    (progressed_at, anchor_ts) = (tokio::time::Instant::now(), None);
                    if std::mem::take(&mut stalled) {
                        info!(alert_resolved = "log_head_stalled", "the on-chain log head advanced");
                    }
                }
                // A head runs ahead of this log, or names another prefix below: only one this enclave's key signed,
                // its ML-DSA half verified, freezes; a forged one is reported and acted on in no way.
                let (ahead, key) = (posted.seq > head.seq, self.key.pq_public_key());
                if ahead && !checks.freezes_on(&self.chain, key, (epoch, posted), (&mut read_failed, turn_failed)).await
                {
                    continue;
                }
                if posted.seq > head.seq {
                    error!(
                        alert = "log_rollback",
                        posted_seq = posted.seq,
                        posted_link = %posted.link,
                        our_seq = head.seq,
                        "the on-chain log head runs ahead of this node over seqs {}..={}: rollback or a \
                         second copy on this key; sequencing frozen",
                        head.seq + 1,
                        posted.seq
                    );
                    self.freeze.freeze();
                    let _ = sequencer.send(Request::Freeze).await;
                    bail!("on-chain log head at seq {} overtakes this log at seq {}", posted.seq, head.seq);
                }
                match anchors.prefix_at(posted.seq).or_else(|| released_ring.prefix_at(posted.seq)) {
                    Some(expected) if expected == posted.link => {
                        unfamiliar = false;
                        checks.stands(epoch);
                        // The chain holds a head this log holds: the next post extends it,
                        // whether the read advanced past the confirmed head or a same-epoch reorg
                        // (reads are at `latest`) restored an ancestor.
                        confirmed = Some(posted);
                    }
                    Some(_)
                        if !checks
                            .freezes_on(&self.chain, key, (epoch, posted), (&mut read_failed, turn_failed))
                            .await =>
                    {
                        continue;
                    }
                    Some(expected) => {
                        error!(
                            alert = "log_rollback",
                            seq = posted.seq,
                            posted_link = %posted.link,
                            our_link = %expected,
                            "the on-chain log head at seq {} names a cumulative prefix this log does \
                             not hold: a second copy on this key sequenced a fork; sequencing frozen",
                            posted.seq
                        );
                        self.freeze.freeze();
                        let _ = sequencer.send(Request::Freeze).await;
                        bail!("on-chain log head at seq {} names a prefix foreign to this log", posted.seq);
                    }
                    None => {
                        // No retained evidence at this seq: keep the current parent. The stale
                        // parent fails the contract's chaining rule and the stall alarm names
                        // the halt; a restart checks the posted head against the whole log.
                        if !unfamiliar {
                            unfamiliar = true;
                            warn!(seq = posted.seq, link = %posted.link, "the on-chain log head names a \
                                seq this node retains no prefix for: keeping the current parent until a \
                                restart checks it against the whole log");
                        }
                    }
                }
            } else if confirmed.is_some() {
                // The epoch reads empty: a reorg removed even the confirmed head. The next post
                // goes parentless under the first-post rule.
                confirmed = None;
            }
            // While a turn names the operator, the head is the heartbeat: it goes out twice per heartbeat
            // interval, as v2.
            let pace = turn.map_or(self.interval, |turn| v2::cadence(turn.interval, self.retry).1);
            let last_post = turn.map_or(posted_at, |_| posted_v2_at);
            let due = last_post.is_none_or(|at| tick.saturating_duration_since(at) >= pace);
            let turn_due = turn_read.is_none_or(|at| tick.saturating_duration_since(at) >= TURN_READ_EVERY);
            if self.heartbeat.is_some() && (due || turn_due || at_boundary) {
                match self.chain.turn().await {
                    // A turn found anew waits for its first head; boundary reads leave the turn reads' cadence alone.
                    Ok(read) => {
                        turn_failed = false;
                        first_head_due |= turn.is_none() && read.is_some();
                        (turn, turn_read) = (read, if at_boundary { turn_read } else { Some(tick) });
                    }
                    Err(cause) => {
                        warn!(alert = "log_head_read_failed", "reading the turn naming the operator failed: {cause:#}");
                        (read_failed, turn_failed) = (true, true);
                        continue;
                    }
                }
            }
            if std::mem::take(&mut read_failed) {
                info!(alert_resolved = "log_head_read_failed", "reading the posted log head recovered");
            }
            // A post waits for a read tick: while a turn names the operator a whole number of them makes half
            // its interval, so heads go out every half interval whatever the checkpoint retry, and at the
            // first tick after a slow read or send that skipped the tick a post was due at.
            let rotating = self.heartbeat.as_ref().map_or(self.retry, |_| TURN_READ_EVERY);
            let reads = turn.map_or(self.retry.min(rotating), |turn| v2::cadence(turn.interval, self.retry).0);
            if retry.period() != reads {
                retry = interval_at(tokio::time::Instant::now() + reads, reads);
                retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
            }
            let pace = turn.map_or(self.interval, |turn| v2::cadence(turn.interval, self.retry).1);
            let carried = first_post.is_some_and(|at| at.elapsed() >= pace);
            let since_anchor =
                anchor_ts.filter(|_| carried).zip(self.trusted.as_ref().and_then(|clock| clock.now_ms()));
            let since_anchor = since_anchor.map_or(0, |(at, now)| u64::try_from(now.saturating_sub(at)).unwrap_or(0));
            let unanchored = progressed_at.elapsed().max(Duration::from_millis(since_anchor));
            let stall_after = pace.saturating_mul(self.stall_intervals);
            if !stalled && head.seq > on_chain_seq && unanchored > stall_after {
                stalled = true;
                warn!(
                    alert = "log_head_stalled",
                    "the on-chain log head has not advanced past seq {on_chain_seq} for over {:?} while \
                     this node released seq {}: the pending send may be dropped and is reconciled on \
                     the next attempt",
                    stall_after,
                    head.seq
                );
            }
            // The contract holds no head at or past ours: post ours if the interval since the last
            // send of its version allows. A failed send still paced the gate; the read-back confirms inclusion.
            if turn.map_or(posted_at, |_| posted_v2_at).is_some_and(|at| tick.saturating_duration_since(at) < pace) {
                continue;
            }
            if let (Some(turn), Some(heartbeat)) = (turn, &self.heartbeat) {
                let keys = heartbeat.keys.as_ref().map(|read| read());
                bound = v2::Assignment::held(&turn, keys).or(bound);
                let inputs = v2::Inputs {
                    signing: *heartbeat.signing.borrow(),
                    tip: *heartbeat.released.borrow(),
                    hold: *heartbeat.hold.borrow(),
                    parent: confirmed,
                    reached: heartbeat.trusted.reached_ms(),
                    last_signed,
                    epoch,
                };
                // Nor, through a hold, while the start check has not passed: such a node stays stopped.
                // Nor, as checkpoints wait, at a confirmation or a tip past its own boundary from which
                // another set may apply, whatever set this poster's own read names or a later read renewed.
                let lapsed = !heartbeat.gate.before(inputs.signing.until());
                if !heartbeat.gate.signs() || !heartbeat.gate.start_checked() || lapsed {
                    continue;
                }
                let Some(next) = v2::next(&turn, bound, keys, inputs) else { continue };
                anchors.record(next.head.seq, next.head.link);
                let signature = match sign_v2(&self.key, &next, self.domain, epoch) {
                    Ok(signature) => signature,
                    Err(cause) => {
                        post_failed = true;
                        warn!(alert = "log_head_post_failed", "signing the log head failed: {cause:#}");
                        continue;
                    }
                };
                last_signed = last_signed.max(next.signed_at);
                let (paced_v2, first_head) = (posted_v2_at, first_head_due);
                (posted_at, posted_v2_at, first_head_due) = (Some(tick), Some(tick), false);
                first_post = first_post.or(posted_at);
                if at_boundary {
                    // A turn's first head was tried between read ticks: the next ones count from this attempt.
                    retry = interval_at(tick + retry.period(), retry.period());
                    retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
                }
                let signed = SignedHead {
                    epoch,
                    head: next,
                    signature: signature.ecdsa.clone(),
                    pq_signature: signature.pq.clone(),
                };
                heartbeat.signed.send_replace(Some(signed));
                match self.chain.post_v2(epoch, &next, &signature).await {
                    Ok(PostOutcome::Accepted) => {
                        if std::mem::take(&mut post_failed) {
                            info!(alert_resolved = "log_head_post_failed", "posting the log head recovered");
                        }
                    }
                    // Nothing went out, as behind a pending v1 send: the next read, from the boundary or on a read
                    // tick, tries the turn's first head again.
                    Ok(PostOutcome::Waiting) if first_head => (posted_v2_at, first_head_due) = (paced_v2, true),
                    Ok(PostOutcome::Waiting) => {}
                    Err(cause) => {
                        post_failed = true;
                        warn!(alert = "log_head_post_failed", "posting the log head failed: {cause:#}")
                    }
                }
                continue;
            }
            if confirmed == Some(head) {
                // A head cannot extend itself: the chain either holds it (handled above) or a
                // reorg replaced it with a head this node retains no evidence for — the stall,
                // not a self-parent post.
                continue;
            }
            // Signed, the head can land whatever the send's outcome — a lost response, a write
            // that outran its bound, a crash after the broadcast — so it is an anchor from here.
            anchors.record(head.seq, head.link);
            let signature = match sign_v1(&self.key, head, confirmed, self.domain, epoch) {
                Ok(signature) => signature,
                Err(cause) => {
                    post_failed = true;
                    warn!(alert = "log_head_post_failed", "signing the log head failed: {cause:#}");
                    continue;
                }
            };
            posted_at = Some(tick);
            first_post = first_post.or(posted_at);
            match self.chain.post(epoch, head, confirmed, &signature).await {
                // Acceptance proves no inclusion: only a quorum-observed advance is anchoring
                // progress, so the stall timer stands.
                Ok(PostOutcome::Accepted) => {
                    if std::mem::take(&mut post_failed) {
                        info!(alert_resolved = "log_head_post_failed", "posting the log head recovered");
                    }
                }
                Ok(PostOutcome::Waiting) => {}
                Err(cause) => {
                    post_failed = true;
                    warn!(alert = "log_head_post_failed", "posting the log head failed: {cause:#}")
                }
            }
        }
    }
}
