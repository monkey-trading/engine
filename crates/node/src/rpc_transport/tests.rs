//! The bound on a provider's answer: refused from its declared length or as it streams, never decoded whole, and
//! sized by the method's class.
//!
//! One test, `no_node_client_of_a_chain_provider_reads_an_answer_unbounded`, scans the text of the crate's source
//! files. The scan leaves out test-only files and directories (`test_only`). The test fails if a scanned file other
//! than `rpc_transport.rs` holds one of eight fixed texts. A text counts only on a line that does not start with
//! `//` once its leading whitespace is removed. The test also fails unless at least seven scanned files contain the
//! text `bounded_client(`. That count includes `rpc_transport.rs`, which defines `bounded_client`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use alloy::primitives::U64;
use alloy::rpc::json_rpc::{Request, RequestPacket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::*;

/// How a stand-in provider answers.
#[derive(Clone, Copy)]
enum Answer {
    /// A complete answer of `result`.
    Honest(&'static str),
    /// Headers that declare `length` bytes and no body at all.
    Declared(usize),
    /// A chunked answer with no length that never ends, written in 4 KiB chunks.
    Endless,
}

/// A provider on a loopback port, the bytes of body it wrote, and its task.
async fn provider(answer: Answer) -> (Url, Arc<AtomicUsize>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let written = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn({
        let written = written.clone();
        async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let written = written.clone();
                tokio::spawn(async move {
                    let mut request = [0u8; 8192];
                    let _ = stream.read(&mut request).await;
                    match answer {
                        Answer::Honest(result) => {
                            let body = format!(r#"{{"jsonrpc":"2.0","id":0,"result":{result}}}"#);
                            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(body.as_bytes()).await;
                        }
                        Answer::Declared(length) => {
                            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            // The body never comes, so only a client that judges the declared length answers.
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        Answer::Endless => {
                            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n").await;
                            let chunk = format!("1000\r\n{}\r\n", "0".repeat(4096));
                            while stream.write_all(chunk.as_bytes()).await.is_ok() {
                                written.fetch_add(4096, Ordering::SeqCst);
                            }
                        }
                    }
                });
            }
        }
    });
    (url, written, task)
}

/// The text of the error `method`'s request ends in against `answer`, under a deadline that a refusal beats.
async fn refusal(method: &'static str, answer: Answer) -> (String, usize) {
    let (url, written, task) = provider(answer).await;
    let client = bounded_client(Client::new(), url);
    let outcome = tokio::time::timeout(Duration::from_secs(10), client.request::<_, U64>(method, ())).await;
    task.abort();
    let error = outcome.expect("the refusal does not wait for a body that never comes").expect_err("refused");
    (format!("{error:#}"), written.load(Ordering::SeqCst))
}

#[tokio::test]
async fn an_honest_answer_decodes() {
    let (url, _, task) = provider(Answer::Honest(r#""0x2a""#)).await;
    let client = bounded_client(Client::new(), url);
    let chain_id: U64 = client.request("eth_chainId", ()).await.unwrap();
    task.abort();
    assert_eq!(chain_id.to::<u64>(), 42);
}

#[tokio::test]
async fn an_answer_that_declares_more_than_its_class_allows_is_refused_before_a_byte_is_read() {
    let (error, _) = refusal("eth_chainId", Answer::Declared(SCALAR_ANSWER_BYTES + ENVELOPE_BYTES + 1)).await;
    assert!(error.contains("eth_chainId") && error.contains("bytes"), "{error}");
    assert!(!error.contains("127.0.0.1"), "the refusal names no endpoint: {error}");
}

#[tokio::test]
async fn an_answer_that_streams_past_its_class_is_cut_off_where_it_passes_the_limit() {
    let (error, written) = refusal("eth_chainId", Answer::Endless).await;
    assert!(error.contains("eth_chainId") && error.contains("bytes"), "{error}");
    // The client stops reading at the limit, so the provider's writes stall in the socket's buffers long before the
    // limit's multiple an unbounded read would reach in the same time.
    assert!(written < 16 * (SCALAR_ANSWER_BYTES + ENVELOPE_BYTES) + 4 * 1024 * 1024, "{written} bytes were read");
}

#[tokio::test]
async fn a_larger_class_takes_a_larger_answer() {
    // An answer a scalar's limit would refuse decodes for `eth_getLogs`, whose class is the largest.
    let padding = "0".repeat(SCALAR_ANSWER_BYTES + 1024);
    let result: &'static str = Box::leak(format!(r#""{padding}""#).into_boxed_str());
    let (url, _, task) = provider(Answer::Honest(result)).await;
    let client = bounded_client(Client::new(), url);
    let logs: serde_json::Value = client.request("eth_getLogs", ()).await.unwrap();
    task.abort();
    assert_eq!(logs.as_str().map(str::len), Some(padding.len()));
}

/// The result an honest answer carries whose whole body is `length` bytes.
fn body_of(length: usize) -> &'static str {
    let envelope = r#"{"jsonrpc":"2.0","id":0,"result":""}"#.len();
    let result = format!(r#""{}""#, "0".repeat(length - envelope));
    Box::leak(result.into_boxed_str())
}

#[tokio::test]
async fn an_answer_of_exactly_the_limit_is_taken_and_one_byte_more_is_refused() {
    let limit = SCALAR_ANSWER_BYTES + ENVELOPE_BYTES;
    // The padded result is the whole of the envelope's `result`, so the body is `limit` bytes.
    let at = body_of(limit);
    let (url, _, task) = provider(Answer::Honest(at)).await;
    let client = bounded_client(Client::new(), url);
    let taken: Result<serde_json::Value, _> = client.request("eth_chainId", ()).await;
    task.abort();
    assert!(taken.is_ok(), "{taken:?}");

    let over = body_of(limit + 1);
    let (url, _, task) = provider(Answer::Honest(over)).await;
    let client = bounded_client(Client::new(), url);
    let refused: Result<serde_json::Value, _> = client.request("eth_chainId", ()).await;
    task.abort();
    let error = format!("{:#}", refused.unwrap_err());
    assert!(error.contains("eth_chainId") && error.contains("bytes"), "{error}");
}

#[tokio::test]
async fn a_json_rpc_error_under_an_error_status_is_the_answer() {
    let (url, task) = status_provider(
        "500 Internal Server Error",
        "",
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":3,"message":"execution reverted"}}"#,
        None,
    )
    .await;
    let client = bounded_client(Client::new(), url);
    let outcome = client.request::<_, U64>("eth_call", ()).await;
    task.abort();
    let error = outcome.unwrap_err();
    assert!(error.is_error_resp(), "the provider's refusal reaches the caller as its answer: {error:?}");
}

#[tokio::test]
async fn an_error_status_with_no_json_rpc_answer_is_an_http_error_with_a_bounded_text() {
    let junk = "x".repeat(10 * ERROR_TEXT_BYTES);
    let (url, task) = status_provider("502 Bad Gateway", "", Box::leak(junk.into_boxed_str()), None).await;
    let client = bounded_client(Client::new(), url);
    let outcome = client.request::<_, U64>("eth_chainId", ()).await;
    task.abort();
    let text = format!("{:#}", outcome.unwrap_err());
    assert!(text.contains("502"), "{text}");
    assert!(text.len() < 2 * ERROR_TEXT_BYTES, "the body is cut in the error's text: {} bytes", text.len());
}

/// A provider that answers every request with `status`, `headers` and `body`, declaring `declared` bytes of body when it
/// is given, so a body shorter than it ends in a failed read.
async fn status_provider(
    status: &'static str,
    headers: &'static str,
    body: &'static str,
    declared: Option<usize>,
) -> (Url, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0u8; 8192];
                let _ = stream.read(&mut request).await;
                let length = declared.unwrap_or(body.len());
                let head = format!("HTTP/1.1 {status}\r\n{headers}content-length: {length}\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                // A body shorter than declared ends with the connection.
                let _ = stream.shutdown().await;
            });
        }
    });
    (url, task)
}

#[tokio::test]
async fn an_error_status_keeps_its_retry_after_and_a_body_that_fails_to_read_is_an_http_error() {
    use std::time::Duration;
    // Complete junk body under 502 with the delay named.
    let (url, task) = status_provider("502 Bad Gateway", "retry-after: 7\r\n", "bad gateway", None).await;
    let client = bounded_client(Client::new(), url);
    let outcome = client.request::<_, U64>("eth_chainId", ()).await;
    task.abort();
    let error = outcome.unwrap_err();
    let alloy::transports::RpcError::Transport(transport) = &error else { panic!("a transport error: {error:?}") };
    assert_eq!(transport.as_http_error().map(|http| http.status), Some(502));
    assert_eq!(transport.retry_after(), Some(Duration::from_secs(7)));

    // A body that ends before its declared length, under 503: the status and the delay survive the failed read.
    let (url, task) = status_provider("503 Service Unavailable", "retry-after: 3\r\n", "0123456789", Some(100)).await;
    let client = bounded_client(Client::new(), url);
    let outcome = client.request::<_, U64>("eth_chainId", ()).await;
    task.abort();
    let error = outcome.unwrap_err();
    let alloy::transports::RpcError::Transport(transport) = &error else { panic!("a transport error: {error:?}") };
    assert_eq!(transport.as_http_error().map(|http| http.status), Some(503));
    assert_eq!(transport.retry_after(), Some(Duration::from_secs(3)));
    assert!(transport.as_http_error().unwrap().body.contains("failed to read response body"));
}

#[test]
fn each_methods_class_bounds_it_and_a_batch_is_bounded_by_one_ceiling() {
    assert_eq!(answer_limit("eth_chainId", false), SCALAR_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_call", false), CALL_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getTransactionReceipt", false), TRANSACTION_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getBlockByNumber", false), HEADER_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getBlockByHash", true), BLOCK_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getLogs", false), LOGS_ANSWER_BYTES);
    assert_eq!(answer_limit("debug_traceTransaction", false), OTHER_ANSWER_BYTES);
    let call =
        |method: &'static str, params: serde_json::Value| Request::new(method, 1.into(), params).serialize().unwrap();
    let header = || call("eth_getBlockByNumber", serde_json::json!(["0x1", false]));
    let whole = call("eth_getBlockByHash", serde_json::json!(["0x01", true]));
    let pair = RequestPacket::Batch(vec![header(), header(), call("eth_chainId", serde_json::json!([]))]);
    assert_eq!(packet_limit(&pair), 2 * (HEADER_ANSWER_BYTES + ENVELOPE_BYTES) + SCALAR_ANSWER_BYTES + ENVELOPE_BYTES);
    assert_eq!(packet_limit(&RequestPacket::Single(whole)), BLOCK_ANSWER_BYTES + ENVELOPE_BYTES);
    // A block read naming no second parameter is read as a whole block, the larger class.
    let bare = call("eth_getBlockByNumber", serde_json::json!(["0x1"]));
    assert_eq!(packet_limit(&RequestPacket::Single(bare)), BLOCK_ANSWER_BYTES + ENVELOPE_BYTES);
    // A class is above any honest answer of a smaller one.
    const { assert!(SCALAR_ANSWER_BYTES < CALL_ANSWER_BYTES && CALL_ANSWER_BYTES < LOGS_ANSWER_BYTES) };
}

#[test]
fn a_batch_of_a_thousand_header_reads_is_bounded_by_the_ceiling_not_its_sum() {
    // A custody scan's first batch after an outage reads `max_block_range` headers, 1,000 at production's config. The
    // sum of their classes, 1,000 x 1 MiB, passes 1 GB, and at the block class the limit was about 16 GiB.
    let header =
        || Request::new("eth_getBlockByNumber", 1.into(), serde_json::json!(["0x1", false])).serialize().unwrap();
    let batch = RequestPacket::Batch((0..1000).map(|_| header()).collect());
    let limit = packet_limit(&batch);
    assert!(limit <= PACKET_ANSWER_BYTES, "{limit} bytes");
    assert!(limit <= 64 * 1024 * 1024, "{limit} bytes");
    // Well above what an honest provider answers for them: a few megabytes.
    assert!(limit >= 8 * 1024 * 1024, "{limit} bytes");
}

/// Whether `name` is a test-only module or file, which builds no binary: `tests`, `*_tests`, `scenario`, `*_scenario`
/// and `test_support`.
fn test_only(name: &str) -> bool {
    let stem = name.strip_suffix(".rs").unwrap_or(name);
    stem == "tests"
        || stem == "test_support"
        || stem == "scenario"
        || stem.ends_with("_tests")
        || stem.ends_with("_scenario")
}

/// Every `.rs` file under `dir` that is not test-only, with its text.
fn sources(dir: &std::path::Path, found: &mut Vec<(std::path::PathBuf, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if test_only(&name) {
            continue;
        }
        if path.is_dir() {
            sources(&path, found);
        } else if name.ends_with(".rs") {
            found.push((path.clone(), std::fs::read_to_string(&path).unwrap()));
        }
    }
}

#[test]
fn no_node_client_of_a_chain_provider_reads_an_answer_unbounded() {
    let mut found = Vec::new();
    sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    let unbounded: Vec<_> = found
        .iter()
        .filter(|(path, text)| {
            !path.ends_with("rpc_transport.rs")
                && [
                    "new_http_with_client",
                    "RpcClient::new_http",
                    "connect_http",
                    "on_http",
                    "Http::with_client",
                    " Http::new(",
                    "(Http::new(",
                    "builder().http(",
                ]
                .iter()
                .any(|call| text.lines().any(|line| !line.trim_start().starts_with("//") && line.contains(call)))
        })
        .map(|(path, _)| path.display().to_string())
        .collect();
    assert!(unbounded.is_empty(), "these build an RPC client that reads an answer whole: {unbounded:?}");
    let bounded = found.iter().filter(|(_, text)| text.contains("bounded_client(")).count();
    assert!(bounded >= 7, "the six clients and the transport use the bound: {bounded}");
}
