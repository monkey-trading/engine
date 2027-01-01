//! The watcher's copy of the operator's log: opened from the archive and the operator's stream as a standby's is
//! (`standby::backfill`, `standby::Follower`), every entry checked against the copy's seal chain and replayed
//! before the copy takes it, the signed heads the stream carries kept as they arrive.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::time::{Duration, Instant};

use alloy::primitives::Address;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use tracing::{error, info, warn};

use crate::archive::{Bucket, log_prefix};
use crate::availability::gaps::GapLog;
use crate::availability::published::Ranges;
use crate::custody::Observed;
use crate::liveness::link::Copy as Link;
use crate::log::{CheckpointDomain, ReplayWorkers};
use crate::log_heads::SignedHead;
use crate::sequencer::{Expected, Identities};
use crate::standby::archive::ArchiveClient;
use crate::standby::backfill::{self, Trust};
use crate::standby::deployment::Deployed;
use crate::standby::{Followed, Follower, OperatorKeys, OutOfStep, ReplicaRefused, rollback_evidence};
use crate::watch::bucket;
use crate::watch::chain::WatchChain;
use crate::watch::config::FollowSection;
use crate::watch::prove::posted::signerPqAtEpochCall;

/// How many commands the copy's segments hold, as the operator's launch configuration cuts its own.
const SEGMENT_COMMANDS: u64 = 10_000;
/// The steps in a row a stream may fail before `watch_follow_failed` pages: a step the chain read ends before
/// the stream connects fails without the operator being at fault.
const FAILED_STEPS: u32 = 3;
/// How long a catch-up from the bucket alone waits before it tries the same newest posting again.
const BUCKET_RETRY: Duration = Duration::from_secs(60);
/// How much longer than a poll a step's stream may take to connect.
const CONNECT_SLACK: Duration = Duration::from_secs(30);

/// The error a start returns when the vault's `signerPqAtEpoch` reverts, as on a vault deployed before it stored key
/// ids. The watcher can then follow only a key id that the config gives. The start stops on this error rather than
/// reading the vault again, since the vault's code does not change.
#[derive(Debug)]
pub(super) struct KeyUnrecorded;

impl std::fmt::Display for KeyUnrecorded {
    /// Writes what went wrong and what to give instead.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the vault stores no ML-DSA-65 key ids, as its signerPqAtEpoch reverts: give the operators' key id as pq_key_id")
    }
}

impl std::error::Error for KeyUnrecorded {}

/// The deployment the stream's frames are bound to.
pub(super) struct Deployment {
    pub chain_id: u64,
    pub vault: AccountId,
}

impl Deployed for Deployment {
    /// The chain the vault is on.
    fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The vault.
    fn vault(&self) -> anyhow::Result<AccountId> {
        Ok(self.vault)
    }

    /// A watcher has no node config: it takes the operators' key by id.
    fn node(&self) -> Option<&crate::config::NodeConfig> {
        None
    }
}

/// The copy, and what follows it.
pub(super) struct Following {
    follower: Option<Follower>,
    deployment: Deployment,
    follow: FollowSection,
    bucket: Option<Bucket>,
    /// The client the archive's bucket is read with.
    archive: ArchiveClient,
    /// The newest posting a catch-up from the bucket alone was last tried through, and when.
    bucket_tried: Option<((u64, B256), Instant)>,
    link: Link,
    /// The operator tried next, and how many steps in a row failed.
    next: usize,
    failures: u32,
    paged: Option<String>,
    /// The operator whose log a step last found no longer extends the copy. It is cleared when a step follows an
    /// operator.
    rolled_back: Option<String>,
    /// Why following stopped for good: the replay refused an entry the operator sealed, or the copy could not keep
    /// what its replica took.
    refused: Option<String>,
    /// The challenge and first seq of a range published on chain the copy did not take, while that is paged.
    untaken: Option<(u64, u64)>,
    /// The challenge and first seq of the last range published on chain that did not extend the copy's history, which
    /// paged Critical `watch_published_mismatch`.
    diverged: Option<(u64, u64)>,
    /// The operator's ML-DSA key, once its attestation passed the enclave's checks at the start.
    attested: Option<engine_wire::PqPublicKey>,
}

impl Following {
    /// Opens the copy in `dir` for the vault `deployment`. The copy's seals and checkpoints must be signed by one of
    /// `signers`, the keys the vault records. `enclave` is the key in effect, and its ML-DSA-65 key has the id
    /// `key_id`. A cold copy is fetched from the first operator's archive that serves it, and replayed in the same way
    /// as a takeover replays a copy. The replica is then built from the copy. It keeps the seqs that `kept_at_start`
    /// gives for `posted` and the posted head's seq `head`.
    /// Error cases:
    /// - no operator's archive serves the copy, the copy does not replay, or the files cannot be opened
    pub(super) async fn open(
        dir: &Path,
        deployment: Deployment,
        follow: &FollowSection,
        (enclave, key_id, signers): (AccountId, B256, &BTreeSet<AccountId>),
        (posted, head): (&[(u64, B256)], Option<u64>),
    ) -> anyhow::Result<(Self, tokio::sync::mpsc::UnboundedReceiver<SignedHead>)> {
        let domain = CheckpointDomain { chain_id: deployment.chain_id, vault: deployment.vault };
        let workers = ReplayWorkers::available();
        let archive =
            crate::standby::archive::archive_client(follow.danger_accept_invalid_certs)?.with_mirrors(&follow.mirrors);
        let bucket = follow
            .bucket
            .as_deref()
            .map(|public| {
                let public = public.parse().with_context(|| format!("follow.bucket {public}"))?;
                Bucket::new(&public, &log_prefix(deployment.chain_id, deployment.vault))
            })
            .transpose()?;
        let mut failure = None;
        for origin in &follow.operators {
            let operator = followed(follow, origin, enclave, bucket.as_ref());
            let trust =
                async || Ok(Trust { signers: signers.clone(), start: None, identities: identities(key_id, enclave) });
            match backfill::prepare(&archive, &operator, dir, (domain, workers), trust).await {
                Ok(()) => {
                    failure = None;
                    break;
                }
                Err(e) => {
                    warn!(operator = %origin, "the operator's archive did not give the copy: {e:#}");
                    failure = Some(e);
                }
            }
        }
        if let (Some(e), Some(bucket)) = (&failure, &bucket) {
            // No operator serves: the log is read from the bucket alone, through the newest checkpoint it holds.
            warn!("no operator serves the log; reading it from the archive's bucket alone: {e:#}");
            let through = bucket::fill(&archive, bucket, dir, posted, SEGMENT_COMMANDS).await?;
            info!(seq = through, "the log is read from the archive's bucket");
            let operator = followed(follow, &follow.operators[0], enclave, Some(bucket));
            let trust =
                async || Ok(Trust { signers: signers.clone(), start: None, identities: identities(key_id, enclave) });
            backfill::prepare(&archive, &operator, dir, (domain, workers), trust).await?;
            failure = None;
        }
        if let Some(e) = failure {
            return Err(e.context("no operator's archive gave the copy"));
        }
        let keep = kept_at_start(posted, head);
        // The replica holds the copy's seals to the operator's ML-DSA key. The key comes from the operator's
        // attestation, held to the key's id. With no operator serving, the check of the copy (`Trust`) held the seals
        // to the id alone.
        let mut keys = OperatorKeys::named(key_id);
        let mut attested = None;
        let expect =
            match keys.signer(&deployment, &followed(follow, &follow.operators[0], enclave, bucket.as_ref())).await {
                Ok(signer) => {
                    attested = Some(signer.pq_key().clone());
                    vec![(enclave, signer.pq_key().clone())]
                }
                Err(e) => {
                    warn!("the operator's ML-DSA key could not be read, so the replica takes it from the log: {e:#}");
                    Vec::new()
                }
            };
        // The gaps the copy took from chain, which its replica holds as such from the start; it forgets any past the
        // copy's last command once it knows it (`Follower::fill_gaps_into`).
        let gaps = GapLog::open(&dir.with_file_name("gaps.json"))?;
        let spans = gaps.spans(Some(u64::MAX));
        let (dir_owned, signers_owned) = (dir.to_path_buf(), signers.clone());
        let follower = tokio::task::block_in_place(|| {
            Follower::open_with_gaps(
                (&dir_owned, SEGMENT_COMMANDS, workers),
                (domain, enclave, signers_owned),
                (None, None, None, None, expect, None),
                (None, &keep),
                None,
                |_| Ok(()),
                &spans,
            )
        })
        .context("building the replica of the copy")?;
        let link = Link::default();
        let mut follower = follower.with_operator_keys(keys);
        follower.fill_gaps_into(gaps)?;
        follower.link_with(link.clone());
        let heads = link.deliver_heads();
        info!(tip = ?follower.tip(), "the copy is open");
        let following = Self {
            follower: Some(follower),
            deployment,
            follow: follow.clone(),
            bucket,
            archive,
            bucket_tried: None,
            link,
            next: 0,
            failures: 0,
            paged: None,
            rolled_back: None,
            refused: None,
            untaken: None,
            diverged: None,
            attested,
        };
        Ok((following, heads))
    }

    /// Holds the operators' frames to the ML-DSA-65 key whose id is `key_id` from the next stint on.
    pub(super) fn follow_key(&mut self, key_id: B256) {
        if let Some(follower) = self.follower.as_mut() {
            follower.set_operator_keys(OperatorKeys::named(key_id));
        }
    }

    /// A copy already open, which a step follows the configured operators into: a test's, or a scenario's watcher's.
    #[cfg(test)]
    pub(super) fn over(mut follower: Follower, deployment: Deployment, follow: FollowSection) -> Self {
        let link = Link::default();
        follower.link_with(link.clone());
        Self {
            follower: Some(follower),
            deployment,
            bucket: None,
            archive: crate::standby::archive::archive_client(follow.danger_accept_invalid_certs)
                .expect("the archive's client"),
            follow,
            bucket_tried: None,
            link,
            next: 0,
            failures: 0,
            paged: None,
            rolled_back: None,
            refused: None,
            untaken: None,
            diverged: None,
            attested: None,
        }
    }

    /// Returns the operator's ML-DSA key, when its attestation passed the checks, so that a signature made under it can
    /// be checked without the chain.
    pub(super) fn attested_key(&self) -> Option<&engine_wire::PqPublicKey> {
        self.attested.as_ref()
    }

    /// Every v2 frame a chain point signs that the stream carries from the next stint on, which `version=2` asks for.
    pub(super) fn frames(&self) -> tokio::sync::mpsc::UnboundedReceiver<crate::liveness::link::frames::KeptFrame> {
        self.link.deliver_frames()
    }

    /// Every signed head the stream carries from here on, whole and in order, as `open` hands them out.
    #[cfg(test)]
    pub(super) fn heads(&self) -> tokio::sync::mpsc::UnboundedReceiver<SignedHead> {
        self.link.deliver_heads()
    }

    /// The same, reading `bucket` with `archive`, after a whole round of operators failed when `failed`.
    #[cfg(test)]
    pub(super) fn reading(mut self, archive: ArchiveClient, bucket: Bucket, failed: bool) -> Self {
        (self.archive, self.bucket) = (archive, Some(bucket));
        self.failures = if failed { self.follow.operators.len() as u32 } else { 0 };
        self
    }

    /// Catches the copy up from the archive's bucket alone once a whole round of operators has failed, through the
    /// newest of `posted`, the checkpoints the vault accepted, past the copy's tip that the bucket holds
    /// (`bucket::take_through`); the same newest posting is tried again only after `BUCKET_RETRY`. An entry the
    /// replica refuses ends the following, as from the stream.
    pub(super) async fn catch_up_from_bucket(&mut self, posted: &[(u64, B256)]) {
        if self.failures < self.follow.operators.len() as u32 {
            return;
        }
        let (Some(bucket), Some(follower)) = (self.bucket.as_ref(), self.follower.as_mut()) else { return };
        let Some(head) = follower.head() else { return };
        let mut newest_first: Vec<(u64, B256)> = posted.iter().filter(|(seq, _)| *seq > head.seq).copied().collect();
        newest_first.sort_unstable_by(|a, b| b.cmp(a));
        newest_first.dedup();
        let Some(newest) = newest_first.first().copied() else { return };
        if self.bucket_tried.is_some_and(|(tried, at)| tried == newest && at.elapsed() < BUCKET_RETRY) {
            return;
        }
        self.bucket_tried = Some((newest, Instant::now()));
        for (seq, root) in newest_first {
            match bucket::take_through(&self.archive, bucket, (seq, root), follower, bucket::TAKE_BYTES).await {
                Ok(taken) => {
                    info!(seq, taken, "no operator serves, so the copy caught up from the archive's bucket");
                    return;
                }
                Err(e) if e.downcast_ref::<ReplicaRefused>().is_some() => {
                    let why = format!("{e:#}");
                    error!(
                        "the replay refused an entry the archive's bucket served, so the log does not replay to its own state: {why}"
                    );
                    self.refused = Some(why);
                    self.follower = None;
                    return;
                }
                Err(e) => warn!(seq, "the archive's bucket does not take the copy through this checkpoint: {e:#}"),
            }
        }
    }

    /// The follower, for the checks to read, while it follows.
    pub(super) fn follower(&mut self) -> Option<&mut Follower> {
        self.follower.as_mut()
    }

    /// Takes into the copy the part of a range published on chain that holds the seq right after the copy's last
    /// command, where the step's following left the copy short of it and the judge holds its posting, at a seq of
    /// `missing`, as one whose commands the copy cannot get: neither the operator's stream nor its archive gave those
    /// seqs (`Follower::fill`). A replica that refuses one of its commands, or a copy that cannot keep what
    /// its replica took, stops the copy, as a step's refusal does. A range whose commands do not extend the copy's
    /// sealed history pages Critical `watch_published_mismatch` once: the checkpoint it answers commits to another
    /// history than the copy holds. Any other range the copy does not take pages Warning `watch_published_untaken` until
    /// it takes one, or no longer lacks it.
    pub(super) fn fill(&mut self, ranges: &Ranges, missing: &BTreeSet<u64>) {
        let Some(follower) = self.follower.as_mut() else { return };
        let next = follower.tip().map_or(0, |(seq, _)| seq + 1);
        let Some(range) = ranges.from(next).filter(|range| missing.contains(&range.origin.seq)) else {
            self.resolve_untaken("the copy no longer lacks a range published on chain");
            return;
        };
        match tokio::task::block_in_place(|| follower.fill(&range)) {
            Ok(true) => self.resolve_untaken("the copy took the range published on chain"),
            Ok(false) => {}
            Err(e) if e.downcast_ref::<ReplicaRefused>().is_some() || e.downcast_ref::<OutOfStep>().is_some() => {
                let why = format!("{e:#}");
                error!(
                    "the copy stopped taking a range published on chain, so following ends until the watcher starts \
                     again: {why}"
                );
                self.refused = Some(why);
                self.follower = None;
                self.resolve_untaken("following ended");
            }
            Err(e) => {
                let (challenge, first) = (range.challenge, range.first_seq);
                if let Some(evidence) = rollback_evidence(&e) {
                    self.resolve_untaken("a range published on chain does not extend the copy");
                    if self.diverged.replace((challenge, first)) != Some((challenge, first)) {
                        error!(
                            alert = "watch_published_mismatch",
                            seq = first,
                            challenge,
                            "the range challenge {challenge} published on chain from seq {first} does not extend the \
                             copy's history, so the checkpoint it answers commits to another history than the \
                             operator served: {evidence}"
                        );
                    }
                } else if self.untaken != Some((challenge, first)) {
                    self.resolve_untaken("the copy does not take another range published on chain");
                    warn!(
                        alert = "watch_published_untaken",
                        challenge,
                        first,
                        "the copy does not take the range published on chain for challenge {challenge} from seq \
                         {first}: {e:#}"
                    );
                    self.untaken = Some((challenge, first));
                }
            }
        }
    }

    /// Resolves the page for a range the copy did not take, if one is open, saying why.
    fn resolve_untaken(&mut self, why: &str) {
        if let Some((challenge, first)) = self.untaken.take() {
            info!(alert_resolved = "watch_published_untaken", challenge, first, "{why}");
        }
    }

    /// Returns why following is failing, for the watcher's status, or none while it works. It fails while
    /// `watch_follow_failed` is raised. It also fails from a step that finds an operator's log no longer extends the
    /// copy until a step follows an operator.
    pub(super) fn failing(&self) -> Option<String> {
        if let Some(operator) = &self.paged {
            return Some(format!("no operator served the stream; {operator} was failing when the alert was raised"));
        }
        self.rolled_back.as_ref().map(|operator| format!("the log of {operator} no longer extends the copy"))
    }

    /// Why the replay refused the operator's log, once it has.
    pub(super) fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// Whether the copy holds another link at a seq of a head the stream carried under `epoch`.
    /// Error cases:
    /// - the copy holds another link than a head of `epoch` it saw
    pub(super) fn stream_status(&self, epoch: u64) -> anyhow::Result<()> {
        self.link.status(epoch).map(|_| ())
    }

    /// Follows the operator in effect, `enclave`'s, while `work` runs and for at most `budget` more, and
    /// returns `work`'s output. A stream that fails three steps in a row pages `watch_follow_failed` and the
    /// next operator is tried; an operator whose log no longer extends the copy pages `operator_log_rollback`;
    /// a replay that refuses an entry the operator sealed pages `watch_replay_refused` and ends the following.
    pub(super) async fn step<T>(&mut self, enclave: AccountId, budget: Duration, work: impl Future<Output = T>) -> T {
        let Some(follower) = self.follower.as_mut() else { return work.await };
        let origin = self.follow.operators[self.next % self.follow.operators.len()].clone();
        let operator = followed(&self.follow, &origin, enclave, self.bucket.as_ref());
        let (output, result) = follower.follow_during(&self.deployment, &operator, budget + CONNECT_SLACK, work).await;
        self.note(origin, result);
        output
    }

    /// Records the outcome of a step that followed the operator at `origin`.
    pub(super) fn note(&mut self, origin: String, result: anyhow::Result<()>) {
        match result {
            Ok(()) => {
                self.failures = 0;
                self.rolled_back = None;
                if let Some(origin) = self.paged.take() {
                    info!(alert_resolved = "watch_follow_failed", operator = %origin, "following works again");
                }
            }
            Err(e) if e.downcast_ref::<ReplicaRefused>().is_some() => {
                let why = format!("{e:#}");
                error!(operator = %origin, "the replay refused an entry the operator sealed, so the log does not replay to its own state: {why}");
                self.refused = Some(why);
                self.follower = None;
            }
            Err(e) if rollback_evidence(&e).is_some() => {
                error!(alert = "operator_log_rollback", operator = %origin, "{e:#}; the copy takes nothing more from it");
                self.failures += 1;
                self.next += 1;
                self.rolled_back = Some(origin);
            }
            Err(e) => {
                // The operator in effect changes with each daily turn, and which origin serves it is not known from
                // here: the next origin is tried at once, and only a stream that no listed origin serves for
                // `FAILED_STEPS` polls, and a whole round of origins, pages.
                self.failures += 1;
                self.next += 1;
                if self.failures >= FAILED_STEPS.max(self.follow.operators.len() as u32) {
                    if self.paged.is_none() {
                        warn!(alert = "watch_follow_failed", operator = %origin, "following failed: {e:#}");
                        self.paged = Some(origin);
                    }
                } else {
                    warn!(operator = %origin, "following failed this step: {e:#}");
                }
            }
        }
    }
}

/// The seqs the start's replay keeps past its windows: each posted checkpoint's, and the posted head's, whose link
/// the first judgment compares however far the copy is past it.
pub(super) fn kept_at_start(posted: &[(u64, B256)], head: Option<u64>) -> Vec<u64> {
    posted.iter().map(|(seq, _)| *seq).chain(head).collect()
}

/// The operator at `origin` serving `enclave`'s log.
fn followed(follow: &FollowSection, origin: &str, enclave: AccountId, bucket: Option<&Bucket>) -> Followed {
    Followed {
        origin: origin.to_owned(),
        enclave,
        mirrors: follow.mirrors.clone(),
        danger_accept_invalid_certs: follow.danger_accept_invalid_certs,
        bucket: bucket.cloned(),
    }
}

/// Returns what a check of the copy expects of the operator's ML-DSA key, which is the id `key_id`.
fn identities(key_id: B256, enclave: AccountId) -> Identities {
    [(enclave, Expected::KeyId(key_id.0))].into()
}

/// Returns the id of the operators' ML-DSA-65 key. That is the id `follow` gives, or else the id that the vault stores
/// for the signer epoch of `observed`. The vault is read through the quorum, at the agreed block of `observed`.
/// Error cases:
/// - the providers have no quorum on the read, or the answer does not decode
/// - the vault's `signerPqAtEpoch` reverts, as on a vault deployed before it stored key ids (`KeyUnrecorded`)
/// - the vault stores no key id for the epoch. The vault's `setSigner` and `promoteSigner` reject a zero id, so a
///   vault in service always stores one
pub(super) async fn operator_key_id(
    chain: &impl WatchChain,
    follow: &FollowSection,
    vault: Address,
    observed: &Observed,
) -> anyhow::Result<B256> {
    if let Some(key_id) = follow.pq_key_id {
        return Ok(key_id);
    }
    let call = signerPqAtEpochCall { epoch: observed.epoch }.abi_encode().into();
    let out = chain.view_or_revert(observed.at, "watch_signer_pq", vault, call).await?.ok_or(KeyUnrecorded)?;
    let key_id = signerPqAtEpochCall::abi_decode_returns(&out).context("decoding the signer epoch's PQ key id")?;
    ensure!(!key_id.is_zero(), "the vault records no ML-DSA-65 key for signer epoch {}", observed.epoch);
    info!(epoch = observed.epoch, key_id = %key_id, "the operators' ML-DSA-65 key is the one the vault records");
    Ok(key_id)
}
