//! Tests payout reissue requests through the API, in protocol version `V128` and later. A request is screened like a
//! new withdrawal, by account and transport peer. A screening refusal is a 403 that the log records with its reason,
//! and a replay reaches the same refusal. A request for an approval that does not exist is a 404 that the log records
//! as a compact record, before any screening call.

use engine_core::access::AccessReject;
use engine_core::event::Reject;

use super::*;

impl Node {
    /// A node with the checkpoint gate EVM custody has, its collateral reconciled, so a withdrawal's
    /// approval is held as an unpaid payout that can be reissued.
    async fn start_gated(name: &str) -> Self {
        let node = Self::start_with_time(name, true, true, true).await;
        let status = sequencer::Request::CheckpointStatus {
            posted: None,
            latest: None,
            health: Some(crate::checkpoints::Health::Healthy),
            lifecycle: None,
        };
        node.state.tx.send(status).await.unwrap();
        node
    }
}

#[tokio::test]
async fn a_reissue_is_refused_in_the_log_for_an_account_sanctioned_or_geo_blocked_since_its_approval() {
    let node = Node::start_gated("reissue-screening").await;
    let client = key(1);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    let approved = node.post("/v1/withdrawals", withdrawal(&client, nonce)).await.1;
    assert!(approved.as_array().unwrap().iter().any(|event| event["type"] == "withdrawal_approved"), "{approved}");
    let hash = engine_core::eip712::reissue_hash(&eip712::domain(31_337, VAULT), account, 1, 0);
    let body = json!({ "replaces_expires_at": 0, "signature": eip712::sign(&client, &hash) });
    let path = format!("/v1/accounts/{account}/withdrawals/1/reissue");
    let queries = node.source.lock().unwrap().requests.len();
    node.source.lock().unwrap().sanctioned.insert(account);
    node.forget_decisions();
    let (status, refused) = node.post(&path, body.clone()).await;
    assert_eq!(
        (status, refused),
        (StatusCode::FORBIDDEN, json!({"error":"access refused","reason":"account_sanctioned"}))
    );
    node.source.lock().unwrap().sanctioned.clear();
    node.source.lock().unwrap().jurisdiction = Jurisdiction::UnitedStates;
    node.forget_decisions();
    let (status, refused) = node.post(&path, body.clone()).await;
    assert_eq!((status, refused), (StatusCode::FORBIDDEN, json!({"error":"access refused","reason":"united_states"})));
    // Allowed, it reaches the payout schedule and queues.
    node.source.lock().unwrap().jurisdiction = Jurisdiction::Allowed;
    node.forget_decisions();
    let (status, queued) = node.post(&path, body.clone()).await;
    assert_eq!((status, queued["status"].as_str()), (StatusCode::OK, Some("queued")), "{queued}");
    let requests = node.source.lock().unwrap().requests[queries..].to_vec();
    assert_eq!(requests.len(), 3);
    // Each asks about the account and its client address, and names no request.
    for request in requests {
        assert_eq!(request, json!({ "account": account, "payer": null, "peer": "127.0.0.1" }));
    }
    // The log holds each request in full with its outcome, none carrying an authorization's expiry.
    let access = |reason| Some(Err(Some(Reject::Access { reason })));
    let expected = [
        (true, None, access(AccessReject::AccountSanctioned)),
        (true, None, access(AccessReject::UnitedStates)),
        (true, None, Some(Ok(()))),
    ];
    let entries = node.entries();
    assert_eq!(reissues(&entries), expected);
    // A copy of the queued request is answered as queued with nothing logged and nothing screened.
    let (logged, screened) = (node.commands(), node.source.lock().unwrap().requests.len());
    let (status, copy) = node.post(&path, body).await;
    assert_eq!((status, copy["status"].as_str()), (StatusCode::OK, Some("queued")), "{copy}");
    assert_eq!((node.commands(), node.source.lock().unwrap().requests.len()), (logged, screened));
    // A replay reaches each logged outcome.
    let replayed = replay(&entries).expect("the replay reaches every logged reissue");
    assert!(replayed.engine.withdrawal_approval(account, 1).is_some());
}

#[tokio::test]
async fn a_reissue_for_an_approval_that_does_not_exist_is_a_compact_record_and_is_not_screened() {
    let node = Node::start_gated("reissue-unknown").await;
    let client = key(1);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    assert_eq!(node.post("/v1/withdrawals", withdrawal(&client, nonce)).await.0, StatusCode::OK);
    let reissue = |signer: &SigningKey, payout_nonce: u64| {
        let account = eip712::address(signer.verifying_key());
        let hash = engine_core::eip712::reissue_hash(&eip712::domain(31_337, VAULT), account, payout_nonce, 0);
        let body = json!({ "replaces_expires_at": 0, "signature": eip712::sign(signer, &hash) });
        (format!("/v1/accounts/{account}/withdrawals/{payout_nonce}/reissue"), body)
    };
    let (before, queries) = (reissues(&node.entries()).len(), node.source.lock().unwrap().requests.len());

    // Keys that never held an approval, and a nonce the real account never was given, spend no
    // screening call, however many ask. Each is a compact record that the engine rejects.
    let mut unknown = (2..14).map(|seed| (key(seed), 1)).collect::<Vec<_>>();
    unknown.push((client.clone(), 2));
    let count = unknown.len();
    for (signer, payout_nonce) in unknown {
        let (path, body) = reissue(&signer, payout_nonce);
        assert_eq!(node.post(&path, body).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(node.source.lock().unwrap().requests.len(), queries, "no request was screened");
    let entries = node.entries();
    let logged = reissues(&entries);
    assert_eq!(logged[before..], vec![(false, None, Some(Err(Some(Reject::UnknownPayout)))); count]);

    // The account that holds the approval is screened and queued as before: with no fresh decision
    // kept, that screening is a call to the source.
    node.forget_decisions();
    let (path, body) = reissue(&client, 1);
    assert_eq!(node.post(&path, body).await.0, StatusCode::OK);
    assert_eq!(node.source.lock().unwrap().requests.len(), queries + 1);
    replay(&node.entries()).expect("the replay reaches every logged reissue");
}

/// A logged reissue command's outcome: `Ok` for a queued request, `Err` with the reason for a refusal, and `None` for a
/// command that logged neither.
type Outcome = Option<Result<(), Option<Reject>>>;

/// Returns each payout reissue command that `entries` log, in log order. Each is whether it was logged in full, the
/// latest authorization's expiry it carries, and its outcome.
fn reissues(entries: &[LogEntry]) -> Vec<(bool, Option<u64>, Outcome)> {
    let reissue = |entry: &LogEntry| {
        let LogEntry::Command(command) = entry else { return None };
        let (full, latest) = match &command.sequenced.cmd {
            Command::AccessReissue { latest_expires_at, .. } => (true, *latest_expires_at),
            Command::RefusedReissue { latest_expires_at, .. } => (false, *latest_expires_at),
            _ => return None,
        };
        let outcome = command.events.iter().flatten().find_map(|event| match event {
            Event::ReissueQueued { .. } => Some(Ok(())),
            Event::ReissueRefused { reason, .. } => Some(Err(reason.clone())),
            _ => None,
        });
        Some((full, latest, outcome))
    };
    entries.iter().filter_map(reissue).collect()
}
