//! One follow stint: the signed stream, its frames, and what they say about the copy. The
//! module doc on `Chain` says what extends a copy; this is the wire path that feeds it. Every frame
//! verifies under the followed operator's hybrid identity (`operator_key`): its ECDSA signature as it
//! arrives, and an ML-DSA chain point within the deadline after it (`engine_wire::frames`), which a
//! timer here drives, so a stream that stops sending points while it holds an unconfirmed frame ends
//! the stint. An entry takes its place in the copy as its frame's ECDSA signature verifies, as nothing
//! is held back: one the stint's end leaves unconfirmed stays.

use engine_core::types::AccountId;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use engine_wire::{MAX_HEARTBEAT_INTERVAL_MS, Signer};
use futures_util::{StreamExt, pin_mut};
use rand::Rng;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

use super::{FETCH_TIMEOUT, tls};

/// How often a follower's copy is synced while it takes entries: a member confirms what is synced.
const SYNC_EVERY: Duration = Duration::from_millis(200);
/// How long a follower's stream may stay quiet after an entry before its copy is synced: an operator
/// whose checkpoint waits for a confirmation stamps nothing, so the stream goes quiet at once.
const QUIET: Duration = Duration::from_millis(20);
/// How often a stint checks that its oldest unconfirmed frame is within its deadline while no frame
/// arrives.
const DEADLINE_CHECK: Duration = Duration::from_millis(250);

/// What a signed heartbeat names: the operator's flushed log head, or `None` before its first entry.
#[derive(serde::Deserialize)]
struct Heartbeat {
    head: Option<Offset>,
}
use super::chain::{Chain, Step};
use super::operator::Followed;
use crate::liveness::link::Copy;
use crate::liveness::link::frames::KeptFrame;
use crate::log::{LogEntry, LogWriter, Offset};
use crate::log_heads::{Head, SignedHead};
use crate::sequencer::replay::LiveReplay;
use crate::standby::deployment::Deployed;

/// An entry the operator sealed that the replica refused: the replica may hold part of it, so it is
/// rebuilt from the copy, which did not take the entry.
#[derive(Debug)]
pub(crate) struct ReplicaRefused;

impl std::fmt::Display for ReplicaRefused {
    /// What happened.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the replica refused an entry the operator sealed")
    }
}

impl std::error::Error for ReplicaRefused {}

/// One follow stint: opens a signed stream at the copy's last command, verifies every frame under
/// `signer`, the followed enclave's hybrid identity, checks each heartbeat and entry against the copy
/// (`Chain`), and applies each new entry to `replica`, if any, before appending it, for up to `budget`.
/// Returns the copy's head. A closed, failed, or ended connection returns to re-check the chain; the
/// next stint opens a fresh connection, which the verifier binds, so a spliced connection is never
/// trusted across stints.
/// Error cases:
/// - the connection fails, a frame fails verification, a chain point fails or misses its deadline, or
///   the copy cannot be written
/// - the operator serves its stream only from after the copy's head (`BeforeServed`)
/// - the operator's log no longer extends the copy (a `Rollback`); nothing more is appended
/// - the replica refuses an entry (`ReplicaRefused`), which the copy then does not take
pub(super) async fn follow(
    writer: &mut LogWriter,
    copied: &mut Chain,
    cfg: &impl Deployed,
    following: (&Followed, &Signer),
    budget: Duration,
    replica: Option<&mut LiveReplay>,
    link: Option<&Copy>,
) -> anyhow::Result<Option<Offset>> {
    follow_until(writer, copied, cfg, following, (budget, None), replica, link).await
}

/// One follow stint, as `follow`, that also ends once `until`, if any, turns true or closes.
/// Error cases:
/// - as `follow`, and `until` ended while it still connected
pub(super) async fn follow_until(
    writer: &mut LogWriter,
    copied: &mut Chain,
    cfg: &impl Deployed,
    (followed, signer): (&Followed, &Signer),
    (budget, until): (Duration, Option<tokio::sync::watch::Receiver<bool>>),
    mut replica: Option<&mut LiveReplay>,
    link: Option<&Copy>,
) -> anyhow::Result<Option<Offset>> {
    if let Some(link) = link {
        link.follows(followed.enclave);
    }
    // The replica requires the followed signer's seals under the key the frames verify under, the follower's own,
    // before anything reaches it, a catch-up from the archive included. A replica that took another key from the
    // copy's own entries, or seals under none, is built again expecting it.
    if let Some(replica) = replica.as_deref_mut()
        && !replica.expect(followed.enclave, signer.pq_key().clone())
    {
        let enclave = followed.enclave;
        return Err(anyhow::anyhow!("the copy holds seals of {enclave} under a key the follower did not check")
            .context(ReplicaRefused));
    }
    let mut challenge = [0u8; 32];
    rand::thread_rng().fill(&mut challenge);
    // A link whose reader keeps v2 frames as evidence has the stream carry them, each naming its history.
    let v2 = link.is_some_and(Copy::wants_frames);
    let version = if v2 { "&version=2" } else { "" };
    let path_and_query = format!(
        "/v1/stream?signed=1&heads=1{version}&challenge={}&from={}",
        hex::encode(challenge),
        copied.resume_seq()
    );
    let url = stream_url(&followed.origin, &path_and_query)?;
    let connector = tokio_tungstenite::Connector::Rustls(tls(followed.danger_accept_invalid_certs)?);
    let connect = tokio_tungstenite::connect_async_tls_with_config(
        url.as_str(),
        Some(super::frame_limits::stream_config()),
        false,
        Some(connector),
    );
    let connect = timeout(FETCH_TIMEOUT, connect);
    // The budget runs from here, so the handshake spends it too; a stint that `until` or the budget ends
    // while it still connects ends there, with nothing appended.
    let deadline = async move {
        let ended = async {
            match until {
                Some(mut until) => _ = until.wait_for(|ended| *ended).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = sleep(budget) => {}
            () = ended => {}
        }
    };
    pin_mut!(deadline);
    let connected = tokio::select! {
        connected = connect => connected,
        () = &mut deadline => anyhow::bail!("following ended before the stream at {url} connected"),
    };
    let (mut stream, _) = match connected.context("connecting to the stream timed out")? {
        Ok(connected) => connected,
        // An operator that started from a daily snapshot serves its stream only from after it, naming the archive
        // for what is before: the follower catches up from the archive (`catch_up`).
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status().as_u16() == 400 => {
            let body = response.body().as_deref().map(String::from_utf8_lossy).unwrap_or_default();
            match body.contains("public archive") {
                true => return Err(super::catch_up::BeforeServed(body.into_owned()).into()),
                false => {
                    if let Some(link) = link.filter(|_| v2) {
                        link.pause_frames("the operator refused a version 2 stream");
                    }
                    anyhow::bail!("connecting to {url}: the operator refused the stream: {body}")
                }
            }
        }
        Err(e) => return Err(e).with_context(|| format!("connecting to {url}")),
    };
    anyhow::ensure!(signer.address() == followed.enclave.0, "the frames' identity is not the followed enclave");
    // Whatever the operator's heartbeat interval, it is at most the longest a server may run.
    let connection = engine_wire::Connection::new(challenge, &path_and_query);
    let new = if v2 { engine_wire::FrameVerifier::new_v2 } else { engine_wire::FrameVerifier::new };
    let deployment = engine_wire::Deployment { chain_id: cfg.chain_id(), vault: cfg.vault()?.0 };
    let mut verifier = new(signer.clone(), deployment, connection, MAX_HEARTBEAT_INTERVAL_MS);
    // The verifier's clock: milliseconds since the connection opened, on the monotonic clock.
    let opened = Instant::now();
    let elapsed = move || u64::try_from(opened.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut deadlines = interval(DEADLINE_CHECK);
    deadlines.set_missed_tick_behavior(MissedTickBehavior::Delay);
    copied.begin();
    // The last final head the copy appended in this stint (`final_head`), with the cumulative prefix after it: what a
    // sync makes durable, never what the replica applied before an append that failed.
    let mut appended: Option<(Head, Option<AccountId>)> = None;
    // Every exit path syncs: a later stint resumes the stream from the copy's last command, so an
    // unwritten append would be skipped forever.
    // A connection the host holds open but feeds nothing must not read as a working stint: no
    // frame, no evidence of anything. A bare head or point counts as one; `signed` counts only the
    // frames that verified, which a v2 stream that cannot name its history never sends, and `open`
    // says the stream was still open when the stint's time ran out, as through a trusted-time halt.
    let (mut frames, mut signed, mut open) = (0usize, 0usize, false);
    // The last v2 frame verified, by its place, while no chain point has signed it on both halves.
    let mut unpointed: Option<(u64, KeptFrame)> = None;
    let followed = async {
        // The copy is synced at most every `SYNC_EVERY` once it took entries, or once the stream stays
        // quiet for `QUIET` after one, never an entry at a time: a sync costs milliseconds, which
        // would cap how fast the copy takes the stream. With a member link its durable head is
        // recorded at each, so the operator's confirmations trail its log by little.
        let (mut unsynced, mut synced_at) = (false, Instant::now());
        loop {
            if unsynced && synced_at.elapsed() >= SYNC_EVERY {
                writer.sync().context("syncing the copy")?;
                if let Some(link) = link {
                    durable(link, appended);
                }
                (unsynced, synced_at) = (false, Instant::now());
            }
            let quiet = async {
                match unsynced {
                    true => sleep(QUIET).await,
                    false => std::future::pending().await,
                }
            };
            let frame = {
                // `next` is cancellation-safe: a quiet stream's sync drops it with nothing read.
                let message = tokio::select! {
                    () = &mut deadline => {
                        open = true;
                        break;
                    }
                    _ = deadlines.tick() => {
                        verifier.check(elapsed()).context("a stream frame failed verification")?;
                        continue;
                    }
                    () = quiet => {
                        writer.sync().context("syncing the copy")?;
                        if let Some(link) = link {
                            durable(link, appended);
                        }
                        (unsynced, synced_at) = (false, Instant::now());
                        continue;
                    }
                    message = stream.next() => message,
                };
                let message = message.context("reading the stream")??;
                let text = match message {
                    Message::Text(text) => text,
                    Message::Close(_) => break,
                    // The stream sends text frames; anything else is ignored, as the subscriber side
                    // of the API does with what a subscriber sends.
                    _ => continue,
                };
                // A bare chain point, as the operator's trusted time halts its frames or before a long
                // message, confirms the frames before it.
                if text.starts_with(r#"{"type":"point""#) {
                    let point =
                        verifier.confirm_text(&text, elapsed()).context("a stream frame failed verification")?;
                    // Its ML-DSA half signs the last frame's digest, so with that frame's ECDSA half it is evidence.
                    if let (Some(link), Some(frame)) = (link, unpointed.take().filter(|(n, _)| *n == point.n)) {
                        link.frame(KeptFrame { pq: point.pq, ..frame.1 });
                    }
                    frames += 1;
                    continue;
                }
                // A held head through the operator's trusted-time halt comes bare, verified by its own
                // signature against the followed enclave.
                if let Some(head) = bare_head(&text) {
                    if let Some(link) = link {
                        signed_head(link, head, cfg, (followed, signer))?;
                        frames += 1;
                    }
                    continue;
                }
                let frame = verifier.verify_text(&text, elapsed()).context("a stream frame failed verification")?;
                signed += 1;
                // A chain point's frame, which carries both halves, is evidence of the history it names; a frame
                // between chain points becomes evidence once a bare point over it brings its ML-DSA half.
                unpointed = None;
                if let (Some(link), Some(head), Some(inner)) = (link, frame.head, verifier.inner()) {
                    let kept =
                        KeptFrame { head, inner, sig: frame.sig.clone(), pq: frame.pq.clone().unwrap_or_default() };
                    match frame.pq {
                        Some(_) => link.frame(kept),
                        None => unpointed = Some((frame.n, kept)),
                    }
                }
                frame
            };
            frames += 1;
            let value: serde_json::Value = serde_json::from_str(&frame.msg).context("a stream message is not JSON")?;
            if value.get("type").and_then(serde_json::Value::as_str) == Some("heartbeat") {
                let heartbeat: Heartbeat = serde_json::from_value(value).context("a heartbeat names no log head")?;
                copied.heartbeat(heartbeat.head)?;
                continue;
            }
            if value.get("type").and_then(serde_json::Value::as_str) == Some("log_head") {
                if let Some(link) = link {
                    signed_head(link, value, cfg, (followed, signer))?;
                }
                continue;
            }
            // The operator ends the connection: its signed close, a chain point, confirms every frame.
            if value.get("type").and_then(serde_json::Value::as_str) == Some("close") {
                tracing::debug!(operator = %followed.origin, "the operator closed the stream: {}", frame.msg);
                break;
            }
            let message: crate::sequencer::StreamMsg =
                serde_json::from_value(value).context("a stream message is not a log entry")?;
            let entry = LogEntry::from(message.body);
            if let Step::Extends(chained) = copied.check(message.offset, &entry)? {
                if let Some(replica) = replica.as_deref_mut() {
                    replica.apply(&entry).map_err(|e| e.context(ReplicaRefused))?;
                    if let (Some(copy), LogEntry::Command(command)) = (link, &entry) {
                        let sealer = command.seal.as_ref().map(|seal| seal.signer);
                        copy.linked(command.sequenced.seq, replica.head_link(), sealer);
                    }
                }
                writer.append(&entry).context("appending a stream entry to the copy")?;
                if let Some(copy) = link {
                    copy.appended(message.offset, &entry);
                    if let Some(head) = replica.as_deref().and_then(|replica| final_head(replica, &entry)) {
                        appended = Some(head);
                    }
                }
                copied.extend(message.offset, entry, chained);
                unsynced = true;
            }
        }
        anyhow::ensure!(frames > 0, "the stream delivered no frame in the stint's {budget:?}");
        anyhow::Ok(copied.head())
    }
    .await;
    // A v2 stream that ended having given no frame, however it ended, as an operator with no history to name sends a
    // bare head at most before it drops the stream.
    if let Some(link) = link.filter(|_| v2 && signed == 0 && !open) {
        link.pause_frames("a version 2 stream delivered no frame");
    }
    writer.sync().context("syncing the copy")?;
    if let Some(link) = link {
        durable(link, appended);
    }
    followed
}

/// The WebSocket URL for the stream: the operator's origin with an `http(s)` scheme rewritten to
/// `ws(s)`.
/// Error cases:
/// - the origin is not a URL with an http(s) scheme
pub(super) fn stream_url(origin: &str, path_and_query: &str) -> anyhow::Result<String> {
    let origin = origin.trim_end_matches('/');
    let url = if origin.starts_with("https://") {
        format!("wss://{}{path_and_query}", origin.strip_prefix("https://").unwrap())
    } else if origin.starts_with("http://") {
        format!("ws://{}{path_and_query}", origin.strip_prefix("http://").unwrap())
    } else {
        bail!("[standby].operator must be an http(s) URL, not {origin:?}");
    };
    Ok(url)
}

/// The head `entry`, which the replica just took, makes final for the copy, with the key that sealed its command: a
/// command, until its signer seals (`Cover::seals`), as a release from before the seals writes none, so the copy's tip
/// is final as it was; and from its signer's first verified seal on, only a command its signer's `pq` seal
/// names right after it, which the replica verified under the key it expects, so the entries after it are provisional
/// and a promotion can go on from it with every run end sealed.
pub(super) fn final_head(replica: &LiveReplay, entry: &LogEntry) -> Option<(Head, Option<AccountId>)> {
    match entry {
        LogEntry::Command(command) => {
            let sealer = command.seal.as_ref().map(|seal| seal.signer);
            let sealing = sealer.is_some_and(|sealer| replica.seals(&sealer));
            (!sealing).then(|| (Head { seq: command.sequenced.seq, link: replica.head_link() }, sealer))
        }
        LogEntry::Pq(seal) if replica.last_seq() == Some(seal.seq) => {
            Some((Head { seq: seal.seq, link: seal.prefix }, Some(seal.signer)))
        }
        _ => None,
    }
}

/// Records the last final head the copy appended (`final_head`), if any, as its durable head, once synced: the
/// copy's earlier head stands from its link (`Follower::link_with`) or an earlier sync.
fn durable(link: &Copy, appended: Option<(Head, Option<AccountId>)>) {
    if let Some((head, sealer)) = appended {
        link.durable(head, sealer);
    }
}

/// A signed head the stream carried outside any frame, as the operator sends one while trusted time
/// does not bound its host clock: a JSON object of type `log_head`, which a frame never is.
pub(super) fn bare_head(text: &str) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    (value.get("type").and_then(serde_json::Value::as_str) == Some("log_head")).then_some(value)
}

/// Takes a signed head the operator's stream carried, a message tagged `log_head`, once both halves of its
/// signature are `signer`'s over its digest, the identity the follower holds for the followed enclave's frames:
/// a head no key the vault names signed, or whose ML-DSA half that identity's key did not sign, is refused.
/// Error cases:
/// - the message is no signed head, `signer` is not the followed enclave, or a half is not `signer`'s
pub(super) fn signed_head(
    link: &Copy,
    mut value: serde_json::Value,
    cfg: &impl Deployed,
    (followed, signer): (&Followed, &Signer),
) -> anyhow::Result<()> {
    // The tag names the message; the signed head is the rest of it.
    if let Some(message) = value.as_object_mut() {
        message.remove("type");
    }
    let signed: SignedHead = serde_json::from_value(value).context("a log_head message is no signed head")?;
    anyhow::ensure!(signer.address() == followed.enclave.0, "the heads' identity is not the followed enclave");
    let vault = cfg.vault()?;
    let digest = signed.head.digest(cfg.chain_id(), alloy::primitives::Address::from(vault.0), signed.epoch);
    crate::log_heads::verify_head_pair(signer, digest, &signed.signature, &signed.pq_signature)
        .with_context(|| format!("a signed head is not the followed enclave {}'s", followed.enclave))?;
    link.saw(signed.epoch, signed.head.head);
    link.signed_head(signed);
    Ok(())
}

/// One follow stint of a `--standby` node: the operator's key read, the connection and the stream share
/// one deadline, `budget` from now.
/// Error cases:
/// - the key read takes the budget or fails, or see `follow`
pub(super) async fn standby_stint(
    writer: &mut LogWriter,
    copied: &mut Chain,
    cfg: &impl Deployed,
    (keys, operator): (&mut super::OperatorKeys, &super::operator::Followed),
    budget: Duration,
) -> anyhow::Result<Option<Offset>> {
    let started = tokio::time::Instant::now();
    let signer = match timeout(budget, keys.signer(cfg, operator)).await {
        Ok(signer) => signer.context("the operator's ML-DSA key")?,
        Err(_) => anyhow::bail!("reading the operator's ML-DSA key took the stint's budget"),
    };
    follow(writer, copied, cfg, (operator, &signer), budget.saturating_sub(started.elapsed()), None, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_log_head_outside_any_frame_is_taken_as_a_bare_head() {
        let head = r#"{"type":"log_head","epoch":1,"signature":"0x00"}"#;
        assert!(bare_head(head).is_some());
        let framed = serde_json::json!({ "v": 1, "n": 0, "time": 1, "msg": head, "sig": "0x00" }).to_string();
        assert!(bare_head(&framed).is_none(), "a frame carrying a head is verified as a frame");
        assert!(bare_head(r#"{"type":"heartbeat"}"#).is_none());
        assert!(bare_head("not json").is_none());
    }
}
