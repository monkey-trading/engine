//! The v2 vectors, `responses_v2` and `connections_v2`: answers and frames that name their history
//! (`engine_wire::Head`). Every signature in them is deterministic, so `build` makes them again from the keys the
//! file names and this module's cases, and the replay requires the file to hold exactly what it makes: each digest,
//! each signature and each verdict the verifiers give. `write_the_v2_vectors` (ignored) writes them.

use engine_wire::{
    FRAME_VERSION_V2, Head, Received, SentRequest, frame_digest_v2, response_digest_v2, response_inner,
    verify_received_v2,
};
use serde::Serialize;

use super::*;

const CHALLENGE: &str = "8f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05b3a9c2e71";
const CHAIN_ID: u64 = 31337;
const VAULT: &str = "0x5fbdb2315678afecb367f032d93f642f64180aa3";
const ACCOUNT: &str = "/v1/accounts/0x0707070707070707070707070707070707070707";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResponseVectorV2 {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    time_ms: u64,
    /// The seq of the last command the log had stored, `X-Engine-Seq`.
    head_seq: u64,
    status: u16,
    method: String,
    path_and_query: String,
    request_body: String,
    body: String,
    /// The history the answer names.
    head: Head,
    /// The hash of what v1 binds of it besides the deployment, and the digest both halves sign.
    inner: String,
    digest: String,
    signature: String,
    pq_signature: Option<String>,
    error: Option<String>,
    /// How its signatures were made, when not by the key over its own digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    made: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectionVectorV2 {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    path_and_query: String,
    heartbeat_interval_ms: u64,
    frames: Vec<SignedFrame>,
    arrivals: Vec<u64>,
    /// Each frame's digest, chained: v2 over the head it names, or v1 for a frame that names none.
    digests: Vec<String>,
    verified: usize,
    error: Option<String>,
    confirmed: Option<u64>,
    unconfirmed: Option<(u64, u64)>,
    confirmed_offset: Option<String>,
    /// The history the last frame verified names.
    history: Option<Head>,
    /// How its frames were made, when not signed by the key for this connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    made: Option<String>,
}

#[test]
fn the_v2_vectors_are_what_the_keys_and_cases_make() {
    let vectors = vectors();
    let (responses, connections) = build(&vectors);
    assert_eq!(vectors.responses_v2, responses, "responses_v2");
    assert_eq!(vectors.connections_v2, connections, "connections_v2");
    for (valid, kinds) in [
        (
            responses.iter().filter(|v| v.error.is_none()).count(),
            responses.iter().map(|v| &v.error).collect::<Vec<_>>(),
        ),
        (connections.iter().filter(|v| v.error.is_none()).count(), connections.iter().map(|v| &v.error).collect()),
    ] {
        assert!(valid >= 1 && kinds.len() > valid, "valid and refused vectors");
    }
    let errors: Vec<_> = responses.iter().filter_map(|v| v.error.as_deref()).collect();
    for error in ["wrong_signer", "wrong_pq_signer", "missing_pq_signature"] {
        assert!(errors.contains(&error), "no {error} response");
    }
    let errors: Vec<_> = connections.iter().filter_map(|v| v.error.as_deref()).collect();
    for error in ["wrong_signer", "frame_head", "unsupported_version"] {
        assert!(errors.contains(&error), "no {error} connection");
    }
}

#[test]
#[ignore = "writes the v2 vectors into vectors.json"]
fn write_the_v2_vectors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors.json");
    let mut file: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
    let (responses, connections) = build(&vectors());
    file["responses_v2"] = serde_json::to_value(responses).unwrap();
    file["connections_v2"] = serde_json::to_value(connections).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
}

// ── The cases ──

/// The v2 vectors the file's keys make.
fn build(vectors: &Vectors) -> (Vec<ResponseVectorV2>, Vec<ConnectionVectorV2>) {
    let keys = Keys {
        key: key(&vectors.private_key),
        pq: pq_key(&vectors.pq_seed),
        signer: Signer::hybrid(
            bytes::<20>(&vectors.signer),
            PqPublicKey::from_base64(&vectors.pq_public_key).expect("an ML-DSA-65 key"),
        ),
    };
    (responses(&keys, vectors), connections(&keys, vectors))
}

struct Keys {
    key: SigningKey,
    pq: ExpandedSigningKey<MlDsa65>,
    signer: Signer,
}

/// An answer's parts before it is signed.
#[derive(Clone)]
struct Answer {
    name: &'static str,
    method: &'static str,
    path: &'static str,
    request_body: &'static str,
    status: u16,
    body: String,
    head_seq: u64,
    head: Head,
}

fn responses(keys: &Keys, vectors: &Vectors) -> Vec<ResponseVectorV2> {
    let account = r#"{"account":"0x0707070707070707070707070707070707070707","cash":"1000.000000"}"#.to_owned();
    let read = Answer {
        name: "account read under no turn",
        method: "GET",
        path: ACCOUNT,
        request_body: "",
        status: 200,
        body: account,
        head_seq: 1206,
        head: head(1, 0, 0, 1204),
    };
    let conflict = Answer {
        name: "nonce conflict in a turn",
        method: "POST",
        path: "/v1/orders",
        request_body: r#"{"nonce":5}"#,
        status: 409,
        body: r#"{"error":"invalid nonce","expected":7}"#.into(),
        head_seq: 1302,
        head: head(2, 20_765, 1, 1300),
    };
    let head_request =
        Answer { name: "HEAD request", method: "HEAD", path: "/v1/markets", body: String::new(), ..read.clone() };
    let mut out: Vec<ResponseVectorV2> = [&read, &conflict, &head_request].map(|a| signed(keys, a)).into();
    let changed = |name, answer: Answer| ResponseVectorV2 {
        made: Some("the first vector's".into()),
        ..reuse(keys, &out[0], name, answer)
    };
    let refusals = [
        changed("another epoch", Answer { head: Head { epoch: 2, ..read.head }, ..read.clone() }),
        changed("another turn", Answer { head: Head { turn: 20_765, ..read.head }, ..read.clone() }),
        changed("another position", Answer { head: Head { position: 1, ..read.head }, ..read.clone() }),
        changed("another head seq", Answer { head: Head { seq: 1205, ..read.head }, ..read.clone() }),
        changed("another prefix", Answer { head: Head { prefix: [0xbd; 32], ..read.head }, ..read.clone() }),
        changed("another stored seq", Answer { head_seq: 1207, ..read.clone() }),
    ];
    out.extend(refusals);
    // A v1 answer's signatures, from the v1 vectors, over the same answer now naming a history.
    let v1 = vectors.responses.iter().find(|v| v.name == "markets").expect("the v1 markets answer");
    let as_v1 = Answer {
        name: "",
        method: "GET",
        path: "/v1/markets",
        request_body: "",
        status: v1.status,
        body: v1.body.clone(),
        head_seq: v1.head_seq,
        head: head(1, 0, 0, v1.head_seq),
    };
    let mut v1_answer = assembled(&as_v1, Some(v1.time_ms));
    (v1_answer.name, v1_answer.signature, v1_answer.pq_signature) =
        ("a v1 answer's signatures".into(), v1.signature.clone(), v1.pq_signature.clone());
    v1_answer.made = Some("the v1 markets answer's".into());
    out.push(verdict(keys, v1_answer));
    // Its ECDSA half signed over its own digest, its ML-DSA half another history's.
    let mut swapped = assembled(&Answer { head: Head { prefix: [0xbd; 32], ..read.head }, ..read.clone() }, None);
    swapped.name = "an ML-DSA half from another history".into();
    swapped.signature = sign(&keys.key, bytes(&swapped.digest));
    swapped.pq_signature = out[0].pq_signature.clone();
    swapped.made = Some("ECDSA over its own digest, ML-DSA the first vector's".into());
    out.push(verdict(keys, swapped));
    let mut stripped = out[0].clone();
    (stripped.name, stripped.pq_signature) = ("no ML-DSA signature".into(), None);
    out.push(verdict(
        keys,
        ResponseVectorV2 { error: None, made: Some("the first vector's ECDSA half".into()), ..stripped },
    ));
    out
}

/// `answer` signed by the key over its own digest.
fn signed(keys: &Keys, answer: &Answer) -> ResponseVectorV2 {
    let mut v = assembled(answer, None);
    let digest = bytes(&v.digest);
    (v.signature, v.pq_signature) = (sign(&keys.key, digest), Some(sign_pq(&keys.pq, digest)));
    verdict(keys, v)
}

/// `answer`, carrying `base`'s signatures.
fn reuse(keys: &Keys, base: &ResponseVectorV2, name: &str, answer: Answer) -> ResponseVectorV2 {
    let mut v = assembled(&answer, None);
    (v.name, v.signature, v.pq_signature) = (name.into(), base.signature.clone(), base.pq_signature.clone());
    verdict(keys, v)
}

/// `answer` with its inner hash and digest, unsigned, at the vectors' time unless `time_ms`.
fn assembled(answer: &Answer, time_ms: Option<u64>) -> ResponseVectorV2 {
    let response = Response {
        challenge: parse_challenge(CHALLENGE).unwrap(),
        time_ms: time_ms.unwrap_or(1_792_540_800_000),
        head_seq: answer.head_seq,
        status: answer.status,
        method: answer.method,
        path_and_query: answer.path,
        request_body: answer.request_body.as_bytes(),
        body: answer.body.as_bytes(),
    };
    let deployment = deployment(CHAIN_ID, VAULT);
    ResponseVectorV2 {
        name: answer.name.into(),
        chain_id: CHAIN_ID,
        vault: VAULT.into(),
        challenge: CHALLENGE.into(),
        time_ms: response.time_ms,
        head_seq: answer.head_seq,
        status: answer.status,
        method: answer.method.into(),
        path_and_query: answer.path.into(),
        request_body: answer.request_body.into(),
        body: answer.body.clone(),
        head: answer.head,
        inner: hex0x(&response_inner(&response)),
        digest: hex0x(&response_digest_v2(&deployment, &answer.head, &response)),
        signature: String::new(),
        pq_signature: None,
        error: None,
        made: None,
    }
}

/// `v` with the verdict a v2 client gives it, from its headers as received.
fn verdict(keys: &Keys, v: ResponseVectorV2) -> ResponseVectorV2 {
    let (time, seq, history_seq) = (v.time_ms.to_string(), v.head_seq.to_string(), v.head.seq.to_string());
    let (epoch, turn, position) = (v.head.epoch.to_string(), v.head.turn.to_string(), v.head.position.to_string());
    let prefix = engine_wire::prefix_hex(&v.head.prefix);
    let received = Received {
        status: v.status,
        signature: Some(&v.signature),
        pq_signature: v.pq_signature.as_deref(),
        time: Some(&time),
        seq: Some(&seq),
        challenge: Some(&v.challenge),
        epoch: Some(&epoch),
        turn: Some(&turn),
        position: Some(&position),
        history_seq: Some(&history_seq),
        prefix: Some(&prefix),
        body: v.body.as_bytes(),
    };
    let request = SentRequest { method: &v.method, path_and_query: &v.path_and_query, body: v.request_body.as_bytes() };
    let challenge = parse_challenge(&v.challenge).unwrap();
    let result = verify_received_v2(&keys.signer, &deployment(v.chain_id, &v.vault), &challenge, &request, &received);
    let error = result.err().map(|e| match e {
        engine_wire::ReceivedError::Signature(e) => kind(e),
        other => panic!("{}: {other}", v.name),
    });
    ResponseVectorV2 { error, ..v }
}

fn connections(keys: &Keys, vectors: &Vectors) -> Vec<ConnectionVectorV2> {
    let path = format!("/v1/stream?after=1203:0&signed=1&version=2&challenge={CHALLENGE}");
    let (first, later) = (head(1, 0, 0, 1204), head(1, 0, 0, 1206));
    let parts = [
        (first, 1_792_540_804_200, r#"{"type":"heartbeat","head":"1204:0"}"#, true),
        (first, 1_792_540_804_300, r#"{"offset":"1205:0","type":"command"}"#, false),
        (later, 1_792_540_805_300, r#"{"offset":"1206:0","type":"command"}"#, true),
    ];
    let connection = Connection::new(parse_challenge(CHALLENGE).unwrap(), &path);
    let mut previous = [0; 32];
    let frames: Vec<SignedFrame> = (0..)
        .zip(parts)
        .map(|(n, (head, time, msg, point))| {
            let digest = frame_digest_v2(&deployment(CHAIN_ID, VAULT), &head, &connection, &previous, n, time, msg);
            previous = digest;
            let (sig, pq) = (sign(&keys.key, digest), point.then(|| sign_pq(&keys.pq, digest)));
            SignedFrame { v: FRAME_VERSION_V2, n, time, head: Some(head), msg: msg.into(), sig, pq }
        })
        .collect();
    let arrivals = vec![0, 100, 1_100];
    let made = |name: &str, frames: Vec<SignedFrame>, made: &str| {
        let v = framed(keys, name, &path, frames, arrivals.clone());
        ConnectionVectorV2 { made: Some(made.into()), ..v }
    };
    let mut altered = frames.clone();
    altered[1].head = Some(Head { prefix: [0xbd; 32], ..first });
    let mut headless = frames.clone();
    headless[0].head = None;
    let v1 = vectors.connections.iter().find(|v| v.name == "three frames").expect("the v1 three frames");
    vec![
        framed(keys, "three frames naming their history", &path, frames, arrivals.clone()),
        made("an altered head", altered, "the first connection's, frame 1 naming another prefix"),
        made("a head removed", headless, "the first connection's, frame 0 naming no head"),
        made("v1 frames", v1.frames.clone(), "the v1 three frames' frames"),
    ]
}

/// A connection of `frames` on `path`, at `arrivals`, with each digest and the verdict a v2 verifier gives.
fn framed(keys: &Keys, name: &str, path: &str, frames: Vec<SignedFrame>, arrivals: Vec<u64>) -> ConnectionVectorV2 {
    let (deployment, challenge) = (deployment(CHAIN_ID, VAULT), parse_challenge(CHALLENGE).unwrap());
    let connection = Connection::new(challenge, path);
    let mut previous = [0; 32];
    let digests = frames
        .iter()
        .map(|f| {
            previous = match &f.head {
                Some(head) => frame_digest_v2(&deployment, head, &connection, &previous, f.n, f.time, &f.msg),
                None => frame_digest(&deployment, &connection, &previous, f.n, f.time, &f.msg),
            };
            hex0x(&previous)
        })
        .collect();
    let mut verifier = FrameVerifier::new_v2(keys.signer.clone(), deployment, connection, 1_000);
    let results: Vec<_> = frames.iter().zip(&arrivals).map(|(f, at)| verifier.verify(f, *at)).collect();
    ConnectionVectorV2 {
        name: name.into(),
        chain_id: CHAIN_ID,
        vault: VAULT.into(),
        challenge: CHALLENGE.into(),
        path_and_query: path.into(),
        heartbeat_interval_ms: 1_000,
        verified: results.iter().take_while(|r| r.is_ok()).count(),
        error: results.into_iter().find_map(Result::err).map(kind),
        confirmed: verifier.confirmed(),
        unconfirmed: verifier.unconfirmed(),
        confirmed_offset: verifier.confirmed_offset().map(str::to_owned),
        history: verifier.head(),
        frames,
        arrivals,
        digests,
        made: None,
    }
}

/// The history at `seq` of signer epoch `epoch` and `turn`'s assignment at `position`, its prefix a hash of them.
fn head(epoch: u64, turn: u64, position: u16, seq: u64) -> Head {
    use sha3::{Digest as _, Keccak256};
    let prefix = Keccak256::digest(format!("vector prefix {epoch} {turn} {position} {seq}")).into();
    Head { epoch, turn, position, seq, prefix }
}
