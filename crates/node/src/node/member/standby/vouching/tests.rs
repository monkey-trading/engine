//! A followed operator's vouch reply is read only up to its limit: a reply that declares more, or that streams more,
//! is refused before it is held whole.

use alloy::primitives::{B256, FixedBytes};
use engine_core::types::AccountId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::standby_key::StandbyKeys;
use crate::test_support::scratch_dir;

/// How an operator's API answers the vouch request.
#[derive(Clone, Copy)]
enum Reply {
    /// Headers that declare this many bytes of body, and no body.
    Declared(usize),
    /// A chunked body of 4 KiB chunks, which never ends.
    Endless,
    /// This body, complete.
    Whole(&'static str),
}

/// An operator on a loopback port answering every request as `reply`, as the `Followed` that names it.
async fn operator(reply: Reply) -> (Followed, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0u8; 16 * 1024];
                let _ = stream.read(&mut request).await;
                match reply {
                    Reply::Declared(length) => {
                        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    }
                    Reply::Endless => {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n").await;
                        let chunk = format!("1000\r\n{}\r\n", "0".repeat(4096));
                        while stream.write_all(chunk.as_bytes()).await.is_ok() {}
                    }
                    Reply::Whole(body) => {
                        let head = format!("HTTP/1.1 502 Bad Gateway\r\ncontent-length: {}\r\n\r\n", body.len());
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(body.as_bytes()).await;
                    }
                }
            });
        }
    });
    let followed = Followed {
        origin,
        enclave: AccountId([0x52; 20]),
        mirrors: Vec::new(),
        danger_accept_invalid_certs: true,
        bucket: None,
    };
    (followed, task)
}

/// A vouch request for a fresh test standby key.
fn request(name: &str) -> VouchRequest {
    let keys = StandbyKeys::for_test(&scratch_dir(name));
    VouchRequest {
        candidate: AccountId([0xb2; 20]),
        key: keys.address(),
        pq_public_key: keys.pq_public_key().to_base64(),
        tls_public_key_sha256: B256::from(keys.tls_public_key_sha256()),
        launch_digest: FixedBytes(keys.release().launch_digest),
        config_sha256: B256::from(keys.release().config_sha256),
        nonce: 1,
        expiry: 1,
        evidence: serde_json::from_value(serde_json::json!({ "provider": "mock", "quote": "00" })).unwrap(),
    }
}

/// The text of the error the vouch ends in against an operator answering `reply`, which a refusal beats the deadline to.
async fn refusal(reply: Reply, name: &str) -> String {
    let (followed, task) = operator(reply).await;
    let outcome =
        tokio::time::timeout(std::time::Duration::from_secs(20), vouch_from_api(&followed, &request(name))).await;
    task.abort();
    format!("{:#}", outcome.expect("a refusal does not wait for the deadline").expect_err("refused"))
}

#[tokio::test]
async fn a_vouch_that_declares_more_than_its_limit_is_refused_before_a_byte_is_read() {
    let error = refusal(Reply::Declared(MAX_VOUCH_BYTES + 1), "vouch-declared").await;
    assert!(error.contains("the vouch declared more than"), "{error}");
}

#[tokio::test]
async fn a_vouch_that_streams_past_its_limit_is_cut_off() {
    let error = refusal(Reply::Endless, "vouch-endless").await;
    assert!(error.contains("the vouch answered more than"), "{error}");
}

#[tokio::test]
async fn a_refusal_in_a_body_within_the_limit_is_named_in_the_error() {
    let error = refusal(Reply::Whole("no vouch for that key"), "vouch-refused").await;
    assert!(error.contains("502") && error.contains("no vouch for that key"), "{error}");
}
