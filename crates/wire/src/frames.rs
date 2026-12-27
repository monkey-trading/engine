//! Signed stream frames. Each frame's ECDSA signature covers its digest, which hashes the frame before
//! it, so an ML-DSA signature over one frame's digest covers that frame and every frame before it on
//! the connection: a chain point. The server signs ECDSA on every frame and ML-DSA on chain points,
//! which go in the frame's `pq`: every heartbeat, a close, and a data frame once
//! `PQ_POINT_INTERVAL_MS`, `PQ_POINT_FRAMES` frames or `PQ_POINT_BYTES` have passed since the last point,
//! whichever comes first. A message of `PQ_POINT_BYTES` or more goes alone between points, after a bare
//! point (`BarePoint`) over the frames before it, so none of them waits behind its transfer. No frame waits
//! for a point.
//!
//! A client shows a frame as soon as its ECDSA signature verifies, and holds it as confirmed once a
//! chain point covers it. Its `FrameVerifier` fails the connection at a point whose ML-DSA signature does
//! not verify, and when the oldest frame not yet confirmed waits longer than the heartbeat interval plus
//! `PQ_GRACE_MS` on the client's own monotonic clock, or `PQ_FRAME_BUDGET` frames, for a point. The
//! client drives that deadline (`FrameVerifier::check`), so a connection that falls silent while it holds
//! an unconfirmed frame fails too. A connection that ends with frames after its last point leaves them
//! unconfirmed (`FrameVerifier::unconfirmed`). A server whose trusted time halts sends, bare, a point over
//! the last frame it sent, which needs no new time, so no frame stays unconfirmed into the halt. A client
//! resumes a connection after the offset of the last log message a point confirmed
//! (`FrameVerifier::confirmed_offset`), and takes what the new connection sends again in place of what it
//! showed after it. Every identity holds an ML-DSA key, so a point is required whatever the frames carry.
//!
//! A connection opened with `version=2` carries v2 frames (`FRAME_VERSION_V2`), each naming the history it comes from
//! in its `head` and signed over the v2 digest (`history`); a verifier made with `FrameVerifier::new_v2` takes no
//! other.

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sha3::{Digest, Keccak256};

use crate::hybrid::{check_ecdsa, verify_pq};
use crate::{Deployment, Error, FRAME_TAG_V2, Head, Signer, digest_of_inner, frame_inner, request_hash};

/// The frame digest's domain tag.
pub const FRAME_TAG: &[u8] = b"engine.frame.v1";
/// The envelope version this server's v1 frames carry in `v`, with `pq` at chain points.
pub const FRAME_VERSION: u8 = 2;
/// The envelope version of a v2 frame, which names its history in `head` and is signed over the v2 digest.
pub const FRAME_VERSION_V2: u8 = 3;
/// The longest heartbeat interval a server may run: a verifier that does not know a deployment's
/// interval assumes it.
pub const MAX_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
/// How long past the heartbeat interval a verifier waits for a chain point: delivery and scheduling.
pub const PQ_GRACE_MS: u64 = 2_000;
/// A data frame is a chain point once this long has passed since the last point.
pub const PQ_POINT_INTERVAL_MS: u64 = 1_000;
/// A data frame is a chain point once this many frames have passed since the last point: the frame
/// this many places after it.
pub const PQ_POINT_FRAMES: u64 = 128;
/// A data frame is a chain point once its escaped message and those since the last point reach this many
/// bytes, and a message this long goes alone between points: a bare point over the frames before it
/// first, then its frame, a point. So under twice this in messages, with the frames' envelopes and the
/// point's ML-DSA signature, about 160 KiB, crosses the link between a frame's arrival and the point that
/// confirms it, about 1.3 s at 1 Mbit/s, however long one message is. A typical log entry's frame is under
/// 1 KiB, so `PQ_POINT_FRAMES` places most points.
pub const PQ_POINT_BYTES: usize = 64 * 1024;
/// A verifier fails a connection whose oldest unconfirmed frame and the frames after it reach this many
/// with no chain point among them.
pub const PQ_FRAME_BUDGET: u64 = 512;
const _: () = assert!(PQ_POINT_FRAMES < PQ_FRAME_BUDGET, "a server's points come well within a verifier's budget");
const _: () = assert!(PQ_POINT_INTERVAL_MS <= MAX_HEARTBEAT_INTERVAL_MS, "a heartbeat is a point too");

/// The request that opened a signed stream connection, which every frame on it binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Connection {
    /// The challenge the client opened the connection with.
    pub challenge: [u8; 32],
    /// The request hash of the `GET` that opened it.
    pub request: [u8; 32],
}

/// One message on a signed stream connection. `msg` is the unsigned stream's message as a JSON
/// string, so the bytes the signature covers survive a JSON round trip. `pq`, on a chain point, is
/// the ML-DSA-65 signature over `engine.hybrid.v1` and the frame's digest, in standard base64. `head`, on a v2 frame,
/// is the history it names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFrame {
    pub v: u8,
    pub n: u64,
    pub time: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<Head>,
    pub msg: String,
    pub sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<String>,
}

/// A chain point the server sends bare, outside any frame, when trusted time halts the frames and before
/// a message of `PQ_POINT_BYTES` or more: the ML-DSA-65 signature over `engine.hybrid.v1` and the digest
/// of frame `n`, the last it sent, which confirms it and every frame before it. As JSON,
/// `{"type":"point","n":…,"pq":"…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "PointJson", from = "PointJson")]
pub struct BarePoint {
    pub n: u64,
    pub pq: String,
}

/// A bare point as JSON: its `type` a field like the others, so a point reads whatever its fields' order.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointJson {
    #[serde(rename = "type")]
    kind: PointKind,
    n: u64,
    pq: String,
}

/// The one `type` a bare point carries.
#[derive(Serialize, Deserialize)]
enum PointKind {
    #[serde(rename = "point")]
    Point,
}

/// Checks one connection's frames in order, and which of them a chain point has confirmed. Once a
/// frame fails, every later one does too: a connection that has dropped, repeated, altered, or spliced
/// in a frame, or held one past its deadline, is closed, not trusted again.
pub struct FrameVerifier {
    /// The envelope version every frame on the connection carries: `FRAME_VERSION`, or `FRAME_VERSION_V2`.
    version: u8,
    signer: Signer,
    deployment: Deployment,
    connection: Connection,
    /// How long the oldest unconfirmed frame may wait for a chain point: the heartbeat interval and
    /// `PQ_GRACE_MS`.
    budget_ms: u64,
    /// The `n` the next frame must carry; `None` once a frame has failed.
    next: Option<u64>,
    /// The digest of the last frame verified; zero before the first.
    previous: [u8; 32],
    /// The last frame verified, whether or not a later one failed.
    last: Option<u64>,
    /// The last frame a chain point confirmed, with every frame before it.
    confirmed: Option<u64>,
    /// The oldest frame verified since the last chain point, and its arrival on the caller's clock.
    waiting: Option<(u64, u64)>,
    /// The offset of the newest log message verified, and of the newest a chain point confirmed.
    offsets: (Option<String>, Option<String>),
    /// The history the last frame verified names, and the hash of everything else it binds (`frame_inner`), which a
    /// fault proof takes beside the history; `None` on a v1 connection.
    head: Option<Head>,
    inner: Option<[u8; 32]>,
}

/// Why a received frame's text does not verify.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The text is not a signed frame's JSON; the parser's reason follows.
    #[error("not a signed frame: {0}")]
    NotAFrame(String),
    #[error(transparent)]
    Refused(#[from] Error),
}

impl From<BarePoint> for PointJson {
    /// The point, tagged.
    fn from(point: BarePoint) -> Self {
        Self { kind: PointKind::Point, n: point.n, pq: point.pq }
    }
}

impl From<PointJson> for BarePoint {
    /// The point its tagged JSON holds.
    fn from(json: PointJson) -> Self {
        Self { n: json.n, pq: json.pq }
    }
}

impl Connection {
    /// The connection a client opened with `challenge` by `GET` of `path_and_query`, exactly as it
    /// sent it.
    pub fn new(challenge: [u8; 32], path_and_query: &str) -> Self {
        Self { challenge, request: request_hash("GET", path_and_query) }
    }
}

impl FrameVerifier {
    /// A verifier for `connection` from its first frame, signed by `signer`, from a server whose
    /// heartbeat interval is `heartbeat_interval_ms`: `MAX_HEARTBEAT_INTERVAL_MS` for a caller that does
    /// not know the deployment's.
    pub fn new(signer: Signer, deployment: Deployment, connection: Connection, heartbeat_interval_ms: u64) -> Self {
        Self {
            version: FRAME_VERSION,
            signer,
            deployment,
            connection,
            budget_ms: heartbeat_interval_ms.saturating_add(PQ_GRACE_MS),
            next: Some(0),
            previous: [0; 32],
            last: None,
            confirmed: None,
            waiting: None,
            offsets: (None, None),
            head: None,
            inner: None,
        }
    }

    /// `new`, for a connection opened with `version=2`, whose frames are all v2 frames: a v1 frame fails it.
    pub fn new_v2(signer: Signer, deployment: Deployment, connection: Connection, heartbeat_interval_ms: u64) -> Self {
        Self { version: FRAME_VERSION_V2, ..Self::new(signer, deployment, connection, heartbeat_interval_ms) }
    }

    /// Checks the connection's next frame, which arrived at `now_ms` on the caller's monotonic clock:
    /// its version, its place, the signer's ECDSA signature over it and the frame before it, and, on a
    /// chain point, the signer's ML-DSA signature, which confirms it and every frame before it.
    /// Error cases:
    /// - an earlier frame failed, or the oldest unconfirmed frame's deadline passed before `now_ms`
    /// - the frame's version is not the connection's, or a v2 frame names no head or a v1 frame one
    /// - its `n` is not the next place: a frame was dropped, repeated, or reordered
    /// - its ECDSA signature is malformed, or not the signer's over this deployment, connection,
    ///   previous frame, place, time, and message
    /// - its `pq` is not 3,309 bytes of base64 or not the signer's ML-DSA signature over the same digest,
    ///   or it carries none and the frames waiting for a point reach `PQ_FRAME_BUDGET`
    pub fn verify(&mut self, frame: &SignedFrame, now_ms: u64) -> Result<(), Error> {
        self.check(now_ms)?;
        let expected = self.next.take().ok_or(Error::ConnectionFailed)?;
        if frame.v != self.version {
            return Err(Error::UnsupportedVersion { got: frame.v, want: self.version });
        }
        if frame.n != expected {
            return Err(Error::OutOfSequence { expected, got: frame.n });
        }
        let (deployment, connection, previous) = (&self.deployment, &self.connection, &self.previous);
        let (digest, inner) = match (self.version, &frame.head) {
            (FRAME_VERSION_V2, Some(head)) => {
                let msg = Sha256::digest(frame.msg.as_bytes()).into();
                let inner = frame_inner(connection, previous, frame.n, frame.time, &msg);
                (digest_of_inner(FRAME_TAG_V2, deployment, head, &inner), Some(inner))
            }
            (FRAME_VERSION, None) => {
                (frame_digest(deployment, connection, previous, frame.n, frame.time, &frame.msg), None)
            }
            _ => return Err(Error::FrameHead),
        };
        check_ecdsa(&self.signer.address(), &digest, &frame.sig)?;
        match &frame.pq {
            Some(pq) => {
                verify_pq(self.signer.pq_key(), &digest, pq)?;
                (self.confirmed, self.waiting) = (Some(frame.n), None);
            }
            None => {
                let (oldest, _) = *self.waiting.get_or_insert((frame.n, now_ms));
                if frame.n - oldest + 1 >= PQ_FRAME_BUDGET {
                    return Err(Error::PqFrameBudget { oldest });
                }
            }
        }
        (self.previous, self.last, self.head, self.inner) = (digest, Some(frame.n), frame.head, inner);
        if let Some(offset) = offset_of(&frame.msg) {
            self.offsets.0 = Some(offset.to_owned());
        }
        if self.confirmed == Some(frame.n) {
            self.offsets.1.clone_from(&self.offsets.0);
        }
        self.next = expected.checked_add(1);
        Ok(())
    }

    /// Checks a bare chain point, which arrived at `now_ms` on the caller's monotonic clock: the signer's
    /// ML-DSA signature over the digest of the last frame verified, which confirms it and every frame
    /// before it.
    /// Error cases:
    /// - an earlier frame failed, or the oldest unconfirmed frame's deadline passed before `now_ms`
    /// - the point names another frame than the last verified, or none was
    /// - its `pq` is not 3,309 bytes of base64 or not the signer's ML-DSA signature over that frame's
    ///   digest
    pub fn confirm(&mut self, point: &BarePoint, now_ms: u64) -> Result<(), Error> {
        self.check(now_ms)?;
        if self.last != Some(point.n) {
            self.next = None;
            return Err(Error::MisplacedPoint { got: point.n });
        }
        verify_pq(self.signer.pq_key(), &self.previous, &point.pq).inspect_err(|_| self.next = None)?;
        (self.confirmed, self.waiting) = (Some(point.n), None);
        self.offsets.1.clone_from(&self.offsets.0);
        Ok(())
    }

    /// Checks a bare chain point from its JSON text, as received at `now_ms`, and returns it. Text that is
    /// not a bare point fails the connection like any other failed frame.
    /// Error cases:
    /// - an earlier frame failed
    /// - the text is not a bare point
    /// - see `confirm`
    pub fn confirm_text(&mut self, text: &str, now_ms: u64) -> Result<BarePoint, FrameError> {
        if self.next.is_none() {
            return Err(Error::ConnectionFailed.into());
        }
        let point: BarePoint = serde_json::from_str(text).map_err(|err| {
            self.next = None;
            FrameError::NotAFrame(err.to_string())
        })?;
        self.confirm(&point, now_ms)?;
        Ok(point)
    }

    /// Checks the connection's next frame from its JSON text, as received at `now_ms`, and returns it.
    /// Text that is not a signed frame fails the connection like any other failed frame.
    /// Error cases:
    /// - an earlier frame failed
    /// - the text is not a signed frame
    /// - see `verify`
    pub fn verify_text(&mut self, text: &str, now_ms: u64) -> Result<SignedFrame, FrameError> {
        if self.next.is_none() {
            return Err(Error::ConnectionFailed.into());
        }
        let frame: SignedFrame = serde_json::from_str(text).map_err(|err| {
            self.next = None;
            FrameError::NotAFrame(err.to_string())
        })?;
        self.verify(&frame, now_ms)?;
        Ok(frame)
    }

    /// Checks, at `now_ms` on the caller's monotonic clock, that the oldest unconfirmed frame is still
    /// within its deadline, and fails the connection once it is not. The caller runs it on a timer as
    /// well as on each frame, so a connection that falls silent holding an unconfirmed frame fails at
    /// the deadline.
    /// Error cases:
    /// - an earlier frame failed
    /// - the oldest unconfirmed frame arrived more than the heartbeat interval and `PQ_GRACE_MS` before
    ///   `now_ms`
    pub fn check(&mut self, now_ms: u64) -> Result<(), Error> {
        if self.next.is_none() {
            return Err(Error::ConnectionFailed);
        }
        match self.waiting {
            Some((oldest, arrived)) if now_ms.saturating_sub(arrived) > self.budget_ms => {
                self.next = None;
                Err(Error::PqDeadline { oldest, budget_ms: self.budget_ms })
            }
            _ => Ok(()),
        }
    }

    /// The last frame a chain point covered, with every frame before it; `None` before one.
    pub fn confirmed(&self) -> Option<u64> {
        self.confirmed
    }

    /// The frames verified since the last chain point, first and last, which a connection that ends
    /// here leaves unconfirmed; `None` when there are none.
    pub fn unconfirmed(&self) -> Option<(u64, u64)> {
        let (oldest, _) = self.waiting?;
        Some((oldest, self.last.expect("a frame waiting for a point was verified")))
    }

    /// The offset of the newest log message a chain point confirmed, after which a client resumes the
    /// stream (`after=`) once this connection ends, taking what the new one sends in place of what it
    /// showed after it; `None` before one.
    pub fn confirmed_offset(&self) -> Option<&str> {
        self.offsets.1.as_deref()
    }

    /// The history the last frame verified names: its signer epoch, turn assignment and log head; `None` on a v1
    /// connection or before a frame.
    pub fn head(&self) -> Option<Head> {
        self.head
    }

    /// The hash of everything but its history that the last frame verified binds (`frame_inner`), which a fault proof
    /// takes beside its history; `None` on a v1 connection or before a frame.
    pub fn inner(&self) -> Option<[u8; 32]> {
        self.inner
    }
}

/// The offset a log message's JSON starts with, `{"offset":"<seq>:<index>"`, as the stream writes every
/// log message; `None` for any other message.
fn offset_of(msg: &str) -> Option<&str> {
    let rest = msg.strip_prefix(r#"{"offset":""#)?;
    let offset = &rest[..rest.find('"')?];
    let (seq, index) = offset.split_once(':')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (digits(seq) && digits(index)).then_some(offset)
}

/// The digest a signature over frame `n` of `connection` covers, where `previous` is the digest of
/// frame `n - 1`, or 32 zero bytes for frame 0.
pub fn frame_digest(
    deployment: &Deployment,
    connection: &Connection,
    previous: &[u8; 32],
    n: u64,
    time_ms: u64,
    msg: &str,
) -> [u8; 32] {
    frame_digest_of_hash(deployment, connection, previous, n, time_ms, &Sha256::digest(msg.as_bytes()).into())
}

/// `frame_digest` for a message whose SHA-256 the caller already has, so one message framed on
/// many connections is hashed once.
pub fn frame_digest_of_hash(
    deployment: &Deployment,
    connection: &Connection,
    previous: &[u8; 32],
    n: u64,
    time_ms: u64,
    msg_sha256: &[u8; 32],
) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(FRAME_TAG);
    h.update(deployment.chain_id.to_be_bytes());
    h.update(deployment.vault);
    h.update(connection.challenge);
    h.update(connection.request);
    h.update(previous);
    h.update(n.to_be_bytes());
    h.update(time_ms.to_be_bytes());
    h.update(msg_sha256);
    h.finalize().into()
}
#[cfg(test)]
mod tests;
