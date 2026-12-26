//! The bound on a provider's answer: refused from its declared length or as it streams, never decoded whole, and
//! sized by the method's class.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use alloy::primitives::U64;
use alloy::rpc::client::RpcClient;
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
    // A logs answer a scalar's limit refuses is one `eth_getLogs` takes: the declared length alone is judged.
    let declared = SCALAR_ANSWER_BYTES + ENVELOPE_BYTES + 1;
    let (url, _, task) = provider(Answer::Declared(declared)).await;
    let client = bounded_client(Client::new(), url);
    let outcome = tokio::time::timeout(Duration::from_millis(300), client.request::<_, U64>("eth_getLogs", ())).await;
    task.abort();
    assert!(outcome.is_err(), "an answer within the logs class is waited for, not refused: {outcome:?}");
}

#[test]
fn each_methods_class_bounds_it_and_a_batch_sums_its_methods() {
    assert_eq!(answer_limit("eth_chainId"), SCALAR_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_call"), CALL_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getTransactionReceipt"), TRANSACTION_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getBlockByNumber"), BLOCK_ANSWER_BYTES);
    assert_eq!(answer_limit("eth_getLogs"), LOGS_ANSWER_BYTES);
    assert_eq!(answer_limit("debug_traceTransaction"), OTHER_ANSWER_BYTES);
    let one = |method: &'static str| Request::new(method, 1.into(), ()).serialize().unwrap();
    let batch =
        RequestPacket::Batch(vec![one("eth_getBlockByNumber"), one("eth_getBlockByNumber"), one("eth_chainId")]);
    assert_eq!(packet_limit(&batch), 2 * (BLOCK_ANSWER_BYTES + ENVELOPE_BYTES) + SCALAR_ANSWER_BYTES + ENVELOPE_BYTES);
    // Each class is above any honest answer of a smaller one and far below the allocation it guards.
    assert!(SCALAR_ANSWER_BYTES < CALL_ANSWER_BYTES && CALL_ANSWER_BYTES < LOGS_ANSWER_BYTES);
    assert!(LOGS_ANSWER_BYTES <= 64 * 1024 * 1024);
}

#[test]
fn a_client_is_local_only_for_a_local_url() {
    let local: RpcClient = bounded_client(Client::new(), Url::parse("http://127.0.0.1:8545").unwrap());
    let remote: RpcClient = bounded_client(Client::new(), Url::parse("https://rpc.example.org").unwrap());
    assert!(local.is_local() && !remote.is_local());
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
                && ["new_http_with_client", "RpcClient::new_http", "connect_http", "on_http", "Http::with_client"]
                    .iter()
                    .any(|call| text.lines().any(|line| !line.trim_start().starts_with("//") && line.contains(call)))
        })
        .map(|(path, _)| path.display().to_string())
        .collect();
    assert!(unbounded.is_empty(), "these build an RPC client that reads an answer whole: {unbounded:?}");
    let bounded = found.iter().filter(|(_, text)| text.contains("bounded_client(")).count();
    assert!(bounded >= 6, "the five clients and the transport use the bound: {bounded}");
}
