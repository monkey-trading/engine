//! Tests the payout reissue requests that a sequencer logs in protocol version `V128` and later. Each logged request
//! carries the expiry of its approval's latest authorization as the log holds it, and the engine logs its outcome
//! from that expiry. A replay reaches the same outcomes, and rejects a request that carries an expiry other than the
//! log's own latest authorization.

use std::sync::Arc;
use std::time::Duration;

use engine_core::access::{AccessEvidence, AccessReject, SanctionsStatus, Screening};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::request_limits::ReissueRequest;
use engine_core::types::AccountId;
use engine_core::{Fixed, command::Command};
use tokio::sync::{broadcast, mpsc, watch};

use super::paths::replay_with_signer;
use super::*;
use crate::checkpoints::{ApprovalId, ApprovalStatus, LifecycleEvidence};
use crate::clock::test_clock::TestClock;
use crate::log::{LogEntry, Manifest};
use crate::sequencer::{Reissue, ReissueView, Sequencer, SequencerConfig, SignedWithdrawal};
use crate::tee::EnclaveKey;
use crate::test_support::{access, dev_config, log_entries, sample_around, scratch_dir, sequencer_config};

const NOW: i64 = 1_792_504_800_000;

#[test]
fn each_logged_reissue_carries_the_log_s_latest_authorization_and_replays_to_its_outcome() {
    let mut node = Signed::new("replay-reissues");
    let (account, expires_at) = (node.account, node.expires_at);
    // While the authorization is usable, and for another expiry or payout nonce, the engine rejects a compact record.
    let usable = Some(Reject::AuthorizationUsable { expires_at });
    assert_eq!(node.refuse(1, expires_at), (Some(expires_at), usable));
    assert_eq!(node.refuse(1, expires_at - 1), (Some(expires_at), Some(Reject::ReissueStale { current: expires_at })));
    assert_eq!(node.refuse(2, 0), (None, Some(Reject::UnknownPayout)));

    // Once the authorization expires, a sanctioned account's request is rejected for its screening, and a clear one is
    // queued. A copy of the queued request is answered with nothing logged.
    node.clock.advance(Duration::from_secs(crate::withdrawals::LIFETIME_SECONDS));
    node.seq.trust(sample_around(node.clock.as_ref())).unwrap();
    let sanctioned = node.screened(expires_at, SanctionsStatus::Sanctioned);
    let reason = Reject::Access { reason: AccessReject::AccountSanctioned };
    assert_eq!(
        node.reissue(expires_at, sanctioned),
        [Event::ReissueRefused { account, nonce: 1, reason: Some(reason) }]
    );
    node.release();
    assert!(node.signed.try_recv().is_err(), "a refused request gets no authorization");
    let clear = node.screened(expires_at, SanctionsStatus::Clear);
    assert_eq!(node.reissue(expires_at, clear.clone()), [Event::ReissueQueued { account, nonce: 1 }]);
    let logged = node.commands();
    let request = node.request(1, expires_at);
    assert_eq!(node.seq.log_reissue(request, Some(clear)).unwrap(), Reissue::Queued);
    assert_eq!(node.commands(), logged, "the copy logs nothing");
    node.release();
    let renewed = node.signed.try_recv().expect("the queued request is signed again").authorization.unwrap().expires_at;
    assert!(renewed > expires_at);
    // The renewed authorization is now the latest, so a request replacing the old one is stale.
    assert_eq!(node.refuse(1, expires_at), (Some(renewed), Some(Reject::ReissueStale { current: renewed })));

    let entries = log_entries(&node.dir);
    let replayed = replay_with_signer(&entries, node.domain(), node.signer())
        .expect("the replay holds each carried expiry to the log's authorizations");
    let outcomes = |entries: &[LogEntry]| -> Vec<Event> {
        let reissued = |event: &&Event| matches!(event, Event::ReissueQueued { .. } | Event::ReissueRefused { .. });
        let logged = entries.iter().filter_map(|entry| match entry {
            LogEntry::Command(command) => command.events.clone(),
            _ => None,
        });
        logged.flatten().filter(|event| reissued(&event)).collect()
    };
    assert_eq!(outcomes(&entries).len(), 6, "each logged request has one outcome");
    assert_eq!(replayed.engine.last_seq(), node.seq.engine.last_seq());
}

#[test]
fn a_replay_rejects_a_reissue_that_carries_another_expiry_than_the_log_s_latest_authorization() {
    let mut node = Signed::new("replay-reissue-forged");
    let expires_at = node.expires_at;
    assert_eq!(node.refuse(1, expires_at).0, Some(expires_at));
    let entries = log_entries(&node.dir);
    let at = entries
        .iter()
        .rposition(
            |entry| matches!(entry, LogEntry::Command(c) if matches!(c.sequenced.cmd, Command::RefusedReissue { .. })),
        )
        .expect("the record is logged");
    let LogEntry::Command(command) = &entries[at] else { unreachable!("a command") };
    let (seq, cmd) = (command.sequenced.seq, command.sequenced.cmd.clone());
    let mut replay = Replay::with_trust(Some(node.domain()), Some(node.signer()));
    entries[..at].iter().for_each(|entry| replay.apply(entry).expect("the log before the record replays"));
    replay.check_reissue(seq, &cmd).expect("the record carries the log's latest expiry");
    for forged in [Some(expires_at + 1), None] {
        let Command::RefusedReissue { request, .. } = cmd.clone() else { unreachable!("a record") };
        let cmd = Command::RefusedReissue { request, latest_expires_at: forged };
        let error = replay.check_reissue(seq, &cmd).expect_err("another expiry than the log's");
        assert!(format!("{error:#}").contains(&format!("carries {forged:?}")), "{error:#}");
    }
    // A request for an approval the log never signed carries no expiry, and one that carries one is rejected.
    let unsigned = Command::RefusedReissue { request: node.request(2, 0), latest_expires_at: Some(expires_at) };
    assert!(replay.check_reissue(seq, &unsigned).is_err());
}

#[test]
fn a_replay_checks_an_approval_past_a_gap_and_a_partial_replay_checks_an_approval_after_its_start() {
    let mut node = Signed::new("replay-reissue-gaps");
    let expires_at = node.expires_at;
    // A command between the approval and the record, which a gap below holds.
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    assert_eq!(node.refuse(1, expires_at).0, Some(expires_at));
    let entries = log_entries(&node.dir);
    let at = entries
        .iter()
        .rposition(
            |entry| matches!(entry, LogEntry::Command(c) if matches!(c.sequenced.cmd, Command::RefusedReissue { .. })),
        )
        .expect("the record is logged");
    let LogEntry::Command(command) = &entries[at] else { unreachable!("a command") };
    let seq = command.sequenced.seq;
    let forged = Command::RefusedReissue { request: node.request(1, expires_at), latest_expires_at: None };
    let replayed = || {
        let mut replay = Replay::with_trust(Some(node.domain()), Some(node.signer()));
        entries[..at].iter().for_each(|entry| replay.apply(entry).expect("the log before the record replays"));
        replay
    };
    let approved_seq = replayed().engine.withdrawal_approval(node.account, 1).expect("the approval").approved_seq;
    assert!(approved_seq + 1 < seq, "a command lies between the approval and the record");
    // A gap before the approval, or one after the record, hides none of the approval's authorizations before the
    // record. The forged expiry is caught.
    for (first, last) in [(0, approved_seq - 1), (seq + 1, seq + 10)] {
        let mut replay = replayed();
        replay.add_gap(first, last);
        assert!(replay.check_reissue(seq, &forged).is_err(), "a gap from {first} to {last}");
    }
    // A gap that holds the approval's command, or a command between it and the record, may hide its authorizations.
    // The check passes the record.
    for (first, last) in [(approved_seq, approved_seq), (approved_seq + 1, seq - 1)] {
        let mut replay = replayed();
        replay.add_gap(first, last);
        assert!(replay.check_reissue(seq, &forged).is_ok(), "a gap from {first} to {last}");
    }
    // A replay of one range that starts before the approval sees its authorizations, and one that starts after it, with
    // none of them held, does not.
    let mut replay = replayed();
    replay.authorized.clear();
    replay.range = Some(ranges::Refs { start: Some(approved_seq - 1), ..Default::default() });
    let unsigned = Command::RefusedReissue { request: node.request(1, 0), latest_expires_at: Some(expires_at) };
    assert!(replay.check_reissue(seq, &unsigned).is_err(), "the approval is after the range's start");
    replay.range = Some(ranges::Refs { start: Some(approved_seq), ..Default::default() });
    assert!(replay.check_reissue(seq, &unsigned).is_ok(), "the approval is at or before the range's start");
}

#[test]
fn a_reissue_for_an_approval_the_vault_has_paid_is_answered_with_nothing_logged() {
    let mut node = Signed::new("replay-reissue-paid");
    let expires_at = node.expires_at;
    // Custody observes the approval claimed, and the gate lets it go.
    let mut evidence = node.evidence.clone();
    evidence.approvals.iter_mut().for_each(|status| status.claimed = true);
    node.seq.release_payouts(&evidence).unwrap();
    node.seq.flush().unwrap();
    let request = node.request(1, expires_at);
    assert_eq!(node.seq.reissue_view(&request, NOW), ReissueView::Unheld);
    let logged = node.commands();
    assert_eq!(node.seq.log_reissue(request, None).unwrap(), Reissue::Unknown);
    let clear = node.screened(expires_at, SanctionsStatus::Clear);
    assert_eq!(node.seq.log_reissue(request, Some(clear)).unwrap(), Reissue::Unknown);
    assert_eq!(node.commands(), logged, "nothing is logged");
    // A payout nonce with no approval is still logged, and the engine rejects it.
    assert_eq!(node.refuse(2, 0), (None, Some(Reject::UnknownPayout)));
}

#[tokio::test]
async fn a_request_screened_before_v128_reached_the_log_is_logged_by_the_run_loop() {
    let mut node = Signed::new("replay-reissue-run-loop");
    let expires_at = node.expires_at;
    node.clock.advance(Duration::from_secs(crate::withdrawals::LIFETIME_SECONDS));
    node.seq.trust(sample_around(node.clock.as_ref())).unwrap();
    let evidence = node.screened(expires_at, SanctionsStatus::Clear);
    let request_hash = node.seq.engine.reissue_digest(&node.request(1, expires_at)).unwrap();
    let (account, dir) = (node.account, node.dir.clone());
    let (tx, rx) = mpsc::channel(4);
    let run = tokio::spawn(node.seq.run(rx));
    let (reply, answer) = tokio::sync::oneshot::channel();
    let screening = Some(crate::sequencer::ReissueScreening { request_hash, evidence });
    let request =
        crate::sequencer::Request::ReissueWithdrawal { account, nonce: 1, replaces: expires_at, screening, reply };
    tx.send(request).await.unwrap();
    assert_eq!(answer.await.unwrap(), Reissue::Logged(vec![Event::ReissueQueued { account, nonce: 1 }]));
    drop(tx);
    run.await.unwrap().unwrap();
    let logged = log_entries(&dir)
        .into_iter()
        .any(|entry| matches!(entry, LogEntry::Command(c) if matches!(c.sequenced.cmd, Command::AccessReissue { .. })));
    assert!(logged, "the request is logged in full");
}

#[test]
fn a_reissue_for_an_approval_a_restart_has_not_loaded_is_logged_and_signed_once_it_loads() {
    let mut node = Signed::new("replay-reissue-backlog");
    let (account, expires_at) = (node.account, node.expires_at);
    node.clock.advance(Duration::from_secs(crate::withdrawals::LIFETIME_SECONDS));
    node.seq.trust(sample_around(node.clock.as_ref())).unwrap();
    // Put the approval back in the backlog, where a restart leaves an approval it has not loaded yet.
    let gate = node.seq.gate.as_mut().unwrap();
    let payout = gate.payouts.remove(&(account, 1)).expect("the approval is held");
    gate.schedule.retire(payout.order);
    gate.times.rename(payout.checkpoint_seq(), None).unwrap();
    gate.backlog = [((account, 1), payout.order.1, payout.latest.clone())].into_iter().collect();

    // The request carries the expiry the backlog holds, and the engine queues it. A copy logs nothing.
    let clear = node.screened(expires_at, SanctionsStatus::Clear);
    assert_eq!(node.reissue(expires_at, clear.clone()), [Event::ReissueQueued { account, nonce: 1 }]);
    let logged = node.commands();
    assert_eq!(node.seq.log_reissue(node.request(1, expires_at), Some(clear)).unwrap(), Reissue::Queued);
    assert_eq!(node.commands(), logged, "the copy logs nothing");

    // Once the approval loads, the queued request makes it due, and the next custody evidence signs it.
    node.seq.load_backlog().unwrap();
    node.release();
    let renewed = node.signed.try_recv().expect("the approval is signed again").authorization.unwrap().expires_at;
    assert!(renewed > expires_at);
    replay_with_signer(&log_entries(&node.dir), node.domain(), node.signer()).expect("the log replays");
}

// ── Helpers ──

/// A sequencer under the latest protocol version with an access policy, whose one account has one approval, payout
/// nonce 1, signed with an authorization that expires at `expires_at`.
struct Signed {
    seq: Sequencer,
    clock: Arc<TestClock>,
    dir: std::path::PathBuf,
    signed: mpsc::UnboundedReceiver<SignedWithdrawal>,
    evidence: LifecycleEvidence,
    account: AccountId,
    expires_at: u64,
    _queued: mpsc::Receiver<crate::checkpoints::Work>,
}

impl Signed {
    /// Builds the sequencer in a scratch directory named `name`, and signs the approval's first authorization.
    fn new(name: &str) -> Self {
        let dir = scratch_dir(name);
        let (work, queued) = mpsc::channel(64);
        let (withdrawals, mut signed) = mpsc::unbounded_channel();
        let clock = Arc::new(TestClock::at(NOW));
        let cfg = SequencerConfig {
            clock: clock.clone(),
            checkpoints: Some(work),
            access_policy: Some(access::policy()),
            ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
        };
        let mut seq =
            Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(128).0, withdrawals).unwrap();
        seq.activate_protocol().unwrap();
        seq.genesis(&dev_config().genesis).unwrap();
        seq.trust(sample_around(clock.as_ref())).unwrap();
        seq.sequence(crate::test_support::empty_custody_frontier()).unwrap();
        let account = access::account(1);
        seq.sequence(access::declaration(&seq.engine, 1)).unwrap().unwrap();
        let funding = access::funding(&seq.engine, Some(account), Some(account), Fixed::from_int(100), "0xreissue:1");
        seq.sequence(funding).unwrap().unwrap();
        seq.checkpoint_status(seq.last_seq(), Some(crate::checkpoints::Health::Healthy)).unwrap();
        let events = seq.sequence(access::withdrawal(&seq.engine, 1, Fixed::from_int(10), true)).unwrap().unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { nonce: 1, .. })), "{events:?}");
        let approved_seq = seq.last_seq().unwrap();
        let checkpoint = log_entries(&dir)
            .into_iter()
            .rev()
            .find_map(|entry| match entry {
                LogEntry::Checkpoint(cp) => Some(cp),
                _ => None,
            })
            .unwrap();
        let evidence = LifecycleEvidence {
            height: 10,
            block_hash: eip712::B256::from([1; 32]),
            signer: AccountId(EnclaveKey::test_key().address()),
            signer_epoch: 1,
            withdrawals_paused: false,
            total_withdrawn: Fixed::ZERO,
            checkpoint_seq: Some(checkpoint.seq),
            checkpoint_root: Some(checkpoint.root.clone()),
            approvals: vec![ApprovalStatus {
                approval: ApprovalId { account, nonce: 1, approved_seq },
                claimed: false,
            }],
        };
        seq.release_payouts(&evidence).unwrap();
        seq.flush().unwrap();
        let expires_at = signed.try_recv().unwrap().authorization.unwrap().expires_at;
        Signed { seq, clock, dir, signed, evidence, account, expires_at, _queued: queued }
    }

    /// Returns the account's reissue request of payout nonce `nonce`, replacing the authorization that expires at
    /// `replaces`.
    fn request(&self, nonce: u64, replaces: u64) -> ReissueRequest {
        ReissueRequest { account: self.account, nonce, replaces_expires_at: replaces }
    }

    /// Logs a compact record of the request of payout nonce `nonce` replacing `replaces`. Returns the expiry the logged
    /// command carries, and the reason the engine logs.
    fn refuse(&mut self, nonce: u64, replaces: u64) -> (Option<u64>, Option<Reject>) {
        let request = self.request(nonce, replaces);
        let Reissue::Logged(events) = self.seq.log_reissue(request, None).unwrap() else { panic!("logged") };
        self.seq.flush().unwrap();
        let last = log_entries(&self.dir).into_iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.cmd),
            _ => None,
        });
        let Some(Command::RefusedReissue { latest_expires_at, .. }) = last else { panic!("the record is logged last") };
        let [Event::ReissueRefused { reason, .. }] = events.as_slice() else { panic!("one refusal: {events:?}") };
        (latest_expires_at, reason.clone())
    }

    /// Logs the request of payout nonce 1 replacing `replaces` in full with `evidence`, and returns its events.
    fn reissue(&mut self, replaces: u64, evidence: AccessEvidence) -> Vec<Event> {
        let request = self.request(1, replaces);
        let Reissue::Logged(events) = self.seq.log_reissue(request, Some(evidence)).unwrap() else { panic!("logged") };
        self.seq.flush().unwrap();
        events
    }

    /// Returns screening evidence for the request of payout nonce 1 replacing `replaces`, observed now, that gives the
    /// account the status `status`.
    fn screened(&self, replaces: u64, status: SanctionsStatus) -> AccessEvidence {
        let digest = self.seq.engine.reissue_digest(&self.request(1, replaces)).unwrap();
        let AccessEvidence::Screened(clear) = access::proof(&self.seq.engine, digest, Some(self.account), None) else {
            unreachable!("the proof is screened")
        };
        let domain = self.seq.engine.access_domain().unwrap();
        let mut screening = Screening { observed_at: self.clock.true_ms(), account_status: status, ..clear };
        screening.signature = eip712::sign(&access::key(0x77), &eip712::screening_hash(&domain, &screening));
        AccessEvidence::Screened(screening)
    }

    /// Releases the payouts that the custody evidence shows unpaid, and syncs the log.
    fn release(&mut self) {
        self.seq.release_payouts(&self.evidence).unwrap();
        self.seq.flush().unwrap();
    }

    /// Returns the commands the log holds.
    fn commands(&self) -> usize {
        crate::test_support::logged_commands(&self.dir)
    }

    /// Returns the deployment that the log's withdrawal authorizations name.
    fn domain(&self) -> crate::log::CheckpointDomain {
        crate::log::CheckpointDomain { chain_id: self.seq.chain_id, vault: self.seq.vault }
    }

    /// Returns the enclave address that signs the log's checkpoints and authorizations.
    fn signer(&self) -> AccountId {
        AccountId(self.seq.key.address())
    }
}
