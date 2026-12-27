//! Checking a node's signed answers offline, as `engine verify-response` and `engine verify-frames`
//! do: a response saved with `curl -D <headers> -o <body>`, against the request the client sent, or
//! a signed stream connection's frames saved one per line from its first, against the request that
//! opened it; both against the attested enclave identity, the deployment, and the client's
//! challenge. Both verify under the enclave's address and the ML-DSA key the verifier names
//! (`PqKeyArgs`): a response only with both halves of its hybrid signature, and frames with ECDSA on
//! each and ML-DSA at the chain points that confirm them, each within its deadline on the arrival
//! times saved beside them. A client that asked for v2 answers or frames (`--answer-version 2`) takes only those,
//! which also name the history they come from. The digests and checks are `engine_wire`'s, which a browser runs too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use clap::Args;
use engine_core::types::AccountId;
use engine_verify::AttestationBundle;
use engine_wire::{
    BarePoint, CHALLENGE_HEADER, Connection, Deployment, EPOCH_HEADER, FrameVerifier, HISTORY_SEQ_HEADER, Head,
    POSITION_HEADER, PQ_SIGNATURE_HEADER, PREFIX_HEADER, PqPublicKey, Received, SEQ_HEADER, SIGNATURE_HEADER, Signer,
    TIME_HEADER, TURN_HEADER, verify_received, verify_received_v2,
};
pub use engine_wire::{SentRequest, VerifiedResponse};

/// What a saved connection's frames show: how many verified, the last a chain point confirmed with
/// every frame before it, and the first and last verified after that point, which the connection
/// left unconfirmed.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedFrames {
    pub count: u64,
    pub confirmed: Option<u64>,
    pub unconfirmed: Option<(u64, u64)>,
    /// The history the last frame names, on a v2 connection, and the hash of everything else it binds, which a fault
    /// proof takes beside the history.
    pub head: Option<(Head, [u8; 32])>,
}

/// What a verified response's signature vouches for besides its body, and the history a v2 answer names with the
/// hash of everything else it binds (`engine_wire::response_inner`), which a fault proof takes beside the history.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedAnswer {
    pub response: VerifiedResponse,
    pub head: Option<(Head, [u8; 32])>,
}

/// A saved connection: its frames, one a line, each frame's arrival in milliseconds on one monotonic
/// clock when the recorder saved them, and the heartbeat interval of the server that sent them.
pub struct SavedFrames<'a> {
    pub frames: &'a Path,
    pub arrivals: Option<&'a Path>,
    pub heartbeat_interval_ms: u64,
}

/// Who must have signed an answer, for which deployment, and under the challenge the client sent.
pub struct Expected {
    /// The enclave identity a verified attestation names: its address and, at a response and a frame's
    /// chain points, its ML-DSA key.
    pub signer: Signer,
    pub chain_id: u64,
    pub vault: AccountId,
    pub challenge: [u8; 32],
    /// The version of answers and frames the client asked for: 1, or 2, which also name their history.
    pub version: u8,
}

/// Who must have signed an answer, for which deployment, and under which challenge, as
/// `engine verify-response` and `engine verify-frames` take them.
#[derive(Args)]
pub struct AnswerArgs {
    /// The enclave address the node's verified attestation names.
    #[arg(long)]
    pub signer: AccountId,
    /// The custody chain id of the deployment the node serves.
    #[arg(long)]
    pub chain_id: u64,
    /// The custody vault of the deployment the node serves.
    #[arg(long)]
    pub vault: AccountId,
    /// The 64 hex characters the client sent as its challenge; 64 zeros when it sent none.
    #[arg(long, value_parser = parse_challenge_arg)]
    pub challenge: [u8; 32],
    /// The version the client asked for: 2 when it sent `X-Engine-Version: 2`, or opened the stream with
    /// `version=2`. A v2 client takes only v2 answers and frames, which name the history they come from.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
    pub answer_version: u8,
}

/// The enclave's ML-DSA-65 key, which a response's second signature must verify under: exactly one
/// of a key file or the attestation that serves it.
#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct PqKeyArgs {
    /// A file holding the enclave's ML-DSA-65 public key in base64, as `/v1/attestation` serves it in
    /// `pq_public_key`.
    #[arg(long)]
    pub pq_key: Option<PathBuf>,
    /// The attestation `/v1/attestation` served, as `engine verify-attestation` verified it: the key
    /// its v2 bundle binds, for the address `--signer` names.
    #[arg(long)]
    pub attestation: Option<PathBuf>,
}

impl Expected {
    fn deployment(&self) -> Deployment {
        Deployment { chain_id: self.chain_id, vault: self.vault.0 }
    }
}

impl AnswerArgs {
    /// The deployment and challenge to verify against, for `signer`.
    pub fn expected(&self, signer: Signer) -> Expected {
        Expected {
            signer,
            chain_id: self.chain_id,
            vault: self.vault,
            challenge: self.challenge,
            version: self.answer_version,
        }
    }
}

impl PqKeyArgs {
    /// The identity a response by `address` must be signed by.
    /// Error cases:
    /// - the key file cannot be read or is not base64 of an ML-DSA-65 key
    /// - the attestation cannot be read, serves another address, or its bundle binds no ML-DSA key or
    ///   another than the one it serves
    pub fn signer(&self, address: AccountId) -> anyhow::Result<Signer> {
        let pq = match (&self.pq_key, &self.attestation) {
            (Some(file), None) => {
                let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
                PqPublicKey::from_base64(&text)
                    .with_context(|| format!("{} is not an ML-DSA-65 key", file.display()))?
            }
            (None, Some(file)) => attested_key(file, address)?,
            _ => bail!("name exactly one of --pq-key and --attestation"),
        };
        Ok(Signer::hybrid(address.0, pq))
    }
}

impl VerifiedFrames {
    /// The line `engine verify-frames` prints for these frames, verified under `expected`'s identity:
    /// how many, by whom, the last a chain point confirmed and the frames after it.
    pub fn summary(&self, expected: &Expected) -> String {
        let key = hex::encode(expected.signer.pq_key().key_id());
        let confirmed =
            self.confirmed.map_or_else(|| "none confirmed".to_owned(), |n| format!("confirmed through n {n}"));
        let unconfirmed = self.unconfirmed.map(|(first, last)| format!(", n {first} to {last} unconfirmed"));
        format!(
            "verified: {} frames, n 0 to {}, signed by 0x{} and ML-DSA key 0x{key}; {confirmed}{}",
            self.count,
            self.count.saturating_sub(1),
            hex::encode(expected.signer.address()),
            unconfirmed.unwrap_or_default()
        ) + &self.head.map(|named| format!("; the last names {}", history(named))).unwrap_or_default()
    }
}

impl VerifiedAnswer {
    /// The line `engine verify-response` prints for this answer, verified under `expected`'s identity.
    pub fn summary(&self, expected: &Expected) -> String {
        let r = &self.response;
        format!(
            "verified: status {}, signed by {} and ML-DSA key 0x{} at {} ms, log head seq {}",
            r.status,
            AccountId(expected.signer.address()),
            hex::encode(expected.signer.pq_key().key_id()),
            r.time_ms,
            r.head_seq
        ) + &self.head.map(|named| format!(", naming {}", history(named))).unwrap_or_default()
    }
}

/// A v2 answer's or frame's history, and its inner hash, as `engine verify-response` and `verify-frames` print them.
fn history((head, inner): (Head, [u8; 32])) -> String {
    format!(
        "signer epoch {}, turn {} position {}, prefix {} at seq {}, inner {}",
        head.epoch,
        head.turn,
        head.position,
        engine_wire::prefix_hex(&head.prefix),
        head.seq,
        engine_wire::prefix_hex(&inner)
    )
}

/// Parses a challenge argument: 64 hex characters, as the client sent it.
/// Error cases:
/// - not exactly 64 hex characters
pub fn parse_challenge_arg(text: &str) -> Result<[u8; 32], String> {
    engine_wire::parse_challenge(text).ok_or_else(|| "a challenge is 64 hex characters, without 0x".to_owned())
}

/// Verifies the response whose status line and headers are in `headers` and whose body is in
/// `body`, as the answer to `request`.
/// Error cases:
/// - either file cannot be read
/// - see `verify_saved_response`
pub fn verify_response_files(
    expected: &Expected,
    request: &SentRequest<'_>,
    headers: &Path,
    body: &Path,
) -> anyhow::Result<VerifiedAnswer> {
    let headers = std::fs::read_to_string(headers).with_context(|| format!("reading {}", headers.display()))?;
    let body = std::fs::read(body).with_context(|| format!("reading {}", body.display()))?;
    verify_saved_response(expected, request, &headers, &body)
}

/// Verifies the frames in `saved`, one JSON frame a line from the first of the connection that `GET`
/// of `path_and_query` opened, each at its arrival, or all at once without arrivals, when only the
/// points and the frame budget are checked.
/// Error cases:
/// - a file cannot be read, or the arrivals are not one decimal number a line, frame or bare point
/// - see `verify_saved_frames`
pub fn verify_frames_file(
    expected: &Expected,
    path_and_query: &str,
    saved: &SavedFrames<'_>,
) -> anyhow::Result<VerifiedFrames> {
    let read = |path: &Path| std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()));
    let text = read(saved.frames)?;
    let arrivals = saved.arrivals.map(|path| arrivals(&read(path)?)).transpose()?;
    verify_saved_frames(expected, path_and_query, &text, arrivals.as_deref(), saved.heartbeat_interval_ms)
}

/// The arrivals in `text`, one decimal number of milliseconds a non-empty line.
/// Error cases:
/// - a line is not a decimal number
fn arrivals(text: &str) -> anyhow::Result<Vec<u64>> {
    let lines = text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty());
    lines.map(|(index, line)| line.trim().parse().with_context(|| format!("arrival line {}", index + 1))).collect()
}

/// Verifies a response from its headers as `curl -D` writes them and its body as sent, with the
/// checks `engine_wire::verify_received` runs for every client, or `verify_received_v2` for a v2 client.
/// Error cases:
/// - the headers have no status line, or name a signature header twice
/// - see `verify_received` and `verify_received_v2`
fn verify_saved_response(
    expected: &Expected,
    request: &SentRequest<'_>,
    headers: &str,
    body: &[u8],
) -> anyhow::Result<VerifiedAnswer> {
    let (status, signed) = parse_headers(headers)?;
    let header = |name: &str| signed.get(name).map(String::as_str);
    let received = Received {
        status,
        signature: header(SIGNATURE_HEADER),
        pq_signature: header(PQ_SIGNATURE_HEADER),
        time: header(TIME_HEADER),
        seq: header(SEQ_HEADER),
        challenge: header(CHALLENGE_HEADER),
        epoch: header(EPOCH_HEADER),
        turn: header(TURN_HEADER),
        position: header(POSITION_HEADER),
        history_seq: header(HISTORY_SEQ_HEADER),
        prefix: header(PREFIX_HEADER),
        body,
    };
    let (signer, deployment, challenge) = (&expected.signer, &expected.deployment(), &expected.challenge);
    if expected.version == 2 {
        let v2 = verify_received_v2(signer, deployment, challenge, request, &received)?;
        let response = VerifiedResponse { status: v2.status, time_ms: v2.time_ms, head_seq: v2.head_seq };
        return Ok(VerifiedAnswer { response, head: Some((v2.head, v2.inner)) });
    }
    Ok(VerifiedAnswer { response: verify_received(signer, deployment, challenge, request, &received)?, head: None })
}

/// Verifies the frames, one a line, of the connection `GET` of `path_and_query` opened, and the bare
/// chain points among them, each at its arrival in `arrivals`, or all at 0, from a server whose
/// heartbeat interval is `heartbeat_interval_ms`.
/// Error cases:
/// - there are no frames, or `arrivals` holds another count than the lines
/// - a line is not a signed frame, or its frame fails (see `FrameVerifier::verify_text`)
fn verify_saved_frames(
    expected: &Expected,
    path_and_query: &str,
    text: &str,
    arrivals: Option<&[u64]>,
    heartbeat_interval_ms: u64,
) -> anyhow::Result<VerifiedFrames> {
    let connection = Connection::new(expected.challenge, path_and_query);
    let new = if expected.version == 2 { FrameVerifier::new_v2 } else { FrameVerifier::new };
    let mut verifier = new(expected.signer.clone(), expected.deployment(), connection, heartbeat_interval_ms);
    let lines: Vec<(usize, &str)> = text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()).collect();
    ensure!(!lines.is_empty(), "no frames");
    if let Some(arrivals) = arrivals {
        ensure!(
            arrivals.len() == lines.len(),
            "{} arrivals for {} lines of frames and bare points",
            arrivals.len(),
            lines.len()
        );
    }
    let mut count = 0u64;
    for (at, (index, line)) in lines.iter().enumerate() {
        let arrived = arrivals.map_or(0, |arrivals| arrivals[at]);
        // A bare chain point, as the server's trusted time halts or before a long message, confirms the
        // frames before it. A frame fails to read as one at its first field.
        let verified = match serde_json::from_str::<BarePoint>(line) {
            Ok(point) => verifier.confirm(&point, arrived).map_err(Into::into),
            Err(_) => verifier.verify_text(line, arrived).map(|_| count += 1),
        };
        verified.with_context(|| format!("line {}", index + 1))?;
    }
    let (confirmed, unconfirmed) = (verifier.confirmed(), verifier.unconfirmed());
    let head = verifier.head().zip(verifier.inner());
    Ok(VerifiedFrames { count, confirmed, unconfirmed, head })
}

/// The `X-Engine-*` headers a v1 or v2 answer's check reads.
const SIGNED_HEADERS: [&str; 10] = [
    SIGNATURE_HEADER,
    PQ_SIGNATURE_HEADER,
    TIME_HEADER,
    SEQ_HEADER,
    CHALLENGE_HEADER,
    EPOCH_HEADER,
    TURN_HEADER,
    POSITION_HEADER,
    HISTORY_SEQ_HEADER,
    PREFIX_HEADER,
];

/// The status and the `X-Engine-*` headers of the last response in `text`, which may hold an
/// informational response before it, as `curl -D` writes them.
/// Error cases:
/// - no status line
/// - an `X-Engine-*` header appears twice
fn parse_headers(text: &str) -> anyhow::Result<(u16, BTreeMap<String, String>)> {
    let mut parsed = None;
    for line in text.lines().map(str::trim) {
        if let Some(status_line) = line.strip_prefix("HTTP/") {
            let status = status_line.split_whitespace().nth(1).and_then(|status| status.parse().ok());
            parsed = Some((status.with_context(|| format!("status line {line:?}"))?, BTreeMap::new()));
        } else if let (Some((_, headers)), Some((name, value))) = (parsed.as_mut(), line.split_once(':')) {
            let name = name.trim().to_ascii_lowercase();
            if SIGNED_HEADERS.contains(&name.as_str())
                && headers.insert(name.clone(), value.trim().to_owned()).is_some()
            {
                bail!("{name} appears twice");
            }
        }
    }
    parsed.context("no status line: not the headers curl -D writes")
}

/// The ML-DSA-65 key the attestation in `file` serves for `address`, once its v2 bundle names that
/// address and binds that key. Whether a quote vouches for the bundle is `engine verify-attestation`'s
/// to check, on the same file.
/// Error cases:
/// - the file cannot be read or is not an attestation
/// - the served key is not base64 of an ML-DSA-65 key, or the bundle does not decode with it
/// - the bundle names another address, or is a v1 bundle, which binds no ML-DSA key
fn attested_key(file: &Path, address: AccountId) -> anyhow::Result<PqPublicKey> {
    let attestation = crate::verify::load_attestation(file)?;
    let served = attestation.pq_public_key.as_deref().map(PqPublicKey::from_base64).transpose();
    let served = served.context("the attestation's ML-DSA key")?;
    let bundle = hex::decode(attestation.bundle.trim_start_matches("0x")).context("the attestation's bundle")?;
    let bundle = AttestationBundle::decode(&bundle, served).context("the attestation's bundle")?;
    ensure!(
        bundle.enclave_address == address.0,
        "the attestation names the enclave 0x{}, not --signer {address}",
        hex::encode(bundle.enclave_address)
    );
    bundle.pq_public_key.context("the attestation's v1 bundle binds no ML-DSA key, and no answer verifies without one")
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod v2_tests;
