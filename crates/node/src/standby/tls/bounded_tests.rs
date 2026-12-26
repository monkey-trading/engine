//! `read_bounded`: a peer node's body is taken up to its limit and refused past it, by its declared length or as it
//! streams.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

/// `body` served whole, with its length declared, from a loopback port.
async fn serve(body: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let body = body.clone();
            tokio::spawn(async move {
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request).await;
                let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    });
    (url, task)
}

/// What reading `url` through `read_bounded` at `limit` gives.
async fn read(url: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
    let response = node_client(true, Duration::from_secs(10)).unwrap().get(url).send().await.unwrap();
    read_bounded(response, limit, "the body").await
}

#[tokio::test]
async fn a_body_of_exactly_the_limit_is_taken_and_one_byte_more_is_refused() {
    let (url, task) = serve(vec![7; 4096]).await;
    assert_eq!(read(&url, 4096).await.unwrap().len(), 4096);
    let error = format!("{:#}", read(&url, 4095).await.unwrap_err());
    task.abort();
    assert!(error.contains("declared more than 4095 bytes"), "{error}");
}

#[tokio::test]
async fn a_body_that_declares_no_length_is_cut_off_where_it_passes_the_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    // Twice the limit in chunks, then the end: a read with no streaming check takes it whole and the test fails
    // cleanly, where an endless body would fill memory.
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        let _ = stream.read(&mut request).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n").await;
        let chunk = format!("400\r\n{}\r\n", "1".repeat(1024));
        for _ in 0..8 {
            let _ = stream.write_all(chunk.as_bytes()).await;
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
    });
    let error = format!("{:#}", read(&url, 4096).await.unwrap_err());
    task.abort();
    assert!(error.contains("answered more than 4096 bytes"), "{error}");
}
