//! What a wrapped API request and its wrapped answer carry. The request is the one the client would send unwrapped.
//! The answer is the one the node would send, with its signature headers. Each travels as JSON with its body in
//! standard base64, so the bytes that a signature covers arrive exactly as they were signed.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The path a wrapped request is sent to, as a `POST` whose body is the wrapped `InnerRequest`.
pub const WRAPPED_PATH: &str = "/v1/wrapped";

/// The request a wrapped API request carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InnerRequest {
    /// The method, which the node accepts only as `GET`, `HEAD`, `POST` or `DELETE`.
    pub method: String,
    /// The path and query, exactly as a signed answer's request hash reads them.
    pub path: String,
    /// The `X-Engine-Challenge` value, 64 hex digits, or `None` when the request carries none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    /// The `X-Engine-Version` value, or `None` for a v1 answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The body, which is empty for a request without one. Every API route reads a JSON body.
    #[serde(default, with = "base64_bytes", skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<u8>,
}

/// The answer a wrapped API request gets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InnerAnswer {
    /// The status the node answered with.
    pub status: u16,
    /// Every header the node answered with, each name in lower case, in the order sent.
    pub headers: Vec<(String, String)>,
    /// The body as sent, which the answer's signature covers.
    #[serde(with = "base64_bytes")]
    pub body: Vec<u8>,
}

impl InnerRequest {
    /// Returns the request's JSON, which a client wraps.
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a request of strings and bytes serializes")
    }

    /// Returns the request whose JSON is `bytes`.
    /// Error cases:
    /// - `bytes` is not the JSON of an `InnerRequest`
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

impl InnerAnswer {
    /// Returns the answer's JSON, which the node wraps.
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("an answer of numbers, strings and bytes serializes")
    }

    /// Returns the answer whose JSON is `bytes`.
    /// Error cases:
    /// - `bytes` is not the JSON of an `InnerAnswer`
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Returns the value of the first header named `name`, in any case; `None` when the answer has none.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(header, _)| header.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// Bytes as standard base64 with padding.
mod base64_bytes {
    use super::*;

    /// Writes `bytes` as a base64 string.
    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(bytes))
    }

    /// Reads a base64 string as bytes.
    /// Error cases:
    /// - the value is not a string of canonical standard base64
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        BASE64.decode(text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_and_an_answer_round_trip_with_their_bodies_exact() {
        let request = InnerRequest {
            method: "POST".into(),
            path: "/v1/orders?x=1".into(),
            challenge: Some("ab".repeat(32)),
            version: Some("2".into()),
            body: b"{\"account\":\"0x01\"}".to_vec(),
        };
        assert_eq!(InnerRequest::decode(&request.encode()).unwrap(), request);
        let answer = InnerAnswer {
            status: 409,
            headers: vec![("x-engine-signature".into(), "0x01".into()), ("content-type".into(), "a/b".into())],
            body: vec![0, 255, b'{'],
        };
        let decoded = InnerAnswer::decode(&answer.encode()).unwrap();
        assert_eq!(decoded, answer);
        assert_eq!(decoded.header("X-Engine-Signature"), Some("0x01"));
        assert_eq!(decoded.header("x-engine-time"), None);
    }

    #[test]
    fn a_get_carries_only_its_method_and_path() {
        let request = InnerRequest {
            method: "GET".into(),
            path: "/v1/markets".into(),
            challenge: None,
            version: None,
            body: Vec::new(),
        };
        assert_eq!(request.encode(), br#"{"method":"GET","path":"/v1/markets"}"#);
        assert_eq!(InnerRequest::decode(br#"{"method":"GET","path":"/v1/markets"}"#).unwrap(), request);
    }

    #[test]
    fn an_unknown_field_or_a_body_that_is_not_base64_is_refused() {
        assert!(InnerRequest::decode(br#"{"method":"GET","path":"/","origin":"x"}"#).is_err());
        assert!(InnerRequest::decode(br#"{"method":"GET","path":"/","body":"!"}"#).is_err());
        assert!(InnerAnswer::decode(br#"{"status":200,"headers":[],"body":"!"}"#).is_err());
    }
}
