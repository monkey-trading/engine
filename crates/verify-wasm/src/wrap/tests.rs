//! The browser's wrap replays engine-wire's known answers. Each request and stream op, wrapped with a vector's seed to
//! the encryption key that a verified attestation identifies, is the vector's bytes. Each wrapped answer and frame
//! opens to the vector's plaintext. A page's wraps draw their own randomness, a seeded wrap accepts only a mock
//! attestation, and an attestation that identifies no encryption key wraps nothing.

use engine_verify::fixtures::{attestation, enclave, encryption_key, pq_key};
use engine_verify::{AttestationBundle, MOCK_QUOTE_MARKER};
use serde_json::Value;

use super::*;
use crate::verify_mock_attestation;

const VECTORS: &str = include_str!("../../../wire/tests/wrap_vectors.json");

#[test]
fn each_request_vector_wraps_to_its_bytes_and_its_answer_opens() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let attested = attested(&vectors);
    let requests = vectors["requests"].as_array().unwrap();
    assert!(!requests.is_empty());
    for vector in requests {
        let request = &vector["request"];
        let text = |field: &str| request[field].as_str().map(str::to_owned);
        let body = request["body"].as_str().map_or_else(Vec::new, base64_bytes);
        let mut wrapped = wrap_request_for_tests(
            &attested,
            &text("method").unwrap(),
            &text("path").unwrap(),
            text("challenge"),
            text("version"),
            &body,
            &unhex(&vector["client_entropy"]),
        )
        .unwrap();
        assert_eq!(wrapped.body(), unhex(&vector["wrapped_request"]), "{}", vector["name"]);
        assert_eq!(wrapped.path(), "/v1/wrapped");
        let answer = unwrap_answer(&mut wrapped, &unhex(&vector["wrapped_answer"])).unwrap();
        let expected = &vector["answer"];
        assert_eq!(u64::from(answer.status), expected["status"].as_u64().unwrap());
        assert_eq!(answer.body(), base64_bytes(expected["body"].as_str().unwrap()));
        for pair in expected["headers"].as_array().unwrap() {
            let (name, value) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
            assert_eq!(answer.header(&name.to_uppercase()).as_deref(), Some(value), "{name}");
        }
        assert_eq!(answer.header("x-no-such-header"), None);
    }
}

#[test]
fn each_stream_vector_wraps_its_ops_to_their_bytes_and_its_frames_open_in_order() {
    let vectors: Value = serde_json::from_str(VECTORS).unwrap();
    let attested = attested(&vectors);
    for vector in vectors["streams"].as_array().unwrap() {
        let messages = vector["messages"].as_array().unwrap();
        let wrapped_messages = vector["wrapped_messages"].as_array().unwrap();
        let seed = unhex(&vector["client_entropy"]);
        let mut stream = wrap_stream_for_tests(&attested, messages[0].as_str().unwrap(), &seed).unwrap();
        assert_eq!(stream.message(), unhex(&wrapped_messages[0]));
        for (message, wrapped) in messages[1..].iter().zip(&wrapped_messages[1..]) {
            assert_eq!(stream.wrap_next(message.as_str().unwrap()).unwrap(), unhex(wrapped));
        }
        let frames = vector["frames"].as_array().unwrap();
        for (frame, wrapped) in frames.iter().zip(vector["wrapped_frames"].as_array().unwrap()) {
            assert_eq!(stream.unwrap_frame(&unhex(wrapped)).unwrap(), frame.as_str().unwrap());
        }
        // The first frame again, out of its place, does not open.
        assert!(stream.unwrap_frame(&unhex(&vector["wrapped_frames"][0])).is_err());
    }
}

#[test]
fn an_attestation_that_names_no_encryption_key_wraps_nothing() {
    let earlier = AttestationBundle { encryption_key: None, ..enclave().bundle };
    let attested = mock(&earlier);
    assert_eq!((attested.encryption_key.as_deref(), attested.encryption_key_id.as_deref()), (None, None));
    let refused = wrap_request(&attested, "GET", "/v1/markets", None, None, &[]).err().unwrap();
    assert!(refused.contains("names no encryption key"), "{refused}");
    assert!(wrap_stream(&attested, "{}").err().unwrap().contains("names no encryption key"));
    let seeded = wrap_request_for_tests(&attested, "GET", "/v1/markets", None, None, &[], &[0; 32]);
    assert!(seeded.err().unwrap().contains("names no encryption key"));
}

#[test]
fn a_page_wrap_draws_its_own_randomness_and_a_test_seed_of_another_length_is_refused() {
    let attested = mock(&enclave().bundle);
    assert_eq!(attested.encryption_key.as_deref(), Some(&encryption_key(0x5e).to_base64()[..]));
    let first = wrap_request(&attested, "GET", "/v1/markets", None, None, &[]).unwrap();
    let second = wrap_request(&attested, "GET", "/v1/markets", None, None, &[]).unwrap();
    assert_ne!(first.body(), second.body(), "two wraps drew the same randomness");
    let (one, two) = (wrap_stream(&attested, "{}").unwrap(), wrap_stream(&attested, "{}").unwrap());
    assert_ne!(one.message(), two.message(), "two stream wraps drew the same randomness");
    let short = wrap_request_for_tests(&attested, "GET", "/v1/markets", None, None, &[], &[0; 31]);
    assert_eq!(short.err().as_deref(), Some("the seed is not 32 bytes"));
}

/// A seed makes every wrap readable to whoever knows it, so the seeded wraps accept only a mock attestation, which no
/// real enclave serves.
#[test]
fn a_seeded_wrap_to_an_attestation_that_is_not_a_mock_is_refused() {
    let real = VerifiedAttestation { mock: false, ..mock(&enclave().bundle) };
    let request = wrap_request_for_tests(&real, "GET", "/v1/markets", None, None, &[], &[0; 32]);
    assert!(request.err().unwrap().contains("accepts only a mock attestation"));
    let stream = wrap_stream_for_tests(&real, "{}", &[0; 32]);
    assert!(stream.err().unwrap().contains("accepts only a mock attestation"));
    assert!(wrap_request(&real, "GET", "/v1/markets", None, None, &[]).is_ok(), "a page's own wrap is refused");
}

// ── Helpers ──

/// Returns the mock attestation of the vectors' encryption key, as the page's verdict holds it.
fn attested(vectors: &Value) -> VerifiedAttestation {
    let key = EncryptionKey::from_base64(vectors["encryption_key"].as_str().unwrap()).unwrap();
    mock(&AttestationBundle { encryption_key: Some(key), pq_public_key: Some(pq_key(0x5e)), ..enclave().bundle })
}

/// Returns `bundle` read through its mock attestation.
fn mock(bundle: &AttestationBundle) -> VerifiedAttestation {
    let quote = [MOCK_QUOTE_MARKER, &bundle.report_data()[..]].concat();
    verify_mock_attestation(&serde_json::to_string(&attestation(bundle, &quote)).unwrap()).unwrap()
}

/// Returns the bytes `0x` hex `value` holds.
fn unhex(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().unwrap().strip_prefix("0x").unwrap()).unwrap()
}

/// Returns the bytes standard base64 `text` holds.
fn base64_bytes(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}
