//! `engine verify-response` and `verify-frames` for a client that asked for v2 answers and frames: what they name,
//! and that a v2 client takes neither a v1 answer nor v1 frames, nor a v1 client a v2 one.

use super::*;
use engine_wire::{FRAME_VERSION, FRAME_VERSION_V2, Response, SignedFrame};

use crate::tee::EnclaveKey;
use crate::test_support::{dev_config, signing};

const CHALLENGE: [u8; 32] = [0x8f; 32];
const BODY: &[u8] = br#"{"cash":"1000"}"#;
const ACCOUNT: &str = "/v1/accounts/0x0707070707070707070707070707070707070707";
const STREAM: &str = "/v1/stream?after=12:0&signed=1&version=2&challenge=8f";
const HEAD: Head = Head { epoch: 3, turn: 20_765, position: 1, seq: 74, prefix: [0xab; 32] };

#[test]
fn a_saved_v2_answer_verifies_and_names_its_history_only_for_a_v2_client() {
    let headers = saved_headers(&HEAD);
    let verified = verify_saved_response(&expected(2), &read(), &headers, BODY).unwrap();
    let response = VerifiedResponse { status: 200, time_ms: 1_793_145_600_000, head_seq: 77 };
    let inner = engine_wire::response_inner(&self::response(77));
    assert_eq!(verified, VerifiedAnswer { response, head: Some((HEAD, inner)) });
    let (signer, key) = (EnclaveKey::test_key().address_hex(), hex::encode(test_signer().pq_key().key_id()));
    let prefix = format!("0x{}", "ab".repeat(32));
    assert_eq!(
        verified.summary(&expected(2)),
        format!(
            "verified: status 200, signed by {signer} and ML-DSA key 0x{key} at 1793145600000 ms, log head seq 77, \
             naming signer epoch 3, turn 20765 position 1, prefix {prefix} at seq 74, inner {}",
            engine_wire::prefix_hex(&inner)
        )
    );
    // A v1 client checks the v1 digest, which no v2 signature covers.
    let err = verify_saved_response(&expected(1), &read(), &headers, BODY).unwrap_err();
    assert!(format!("{err:#}").contains("not the attested key"), "{err:#}");
    // Each header of the history is signed.
    for (header, from, to) in [
        (EPOCH_HEADER, "x-engine-epoch: 3", "x-engine-epoch: 4"),
        (TURN_HEADER, "x-engine-turn: 20765", "x-engine-turn: 20766"),
        (POSITION_HEADER, "x-engine-position: 1", "x-engine-position: 0"),
        (HISTORY_SEQ_HEADER, "x-engine-history-seq: 74", "x-engine-history-seq: 73"),
        (PREFIX_HEADER, "x-engine-prefix: 0xab", "x-engine-prefix: 0xac"),
    ] {
        let err = verify_saved_response(&expected(2), &read(), &headers.replacen(from, to, 1), BODY).unwrap_err();
        assert!(format!("{err:#}").contains("not the attested key"), "{header}: {err:#}");
        let without: String = headers.lines().filter(|l| !l.starts_with(header)).map(|l| format!("{l}\n")).collect();
        let err = verify_saved_response(&expected(2), &read(), &without, BODY).unwrap_err();
        assert_eq!(format!("{err:#}"), format!("no {header}: the response is unsigned"), "{header}");
    }
    let twice = headers.replacen(PREFIX_HEADER, &format!("{PREFIX_HEADER}: 0x00\r\n{PREFIX_HEADER}"), 1);
    let err = verify_saved_response(&expected(2), &read(), &twice, BODY).unwrap_err();
    assert!(format!("{err:#}").contains("appears twice"), "{err:#}");
}

#[test]
fn a_v2_client_takes_no_v1_answer() {
    let response = response(77);
    let signature = signing().sign_response(&response).unwrap();
    let headers = format!(
        "HTTP/1.1 200 OK\r\n{SIGNATURE_HEADER}: {}\r\n{PQ_SIGNATURE_HEADER}: {}\r\n{TIME_HEADER}: 1793145600000\r\n\
         {SEQ_HEADER}: 77\r\n\r\n",
        signature.ecdsa, signature.pq
    );
    assert!(verify_saved_response(&expected(1), &read(), &headers, BODY).is_ok());
    let err = verify_saved_response(&expected(2), &read(), &headers, BODY).unwrap_err();
    assert_eq!(format!("{err:#}"), "no x-engine-epoch: the response is unsigned");
}

#[test]
fn a_saved_v2_connection_verifies_and_names_the_history_of_its_last_frame() {
    let later = Head { seq: 80, prefix: [0xcd; 32], ..HEAD };
    let frames = saved_frames(&[HEAD, HEAD, later]).join("\n");
    let verified = verify_saved_frames(&expected(2), STREAM, &frames, None, 1_000).unwrap();
    let (head, inner) = verified.head.unwrap();
    assert_eq!(
        verified,
        VerifiedFrames { count: 3, confirmed: Some(2), unconfirmed: None, head: Some((later, inner)) }
    );
    assert_eq!(head, later);
    assert!(verified.summary(&expected(2)).ends_with(&format!(
        "confirmed through n 2; the last names signer epoch 3, turn 20765 position 1, prefix 0x{} at seq 80, inner {}",
        "cd".repeat(32),
        engine_wire::prefix_hex(&inner)
    )));
    let err = verify_saved_frames(&expected(1), STREAM, &frames, None, 1_000).unwrap_err();
    assert_eq!(format!("{err:#}"), format!("line 1: frame version {FRAME_VERSION_V2} is not {FRAME_VERSION}"));
    let altered = frames.replacen(r#""seq":74"#, r#""seq":75"#, 1);
    let err = verify_saved_frames(&expected(2), STREAM, &altered, None, 1_000).unwrap_err();
    assert_eq!(format!("{err:#}"), "line 1: the signature is not the attested key's over these bytes");
}

// ── Helpers ──

/// The dev node's signer and deployment, under `CHALLENGE`, for a client that asked for `version`.
fn expected(version: u8) -> Expected {
    let cfg = dev_config();
    Expected {
        signer: test_signer(),
        chain_id: cfg.custody.chain_id,
        vault: cfg.custody.vault.parse().unwrap(),
        challenge: CHALLENGE,
        version,
    }
}

fn test_signer() -> Signer {
    let key = EnclaveKey::test_key();
    Signer::hybrid(key.address(), key.pq_public_key().clone())
}

/// `GET` of the account.
fn read() -> SentRequest<'static> {
    SentRequest { method: "GET", path_and_query: ACCOUNT, body: b"" }
}

/// The dev node's answer to `read()`, its log stored through `head_seq`.
fn response(head_seq: u64) -> Response<'static> {
    Response {
        challenge: CHALLENGE,
        time_ms: 1_793_145_600_000,
        head_seq,
        status: 200,
        method: "GET",
        path_and_query: ACCOUNT,
        request_body: b"",
        body: BODY,
    }
}

/// The headers of the dev node's v2 answer to `read()` naming `head`, as `curl -D` saves them.
fn saved_headers(head: &Head) -> String {
    let signature = signing().sign_response_v2(head, &response(77)).unwrap();
    format!(
        "HTTP/1.1 200 OK\r\n{SIGNATURE_HEADER}: {}\r\n{PQ_SIGNATURE_HEADER}: {}\r\n{TIME_HEADER}: 1793145600000\r\n\
         {SEQ_HEADER}: 77\r\n{CHALLENGE_HEADER}: {}\r\nx-engine-version: 2\r\n{EPOCH_HEADER}: {}\r\n\
         {TURN_HEADER}: {}\r\n{POSITION_HEADER}: {}\r\n{HISTORY_SEQ_HEADER}: {}\r\n{PREFIX_HEADER}: {}\r\n\r\n",
        signature.ecdsa,
        signature.pq,
        hex::encode(CHALLENGE),
        head.epoch,
        head.turn,
        head.position,
        head.seq,
        engine_wire::prefix_hex(&head.prefix)
    )
}

/// The dev node's v2 frames on the connection `GET` of `STREAM` opened with `CHALLENGE`, one naming each of
/// `heads`, one JSON a line, the last a chain point.
fn saved_frames(heads: &[Head]) -> Vec<String> {
    let (connection, mut previous) = (Connection::new(CHALLENGE, STREAM), [0; 32]);
    let last = heads.len() as u64 - 1;
    (0..)
        .zip(heads)
        .map(|(n, head)| {
            let (time, msg) = (1_793_145_600_000 + n, format!(r#"{{"type":"heartbeat","head":"{n}:0"}}"#));
            let sha256 = sha2::Digest::finalize(sha2::Digest::chain_update(sha2::Sha256::default(), &msg)).into();
            let message = (&sha256, Some(head));
            let signed = signing().sign_frame_of_hash(&connection, &previous, (n, time), message, n == last).unwrap();
            previous = signed.digest;
            let (v, head) = (FRAME_VERSION_V2, Some(*head));
            serde_json::to_string(&SignedFrame { v, n, time, head, msg, sig: signed.sig, pq: signed.pq }).unwrap()
        })
        .collect()
}
