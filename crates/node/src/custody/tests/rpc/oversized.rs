//! A provider's oversized answer to a vault read is that provider's failure: the read refuses it by its method's class
//! and nothing decodes it.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::rpc_transport::{LOGS_ANSWER_BYTES, SCALAR_ANSWER_BYTES};

/// A provider that answers every request with headers declaring `length` bytes of body and sends none.
async fn declaring(length: usize) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0u8; 8192];
                let _ = stream.read(&mut request).await;
                let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });
    (url, task)
}

#[tokio::test]
async fn a_logs_answer_past_its_class_is_refused_not_decoded() {
    let (url, task) = declaring(LOGS_ANSWER_BYTES + 1024).await;
    let rpc = rpc_at(&url);
    let error = format!("{:#}", rpc.deposits(1, 2).await.unwrap_err());
    task.abort();
    assert!(error.contains("eth_getLogs") && error.contains("bytes"), "{error}");
    assert!(!error.contains("timed out"), "refused from its length, not waited for: {error}");
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[tokio::test]
async fn a_scalar_answer_past_its_class_is_refused_not_decoded() {
    let (url, task) = declaring(SCALAR_ANSWER_BYTES + 1024).await;
    let rpc = rpc_at(&url);
    let error = format!("{:#}", rpc.identity().await.unwrap_err());
    task.abort();
    assert!(error.contains("eth_chainId") && error.contains("bytes"), "{error}");
    assert!(!error.contains("timed out"), "{error}");
}

#[tokio::test]
async fn a_headers_batch_past_its_classes_is_refused_not_decoded() {
    let (url, task) = declaring(crate::rpc_transport::HEADER_ANSWER_BYTES * 3).await;
    let rpc = rpc_at(&url);
    let error = format!("{:#}", rpc.headers(1, 2).await.unwrap_err());
    task.abort();
    assert!(error.contains("eth_getBlockByNumber") && error.contains("bytes"), "{error}");
    assert!(!error.contains("timed out"), "{error}");
}
