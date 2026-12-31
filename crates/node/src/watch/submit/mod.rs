//! Accepts a client's v2 answer or stream frame on `POST /v1/evidence`. The route exists only when the config sets both
//! `[listen]` and `[prove.client]`. A trader whose browser holds an answer that contradicts the published log can then
//! have it proven.
//!
//! The watcher treats a submission as a line of the client's file (`watch::client`). It checks the signatures as it
//! checks a line and answers 422 when they do not verify. It appends a verified record to the file, and the next poll
//! reads it with the same bounds. Anyone may submit, because each artefact's signatures verify themselves.
//!
//! The poll loop does the checking, because it owns the proofs' state (`Prover::submitted`). The route sends it each
//! record over a channel and waits for the verdict.
//!
//! - The vault's signing key for an epoch is read once and stored.
//! - The vault's verifier checks an ML-DSA signature, and the watcher trusts the verdict for ten minutes, whether the
//!   verifier accepted or rejected the signature. A signature checked within ten minutes is not asked about again.
//! - A budget of chain calls a minute caps the rest.
//! - An address that sends records that do not verify has a smaller allowance.
//!
//! The route holds each client's address in memory, with its limits. When the table of 65,536 addresses fills, it drops
//! the addresses whose limits have refilled, and then the oldest half if the table is still full. At the `info` level
//! and above, it logs and stores nothing about the submitter.

mod append;
pub(super) mod limits;
#[cfg(test)]
mod proxy_tests;
pub(in crate::watch) mod server;
mod service;
#[cfg(test)]
mod tests;

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info};

use crate::limits::ThrottledAlert;
use crate::watch::client::{ClientKind, ClientRecord};
use crate::watch::config::ListenSection;
use crate::watch::prove::artefact::Signed;
use crate::watch::submit::append::{Appended, Appender};
use crate::watch::submit::limits::{Limits, Window};
pub(super) use crate::watch::submit::service::Route;

/// How long the route waits for the watcher's verdict before it answers 503.
pub(in crate::watch) const VERDICT_WAIT: Duration = Duration::from_secs(30);
/// How many seconds a client is told to wait when the watcher is busy or cannot check yet.
const RETRY_LATER: u64 = 30;
/// Why a submission waits when the chain cannot be read, after which the poll leaves the rest of its checks.
pub(in crate::watch) const UNREADABLE: &str = "the chain cannot be read";
/// How many calls of the chain a read of an epoch's signing key makes.
pub(in crate::watch) const SIGNER_READS: usize = 1;
/// How many calls of the chain a check of an ML-DSA signature makes at most: the epoch's key id, the vault's verifier
/// and the verdict.
pub(in crate::watch) const PQ_READS: usize = 3;
/// How many calls of the chain a read of an epoch's ML-DSA key id makes.
pub(in crate::watch) const KEY_ID_READS: usize = 1;
/// Why a submission waits when the minute's chain calls are spent.
pub(in crate::watch) const SPENT: &str = "the watcher's reads of the chain for the minute are spent";

/// What the watcher found of a submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::watch) enum Verdict {
    /// Its signatures verify under its epoch's key, and the watcher does not hold it yet.
    Verified,
    /// The watcher holds it already, in its file of kept answers.
    Known,
    /// It does not verify, or the watcher passes over it for good, as an answer older than all of the 4,096 that it
    /// holds.
    Invalid(&'static str),
    /// The watcher cannot say yet, because the chain cannot be read or its reads for the minute are spent.
    Unavailable(&'static str),
}

/// A submission on its way to the watcher's poll loop, which answers on `reply`.
pub(in crate::watch) struct Check {
    pub signed: Signed,
    pub reply: oneshot::Sender<Verdict>,
    /// The span of the request, which the poll loop enters while it checks the submission, so that the logs of the
    /// route, the check and the append share the request's identifier.
    pub span: tracing::Span,
}

/// The route's answer to one request.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Answer {
    pub status: u16,
    /// Why, for a refusal.
    pub reason: Option<String>,
    /// The seconds a client should wait before it tries again, for a 429 or 503.
    pub retry_after: Option<u64>,
}

impl Answer {
    /// Creates a refusal with `status` and the `reason` that the body gives.
    fn refused(status: u16, reason: impl Into<String>) -> Self {
        Self { status, reason: Some(reason.into()), retry_after: None }
    }

    /// Adds the seconds that a client should wait before it tries again.
    fn after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds);
        self
    }

    /// Creates the answer to a record that the watcher holds now.
    fn done() -> Self {
        Self { status: 204, reason: None, retry_after: None }
    }
}

/// What the route does with a request once its listener has the body.
pub(super) struct Intake {
    limits: Mutex<Limits>,
    /// How many records the route may append in a minute, which the poll can read at its pace.
    stored: Mutex<Window>,
    /// Held while a record is stored, so that copies of one record that arrive together use one stored record.
    storing: tokio::sync::Mutex<()>,
    checks: mpsc::Sender<Check>,
    appender: Appender,
    unwritable: ThrottledAlert,
    saturated: ThrottledAlert,
    pub(super) max_body: usize,
    /// Whether the watcher's start is over. The poll loop checks submissions only after it, so the route answers each
    /// submission 503 at once until then.
    started: watch::Receiver<bool>,
}

impl Intake {
    /// Creates the route over `listen`'s limits. It sends submissions to `checks` and appends the verified ones to
    /// `answers`.
    pub(super) fn new(listen: &ListenSection, answers: std::path::PathBuf, checks: mpsc::Sender<Check>) -> Self {
        let limits = Limits::new(
            listen.requests_per_minute,
            listen.bytes_per_minute,
            listen.connections_per_minute,
            listen.total_bytes_per_minute,
            Instant::now(),
        );
        Self {
            limits: Mutex::new(limits),
            stored: Mutex::new(Window::new(listen.stored_per_minute)),
            storing: tokio::sync::Mutex::new(()),
            checks,
            appender: Appender::new(answers, listen.max_file_bytes),
            unwritable: ThrottledAlert::new(
                "watch_submit_unwritable",
                "a verified submission could not be appended to the client's file; submissions are being refused",
            ),
            saturated: ThrottledAlert::new(
                "watch_submit_saturated",
                "a limit that all clients of the evidence route share is used up; clients are being refused",
            ),
            max_body: listen.max_body_bytes,
            started: watch::channel(true).1,
        }
    }

    /// Returns the intake for a watcher that is starting, and the sender that marks its start as over. Until then the
    /// route answers each submission 503 at once, with no alert.
    pub(super) fn starting(mut self) -> (Self, watch::Sender<bool>) {
        let (started, receiver) = watch::channel(false);
        self.started = receiver;
        (self, started)
    }

    /// Charges a request of `length` body bytes from `client` before its body is read.
    /// Error cases:
    /// - the body is longer than `max_body` (413)
    /// - `client` has used its share, or has sent too many records that did not verify (429)
    pub(super) fn admit(&self, client: IpAddr, length: u64) -> Result<(), Answer> {
        if length > self.max_body as u64 {
            return Err(Answer::refused(413, format!("a body is at most {} bytes", self.max_body)));
        }
        let charged = self.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner).charge(
            client,
            length,
            Instant::now(),
        );
        charged.map_err(|wait| Answer::refused(429, "this address has used its share for the minute").after(wait))
    }

    /// Checks `body`, one record from `client`, with the watcher, and appends it to the client's file when it
    /// verifies. The unit that `admit` took from the address's allowance is given back unless the record did not verify.
    /// The listener does the same in `route`, with a guard that also gives the unit back when the request ends early.
    #[cfg(test)]
    pub(super) async fn submit(&self, client: IpAddr, body: &[u8]) -> Answer {
        let (answer, invalid) = self.judge(body).await;
        if !invalid {
            self.refund(client);
        }
        answer
    }

    /// Gives back the unit that `admit` took from `client`'s allowance of records that do not verify.
    pub(super) fn refund(&self, client: IpAddr) {
        self.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner).refund_invalid(client, Instant::now());
    }

    /// Returns the answer to `body`, and whether the record failed to verify. A record that failed keeps the unit that
    /// `admit` took from the address's allowance.
    pub(super) async fn judge(&self, body: &[u8]) -> (Answer, bool) {
        if !*self.started.borrow() {
            let answer = Answer::refused(503, "the watcher is starting and checks no submission until it has started");
            return (answer.after(RETRY_LATER), false);
        }
        let record: ClientRecord = match serde_json::from_slice(body) {
            Ok(record) => record,
            Err(e) => return (Answer::refused(400, format!("the body is not one answer or frame: {e}")), false),
        };
        if let Err(reason) = shaped(&record) {
            return (Answer::refused(422, reason), true);
        }
        let (epoch, seq) = (record.epoch, record.seq);
        let line = record.line();
        if self.appender.has_appended(&line) {
            return (Answer::done(), false);
        }
        // A line that is in the file already needs only its sync, which a full file does not prevent.
        if self.appender.is_full() && !self.appender.has_written(&line) {
            self.unwritable.raise(&"the client's file is full");
            return (Answer::refused(503, "the watcher's file of answers is full").after(RETRY_LATER), false);
        }
        // The bytes all clients share are charged for the line of a record the route has not appended, so that bodies
        // that are no records, and padding, cannot use them up.
        let total = self
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .charge_total(line.len() as u64, Instant::now());
        if let Err(wait) = total {
            self.saturated.raise(&"the bytes all clients share are used");
            return (Answer::refused(429, "the watcher has used its share of bytes for the minute").after(wait), false);
        }
        let (reply, verdict) = oneshot::channel();
        if self.checks.try_send(Check { signed: record.signed(), reply, span: tracing::Span::current() }).is_err() {
            self.saturated.raise(&"the queue of checks is full");
            let answer = Answer::refused(503, "the watcher has too many submissions to check").after(RETRY_LATER);
            return (answer, false);
        }
        match tokio::time::timeout(VERDICT_WAIT, verdict).await {
            Ok(Ok(Verdict::Verified)) => (self.store(&line, (record.kind, epoch, seq)).await, false),
            Ok(Ok(Verdict::Known)) => (Answer::done(), false),
            Ok(Ok(Verdict::Invalid(reason))) => {
                debug!(epoch, seq, reason, "a submission did not verify");
                (Answer::refused(422, reason), true)
            }
            Ok(Ok(Verdict::Unavailable(reason))) => {
                if reason == SPENT {
                    self.saturated.raise(&"the chain calls for the minute are used");
                }
                debug!(epoch, seq, reason, "a submission could not be checked yet");
                (Answer::refused(503, reason).after(RETRY_LATER), false)
            }
            Ok(Err(_)) | Err(_) => {
                self.saturated.raise(&"the poll did not check a submission in time");
                (Answer::refused(503, "the watcher could not check it in time").after(RETRY_LATER), false)
            }
        }
    }

    /// Appends `line` unless the route has appended it already, or has appended as many records as the poll can read in
    /// a minute. Copies of one record that arrive together use one stored record, because they are stored one at a time.
    async fn store(&self, line: &[u8], (kind, epoch, seq): (ClientKind, u64, u64)) -> Answer {
        let _storing = self.storing.lock().await;
        if self.appender.has_appended(line) {
            return Answer::done();
        }
        let room = self.stored.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take(Instant::now(), 1);
        if !room {
            self.saturated.raise(&"the records the route may store for the minute are used");
            return Answer::refused(503, "the watcher has stored as many answers as it can read for the minute")
                .after(RETRY_LATER);
        }
        match self.appender.append(line).await {
            Ok(Appended::Written) => {
                info!(epoch, seq, ?kind, "a client submitted a record");
                Answer::done()
            }
            Ok(Appended::Repeated) => Answer::done(),
            Err(e) => {
                self.unwritable.raise(&e);
                Answer::refused(503, "the watcher could not store it").after(RETRY_LATER)
            }
        }
    }
}

/// Checks that `record`'s signatures have the lengths of an ECDSA signature and an ML-DSA-65 one. A frame that no chain
/// point signs has no ML-DSA signature.
/// Error cases:
/// - a signature of another length, or a signer epoch of zero
fn shaped(record: &ClientRecord) -> Result<(), &'static str> {
    if record.epoch == 0 {
        return Err("the signer epoch is zero");
    }
    if record.signature.len() != 65 {
        return Err("the ECDSA signature is not 65 bytes");
    }
    if !record.pq_signature.is_empty() && record.pq_signature.len() != engine_wire::PQ_SIGNATURE_BYTES {
        return Err("the ML-DSA-65 signature is not 3,309 bytes");
    }
    Ok(())
}
