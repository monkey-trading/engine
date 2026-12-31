//! The watcher's proof from an answer a client hands it, which `scripts/dev-watch-proves.sh` runs beside the posted
//! checkpoint's (`watched`), on the same stage. A key that showed a client another history signed, with both halves of
//! epoch 2's key, a v2 account answer naming the member's assignment and a prefix the log does not hold at the node's
//! last seq. The client hands the answer to a watcher configured to prove, in its file of answers, after a line whose
//! ML-DSA half another answer's signature replaced. The watcher passes that line over, and proves the answer against
//! the head `LogHeads` holds at the seq: it commits, strikes, and pages `watch_proof_submitted`. The vault strikes
//! epoch 2 and pauses. The strike slashes the member's whole self-bond. The fault proof holds half of the bond for the
//! member's appeal and keeps the rest as the reward.

use std::time::Duration;

use alloy::primitives::{Address, B256, keccak256};
use alloy::sol_types::SolCall;
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::super::monkey;
use super::artefacts::{EquivocationProven, epochStruckCall, lockedBondCall, strikeCall, strikePausedCall};
use super::stage;
use super::watched::{Proving, event, named, open_copy, proving, receipt, transaction_input, watch_config};
use crate::custody::WatchReader;
use crate::test_support::capture_alerts_and_logs;
use crate::watch::Watcher;

/// The watcher's polls.
const POLL_MS: u64 = 100;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-watch-proves.sh runs it"]
async fn dev_scenario_a_watcher_strikes_with_an_answer_a_client_hands_it() {
    let (_guard, mut alerts, logs) = capture_alerts_and_logs();
    let Proving { chain, log_heads, member, signing, key2, seq, sealed, held, store, data, copy } =
        proving("watch-answer").await;

    // The answer a key showing another history signs: the account read at the node's last seq, under another prefix.
    let forged_prefix = keccak256(b"another history");
    assert_ne!(forged_prefix, sealed.prefix);
    let head = engine_wire::Head { epoch: 2, turn: held.turn, position: held.position, seq, prefix: forged_prefix.0 };
    let body = br#"{"account":"0x0707070707070707070707070707070707070707","cash":"1000000.000000"}"#;
    let response = engine_wire::Response {
        challenge: [0x8f; 32],
        time_ms: sealed.stamp + 1_000,
        head_seq: seq,
        status: 200,
        method: "GET",
        path_and_query: "/v1/accounts/0x0707070707070707070707070707070707070707",
        request_body: b"",
        body,
    };
    let deployment = engine_wire::Deployment { chain_id: 31_337, vault: chain.vault.into_array() };
    let inner = engine_wire::response_inner(&response);
    let signed = key2.sign_hybrid(engine_wire::response_digest_v2(&deployment, &head, &response)).unwrap();
    let line = |pq: &str| {
        let pq = format!("0x{}", hex::encode(engine_wire::decode_pq_signature(pq).unwrap()));
        let (prefix, inner) = (format!("{forged_prefix:#x}"), format!("0x{}", hex::encode(inner)));
        let (turn, position) = (held.turn, held.position);
        json!({ "kind": "answer", "epoch": 2, "turn": turn, "position": position, "seq": seq, "prefix": prefix,
            "inner": inner, "signature": signed.ecdsa, "pq_signature": pq })
        .to_string()
    };
    // The same answer, its ML-DSA half another digest's: a forger of the ECDSA key alone.
    let other = key2.sign_hybrid([0x77; 32]).unwrap();
    let answers = data.join("client-answers.jsonl");
    std::fs::write(&answers, format!("{}\n{}\n", line(&other.pq), line(&signed.pq))).unwrap();
    println!("PASS: a client holds a v2 answer epoch 2's key signed, naming {forged_prefix:#x} at seq {seq}");

    // The watcher, funded, configured to prove and given the client's file.
    let watcher_key = SigningKey::from_slice(&[0x92; 32]).expect("the watcher's key");
    let account = Address::from(engine_core::eip712::address(watcher_key.verifying_key()).0);
    chain.rpc("anvil_setBalance", json!([format!("{account:#x}"), "0xde0b6b3a7640000"])).await;
    let recipient = named("the answer's watcher's recipient");
    let cfg = watch_config(&chain, &data, (log_heads, &key2), (&watcher_key, recipient), Some(&answers));
    let bond = chain.view(chain.staking, lockedBondCall { candidate: member }).await;
    assert_eq!(bond, monkey(stage::BOND));
    // The watcher judges what it holds as it opens, so its proof may go from its first pass.
    let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
    let mut watcher =
        Watcher::open_over(&cfg, reader, open_copy(&chain, &copy, [&signing, &key2])).await.expect("the watcher opens");
    let submitted = loop {
        watcher.step().await.expect("a poll");
        if let Ok(alert) = alerts.try_recv() {
            if alert["alert"] == "watch_proof_submitted" {
                break alert;
            }
            println!("    alert: {alert:?}");
        }
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
    };
    assert_eq!(logs.count("does not verify under its epoch's key"), 1, "the line with another ML-DSA half");
    let strike_hash: B256 = submitted["transaction"].parse().expect("the strike's transaction");
    let strike = receipt(&chain, strike_hash).await;
    let call = strikeCall::abi_decode(&transaction_input(&chain, strike_hash).await).expect("a strike");
    assert_eq!((strike.from, call.recipient), (account, recipient), "sent from its account, for its recipient");
    let proven = event::<EquivocationProven>(&strike);
    let kinds = [proven.kindA, proven.kindB];
    assert!(kinds.contains(&4), "an answer is one of the artefacts: kinds {kinds:?}");
    assert!(proven.hybrid && proven.member == member, "the answer and the head name the member");
    assert_eq!((proven.recipient, proven.taken), (recipient, bond), "the strike slashed the member's whole self-bond");
    assert!(chain.view(store, epochStruckCall { epoch: 2 }).await, "epoch 2 is struck");
    assert!(chain.view(store, strikePausedCall {}).await, "payments pause");
    assert_eq!(logs.critical("watch_proof_failed"), 0, "no proof failed: {}", logs.text());
    let kept = std::fs::read_to_string(data.join("evidence/answers.jsonl")).expect("the kept answers");
    assert_eq!(kept.lines().count(), 1, "only the answer whose halves verify is kept");
    println!(
        "PASS: handed the client's answer, the watcher proved it against the head LogHeads holds at seq {seq}: epoch 2 \
         struck and paused, {} MONKEY held for its recipient, the strike {} gas",
        stage::BOND,
        strike.gas_used
    );
}
