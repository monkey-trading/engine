//! Replays `vectors.json`, the known answers a browser verifier replays too: each digest is
//! recomputed from its inputs, each verification ends as recorded, and each signature is
//! re-derived from how the vector says it was made, so no vector can pass by accident. A response's
//! ML-DSA half, and a frame's point, is FIPS 204's deterministic signature, so it is re-derived as the
//! ECDSA half is. The file also holds watchers' signed statuses (`watcher`).

use engine_wire::{
    BarePoint, Connection, Deployment, Error, FrameVerifier, PQ_SIGNATURE_BYTES, PqPublicKey, Response, SignedFrame,
    Signer, encode_pq_signature, frame_digest, parse_challenge, pq_message, response_digest, verify_response,
};
use k256::ecdsa::SigningKey;
use ml_dsa::{ExpandedSigningKey, MlDsa65, Seed};
use serde::Deserialize;

const VECTORS: &str = include_str!("vectors.json");

#[path = "vectors/v2.rs"]
mod v2;
#[path = "vectors/watcher.rs"]
mod watcher;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    about: String,
    private_key: String,
    other_private_key: String,
    signer: String,
    /// The ML-DSA-65 seed of the signer's key, and of the other key.
    pq_seed: String,
    other_pq_seed: String,
    /// The signer's ML-DSA-65 public key, in base64.
    pq_public_key: String,
    responses: Vec<ResponseVector>,
    connections: Vec<ConnectionVector>,
    /// The v2 answers and connections, which name their history (`v2`); absent only before `write_the_v2_vectors`
    /// first writes them, when the replay fails.
    #[serde(default)]
    responses_v2: Vec<v2::ResponseVectorV2>,
    #[serde(default)]
    connections_v2: Vec<v2::ConnectionVectorV2>,
    /// The watchers' signed statuses (`watcher`); absent only before `write_the_watcher_vectors` first writes them,
    /// when the replay fails.
    #[serde(default)]
    watcher_statuses: Vec<watcher::WatcherStatusVector>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponseVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    time_ms: u64,
    head_seq: u64,
    status: u16,
    method: String,
    path_and_query: String,
    request_body: String,
    body: String,
    digest: String,
    signature: String,
    /// The ML-DSA half, in base64; absent from a vector that tests its absence.
    pq_signature: Option<String>,
    error: Option<String>,
    /// The valid vector whose signatures this one reuses.
    #[serde(default)]
    base: Option<String>,
    /// Signed by the other key over this vector's own digest.
    #[serde(default)]
    other_key: bool,
    /// The valid vector whose ML-DSA half this one reuses, in place of its base's.
    #[serde(default)]
    pq_base: Option<String>,
    /// Its ML-DSA half is the other key's over this vector's own digest.
    #[serde(default)]
    pq_other_key: bool,
    /// Its ML-DSA half has its first byte flipped.
    #[serde(default)]
    pq_altered: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectionVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    /// The path and query of the `GET` that opened the connection.
    path_and_query: String,
    /// The heartbeat interval the verifier expects of the server.
    heartbeat_interval_ms: u64,
    frames: Vec<SignedFrame>,
    /// Each frame's arrival on the verifier's monotonic clock.
    arrivals: Vec<u64>,
    /// Each frame's digest under this connection, each chained to the frame listed before it.
    digests: Vec<String>,
    verified: usize,
    error: Option<String>,
    /// The last frame a chain point covered once the verified frames are in.
    confirmed: Option<u64>,
    /// The first and last frames verified after it.
    unconfirmed: Option<(u64, u64)>,
    /// The offset of the newest log message the confirmed frames hold.
    confirmed_offset: Option<String>,
    /// A bare chain point over the last frame, after the frames, and its arrival.
    #[serde(default)]
    point: Option<BarePoint>,
    #[serde(default)]
    point_arrival: Option<u64>,
    /// The valid connections these frames are taken from.
    #[serde(default)]
    bases: Vec<String>,
    /// Signed by the other key over this connection's own digests.
    #[serde(default)]
    other_key: bool,
    /// Its frames are the bases' with some of their points removed.
    #[serde(default)]
    pq_stripped: bool,
    /// A point is the other key's ML-DSA signature over its frame's digest.
    #[serde(default)]
    pq_other_key: bool,
    /// A point is a base's with its first byte flipped.
    #[serde(default)]
    pq_altered: bool,
}

#[test]
fn every_response_vector_digests_verifies_and_was_signed_as_it_says() {
    let vectors = vectors();
    let (key, other) = (key(&vectors.private_key), key(&vectors.other_private_key));
    let (pq_key, other_pq) = (pq_key(&vectors.pq_seed), pq_key(&vectors.other_pq_seed));
    let pq_public = PqPublicKey::from_base64(&vectors.pq_public_key).expect("a base64 ML-DSA-65 key");
    assert_eq!(pq_public.as_bytes(), &pq_key.verifying_key().encode()[..], "the public key is the seed's");
    let signer = Signer::hybrid(bytes::<20>(&vectors.signer), pq_public);
    assert!(!vectors.about.is_empty());
    for v in &vectors.responses {
        let (deployment, body) = (deployment(v.chain_id, &v.vault), v.body.as_bytes());
        let response = Response {
            challenge: parse_challenge(&v.challenge).expect("a 64-hex challenge"),
            time_ms: v.time_ms,
            head_seq: v.head_seq,
            status: v.status,
            method: &v.method,
            path_and_query: &v.path_and_query,
            request_body: v.request_body.as_bytes(),
            body,
        };
        let digest = response_digest(&deployment, &response);
        assert_eq!(hex0x(&digest), v.digest, "{}: digest", v.name);
        let result = verify_response(&signer, &deployment, &response, &v.signature, v.pq_signature.as_deref());
        assert_eq!(result.err().map(kind), v.error, "{}: verification", v.name);
        let valid = |name: &String| vectors.responses.iter().find(|b| &b.name == name && b.error.is_none());
        let pq = v.pq_signature.as_ref();
        match (&v.base, v.other_key, &v.error) {
            (None, false, None) => {
                assert_eq!(sign(&key, digest), v.signature, "{}: signature", v.name);
                assert_eq!(pq, Some(&sign_pq(&pq_key, digest)), "{}: ML-DSA signature", v.name);
            }
            (None, true, Some(_)) => {
                assert_eq!(sign(&other, digest), v.signature, "{}: other key", v.name);
                assert_eq!(pq, Some(&sign_pq(&other_pq, digest)), "{}: other ML-DSA key", v.name);
            }
            (Some(base), false, Some(error)) => {
                let base = valid(base).unwrap_or_else(|| panic!("{}: no valid base", v.name));
                assert_eq!(base.signature, v.signature, "{}: base signature", v.name);
                let reused = match (&v.pq_base, v.pq_other_key) {
                    (None, false) => base.pq_signature.clone(),
                    (Some(name), false) => valid(name).and_then(|b| b.pq_signature.clone()),
                    (None, true) => Some(sign_pq(&other_pq, digest)),
                    (Some(_), true) => panic!("{}: an ML-DSA half reuses one vector or is the other key's", v.name),
                };
                match error.as_str() {
                    "missing_pq_signature" => assert_eq!(pq, None, "{}: no ML-DSA half", v.name),
                    // A refusal of the ML-DSA half's own shape, which no key produced.
                    "malformed_pq_signature" => assert!(
                        pq.and_then(|pq| decoded(pq)).is_none_or(|bytes| bytes.len() != PQ_SIGNATURE_BYTES),
                        "{}: a malformed ML-DSA half",
                        v.name
                    ),
                    _ => assert_eq!(pq, altered(reused, v.pq_altered).as_ref(), "{}: reused ML-DSA half", v.name),
                }
            }
            // A refusal of the ECDSA signature's own shape, which no key produced.
            (None, false, Some(error)) => {
                assert_eq!(error, "malformed_signature", "{}", v.name);
                assert_eq!(pq, Some(&sign_pq(&pq_key, digest)), "{}: ML-DSA signature", v.name);
            }
            _ => panic!("{}: a vector is valid, reuses a base, or is the other key's", v.name),
        }
    }
    let valid = vectors.responses.iter().filter(|v| v.error.is_none()).count();
    assert!(valid >= 3 && vectors.responses.len() > valid, "valid and refused responses");
    for error in ["missing_pq_signature", "malformed_pq_signature", "wrong_pq_signer"] {
        assert!(vectors.responses.iter().any(|v| v.error.as_deref() == Some(error)), "no {error} vector");
    }
}

#[test]
fn every_connection_vector_digests_verifies_to_its_recorded_frame_and_was_signed_as_it_says() {
    let vectors = vectors();
    let (key, other) = (key(&vectors.private_key), key(&vectors.other_private_key));
    let (pq_key, other_pq) = (pq_key(&vectors.pq_seed), pq_key(&vectors.other_pq_seed));
    let pq_public = PqPublicKey::from_base64(&vectors.pq_public_key).expect("a base64 ML-DSA-65 key");
    let signer = Signer::hybrid(bytes::<20>(&vectors.signer), pq_public);
    for v in &vectors.connections {
        let deployment = deployment(v.chain_id, &v.vault);
        let connection = Connection::new(parse_challenge(&v.challenge).expect("a 64-hex challenge"), &v.path_and_query);
        let mut previous = [0; 32];
        let digests: Vec<[u8; 32]> = v
            .frames
            .iter()
            .map(|f| {
                previous = frame_digest(&deployment, &connection, &previous, f.n, f.time, &f.msg);
                previous
            })
            .collect();
        assert_eq!(digests.iter().map(|d| hex0x(d)).collect::<Vec<_>>(), v.digests, "{}: digests", v.name);
        assert_eq!(v.arrivals.len(), v.frames.len(), "{}: an arrival for each frame", v.name);

        let mut verifier = FrameVerifier::new(signer.clone(), deployment, connection, v.heartbeat_interval_ms);
        let results: Vec<Result<(), Error>> =
            v.frames.iter().zip(&v.arrivals).map(|(f, at)| verifier.verify(f, *at)).collect();
        let verified = results.iter().take_while(|r| r.is_ok()).count();
        assert_eq!(verified, v.verified, "{}: frames verified", v.name);
        let point = v.point.as_ref().map(|point| {
            let at = v.point_arrival.expect("a point's arrival");
            assert_eq!(point.pq, sign_pq(&pq_key, digests[usize::try_from(point.n).unwrap()]), "{}: the point", v.name);
            verifier.confirm(point, at)
        });
        let error = results.into_iter().chain(point).find_map(Result::err).map(kind);
        assert_eq!(error, v.error, "{}: error", v.name);
        assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (v.confirmed, v.unconfirmed), "{}", v.name);
        assert_eq!(verifier.confirmed_offset(), v.confirmed_offset.as_deref(), "{}: confirmed offset", v.name);

        match (v.bases.as_slice(), v.other_key) {
            ([], other_key) => {
                assert!(other_key || v.error.is_none(), "{}: a connection the key signed verifies", v.name);
                let (key, pq_key) = if other_key { (&other, &other_pq) } else { (&key, &pq_key) };
                for (frame, digest) in v.frames.iter().zip(digests) {
                    assert_eq!(sign(key, digest), frame.sig, "{}: frame {}", v.name, frame.n);
                    let point = frame.pq.as_ref().map(|_| sign_pq(pq_key, digest));
                    assert_eq!(point, frame.pq, "{}: frame {}'s point", v.name, frame.n);
                }
                // The server's points: the opening heartbeat, and a frame a second after it.
                let points: Vec<u64> = v.frames.iter().filter(|f| f.pq.is_some()).map(|f| f.n).collect();
                assert_eq!(points, [0, 2], "{}: points", v.name);
            }
            (bases, false) => {
                let valid = |name: &String| vectors.connections.iter().find(|b| &b.name == name && b.error.is_none());
                let frames: Vec<&SignedFrame> = bases
                    .iter()
                    .flat_map(|name| &valid(name).unwrap_or_else(|| panic!("{}: no valid base {name}", v.name)).frames)
                    .collect();
                for (frame, digest) in v.frames.iter().zip(digests) {
                    // The base's frame at the same place, time and message, with the same ECDSA signature.
                    let same = |base: &&&SignedFrame| {
                        SignedFrame { v: base.v, pq: None, ..frame.clone() }
                            == SignedFrame { pq: None, ..(**base).clone() }
                    };
                    let base =
                        frames.iter().find(same).unwrap_or_else(|| panic!("{}: frame {} from a base", v.name, frame.n));
                    let unsupported = v.error.as_deref() == Some("unsupported_version");
                    assert!(frame.v == base.v || unsupported, "{}: frame {}'s version", v.name, frame.n);
                    let derived = [
                        (v.pq_stripped || unsupported).then_some(None),
                        v.pq_other_key.then(|| Some(sign_pq(&other_pq, digest))),
                        v.pq_altered.then(|| altered(base.pq.clone(), true)),
                    ];
                    assert!(
                        frame.pq == base.pq || derived.contains(&Some(frame.pq.clone())),
                        "{}: frame {}'s point",
                        v.name,
                        frame.n
                    );
                }
            }
            (_, true) => panic!("{}: a vector reuses bases or is the other key's", v.name),
        }
    }
    for error in ["pq_deadline", "wrong_pq_signer", "unsupported_version"] {
        assert!(vectors.connections.iter().any(|v| v.error.as_deref() == Some(error)), "no {error} connection");
    }
    assert!(vectors.connections.iter().any(|v| v.error.is_none() && v.unconfirmed.is_some()), "no unconfirmed tail");
    assert!(vectors.connections.iter().any(|v| v.point.is_some()), "no bare point");
}

// ── Helpers ──

fn vectors() -> Vectors {
    serde_json::from_str(VECTORS).expect("vectors.json parses")
}

fn key(hex: &str) -> SigningKey {
    SigningKey::from_slice(&bytes::<32>(hex)).unwrap()
}

fn pq_key(seed: &str) -> ExpandedSigningKey<MlDsa65> {
    ExpandedSigningKey::from_seed(&Seed::from(bytes::<32>(seed)))
}

fn deployment(chain_id: u64, vault: &str) -> Deployment {
    Deployment { chain_id, vault: bytes(vault) }
}

fn bytes<const N: usize>(hex: &str) -> [u8; N] {
    let mut out = [0; N];
    hex::decode_to_slice(hex.strip_prefix("0x").expect("0x hex"), &mut out).unwrap();
    out
}

fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

/// `key`'s recoverable signature over `digest`, as the node writes it.
fn sign(key: &SigningKey, digest: [u8; 32]) -> String {
    let (signature, recovery_id) = key.sign_prehash_recoverable(&digest);
    format!("0x{}{:02x}", hex::encode(signature.to_bytes()), 27 + recovery_id.to_byte())
}

/// `key`'s deterministic ML-DSA-65 signature over `engine.hybrid.v1 ‖ digest`, in base64.
fn sign_pq(key: &ExpandedSigningKey<MlDsa65>, digest: [u8; 32]) -> String {
    encode_pq_signature(&key.sign_deterministic(&pq_message(&digest), &[]).unwrap().encode())
}

/// `pq` with its first byte flipped when `altered`.
fn altered(pq: Option<String>, altered: bool) -> Option<String> {
    let mut bytes = decoded(&pq?)?;
    bytes[0] ^= u8::from(altered);
    Some(encode_pq_signature(&bytes))
}

/// The bytes standard base64 `text` holds.
fn decoded(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// The vectors' name for an error.
fn kind(error: Error) -> String {
    match error {
        Error::MalformedSignature => "malformed_signature",
        Error::WrongSigner => "wrong_signer",
        Error::UnsupportedVersion { .. } => "unsupported_version",
        Error::FrameHead => "frame_head",
        Error::OutOfSequence { .. } => "out_of_sequence",
        Error::ConnectionFailed => "connection_failed",
        Error::MissingPqSignature => "missing_pq_signature",
        Error::MalformedPqSignature => "malformed_pq_signature",
        Error::WrongPqSigner => "wrong_pq_signer",
        Error::MalformedPqKey => "malformed_pq_key",
        Error::PqDeadline { .. } => "pq_deadline",
        Error::PqFrameBudget { .. } => "pq_frame_budget",
        Error::MisplacedPoint { .. } => "misplaced_point",
    }
    .to_owned()
}
