//! A publication's calls: the inputs fetched several at a time and kept in chain order.
use std::collections::BTreeMap;
use std::time::Duration;

use alloy::rpc::types::Filter;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::*;

/// The transactions the endpoint's publication spans, one log each.
const TRANSACTIONS: u8 = 12;

/// How long the test waits to see that no further request comes. The code under test passes whatever it is: it only
/// gives a request that should not be sent the time to arrive.
const QUIET: Duration = Duration::from_millis(200);

/// A request for transaction `n`'s input, which the endpoint answers once the test sends on its sender.
type Held = (u8, oneshot::Sender<()>);

/// A vault log of transaction `n`, its only log.
fn sent(n: u8) -> Log {
    let mut sent = log(LogData::new_unchecked(Vec::new(), Bytes::new()));
    sent.transaction_hash = Some(B256::repeat_byte(n));
    sent.log_index = Some(n.into());
    sent
}

/// The input requests the endpoint holds now and the most it held at once, and each as it arrives.
#[derive(Clone)]
struct Flight {
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    arrived: mpsc::UnboundedSender<Held>,
}

/// The logs, and each transaction's input, its number, once the test answers its request.
async fn answer(
    axum::extract::State(flight): axum::extract::State<Flight>,
    axum::Json(request): axum::Json<Value>,
) -> axum::Json<Value> {
    let result = match request["method"].as_str().unwrap() {
        "eth_getLogs" => serde_json::to_value((1..=TRANSACTIONS).map(sent).collect::<Vec<_>>()).unwrap(),
        "eth_getTransactionByHash" => {
            let n = u8::from_str_radix(&request["params"][0].as_str().unwrap()[2..4], 16).unwrap();
            let (answer, answered) = oneshot::channel();
            flight.most.fetch_max(flight.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            flight.arrived.send((n, answer)).unwrap();
            answered.await.unwrap();
            flight.now.fetch_sub(1, Ordering::SeqCst);
            json!({ "input": format!("0x{n:02x}") })
        }
        other => panic!("unexpected method {other}"),
    };
    axum::Json(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
}

/// A client of `url` whose deadline outlasts every request the test holds.
fn patient_rpc(url: &str) -> VaultRpc {
    let toml = evm_toml(&std::env::temp_dir(), 1_000)
        .replace("rpc_url = \"http://127.0.0.1:1\"", &format!("rpc_url = \"{url}\""))
        .replace("rpc_timeout = \"1s\"", "rpc_timeout = \"60s\"");
    let cfg: EvmCustodySection = toml::from_str(&toml).unwrap();
    VaultRpc::new(&cfg, &cfg.providers[0].rpc_url, VAULT).unwrap()
}

/// The next `count` input requests to arrive, by transaction.
async fn arrivals(arrived: &mut mpsc::UnboundedReceiver<Held>, count: usize) -> BTreeMap<u8, oneshot::Sender<()>> {
    let mut held = BTreeMap::new();
    while held.len() < count {
        let next = tokio::time::timeout(Duration::from_secs(30), arrived.recv()).await;
        let (n, answer) = next.expect("a request arrives").unwrap();
        held.insert(n, answer);
    }
    held
}

/// Whether a request arrives within `QUIET`.
async fn another(arrived: &mut mpsc::UnboundedReceiver<Held>) -> bool {
    tokio::time::timeout(QUIET, arrived.recv()).await.is_ok()
}

#[tokio::test]
async fn a_publications_inputs_are_fetched_together_and_kept_in_chain_order() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, mut arrived) = mpsc::unbounded_channel();
    let flight = Flight { now: Arc::default(), most: Arc::default(), arrived: sender };
    let app = axum::Router::new().route("/", axum::routing::post(answer)).with_state(flight.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let rpc = patient_rpc(&url);
    let read = tokio::spawn(async move {
        let mut left = 1 << 20;
        rpc.emitting_calls(&Filter::new().address(VAULT), &mut left).await
    });
    // The first eight are asked for together, and no ninth while they are unanswered.
    let mut first = arrivals(&mut arrived, 8).await;
    assert_eq!(first.keys().copied().collect::<Vec<_>>(), (1..=8).collect::<Vec<_>>());
    assert!(!another(&mut arrived).await, "a ninth while eight are unanswered");
    // Answered last first but for the first, the later answers open no place ahead of it.
    let earliest = first.remove(&1).unwrap();
    for (_, answer) in first.into_iter().rev() {
        answer.send(()).unwrap();
    }
    assert!(!another(&mut arrived).await, "a ninth while the first is unanswered");
    earliest.send(()).unwrap();
    let rest = arrivals(&mut arrived, 4).await;
    assert_eq!(rest.keys().copied().collect::<Vec<_>>(), (9..=12).collect::<Vec<_>>());
    for (_, answer) in rest.into_iter().rev() {
        answer.send(()).unwrap();
    }
    let calls = read.await.unwrap().unwrap();
    server.abort();
    let inputs: Vec<Bytes> = calls.into_iter().map(|(_, input)| input).collect();
    assert_eq!(inputs, (1..=TRANSACTIONS).map(|n| Bytes::from(vec![n])).collect::<Vec<_>>(), "in chain order");
    assert_eq!(flight.most.load(Ordering::SeqCst), 8, "at most eight at once");
}
