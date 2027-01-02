//! Sequencer requests and public log stream messages.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use engine_core::access::{AccessEvidence, AccessReject};
use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::event::{Event, Reject};
use engine_core::merkle::{AccountProof, DistributionProof, EntitlementProof, ExitProof};
use engine_core::request_limits::{RefusedRequest, ReissueRequest};
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, watch};

use crate::benchmarks::BenchmarkSchedule;
use crate::log::{Checkpoint, CommandEntry, JournalMac, LogEntry, Offset, PqSeal, SignerKey};
use crate::sequencer::ClaimAnswer;
use crate::sequencer::house::HouseState;
use crate::trusted_time::Sample;

pub type Query = Box<dyn FnOnce(&Engine) + Send>;

/// Why a handover's stop was refused at the checkpoint gate: the node goes on sequencing, so the
/// predecessor refuses the successor and keeps serving. Distinct from a post-commit failure, where
/// sequencing has already stopped and the node must end.
#[derive(Debug)]
pub struct HandoverRefused(String);

impl std::fmt::Display for HandoverRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HandoverRefused {}

impl HandoverRefused {
    /// The gate's refusal, reported to the successor.
    pub fn new(reason: String) -> Self {
        Self(reason)
    }
}

/// What the sequencer answers a compact refusal (`Request::Refuse`).
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The sequencer logged the record, which produced these events.
    Logged(Vec<Event>),
    /// The record was past the refusal allowance at its timestamp, so the sequencer logged nothing.
    Past {
        /// The milliseconds until a record for the account fits the allowance.
        wait_ms: u64,
        /// Whether the part of the allowance that accounts share turned the record away.
        shared: bool,
    },
}

/// Where a venue's quote came from: its connection's feed and venue, and the symbol the connection quotes it under,
/// which the market's current listing must name the venue under at the quote's stamp (`alerts::sources`).
#[derive(Clone, Debug)]
pub struct QuoteOrigin {
    pub feed: Arc<str>,
    pub venue: &'static str,
    pub symbol: String,
}

// Unboxed on purpose: boxing every command would add an allocation to the hot path.
#[allow(clippy::large_enum_variant)]
pub enum Request {
    Submit {
        cmd: Command,
        reply: Option<oneshot::Sender<Vec<Event>>>,
    },
    /// A compact refusal of a signed request. The answer goes out once the batch that decides it is synced.
    Refuse {
        record: RefusedRequest,
        reply: oneshot::Sender<Refused>,
    },
    /// A venue's quote, sequenced only while the monotonic clock has not passed `not_after`, by when
    /// its connection's pings stop bounding its age. `received` is when its venue task read it, which
    /// its wait to its stamp is measured from.
    Quote {
        cmd: Command,
        not_after: Instant,
        received: Instant,
        origin: QuoteOrigin,
    },
    Query(Query),
    /// The cumulative command prefix after the command at `seq`, while the sequencer retains it.
    PrefixAt {
        seq: u64,
        reply: oneshot::Sender<Option<engine_core::eip712::B256>>,
    },
    /// The parameters and latest checkpoint, answered once every prior request is flushed.
    HouseState(oneshot::Sender<HouseState>),
    /// A verification of `head` its node admitted for the log check, by `candidate`'s member on
    /// `release`: answered whether it was taken as the verified head (`Sequencer::log_checked`).
    LogChecked {
        head: crate::log_check::VerifiedHead,
        candidate: AccountId,
        release: B256,
        reply: oneshot::Sender<bool>,
    },
    /// A trusted time sample from the trusted time task.
    TimeSample(Sample),
    /// Answered with the last seq once every command before it is synced, so it survives power loss.
    Sync(oneshot::Sender<Option<u64>>),
    /// Subscribes to durable rollover changes after every prior request has been flushed.
    WatchBenchmarkSchedule(oneshot::Sender<watch::Receiver<BenchmarkSchedule>>),
    /// Custody confirmation; affects signature release, never deterministic protocol state. `None`
    /// health names an observation that failed: the previous verdict stands, so a proved
    /// divergence or an unrevalidated startup is never erased by an RPC error.
    CheckpointStatus {
        posted: Option<u64>,
        /// The latest checkpoint the vault includes, which can be ahead of the finalized `posted`,
        /// and whether a claim can prove against it; `None` when it has none or the read failed.
        latest: Option<crate::checkpoints::LatestCheckpoint>,
        health: Option<crate::checkpoints::Health>,
        lifecycle: Option<crate::checkpoints::LifecycleEvidence>,
    },
    /// The checkpoint store's times for checkpoints unpaid authorizations name, read by the checkpoint worker.
    CheckpointTimes(Vec<crate::checkpoints::CheckpointTimes>),
    /// The vault refuses this checkpoint for good, as its durable reservation now records: the next checkpoint is
    /// signed over its parent (`Sequencer::checkpoint_superseded`), under `signer`, the vault's signer and epoch as the
    /// latest and finalized blocks agree on them, when they could be read.
    CheckpointSuperseded {
        checkpoint: crate::log::Checkpoint,
        signer: Option<(engine_core::types::AccountId, u64)>,
    },
    /// A holder, already authenticated, asks for a fresh authorization of an approval whose last one
    /// expired unclaimed. `replaces` is the expiry of the authorization being replaced, 0 if none.
    /// `screening` is the account's and peer's screening of the signed request, once access is
    /// enforced.
    ReissueWithdrawal {
        account: AccountId,
        nonce: u64,
        replaces: u64,
        screening: Option<ReissueScreening>,
        reply: oneshot::Sender<Reissue>,
    },
    /// In protocol version `V128` and later, what the sequencer finds at `now` for a payout reissue request before the
    /// request is screened (`Sequencer::reissue_view`).
    ReissueView {
        request: ReissueRequest,
        now: Millis,
        reply: oneshot::Sender<ReissueView>,
    },
    /// In protocol version `V128` and later, logs a payout reissue request: in full with its screening `evidence`, or as
    /// a compact record with none (`Sequencer::log_reissue`). The answer goes out once the batch that logs the request
    /// is synced.
    LogReissue {
        request: ReissueRequest,
        evidence: Option<AccessEvidence>,
        reply: oneshot::Sender<Reissue>,
    },
    /// An account's unpaid payouts and their latest authorizations, from the gate's memory.
    AccountPayouts {
        account: AccountId,
        after: Option<u64>,
        limit: usize,
        reply: oneshot::Sender<AccountPayouts>,
    },
    /// An account's proof against the newest checkpoint the log holds durably, read on the root
    /// worker.
    AccountProof {
        account: AccountId,
        reply: oneshot::Sender<Option<AccountProof>>,
    },
    /// Every proof an account exits with against the newest checkpoint the log holds durably, read on
    /// the root worker.
    ExitProof {
        account: AccountId,
        reply: oneshot::Sender<Option<ExitProof>>,
    },
    /// An account's MONKEY entitlement proof, at the accepted checkpoint when one is retained for it.
    EntitlementClaim {
        account: AccountId,
        reply: oneshot::Sender<Option<ClaimAnswer<EntitlementProof>>>,
    },
    /// An account's USDC distribution proof, at the accepted checkpoint when one is retained for it.
    DistributionClaim {
        account: AccountId,
        reply: oneshot::Sender<Option<ClaimAnswer<DistributionProof>>>,
    },
    /// A key handover's stop: answered once the final checkpoint the successor is handed is written
    /// and durable, and refused with the checkpoint gate's reason while it would withhold that
    /// checkpoint, the node going on sequencing.
    FinalCheckpoint(oneshot::Sender<anyhow::Result<()>>),
    /// A detected on-chain log-head rollback freezes sequencing: `Submit` and `Quote` are refused
    /// like a command whose stamp trusted time refuses, reads still answer, and the drain writes no
    /// final checkpoint. The poster latches the freeze directly, ahead of this request, so what is
    /// queued behind the detection is refused without waiting for the queue; the request remains
    /// as the marker that orders the drain. Sent by the log-head poster before the node stops.
    Freeze,
    /// Root work to do: the root worker reached a wake-up or reported, a deferred checkpoint's time
    /// is up, or the sequencer has leaf writes to copy out while no request waits. The sequencer
    /// makes this itself (`next_request`); nothing sends it.
    RootWake,
    /// Journal work to do: a seal is signed, or a quiet log's commands wait for one (`journal`). The sequencer
    /// makes this itself (`next_request`); nothing sends it.
    JournalWake,
}

/// The source's evidence for a signed reissue request, and the request's digest it must name.
#[derive(Clone, Debug)]
pub struct ReissueScreening {
    pub request_hash: B256,
    pub evidence: AccessEvidence,
}

/// The sequencer's answer to a reissue request.
#[derive(Clone, Debug, PartialEq)]
pub enum Reissue {
    /// Queued behind earlier approvals; the new authorization arrives on the stream.
    Queued,
    /// No unpaid approval of this account and nonce is loaded: it is unknown, paid, or still waiting
    /// for a restart's recovery to load it.
    Unknown,
    /// The request replaces an authorization other than the latest, whose expiry is `current`.
    Stale { current: u64 },
    /// The latest authorization is still usable until `expires_at` (unix seconds).
    StillValid { expires_at: u64 },
    /// Access screening refused the account or its peer, as it refuses a new withdrawal; the
    /// approval stays unpaid and held.
    Refused { reason: AccessReject },
    /// No checkpoint gate (mock custody), or no trusted time yet.
    Unavailable,
    /// In protocol version `V128` and later, the sequencer logged the request, which produced these events.
    Logged(Vec<Event>),
    /// In protocol version `V128` and later, a compact record past the refusal allowance at its timestamp, which the
    /// sequencer logged nothing for.
    Past {
        /// The milliseconds until a record for the account fits the allowance.
        wait_ms: u64,
        /// Whether the part of the allowance that accounts share turned the record away.
        shared: bool,
    },
}

/// What the sequencer finds for a payout reissue request before the request is screened, in protocol version `V128`
/// and later (`Sequencer::reissue_view`).
#[derive(Clone, Debug, PartialEq)]
pub enum ReissueView {
    /// The log runs a protocol version up to `V127`, in which the sequencer decides a reissue with nothing logged
    /// (`Request::ReissueWithdrawal`).
    Unlogged,
    /// The sequencer cannot act on a reissue: it has no checkpoint gate, as under mock custody.
    Unavailable,
    /// The engine holds the approval, and neither the gate nor its backlog holds it unpaid, because the vault has paid
    /// it.
    Unheld,
    /// The log already queued a reissue that replaces the same authorization, and the node has not signed it yet.
    Queued,
    /// What the engine says of the request. `reason` is the engine's reason to reject it before screening
    /// (`Engine::reissue_standing`), if it gives one. `refusal_wait_ms` is the wait until a compact record of the
    /// request fits the refusal allowance, and `shared_wait_ms` the wait until it fits the part that accounts share.
    Engine { reason: Option<Reject>, refusal_wait_ms: u64, shared_wait_ms: u64 },
}

/// One page of an account's unpaid payouts, oldest first (nonces rise with approval order).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AccountPayouts {
    /// The last sequenced command the answer reflects.
    pub seq: Option<u64>,
    /// Whether every unpaid approval is held: false with no checkpoint gate, and while a restart is
    /// still loading approvals, so an absent nonce says nothing then.
    pub loaded: bool,
    pub payouts: Vec<PayoutView>,
    /// The nonce to pass as `after` for the rest, if the page was full.
    pub next: Option<u64>,
}

/// An unpaid approval and its latest signed authorization, `None` until one is signed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PayoutView {
    pub nonce: u64,
    pub amount: Fixed,
    pub withdrawal: Option<SignedWithdrawal>,
    /// When the challenge window of the checkpoint the authorization proves against ends, in Unix seconds: the
    /// vault pays it from then. `None` until it is signed and the checkpoint store's time is read.
    pub payable_from: Option<u64>,
    /// When that checkpoint stops being young, in Unix seconds: until then the payment counts against the vault's
    /// cap on payments against young checkpoints, and past the cap waits for this time. `None` as `payable_from`.
    pub uncapped_from: Option<u64>,
    /// Set when the logged authorization's proof could not be used again, so the next signature proves against the
    /// checkpoint the start proved it against and waits its window and cap anew, rather than the one the last named.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reproved: bool,
    /// What the approval's next signature waits for, while the last log check has not verified the
    /// log through it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckWait>,
    /// The expiry of the latest authorization while it is usable as of the last command: of the latest
    /// signer epoch and not yet expired. In protocol versions up to `V127`, the API refuses a reissue of it before
    /// screening the request. In `V128` and later, the engine decides the request (`Engine::reissue_standing`).
    #[serde(skip)]
    pub usable_until: Option<u64>,
}

/// What a log check that will cover an approval waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "waits", rename_all = "snake_case")]
pub enum CheckWait {
    /// The check at a daily turn's boundary, and when that boundary is: nobody has taken the turn in
    /// effect yet, or this node does not hold it.
    Boundary { turn: u64, boundary_ms: engine_core::types::Millis },
    /// A check this node asks for within the turn it holds: of the checkpoint at `checkpoint_seq`, which
    /// covers the approval, while that check is due; `None` while the check of a checkpoint covering it
    /// is not due yet, as before that checkpoint is written or while an earlier one's check is asked.
    Check { checkpoint_seq: Option<u64> },
    /// The timelock's installation of an operator, which ends the turns and lifts the gate: rotation
    /// is off, no turn after `turn`, the last drawn, is assigned, and this node does not hold it, so no
    /// check it asks for covers the approval.
    Installation { turn: u64 },
}

/// What `/v1/stream` publishes: each log entry at its offset, in offset order. A standby follower
/// deserializes what it serializes, and verifies each frame's signature before trusting it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamMsg {
    pub offset: Offset,
    #[serde(flatten)]
    pub body: StreamBody,
    /// The message's stream encoding, made by the first subscriber that sends it and shared by the rest.
    #[serde(skip)]
    encoded: OnceLock<Result<Encoded, String>>,
    /// The monotonic time the sequencer stamped the message's command at, which its stream lag is
    /// measured from; none for any other message, or one read back from the log.
    #[serde(skip)]
    stamped: Option<Instant>,
}

/// A stream message's JSON, and what a signed frame needs of it: the SHA-256 its signature covers and
/// the text escaped as the frame's `msg` string.
#[derive(Clone, Debug)]
struct Encoded {
    json: String,
    framed: OnceLock<Framed>,
}

/// The parts of a signed frame that depend only on its message.
#[derive(Clone, Debug)]
pub struct Framed {
    /// SHA-256 of the message's JSON.
    pub sha256: [u8; 32],
    /// The message's JSON as a quoted, escaped JSON string.
    pub escaped: String,
}

// Unboxed on purpose, like `Request`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamBody {
    Command(CommandEntry),
    Checkpoint(Checkpoint),
    Withdrawal(SignedWithdrawal),
    Pq(PqSeal),
    Mac(JournalMac),
    Signer(SignerKey),
}

impl From<StreamBody> for LogEntry {
    fn from(body: StreamBody) -> Self {
        match body {
            StreamBody::Command(command) => LogEntry::Command(command),
            StreamBody::Checkpoint(checkpoint) => LogEntry::Checkpoint(checkpoint),
            StreamBody::Withdrawal(withdrawal) => LogEntry::Withdrawal(withdrawal),
            StreamBody::Pq(seal) => LogEntry::Pq(seal),
            StreamBody::Mac(mac) => LogEntry::Mac(mac),
            StreamBody::Signer(signer) => LogEntry::Signer(signer),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedWithdrawal {
    pub account: AccountId,
    pub amount: Fixed,
    pub nonce: u64,
    pub chain_id: u64,
    pub vault: AccountId,
    pub signature: String,
    /// The ML-DSA-65 half over `engine.hybrid.v1 ‖ digest`, in base64, which the vault's `withdraw` takes
    /// beside `signature` (`tee::EnclaveKey::sign_payout`); absent from authorizations signed before the
    /// vault took the pair and from the historical pre-V22 form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<crate::withdrawals::Authorization>,
}

impl StreamMsg {
    /// A message of `body` at `offset`.
    pub fn from_body(offset: Offset, body: StreamBody) -> Self {
        Self { offset, body, encoded: OnceLock::new(), stamped: None }
    }

    /// This message, its command stamped at monotonic time `at`.
    pub(crate) fn stamped_at(self, at: Instant) -> Self {
        Self { stamped: Some(at), ..self }
    }

    /// The monotonic time the sequencer stamped the message's command at, if it did.
    pub(crate) fn stamped(&self) -> Option<Instant> {
        self.stamped
    }

    /// A tick at `offset` whose encoding failed, as no logged entry's does: the stream's refusal of it.
    #[cfg(test)]
    pub(crate) fn unencodable(offset: Offset) -> Self {
        let tick = crate::log::CommandEntry {
            seal: None,
            sequenced: engine_core::command::Sequenced {
                seq: offset.seq,
                ts: 0,
                cmd: engine_core::command::Command::Tick,
            },
            events: Some(Vec::new()),
        };
        let encoded = OnceLock::from(Err("refused by the test".to_owned()));
        Self { offset, body: StreamBody::Command(tick), encoded, stamped: None }
    }

    /// The message's JSON, encoded once however many subscribers send it.
    /// Error cases:
    /// - the message does not encode
    pub fn json(&self) -> Result<&str, &str> {
        self.encoded().map(|e| e.json.as_str()).map_err(String::as_str)
    }

    /// What a signed frame carries of the message, made once however many connections frame it.
    /// Error cases:
    /// - as `json`
    pub fn framed(&self) -> Result<&Framed, &str> {
        let e = self.encoded().map_err(String::as_str)?;
        Ok(e.framed.get_or_init(|| Framed {
            sha256: Sha256::digest(e.json.as_bytes()).into(),
            escaped: serde_json::to_string(&e.json).expect("a string encodes"),
        }))
    }

    fn encoded(&self) -> Result<&Encoded, &String> {
        self.encoded
            .get_or_init(|| {
                serde_json::to_string(self)
                    .map(|json| Encoded { json, framed: OnceLock::new() })
                    .map_err(|e| e.to_string())
            })
            .as_ref()
    }

    /// The stream form of the log entry at `offset`.
    pub fn new(offset: Offset, entry: LogEntry) -> Self {
        let body = match entry {
            LogEntry::Command(c) => StreamBody::Command(c),
            LogEntry::Checkpoint(cp) => StreamBody::Checkpoint(cp),
            LogEntry::Withdrawal(w) => StreamBody::Withdrawal(w),
            LogEntry::Pq(seal) => StreamBody::Pq(seal),
            LogEntry::Mac(mac) => StreamBody::Mac(mac),
            LogEntry::Signer(signer) => StreamBody::Signer(signer),
        };
        Self::from_body(offset, body)
    }
}
