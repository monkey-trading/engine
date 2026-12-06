use std::sync::Arc;

use engine_core::Fixed;
use engine_core::binary::{BinaryListed, BinaryPayoutRow, ExpiryKind};
use engine_core::command::{Command, Sequenced};
use tokio::sync::watch;

use super::*;
use crate::api::tests::api_state;
use crate::history::binaries::BinaryTerms;
use crate::history::{INDEX_FILE, Reader};
use crate::log::CommandEntry;
use crate::test_support::{RETENTION, scratch_dir};

const TRADER: AccountId = AccountId([2; 20]);

#[tokio::test]
async fn each_binary_row_names_its_strikes_question_and_a_strike_the_node_lacks_names_none() {
    let dir = scratch_dir("api-history-questions");
    let retention = RETENTION.as_millis() as i64;
    let payout =
        BinaryPayoutRow { account: TRADER, market: 7, qty: Fixed::from_int(400), payout: Fixed::from_int(400) };
    let unknown = BinaryPayoutRow { market: 9, ..payout };
    let logged = CommandEntry {
        sequenced: Sequenced { seq: 3, ts: 0, cmd: Command::Tick },
        events: Some(vec![Event::Deposited { account: TRADER, amount: Fixed::ONE }]),
        seal: None,
    };
    let derived = engine_core::DerivedOutput { binary_payouts: vec![payout, unknown], ..Default::default() };
    // The rows are stored as the events they stand for, past the logged ones.
    crate::history::index_with_rows(&dir.join(INDEX_FILE), retention, &logged, derived);

    let terms = Arc::new(BinaryTerms::open(&dir, 1_000, &[3; 32]));
    terms.fold(
        1,
        &[Event::BinaryListed(BinaryListed {
            market: 7,
            underlying: 1,
            kind: ExpiryKind::Daily,
            strike: Fixed::from_int(100_000),
            expiry_ms: 5_000,
        })],
    );
    let (mut state, mut requests) = api_state(true);
    // The sequencer's stand-in answers the engine reads with an empty engine.
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            if let crate::sequencer::Request::Query(query) = request {
                query(&engine_core::Engine::new());
            }
        }
    });
    state.history = Reader::new(dir.join(INDEX_FILE), watch::channel(true).1).with_terms(terms);

    let params = HistoryParams { kind: None, before: None, after: None, limit: None };
    let Json(page) = history(State(state), Path(format!("{TRADER}")), Query(params)).await.unwrap();
    let rows = page["events"].as_array().unwrap();
    let of = |market: u64| rows.iter().find(|row| row["market"] == market).expect("the row");
    let question = &of(7)["question"];
    assert_eq!(question["underlying"], 1);
    assert_eq!(question["kind"], "daily");
    assert_eq!(question["expiry_ms"], 5_000);
    assert_eq!(question["listed"], "1:0");
    assert!(question["strike"].is_string() || question["strike"].is_number(), "{question}");
    assert!(of(9)["question"].is_null(), "no terms held");
    assert!(rows.iter().any(|row| row["type"] == "deposited" && row.get("question").is_none()), "other rows as before");
}
