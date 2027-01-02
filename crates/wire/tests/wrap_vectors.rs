//! Replays `wrap_vectors.json`, the known answers of wrapped requests and stream messages that the browser
//! verifier replays too. Every wrap in them is deterministic, made with generators seeded as each vector specifies,
//! so `build` makes the file again from the cases below, and the replay requires the file to hold exactly what it
//! makes. Each wrapped message and answer must also open at the other end to its plaintext, and none with a byte
//! flipped. `write_the_wrap_vectors` (ignored) writes the file.

use engine_wire::wrap::{ClientEnd, DecryptionKey, Exchange, InnerAnswer, InnerRequest, seeded_rng, unwrap, wrap};
use serde::{Deserialize, Serialize};

const VECTORS: &str = include_str!("wrap_vectors.json");

/// The published mock enclave identity's X-Wing seed, as its other secrets are 32 bytes of 0x43.
const ENCRYPTION_SEED: [u8; 32] = [0x43; 32];

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    about: String,
    /// The enclave's X-Wing seed, `0x` hex.
    encryption_seed: String,
    /// The encryption key it expands to, in standard base64, and its key id.
    encryption_key: String,
    encryption_key_id: String,
    requests: Vec<RequestVector>,
    streams: Vec<StreamVector>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestVector {
    name: String,
    /// The seeds of the client's and the enclave's generators, `0x` hex.
    client_entropy: String,
    enclave_entropy: String,
    request: InnerRequest,
    answer: InnerAnswer,
    /// What goes over the wire: the wrapped request the client posts, and the wrapped answer, `0x` hex.
    wrapped_request: String,
    wrapped_answer: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamVector {
    name: String,
    client_entropy: String,
    enclave_entropy: String,
    /// The client's messages, first to last, and the frames the enclave sends, each as JSON text.
    messages: Vec<String>,
    frames: Vec<String>,
    wrapped_messages: Vec<String>,
    wrapped_frames: Vec<String>,
}

#[test]
fn the_file_holds_the_vectors_the_cases_make() {
    let file: Vectors = serde_json::from_str(VECTORS).expect("wrap_vectors.json parses");
    assert_eq!(file, build(), "wrap_vectors.json differs from what its cases make: run write_the_wrap_vectors");
}

#[test]
fn each_request_opens_at_the_enclave_and_its_answer_at_the_client() {
    let key = DecryptionKey::from_seed(&ENCRYPTION_SEED);
    let file: Vectors = serde_json::from_str(VECTORS).unwrap();
    assert!(!file.requests.is_empty());
    for vector in &file.requests {
        let wrapped = unhex(&vector.wrapped_request);
        let (opened, _) = unwrap(&key, Exchange::Request, &wrapped, &mut seeded_rng([0; 32])).unwrap();
        assert_eq!(InnerRequest::decode(&opened).unwrap(), vector.request, "{}", vector.name);
        let mut client = client_end(Exchange::Request, &vector.client_entropy, &vector.request.encode());
        let answer = client.unwrap(&unhex(&vector.wrapped_answer)).unwrap();
        assert_eq!(InnerAnswer::decode(&answer).unwrap(), vector.answer, "{}", vector.name);
        for at in [0, wrapped.len() / 2, wrapped.len() - 1] {
            let mut altered = wrapped.clone();
            altered[at] ^= 1;
            assert!(unwrap(&key, Exchange::Request, &altered, &mut seeded_rng([0; 32])).is_err(), "{}", vector.name);
        }
        let mut altered = unhex(&vector.wrapped_answer);
        *altered.last_mut().unwrap() ^= 1;
        let mut client = client_end(Exchange::Request, &vector.client_entropy, &vector.request.encode());
        assert!(client.unwrap(&altered).is_err(), "{}", vector.name);
    }
}

#[test]
fn each_streams_messages_and_frames_open_in_order() {
    let key = DecryptionKey::from_seed(&ENCRYPTION_SEED);
    let file: Vectors = serde_json::from_str(VECTORS).unwrap();
    assert!(!file.streams.is_empty());
    for vector in &file.streams {
        let messages: Vec<_> = vector.wrapped_messages.iter().map(|text| unhex(text)).collect();
        let (first, mut enclave) = unwrap(&key, Exchange::Stream, &messages[0], &mut seeded_rng([0; 32])).unwrap();
        assert_eq!(first, vector.messages[0].as_bytes());
        for (message, text) in messages[1..].iter().zip(&vector.messages[1..]) {
            assert_eq!(enclave.unwrap_next(message).unwrap(), text.as_bytes(), "{}", vector.name);
        }
        let mut client = client_end(Exchange::Stream, &vector.client_entropy, vector.messages[0].as_bytes());
        for (frame, text) in vector.wrapped_frames.iter().zip(&vector.frames) {
            assert_eq!(client.unwrap(&unhex(frame)).unwrap(), text.as_bytes(), "{}", vector.name);
        }
        // A frame out of its place does not open.
        let mut client = client_end(Exchange::Stream, &vector.client_entropy, vector.messages[0].as_bytes());
        assert!(client.unwrap(&unhex(&vector.wrapped_frames[1])).is_err(), "{}", vector.name);
    }
}

#[test]
#[ignore = "writes wrap_vectors.json"]
fn write_the_wrap_vectors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wrap_vectors.json");
    std::fs::write(path, serde_json::to_string_pretty(&build()).unwrap() + "\n").unwrap();
}

// ── The cases ──

/// Returns the file the cases make.
fn build() -> Vectors {
    let key = DecryptionKey::from_seed(&ENCRYPTION_SEED);
    Vectors {
        about: ABOUT.into(),
        encryption_seed: hex0x(&ENCRYPTION_SEED),
        encryption_key: key.encryption_key().to_base64(),
        encryption_key_id: hex0x(&key.encryption_key().key_id()),
        requests: requests().into_iter().zip(1..).map(|(case, seed)| request_vector(&key, case, seed)).collect(),
        streams: vec![stream_vector(&key)],
    }
}

const ABOUT: &str = "Known answers for engine-wire's wrap: HPKE base mode with X-Wing (KEM 0x647a), HKDF-SHA256 and \
    ChaCha20-Poly1305 to the enclave's encryption key, which encryption_seed (the published mock enclave identity's \
    X-Wing seed) expands to. A wrapped request is the suite's six bytes, the encapsulation and the sealed plaintext: \
    a fresh X-Wing answer key, then the framed request (its length as a big-endian u32, the JSON of request, zero \
    padding to a multiple of 256 bytes). The wrapped answer is the encapsulation to that answer key, then the sealed \
    framed answer. A stream's later messages and frames are each sealed in their direction's context alone. \
    client_entropy and enclave_entropy seed each side's generator, ChaCha20 as RustCrypto's chacha20 runs it, so \
    every wrap is made again by tests/wrap_vectors.rs.";

/// Returns the requests and answers that the file holds. They are a signed read, a signed order that is rejected, and a
/// read without a challenge.
fn requests() -> Vec<(&'static str, InnerRequest, InnerAnswer)> {
    let challenge = Some("8f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05b3a9c2e71".to_owned());
    let headers = |time: &str| {
        vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("x-engine-signature".to_owned(), format!("0x{}1b", "11".repeat(64))),
            ("x-engine-time".to_owned(), time.to_owned()),
            ("x-engine-seq".to_owned(), "42".to_owned()),
            ("x-engine-challenge".to_owned(), challenge.clone().unwrap()),
        ]
    };
    let read = InnerRequest {
        method: "GET".into(),
        path: "/v1/accounts/0x0707070707070707070707070707070707070707".into(),
        challenge: challenge.clone(),
        version: Some("2".into()),
        body: Vec::new(),
    };
    let order = InnerRequest {
        method: "POST".into(),
        path: "/v1/orders".into(),
        challenge: challenge.clone(),
        version: None,
        body: br#"{"account":"0x0707070707070707070707070707070707070707","market":1,"qty":"1.5"}"#.to_vec(),
    };
    let markets = InnerRequest {
        method: "GET".into(),
        path: "/v1/markets".into(),
        challenge: None,
        version: None,
        body: Vec::new(),
    };
    vec![
        (
            "a signed read of an account",
            read,
            InnerAnswer { status: 200, headers: headers("1767225600000"), body: br#"{"cash":"100"}"#.to_vec() },
        ),
        (
            "a signed order refused for its nonce",
            order,
            InnerAnswer {
                status: 409,
                headers: headers("1767225600001"),
                body: br#"{"error":"invalid nonce","expected":3}"#.to_vec(),
            },
        ),
        ("a read without a challenge", markets, InnerAnswer { status: 200, headers: Vec::new(), body: b"[]".to_vec() }),
    ]
}

/// Returns the vector of `case`, wrapped with generators seeded from `seed`, its place in the file from 1.
fn request_vector(
    key: &DecryptionKey,
    (name, request, answer): (&str, InnerRequest, InnerAnswer),
    seed: u8,
) -> RequestVector {
    let (client_entropy, enclave_entropy) = ([seed; 32], [seed ^ 0x80; 32]);
    let (wrapped_request, _) =
        wrap(key.encryption_key(), Exchange::Request, &request.encode(), &mut seeded_rng(client_entropy)).unwrap();
    let (_, mut enclave) = unwrap(key, Exchange::Request, &wrapped_request, &mut seeded_rng(enclave_entropy)).unwrap();
    let wrapped_answer = enclave.wrap(&answer.encode()).unwrap();
    RequestVector {
        name: name.into(),
        client_entropy: hex0x(&client_entropy),
        enclave_entropy: hex0x(&enclave_entropy),
        request,
        answer,
        wrapped_request: hex0x(&wrapped_request),
        wrapped_answer: hex0x(&wrapped_answer),
    }
}

/// Returns a quote subscription, a second one that replaces it, and the frames that answer them.
fn stream_vector(key: &DecryptionKey) -> StreamVector {
    let (client_entropy, enclave_entropy) = ([0x51; 32], [0x52; 32]);
    let messages = vec![
        r#"{"op":"quotes","account":"0x0707070707070707070707070707070707070707","markets":[1]}"#.to_owned(),
        r#"{"op":"quotes","account":"0x0707070707070707070707070707070707070707","markets":[]}"#.to_owned(),
    ];
    let frames: Vec<String> =
        (0..3).map(|n| format!(r#"{{"v":1,"n":{n},"t":1767225600000,"msg":"{{}}","sig":"0x01"}}"#)).collect();
    let (first, mut client) =
        wrap(key.encryption_key(), Exchange::Stream, messages[0].as_bytes(), &mut seeded_rng(client_entropy)).unwrap();
    let mut wrapped_messages = vec![first];
    wrapped_messages.extend(messages[1..].iter().map(|message| client.wrap_next(message.as_bytes()).unwrap()));
    let (_, mut enclave) =
        unwrap(key, Exchange::Stream, &wrapped_messages[0], &mut seeded_rng(enclave_entropy)).unwrap();
    let wrapped_frames: Vec<_> = frames.iter().map(|frame| enclave.wrap(frame.as_bytes()).unwrap()).collect();
    StreamVector {
        name: "a quote subscription replaced, and three frames".into(),
        client_entropy: hex0x(&client_entropy),
        enclave_entropy: hex0x(&enclave_entropy),
        messages,
        frames,
        wrapped_messages: wrapped_messages.iter().map(|bytes| hex0x(bytes)).collect(),
        wrapped_frames: wrapped_frames.iter().map(|bytes| hex0x(bytes)).collect(),
    }
}

// ── Helpers ──

/// Wraps `message` again as the first message of an exchange, from `entropy`, and returns the client's end. That end
/// holds the vector's answer key.
fn client_end(exchange: Exchange, entropy: &str, message: &[u8]) -> ClientEnd {
    let key = DecryptionKey::from_seed(&ENCRYPTION_SEED);
    let seed: [u8; 32] = unhex(entropy).try_into().expect("a 32-byte seed");
    wrap(key.encryption_key(), exchange, message, &mut seeded_rng(seed)).unwrap().1
}

/// Returns `0x` and the lower-case hex of `bytes`.
fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

/// Returns the bytes `0x` hex `text` holds.
fn unhex(text: &str) -> Vec<u8> {
    hex::decode(text.strip_prefix("0x").expect("0x hex")).expect("hex")
}
