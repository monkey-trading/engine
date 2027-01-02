//! Wrapping for the browser (`engine_wire::wrap`). A page wraps each request, and its stream's quote requests, to the
//! encryption key that a verified attestation identifies. It then opens what the enclave wraps back. A party that reads
//! the TLS traffic with a certificate the browser trusts therefore reads neither the requests nor the answers.
//!
//! A request is wrapped whole, with its method, path and query, challenge, version and body. The page posts it to
//! `/v1/wrapped`. The answer opens to a status, headers and a body. The page verifies them with `verifyResponse`, as
//! it verifies an answer that it did not wrap.
//!
//! A stream's first wrapped quote request goes as a binary message. Frames that the server sent before it read that
//! message still arrive as text. From the first binary frame on, every frame is binary. Each one opens to the frame's
//! text, which the page verifies with its `FrameVerifier` in the same way as a frame sent in the clear.
//!
//! The key comes only from a `VerifiedAttestation`, which only `verifyAttestation` and `verifyMockAttestation` make. A
//! page therefore cannot wrap to a key that no verified attestation identifies. An attestation of a release from before
//! the encryption key identifies none, and a wrap to it is rejected.
//!
//! `wrapRequest` and `wrapStream` take their randomness from the browser's `crypto.getRandomValues`, and nothing
//! else. `wrapRequestForTests` and `wrapStreamForTests` take a 32-byte seed in its place, so the known-answer vectors
//! replay. Whoever knows a seed can read every wrap made with it. The seeded wraps therefore accept only a mock
//! attestation, which only a development node serves, and reject an attestation that `verifyAttestation` verified.

use engine_wire::wrap::{
    ClientEnd, EncryptionKey, Exchange, InnerAnswer, InnerRequest, WRAPPED_PATH, seeded_rng, wrap,
};
use hpke::rand_core::UnwrapErr;
use wasm_bindgen::prelude::*;

use crate::VerifiedAttestation;

/// A wrapped request: the bytes to post to `/v1/wrapped`, and what opens the answer.
#[wasm_bindgen]
pub struct WrappedRequest {
    body: Vec<u8>,
    client: ClientEnd,
}

/// A wrapped answer, opened: what the page verifies with `verifyResponse`.
#[wasm_bindgen]
pub struct UnwrappedAnswer {
    /// The status the node answered the wrapped request with.
    #[wasm_bindgen(readonly)]
    pub status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

/// A stream connection's wrapped quote subscription: its first message, what wraps the ops after it, and what opens
/// the frames.
#[wasm_bindgen]
pub struct WrappedStream {
    message: Vec<u8>,
    client: ClientEnd,
}

#[wasm_bindgen]
impl WrappedRequest {
    /// Returns the bytes to post to `/v1/wrapped`, with `Content-Type: application/octet-stream`.
    #[wasm_bindgen(getter)]
    pub fn body(&self) -> Vec<u8> {
        self.body.clone()
    }

    /// Returns the path that the wrapped request is posted to, which is `/v1/wrapped`.
    #[wasm_bindgen(getter)]
    pub fn path(&self) -> String {
        WRAPPED_PATH.to_owned()
    }
}

#[wasm_bindgen]
impl UnwrappedAnswer {
    /// Returns the body as the node sent it, which its signature covers.
    #[wasm_bindgen(getter)]
    pub fn body(&self) -> Vec<u8> {
        self.body.clone()
    }

    /// Returns the value of the header `name`, in any case, such as `X-Engine-Signature`; `undefined` when the answer
    /// has none.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(header, _)| header.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone())
    }
}

#[wasm_bindgen]
impl WrappedStream {
    /// Returns the first message to send on the signed stream connection, as a binary message.
    #[wasm_bindgen(getter)]
    pub fn message(&self) -> Vec<u8> {
        self.message.clone()
    }

    /// Wraps the connection's next quotes op, `op` as JSON text, to send as a binary message.
    /// Error cases:
    /// - the exchange cannot seal another message
    #[wasm_bindgen(js_name = wrapNext)]
    pub fn wrap_next(&mut self, op: &str) -> Result<Vec<u8>, String> {
        self.client.wrap_next(op.as_bytes()).map_err(|err| err.to_string())
    }

    /// Opens the connection's next binary message: a frame's JSON text, which the page then verifies, or a bare chain
    /// point's, which it confirms. Messages open only in the order the server sent them.
    /// Error cases:
    /// - the message does not open: it is a repeat, it was altered, or one before it was dropped
    /// - it holds no text
    #[wasm_bindgen(js_name = unwrapFrame)]
    pub fn unwrap_frame(&mut self, message: &[u8]) -> Result<String, String> {
        let frame = self.client.unwrap(message).map_err(|err| err.to_string())?;
        String::from_utf8(frame).map_err(|_| "the wrapped frame does not hold text".to_owned())
    }
}

/// Wraps a request to the encryption key that `attestation` identifies, with randomness from the browser. `attestation`
/// is the result of `verifyAttestation` or `verifyMockAttestation`. `method` and `pathAndQuery` are the request's,
/// exactly as the page will verify the answer under. `challenge` and `version` are the `X-Engine-Challenge` and
/// `X-Engine-Version` values it would send, or `undefined` for none. `body` is the request's body, empty for none.
/// Error cases:
/// - the attestation identifies no encryption key, which is the case for a release from before the key
#[wasm_bindgen(js_name = wrapRequest)]
pub fn wrap_request(
    attestation: &VerifiedAttestation,
    method: &str,
    path_and_query: &str,
    challenge: Option<String>,
    version: Option<String>,
    body: &[u8],
) -> Result<WrappedRequest, String> {
    wrap_request_with(attestation, (method, path_and_query, challenge, version, body), None)
}

/// Wraps a request in the same way as `wrapRequest`, with randomness from the 32-byte `seed`, for the known-answer
/// vectors alone.
/// Error cases:
/// - as `wrapRequest`
/// - the attestation is not a mock, so it may be a real enclave's (see the module docs)
/// - `seed` is not 32 bytes
#[wasm_bindgen(js_name = wrapRequestForTests)]
pub fn wrap_request_for_tests(
    attestation: &VerifiedAttestation,
    method: &str,
    path_and_query: &str,
    challenge: Option<String>,
    version: Option<String>,
    body: &[u8],
    seed: &[u8],
) -> Result<WrappedRequest, String> {
    wrap_request_with(attestation, (method, path_and_query, challenge, version, body), Some(seed))
}

/// Opens the answer to `request`, the body that `/v1/wrapped` answered with.
/// Error cases:
/// - the answer does not open under the request's answer key, or is not an answer
#[wasm_bindgen(js_name = unwrapAnswer)]
pub fn unwrap_answer(request: &mut WrappedRequest, answer: &[u8]) -> Result<UnwrappedAnswer, String> {
    let opened = request.client.unwrap(answer).map_err(|err| err.to_string())?;
    let InnerAnswer { status, headers, body } =
        InnerAnswer::decode(&opened).map_err(|err| format!("the wrapped answer is not an answer: {err}"))?;
    Ok(UnwrappedAnswer { status, body, headers })
}

/// Wraps a signed stream connection's first quotes op, `op` as JSON text, to the encryption key that `attestation`
/// identifies, with randomness from the browser.
/// Error cases:
/// - as `wrapRequest`
#[wasm_bindgen(js_name = wrapStream)]
pub fn wrap_stream(attestation: &VerifiedAttestation, op: &str) -> Result<WrappedStream, String> {
    let (message, client) = wrapped(attestation, Exchange::Stream, op.as_bytes(), None)?;
    Ok(WrappedStream { message, client })
}

/// Wraps a stream's first quotes op in the same way as `wrapStream`, with randomness from the 32-byte `seed`, for the
/// known-answer vectors alone.
/// Error cases:
/// - as `wrapStream`
/// - the attestation is not a mock, so it may be a real enclave's (see the module docs)
/// - `seed` is not 32 bytes
#[wasm_bindgen(js_name = wrapStreamForTests)]
pub fn wrap_stream_for_tests(
    attestation: &VerifiedAttestation,
    op: &str,
    seed: &[u8],
) -> Result<WrappedStream, String> {
    let (message, client) = wrapped(attestation, Exchange::Stream, op.as_bytes(), Some(seed))?;
    Ok(WrappedStream { message, client })
}

/// A request's method, path and query, challenge, version and body.
type RequestParts<'a> = (&'a str, &'a str, Option<String>, Option<String>, &'a [u8]);

/// Returns the request `parts` wrapped to `attestation`'s key, with randomness from `seed` or, without it, the
/// browser's.
/// Error cases:
/// - see `wrapped`
fn wrap_request_with(
    attestation: &VerifiedAttestation,
    (method, path_and_query, challenge, version, body): RequestParts<'_>,
    seed: Option<&[u8]>,
) -> Result<WrappedRequest, String> {
    let request = InnerRequest {
        method: method.to_owned(),
        path: path_and_query.to_owned(),
        challenge,
        version,
        body: body.to_vec(),
    };
    let (body, client) = wrapped(attestation, Exchange::Request, &request.encode(), seed)?;
    Ok(WrappedRequest { body, client })
}

/// Returns `message` wrapped as the first of an `exchange` to `attestation`'s encryption key, with randomness from
/// `seed` or, without it, the browser's.
/// Error cases:
/// - the attestation identifies no encryption key
/// - `seed` is given and the attestation is not a mock, or the seed is not 32 bytes
fn wrapped(
    attestation: &VerifiedAttestation,
    exchange: Exchange,
    message: &[u8],
    seed: Option<&[u8]>,
) -> Result<(Vec<u8>, ClientEnd), String> {
    let key: &EncryptionKey = attestation.encryption.as_ref().ok_or_else(|| {
        "the attestation names no encryption key: its release is from before wrapping, so nothing is sent to it \
         wrapped"
            .to_owned()
    })?;
    let wrapped = match seed {
        Some(_) if !attestation.mock => {
            return Err("a seeded wrap accepts only a mock attestation: a page's wraps draw the browser's randomness \
                        through wrapRequest and wrapStream"
                .to_owned());
        }
        Some(seed) => {
            let seed: [u8; 32] = seed.try_into().map_err(|_| "the seed is not 32 bytes".to_owned())?;
            wrap(key, exchange, message, &mut seeded_rng(seed))
        }
        None => wrap(key, exchange, message, &mut UnwrapErr(getrandom::SysRng)),
    };
    wrapped.map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests;
