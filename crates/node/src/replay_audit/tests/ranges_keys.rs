//! A replay in ranges holds each range's command seals to the ML-DSA keys the command line names, as the whole replay
//! does: `--pq-key`'s and each attestation's, every seal in full with `--every-seal`, and a signer's seals required
//! where its key requires them.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::*;
use crate::checkpoints::{LifecycleEvidence, Observation, VaultState};
use crate::log::ReplayWorkers;
use crate::replay_audit::tests::fixture::Chain;
use crate::replay_audit::{replay_ranges_with_chain, replay_with_chain_expecting};
use crate::sequencer::Expected;
use crate::sequencer::replay::Audited;
use crate::sequencer::replay::ranges::fixture::{funded_log_with_snapshots, snapshot_funded_log, without_carried};
use crate::tee::EnclaveKey;

/// The deployment the test sequencer seals and signs for.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

/// A replay in ranges under a `--pq-key` that is not the log's signer's is refused, as the whole replay is; under the
/// signer's own key both pass, to one state.
#[test]
fn a_replay_in_ranges_under_another_pq_key_is_refused_as_the_whole_replay_is() {
    let logged = Logged::new("ranges-keys-pinned", &[2, 4]);
    let other = EnclaveKey::generate();
    let refusals = [None, logged.ranges()].map(|ranges| logged.pinned(&other, SealChecks::RunEnds, ranges));
    refused(refusals, "the pq seal of seq");
    let own = EnclaveKey::test_key();
    let [whole, in_ranges] = [None, logged.ranges()].map(|ranges| logged.pinned(&own, SealChecks::RunEnds, ranges));
    let (whole, in_ranges) = (whole.expect("whole"), in_ranges.expect("in ranges"));
    assert_eq!(in_ranges.ranges, 3);
    agree(&whole, &in_ranges);
    assert!(whole.coverage.to_string().starts_with("PQ-covered through seq"), "{}", whole.coverage);
    assert_eq!(
        in_ranges.coverage.to_string(),
        "PQ cover unchecked: a replay in ranges checks each range's seals apart"
    );
}

/// A replay in ranges holds the log's signer to the ML-DSA key its attestation names, alone or beside another
/// enclave's: refused under another key, as the whole replay is, and passing under the signer's own.
#[test]
fn a_replay_in_ranges_holds_the_signer_to_its_attested_key() {
    let logged = Logged::new("ranges-keys-attested", &[2, 4]);
    let elsewhere = EnclaveKey::generate();
    let beside = || attested(AccountId(elsewhere.address()), &elsewhere);
    for (case, verified) in [
        ("one attestation", vec![attested(signer(), &EnclaveKey::generate())]),
        ("two attestations", vec![attested(signer(), &EnclaveKey::generate()), beside()]),
    ] {
        let refusals = [None, logged.ranges()].map(|ranges| logged.attested(&verified, ranges));
        assert!(refusals.iter().all(Result::is_err), "{case}: another attested key passed");
        refused(refusals, "the pq seal of seq");
    }
    for verified in
        [vec![attested(signer(), &EnclaveKey::test_key())], vec![attested(signer(), &EnclaveKey::test_key()), beside()]]
    {
        let [whole, in_ranges] = [None, logged.ranges()].map(|ranges| logged.attested(&verified, ranges));
        agree(&whole.expect("whole"), &in_ranges.expect("in ranges"));
    }
}

/// With `--every-seal`, each range checks each `pq` seal in full, from snapshots of either format: one in a range that
/// ends before the log does whose signature is not over it, though a later seal of its signer in its checkpoint
/// interval verifies, is refused in ranges as it is whole, and only `--every-seal` refuses it.
#[test]
fn every_seal_checks_each_seal_of_each_range() {
    let run = scratch_dir("ranges-keys-every-seal");
    let logged = Logged { log: run.join("log"), snapshots: run.join("snapshots") };
    // Ticks sealed one by one before the last checkpoint, and a snapshot there, so a range that ends before the log
    // does holds an interval of several seals.
    crate::sequencer::fixture_tests::write_funded_log_sealing(&logged.log, 4, 3);
    let checkpoints = logged.checkpoints();
    snapshot_funded_log(&logged.log, &logged.snapshots, DOMAIN, &[2, checkpoints.len()]);
    let [.., before, last] = checkpoints.as_slice() else { panic!("{} checkpoints", checkpoints.len()) };
    let missigned = logged.seals().into_iter().find(|seq| *seq > before.seq && *seq < last.seq);
    let missigned = missigned.expect("a seal in the last interval before its checkpoint's");
    crate::test_support::missign_seal(&logged.log, missigned, &EnclaveKey::test_key());
    let own = EnclaveKey::test_key();
    let every = SealChecks::Every(ReplayWorkers::available());
    for format in ["carrying the replay state", "carrying none"] {
        if format == "carrying none" {
            crate::daily_snapshots::list(&logged.snapshots).unwrap().iter().for_each(|(_, file)| without_carried(file));
        }
        for ranges in [None, logged.ranges()] {
            let passed = logged.pinned(&own, SealChecks::RunEnds, ranges.clone());
            passed.unwrap_or_else(|error| panic!("{format}: run ends check another seal of its signer: {error:#}"));
        }
        let refusals = [None, logged.ranges()].map(|ranges| logged.pinned(&own, every, ranges));
        refused(refusals, &format!("the pq seal of seq {missigned}"));
    }
}

/// From snapshots that carry no replay state, a range does not compute the command prefix that ties a `pq` seal to
/// every command before it, so it checks each signer's last seal of each checkpoint interval in full: one whose
/// signature is not over it is refused, though a later seal of its signer in the range verifies.
#[test]
fn a_range_from_a_snapshot_without_replay_state_checks_each_intervals_last_seal() {
    let logged = Logged::new("ranges-keys-interval-seal", &[2]);
    crate::daily_snapshots::list(&logged.snapshots).unwrap().iter().for_each(|(_, file)| without_carried(file));
    let after = logged.snapshot_seq();
    let checkpoints: Vec<u64> = logged.checkpoints().iter().map(|checkpoint| checkpoint.seq).collect();
    let interval = *checkpoints.iter().find(|seq| **seq > after).expect("a checkpoint after the snapshot's");
    assert!(checkpoints.last().is_some_and(|last| *last > interval), "a later interval in the range");
    assert!(logged.seals().contains(&interval), "the interval's last command is sealed");
    crate::test_support::missign_seal(&logged.log, interval, &EnclaveKey::test_key());
    let in_ranges = logged.pinned(&EnclaveKey::test_key(), SealChecks::RunEnds, logged.ranges());
    let error = format!("{:#}", in_ranges.err().expect("the replay in ranges passed"));
    assert!(error.contains(&format!("the pq seal of seq {interval}")), "{error}");
}

/// A replay in ranges under the signer's key requires its seals, as the whole replay does: a log stripped of them is
/// refused, though from snapshots that carry no replay state, and under the signer pinned with no key both replays
/// pass it.
#[test]
fn a_replay_in_ranges_under_the_signers_key_requires_its_seals() {
    let logged = Logged::new("ranges-keys-stripped", &[2, 4]);
    crate::test_support::strip_seals(&logged.log);
    crate::daily_snapshots::list(&logged.snapshots).unwrap().iter().for_each(|(_, file)| without_carried(file));
    let unkeyed = (SealChecks::RunEnds, &crate::sequencer::Identities::new());
    crate::sequencer::replay_path_with_trust(&logged.log, Some(DOMAIN), Some(signer()), SealChecks::RunEnds)
        .expect("no key requires the seals of the whole log");
    let (snapshots, jobs) = logged.ranges().unwrap();
    crate::replay_ranges_with_trust(&logged.log, &snapshots, Some(DOMAIN), Some(signer()), unkeyed, jobs)
        .expect("nor those of a range");
    let refusals =
        [None, logged.ranges()].map(|ranges| logged.pinned(&EnclaveKey::test_key(), SealChecks::RunEnds, ranges));
    refused(refusals, "no pq seal of");
}

/// Under custody, a replay in ranges holds the pinned signer's seals to its `--pq-key`, as the whole replay does:
/// refused under another key, and under the signer's own passing to one state.
#[tokio::test]
async fn a_custody_replay_in_ranges_holds_the_signer_to_its_pq_key() {
    let run = scratch_dir("ranges-keys-custody");
    let logged = Logged { log: run.join("log"), snapshots: run.join("snapshots") };
    crate::sequencer::fixture_tests::write_funded_log(&logged.log, 4);
    // Each checkpoint names the one before it as its signed parent, as a node under the vault signs it.
    let mut parent = CheckpointParent::default();
    for checkpoint in logged.checkpoints() {
        let resigned =
            crate::test_support::resign_checkpoint(&logged.log, checkpoint.seq, &EnclaveKey::test_key(), Some(parent));
        parent = checkpoint_parent(&resigned);
    }
    snapshot_funded_log(&logged.log, &logged.snapshots, DOMAIN, &[2, 4]);
    let chain = logged.chain();
    let other = EnclaveKey::generate();
    let refusals = [logged.custody(&chain, &other, false).await, logged.custody(&chain, &other, true).await];
    refused(refusals, "the pq seal of seq");
    let own = EnclaveKey::test_key();
    let whole = logged.custody(&chain, &own, false).await.expect("whole");
    let in_ranges = logged.custody(&chain, &own, true).await.expect("in ranges");
    assert_eq!(in_ranges.ranges, 3);
    agree(&whole, &in_ranges);
}

// ── Helpers ──

/// A funded log the test key sealed and daily snapshots of it that carry the replay state.
struct Logged {
    log: PathBuf,
    snapshots: PathBuf,
}

impl Logged {
    fn new(name: &str, at: &[usize]) -> Self {
        let (log, snapshots) = funded_log_with_snapshots(&scratch_dir(name), DOMAIN, at);
        Self { log, snapshots }
    }

    /// The snapshots' directory and two ranges at once, as `--snapshots` and `--jobs` give them.
    fn ranges(&self) -> Option<(PathBuf, NonZeroUsize)> {
        Some((self.snapshots.clone(), NonZeroUsize::new(2).unwrap()))
    }

    /// The seq of the last snapshot's checkpoint.
    fn snapshot_seq(&self) -> u64 {
        crate::daily_snapshots::list(&self.snapshots).unwrap().last().expect("a snapshot").0.seq
    }

    /// `engine replay --signer <the test key's address> --pq-key <key's>`, its seals checked as `seals` says, in
    /// `ranges` if given.
    fn pinned(
        &self,
        key: &EnclaveKey,
        seals: SealChecks,
        ranges: Option<(PathBuf, NonZeroUsize)>,
    ) -> anyhow::Result<Audited> {
        let signer = Some((signer(), key.pq_public_key().clone()));
        audit(&self.log, (ranges, None), seals, None, (signer, Some(DOMAIN)), &[]).map(|(audited, _)| audited)
    }

    /// `engine replay --custody-config` against `chain`, the vault over the log, with `--signer <the test key's
    /// address> --pq-key <key's>`, in ranges when `ranges`.
    async fn custody(&self, chain: &Chain, key: &EnclaveKey, ranges: bool) -> anyhow::Result<Audited> {
        let identities = crate::sequencer::Identities::from([(signer(), Expected::Key(key.pq_public_key().clone()))]);
        let checks = (SealChecks::RunEnds, &identities);
        match self.ranges().filter(|_| ranges) {
            Some((snapshots, jobs)) => {
                replay_ranges_with_chain(&self.log, &snapshots, (chain, DOMAIN), signer(), checks, jobs).await
            }
            None => replay_with_chain_expecting(
                &self.log,
                chain,
                DOMAIN,
                (signer(), &identities),
                (SealChecks::RunEnds, Vec::new()),
            )
            .await
            .map(Audited::from),
        }
    }

    /// The log's checkpoints, in log order.
    fn checkpoints(&self) -> Vec<Checkpoint> {
        let entries = crate::test_support::log_entries(&self.log).into_iter();
        let checkpoints = entries.filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        });
        checkpoints.collect()
    }

    /// The seqs the log's `pq` seals name, in log order.
    fn seals(&self) -> Vec<u64> {
        let entries = crate::test_support::log_entries(&self.log).into_iter();
        let seals = entries.filter_map(|entry| match entry {
            LogEntry::Pq(seal) => Some(seal.seq),
            _ => None,
        });
        seals.collect()
    }

    /// The vault over the log: the test key its signer in epoch 1, with its ML-DSA key's id, having accepted every
    /// checkpoint, the last finalized.
    fn chain(&self) -> Chain {
        let checkpoints = self.checkpoints();
        let last = checkpoints.last().expect("a checkpoint");
        let state = VaultState {
            height: 99,
            signer: signer(),
            checkpoint: Some((last.seq, last.root.clone())),
            balance: Fixed::ZERO,
            deposits: 0,
            deposited: Fixed::ZERO,
            distributions_paid: Fixed::ZERO,
        };
        let lifecycle = LifecycleEvidence {
            height: 99,
            block_hash: B256::repeat_byte(0x88),
            signer: signer(),
            signer_epoch: 1,
            withdrawals_paused: false,
            total_withdrawn: Fixed::ZERO,
            checkpoint_seq: Some(last.seq),
            checkpoint_root: Some(last.root.clone()),
            approvals: Vec::new(),
        };
        let accepted = checkpoints.iter().map(|checkpoint| (checkpoint.seq, accepted(checkpoint, 1))).collect();
        Chain {
            at: Observation { view: View::Finalized, state, lifecycle: Some(lifecycle) },
            accepted: Arc::new(Mutex::new(accepted)),
            pages: Default::default(),
            epochs: Arc::new(Mutex::new([(1, signer())].into())),
            epoch_pages: Default::default(),
            pq_ids: Arc::new(Mutex::new([(1, EnclaveKey::test_key().pq_public_key().key_id())].into())),
            checkpoint_pages: Default::default(),
            stored: Default::default(),
            max_interval: None,
        }
    }

    /// `engine replay` under the attestations `verified`, in `ranges` if given.
    fn attested(
        &self,
        verified: &[crate::VerifiedAttestation],
        ranges: Option<(PathBuf, NonZeroUsize)>,
    ) -> anyhow::Result<Audited> {
        audit(&self.log, (ranges, None), SealChecks::RunEnds, None, (None, Some(DOMAIN)), verified)
            .map(|(audited, _)| audited)
    }
}

/// The test key's address, which signs and seals the log.
fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// An attestation naming `enclave` with `key`'s ML-DSA key.
fn attested(enclave: AccountId, key: &EnclaveKey) -> crate::VerifiedAttestation {
    crate::VerifiedAttestation {
        release_name: "test-release".into(),
        enclave_address: enclave,
        pq_public_key: key.pq_public_key().clone(),
        encryption_key: None,
        config_name: "node.toml".into(),
        tls_public_key_sha256: [1; 32],
    }
}

/// Requires the whole replay and the replay in ranges both refused, saying `said`.
fn refused([whole, in_ranges]: [anyhow::Result<Audited>; 2], said: &str) {
    for (replay, result) in [("the whole replay", whole), ("the replay in ranges", in_ranges)] {
        let error = format!("{:#}", result.err().unwrap_or_else(|| panic!("{replay} passed")));
        assert!(error.contains(said), "{replay}: {error}");
    }
}

/// Requires the whole replay and the replay in ranges to agree on what an audit reports.
fn agree(whole: &Audited, in_ranges: &Audited) {
    assert_eq!(
        (whole.commands, whole.checkpoints, whole.pending, &whole.checkpoint_signers),
        (in_ranges.commands, in_ranges.checkpoints, in_ranges.pending, &in_ranges.checkpoint_signers)
    );
    let state = |audited: &Audited| serde_json::to_vec(&audited.engine).unwrap();
    assert_eq!(state(whole), state(in_ranges));
}
