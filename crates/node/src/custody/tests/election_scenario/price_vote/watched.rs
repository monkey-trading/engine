//! This module holds the dev scenario of the watcher's quote check with the price vote, which
//! `scripts/dev-watch-quotes.sh` runs.
//!
//! The scenario runs on the price vote scenario's stage. That stage is an Anvil chain whose vault names a `PriceVote`
//! over a bond escrow, with three stakers at 50:30:20 that each run the voter that `engine vote` runs. A dev node posts
//! checkpoints there. The node prices BTC-USD and ETH-USD through its real venue feed, from a loopback stand-in for
//! Kraken's book stream. A watcher over the node's log checks every quote that the node logs. The watcher has a
//! connection of its own to a second stand-in, and reads Kraken's published trades. The stand-ins' true price moves on
//! a fixed curve. Their published trades and every staker's stand-in hold that curve.
//!
//! The scenario checks these steps:
//!
//! 1. The watcher checks the quotes that the node's feed logs against its own record. It finds them inside the
//!    tolerance, for both markets.
//! 2. The engine rejects a `Prices` command that names a source BTC-USD's listing does not name, and the rejection
//!    names the source. The watcher does not record that source, and warns `watch_source_unchecked` for the logged
//!    quote.
//! 3. For `WATCH_HONEST_MINUTES` minutes, an hour by default, both stand-ins feed the true price while it moves. The
//!    watcher pages no false quote and opens no challenge. Its largest distance stays inside the tolerance.
//! 4. The node's stand-in alone sends BTC-USD books 40 bps above the true price for a moment, in place of a forged
//!    quote. The published trades keep the true price. The node logs one or more forged quotes, because the feed may
//!    send a standing book again before the true price resumes. The watcher finds a logged forged quote outside its
//!    record. The node then stops, and the watcher restarts over a copy of the node's log. The watcher's judge then
//!    agrees the checkpoint that holds the quotes, and the quote check challenges only in such a checkpoint. The
//!    watcher finds a forged quote outside the published trades too. It pages `watch_quote_false` for BTC-USD's Kraken
//!    quotes, naming a forged seq. It challenges the quote on the price vote with a bond. The challenge names the
//!    quote, a checkpoint over it, and the rule set and bond that the vote records for the challenge, as the guarded
//!    call requires. Only forged quotes are challenged, each in turn, until every one is challenged, let go, or waits
//!    behind its checkpoint's open challenge. The page resolves unless a quote waits in that way.
//! 5. The stakers each find the quote outside, and the vote upholds it. The checkpoint's epoch is struck, and the
//!    signer is retired. The watcher's bond returns to its credit. The node's log replays to its roots.

mod stage;
mod stand_in;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::{SolCall, SolEvent};
use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::challenges::{Challenged, challengeCall};
use super::{
    Answer, Chain, Node, PRICE_BOND, RESOLVED, STAKERS, Staker, UPHELD, WINDOW_SECS, balanceOfCall, challenge_of,
    checkpointSignerCall, claimableCall, custody, hasCheckpointAtCall, mintCall, poll, replay_path, setCustodyCall,
    setRegistryCall, vote_of, vote_through, wait_for,
};
use crate::clock::Clock;
use crate::custody::WatchReader;
use crate::log::LogEntry;
use crate::metrics::{MarketLabel, WatchQuoteMetrics};
use crate::tee::EnclaveKey;
use crate::test_support::{Alert, capture_alerts_and_resolutions, copy_dir, log_entries, scratch_dir};
use crate::watch::Watcher;
use crate::watch::quotes::{Given, give};
use stand_in::Feeds;

/// The honest run's length in minutes when `WATCH_HONEST_MINUTES` sets none, an hour.
const HONEST_MINUTES: u64 = 60;
/// Crypto's tolerance in the price vote's first rule set, in basis points.
const CRYPTO_BPS: i64 = 15;

/// The watcher the scenario steps.
type Watching<'a> = Watcher<'a, WatchReader>;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-watch-quotes.sh runs it"]
async fn dev_scenario_a_watcher_challenges_a_false_quote_and_stakers_uphold_it() {
    let (_tracing, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let minutes =
        std::env::var("WATCH_HONEST_MINUTES").ok().and_then(|text| text.parse().ok()).unwrap_or(HONEST_MINUTES);
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_price_vote(&signing, &deployer, WINDOW_SECS).await;
    chain.hybrid_operator = true;
    let contracts = chain.availability.expect("the dispute contracts");
    let vote = contracts.price_vote.expect("the price vote");
    let calls = vec![
        (chain.registry, setCustodyCall { vault_: chain.vault, schedule_: Address::ZERO }.abi_encode()),
        (chain.vault, setRegistryCall { registry_: chain.registry }.abi_encode()),
    ];
    chain.govern_each(calls).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let pace = node.keep_pace();
    let custody = custody(&chain, &node);
    let feeds = Feeds::serve(node.clock.clone()).await;
    let mut stakers = Vec::new();
    for staker in STAKERS {
        let started = Staker::start_reading(
            &chain,
            &custody,
            (vote, contracts.log_heads),
            &node.dir,
            staker,
            Some(&feeds.history_url),
        );
        stakers.push(started.await);
    }

    // The watcher has a key of its own, funded with USDC for the bonds and ether for gas. It reads the node's log as
    // its copy, connects to its own stand-in, and runs on the node's clock.
    let key = SigningKey::from_slice(&[0x71; 32]).expect("the watcher's challenger key");
    let challenger = Address::from(engine_core::eip712::address(key.verifying_key()).0);
    let funds = U256::from(7 * PRICE_BOND);
    chain.send(chain.accounts[0], chain.usdc, mintCall { to: challenger, amount: funds }.abi_encode()).await;
    chain.rpc("anvil_setBalance", json!([format!("{challenger:#x}"), "0xde0b6b3a7640000"])).await;
    let data = scratch_dir("watch-quotes");
    let cfg = stage::watch_config(&chain, &data, (contracts.log_heads, &signing), (vote, &feeds.history_url, &key));
    let mark = node.dir.join(crate::standby::backfill::CHECKED);
    if !mark.exists() {
        std::fs::File::create(&mark).expect("the copy's mark");
    }
    give(Given { venues: stage::venues(&feeds.watcher_url), clock: node.clock.clone(), copy: node.dir.clone() });
    let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
    let follow = stage::open_copy(&chain, &data.join("follow"), &signing);
    let mut watcher = Watcher::open_over(&cfg, reader, follow).await.expect("the watcher opens");
    let metrics = WatchQuoteMetrics::default();
    watcher.count_quotes_in(metrics.clone());
    // The first poll takes the end of the log as the place the check reads quotes from.
    pump(&mut watcher).await;
    let feed = stage::feed_node(&node, &feeds.node_url);
    let mut seen = Vec::new();

    // 1. The node's feed logs quotes of both markets, and the watcher finds them inside the tolerance.
    let started = Instant::now();
    wait_for("the watcher to check a quote of each market", async {
        while checked(&metrics, 1) < 2 || checked(&metrics, 2) < 2 {
            pump(&mut watcher).await;
            collect(&mut alerts, &mut seen);
            assert!(!feed.is_finished(), "the node's feed ended");
        }
    })
    .await;
    let logged = kraken_quotes(&node.dir);
    assert!(
        logged.iter().any(|q| q.market == 1) && logged.iter().any(|q| q.market == 2),
        "the node's feed logged both"
    );
    assert!(largest(&metrics, 1).max(largest(&metrics, 2)) < CRYPTO_BPS, "the quotes lie inside the tolerance");
    println!(
        "PASS: the node's own venue feed logged {} Kraken quotes of BTC-USD and ETH-USD; the watcher checked {} and {} of \
         them against its own record in {:?}, the largest at {} bps and {} bps",
        logged.len(),
        checked(&metrics, 1),
        checked(&metrics, 2),
        started.elapsed(),
        largest(&metrics, 1),
        largest(&metrics, 2)
    );

    // 2. The engine rejects a quote that names a source BTC-USD's listing does not name. The watcher cannot check the
    // quote.
    let ts = node.clock.now_ms();
    let quote = SourceQuote { source: "okx".into(), mid: "100000".parse().expect("a mid"), ts, contract: None };
    let events = node.submit(Command::Prices { market: 1, quotes: vec![quote] }).await;
    let refused = events.iter().find_map(|event| match event {
        Event::PricesRejected { market: 1, reason } => Some(reason.clone()),
        _ => None,
    });
    assert!(refused.as_deref().is_some_and(|reason| reason.contains("okx")), "the engine names the source: {events:?}");
    println!("PASS: the engine refused the quote from the unlisted source okx: {}", refused.unwrap_or_default());

    // 3. An honest run finds nothing false and challenges nothing. The unlisted source's quote is reported as
    // unchecked.
    let (checked_before, run) = ((checked(&metrics, 1), checked(&metrics, 2)), Duration::from_secs(60 * minutes));
    let mut next_report = Instant::now();
    let begun = Instant::now();
    let mut unchecked = false;
    while begun.elapsed() < run || !unchecked {
        pump(&mut watcher).await;
        collect(&mut alerts, &mut seen);
        assert_honest(&seen);
        unchecked = seen.iter().any(|alert| alert["alert"] == "watch_source_unchecked" && alert["source"] == "okx");
        assert!(begun.elapsed() < run + Duration::from_secs(120), "the watcher never warned of the okx quote");
        if next_report.elapsed() >= Duration::from_secs(60) {
            next_report = Instant::now();
            println!(
                "    honest run: {:?} of {run:?}, checked {} and {}",
                begun.elapsed(),
                checked(&metrics, 1),
                checked(&metrics, 2)
            );
        }
    }
    let after = (checked(&metrics, 1), checked(&metrics, 2));
    assert!(after.0 > checked_before.0 && after.1 > checked_before.1, "the watcher kept checking: {after:?}");
    assert!(largest(&metrics, 1).max(largest(&metrics, 2)) < CRYPTO_BPS, "every quote lay inside the tolerance");
    assert!(challenges(&chain, vote).await.is_empty(), "an honest run challenges nothing");
    println!(
        "PASS: after {minutes} minutes of honest books the watcher had checked {} more quotes of BTC-USD and {} of \
         ETH-USD, all within {} bps and {} bps of its record, paged no false quote and opened no challenge; it warned \
         watch_source_unchecked for okx",
        after.0 - checked_before.0,
        after.1 - checked_before.1,
        largest(&metrics, 1),
        largest(&metrics, 2)
    );

    // 4. The node's stand-in alone forges BTC-USD for a moment, and the watcher challenges the logged quote.
    seen.clear();
    while !(1_000..2_000).contains(&(node.clock.now_ms() % 10_000)) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    feeds.forging.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    feeds.forging.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let truth = stand_in::truth(1, node.clock.now_ms());
    let forged: Vec<_> =
        kraken_quotes(&node.dir).into_iter().filter(|quote| quote.market == 1 && quote.mid > truth * 1.003).collect();
    let recent: Vec<_> = kraken_quotes(&node.dir).into_iter().filter(|quote| quote.market == 1).rev().take(8).collect();
    assert!(!forged.is_empty(), "the node logged a forged quote, the truth being {truth}: of {recent:?}");
    let seqs: Vec<u64> = forged.iter().map(|quote| quote.seq).collect();
    let last = forged.last().expect("a forged quote");
    println!(
        "    the node logged {} forged BTC-USD quotes from Kraken, at seqs {seqs:?}, the last at {}; the truth is {truth}",
        forged.len(),
        last.mid
    );
    let checkpoint = super::covering(&chain, &mut node, last.seq).await;
    wait_for("the watcher's record to find a forged quote outside", async {
        while !kept(&data, ("quotes.json", "suspects"), &["seq"]).iter().any(|seq| seqs.contains(seq)) {
            pump(&mut watcher).await;
            collect(&mut alerts, &mut seen);
            assert!(!feed.is_finished(), "the node's feed ended");
        }
    })
    .await;
    // The watcher's base check has followed an empty copy, whose judge agrees no checkpoint. Once the node stops, the
    // watcher restarts over a copy of the node's log, which holds the checkpoint over the quote. It takes the suspect
    // up from what it stored.
    feed.abort();
    pace.abort();
    let (log, clock) = (node.dir.clone(), node.clock.clone());
    node.stop().await;
    // Blocks are mined past the finality that the watcher reads, so the node's last checkpoints are final. The
    // watcher's judge therefore settles each in turn, rather than reading the same provisional ones again at every
    // poll.
    chain.rpc("anvil_mine", json!(["0x80"])).await;
    drop(watcher);
    copy_dir(&log, &data.join("judged"));
    give(Given { venues: stage::venues(&feeds.watcher_url), clock, copy: log.clone() });
    let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
    let judged = stage::open_copy(&chain, &data.join("judged"), &signing);
    let mut watcher = Watcher::open_over(&cfg, reader, judged).await.expect("the watcher opens again");
    watcher.count_quotes_in(metrics.clone());
    wait_for("the restarted watcher's judge to agree the checkpoint over the quote", async {
        while !kept(&data, ("judged.json", "agreed"), &["id", "seq"]).contains(&checkpoint) {
            pump(&mut watcher).await;
            collect(&mut alerts, &mut seen);
        }
    })
    .await;
    // The publication margin is read on the chain's clock, which may be behind the node's.
    let latest = forged.iter().map(|quote| quote.ts).max().expect("a forged quote");
    let published = u64::try_from((latest + 30_000 + 300_000) / 1_000).expect("a time");
    if chain.latest_timestamp().await < published {
        chain.mine_at(published).await;
    }
    // A start resolves what an earlier run may have left open. Only a resolution after the challenge counts.
    while resolutions.try_recv().is_ok() {}
    wait_for("the watcher to challenge the forged quote", async {
        while challenges(&chain, vote).await.is_empty() {
            pump(&mut watcher).await;
            collect(&mut alerts, &mut seen);
        }
    })
    .await;
    // The watcher challenges one forged quote at a time, and one a checkpoint. It is pumped until every forged quote
    // that it stores is challenged, let go, or waits behind the open challenge of its checkpoint.
    wait_for("every forged quote to be challenged, let go or held behind its checkpoint's challenge", async {
        while !forged_waiting(&data, &seqs, &open_checkpoints(&chain, vote).await).0.is_empty() {
            pump(&mut watcher).await;
            collect(&mut alerts, &mut seen);
        }
    })
    .await;
    let held = forged_waiting(&data, &seqs, &open_checkpoints(&chain, vote).await).1;
    let ids = challenges(&chain, vote).await;
    // A checkpoint holds one challenge at a time. Forged quotes in two checkpoints may each take one.
    for id in &ids {
        let opened = challenge_of(&chain, vote, *id).await;
        assert!(seqs.contains(&opened.quote.seq), "only forged quotes are challenged: {:?}", opened.quote);
    }
    let id = ids[0];
    let opened = challenge_of(&chain, vote, id).await;
    assert_eq!(opened.opening.challenger, challenger, "the watcher's account opened it");
    let named_guard = guard_of(&chain, vote, id).await;
    assert_eq!(named_guard, (opened.tally.rulesVersion, opened.tally.bond), "naming the rule set and bond recorded");
    let named = &opened.quote;
    let quote = forged.iter().find(|quote| quote.seq == named.seq).expect("a forged quote");
    let checkpoint = opened.opening.checkpointSeq;
    assert!(checkpoint >= named.seq, "in a checkpoint over it");
    assert_eq!((named.market, named.source.as_str()), (1, "kraken"), "naming the quote");
    assert_eq!(named.mid.parse::<f64>().expect("a mid"), quote.mid, "at the mid the log holds");
    let pages: Vec<_> = seen.iter().filter(|alert| alert["alert"] == "watch_quote_false").collect();
    assert!(!pages.is_empty(), "the false quote paged");
    for page in &pages {
        assert_eq!((page["market"].as_str(), page["source"].as_str()), ("1", "kraken"), "for BTC-USD's Kraken quotes");
        let names = |seq: &u64| page["message"].contains(&format!("at seq {seq},"));
        assert!(seqs.iter().any(names), "naming a forged quote's seq: {page:?}");
    }
    assert!(!seen.iter().any(|alert| alert["alert"] == "watch_quote_challenge_refused"), "the chain took it");
    let counted = metrics.challenges.get_or_create(&MarketLabel { market: 1 }).get();
    assert_eq!(counted, ids.len() as u64, "each counted");
    assert_eq!(chain.view(contracts.holds, super::holdsAtCall { seq: checkpoint }).await, U256::from(1), "the hold");
    // The check pages at every poll while a quote is false and unchallenged. One more poll therefore pages only while a
    // forged quote waits behind its checkpoint's open challenge. Otherwise, the page has resolved.
    pump(&mut watcher).await;
    let paging = std::iter::from_fn(|| alerts.try_recv().ok())
        .any(|alert| alert["alert"] == "watch_quote_false" && alert["market"] == "1");
    assert_eq!(paging, !held.is_empty(), "paged only while a forged quote waits unchallenged: {held:?}");
    let resolved = std::iter::from_fn(|| resolutions.try_recv().ok()).any(|resolution| {
        (resolution["alert_resolved"].as_str(), resolution["market"].as_str()) == ("watch_quote_false", "1")
    });
    assert!(resolved || !held.is_empty(), "the page resolves once every forged quote is challenged or let go");
    println!(
        "PASS: the node's quote of {} at seq {} lay outside the watcher's record and Kraken's published trades; the \
         watcher paged watch_quote_false and challenged it as challenge {id} in the checkpoint at {checkpoint}, which the \
         vault holds",
        quote.mid, named.seq
    );

    // 5. The stakers each find the quote outside, and the vote upholds it.
    let bond = opened.tally.bond;
    let before = chain.view(contracts.escrow, claimableCall { recipient: challenger }).await;
    let answers = vote_through(&chain, &mut stakers, vote, id).await;
    assert_eq!(answers, [Answer::Outside as u8; 3], "every staker's published trades contradict the quote");
    wait_for("a voter to resolve the challenge", async {
        loop {
            poll(&mut stakers).await;
            if challenge_of(&chain, vote, id).await.opening.status == RESOLVED {
                break;
            }
        }
    })
    .await;
    let resolved = challenge_of(&chain, vote, id).await;
    assert_eq!(resolved.opening.outcome, UPHELD, "upheld");
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    assert!(!chain.view(store, hasCheckpointAtCall { seq: checkpoint }).await, "the checkpoint is struck");
    assert_eq!(chain.view(chain.vault, checkpointSignerCall {}).await, Address::ZERO, "the signer retired");
    let back = chain.view(contracts.escrow, claimableCall { recipient: challenger }).await - before;
    assert_eq!(back, bond, "the watcher's bond returned to its credit");
    for staker in &stakers {
        assert!(vote_of(&chain, vote, id, staker.address).await.answer == Answer::Outside as u8);
    }
    let usdc = chain.view(chain.usdc, balanceOfCall { account: challenger }).await;
    println!(
        "PASS: the three stakers answered outside and challenge {id} was upheld: the checkpoint's epoch is struck, the \
         signer retired, and the watcher's {bond} USDC bond is back in its credit (its account holds {usdc})"
    );

    // The node's log replays to its roots.
    replay_path(&log).expect("the node's log replays");
    println!("PASS: the node's log replays to its roots");
}

/// A venue quote that the log holds.
#[derive(Debug)]
struct Logged {
    seq: u64,
    market: u32,
    mid: f64,
    ts: i64,
}

/// Returns each Kraken quote that the log in `dir` holds, in log order.
fn kraken_quotes(dir: &std::path::Path) -> Vec<Logged> {
    let mut quotes = Vec::new();
    for entry in log_entries(dir) {
        let LogEntry::Command(command) = entry else { continue };
        let Command::Prices { market, quotes: logged } = &command.sequenced.cmd else { continue };
        for quote in logged.iter().filter(|quote| quote.source == "kraken") {
            let mid = quote.mid.to_string().parse().expect("a mid");
            quotes.push(Logged { seq: command.sequenced.seq, market: *market, mid, ts: quote.ts });
        }
    }
    quotes
}

/// Returns the seqs of the entries that `file` lists in `list`, each read at `path` within its entry. `file` is a file
/// that the quote check stores in `data`. The list is either the suspects of `quotes.json`, which are the quotes that
/// the record found outside, or the agreed checkpoints of `judged.json`.
fn kept(data: &std::path::Path, (file, list): (&str, &str), path: &[&str]) -> Vec<u64> {
    let Ok(kept) = std::fs::read(data.join(file)) else { return Vec::new() };
    let kept: serde_json::Value = serde_json::from_slice(&kept).expect("the kept file parses");
    let entries = kept[list].as_array().cloned().unwrap_or_default();
    let seq = |entry: &serde_json::Value| path.iter().fold(entry.clone(), |at, key| at[*key].clone()).as_u64();
    entries.iter().filter_map(seq).collect()
}

/// Returns the forged quotes of `seqs` that the quote check in `data` stores and that no challenge has taken. The first
/// list holds those still to be challenged or let go. The second holds those paged false that wait behind the open
/// challenge of their checkpoint, which is one of `open`.
fn forged_waiting(data: &std::path::Path, seqs: &[u64], open: &[u64]) -> (Vec<u64>, Vec<u64>) {
    let Ok(kept) = std::fs::read(data.join("quotes.json")) else { return (seqs.to_vec(), Vec::new()) };
    let kept: serde_json::Value = serde_json::from_slice(&kept).expect("the kept file parses");
    let (mut pending, mut held) = (Vec::new(), Vec::new());
    for suspect in kept["suspects"].as_array().cloned().unwrap_or_default() {
        let Some(seq) = suspect["seq"].as_u64().filter(|seq| seqs.contains(seq)) else { continue };
        let progress = &suspect["progress"];
        if !progress["taken_since"].is_null() || !progress["landed"].is_null() {
            continue;
        }
        let covered = progress["covered"]["seq"].as_u64();
        let waits = progress["paged"] == true && covered.is_some_and(|covered| open.contains(&covered));
        if waits { held.push(seq) } else { pending.push(seq) }
    }
    (pending, held)
}

/// Returns the checkpoints that an open challenge of the price vote at `vote` names.
async fn open_checkpoints(chain: &Chain, vote: Address) -> Vec<u64> {
    let mut open = Vec::new();
    for id in challenges(chain, vote).await {
        let opening = challenge_of(chain, vote, id).await.opening;
        if opening.status == crate::vote::chain::OPEN {
            open.push(opening.checkpointSeq);
        }
    }
    open
}

/// Runs one poll of the watcher, its base check and its quote check.
async fn pump(watcher: &mut Watching<'_>) {
    watcher.step().await.expect("a poll");
    watcher.quotes().await.expect("the quote check's poll");
}

/// Moves the alerts raised so far into `seen`.
fn collect(alerts: &mut UnboundedReceiver<Alert>, seen: &mut Vec<Alert>) {
    while let Ok(alert) = alerts.try_recv() {
        // The base check follows an empty copy, so it pages every posting's missing commands at every poll.
        if alert["alert"] == "watch_log_missing" || seen.contains(&alert) {
            continue;
        }
        println!("    alert: {alert:?}");
        seen.push(alert);
    }
}

/// Asserts that an honest run raises none of the quote check's alarms, apart from the warning about a source that it
/// does not record.
fn assert_honest(seen: &[Alert]) {
    for alert in seen {
        let name = alert["alert"].as_str();
        assert!(
            !matches!(name, "watch_quote_false" | "watch_quote_challenge_refused"),
            "an honest run raised {alert:?}"
        );
    }
}

/// Returns how many quotes of `market` the watcher has compared with its record.
fn checked(metrics: &WatchQuoteMetrics, market: u32) -> u64 {
    metrics.checked.get_or_create(&MarketLabel { market }).get()
}

/// Returns the largest distance from its record, in basis points, that the watcher has found in a quote of `market`.
fn largest(metrics: &WatchQuoteMetrics, market: u32) -> i64 {
    metrics.largest_difference_bps.get_or_create(&MarketLabel { market }).get()
}

/// Returns the rule set version and the maximum bond that the call opening challenge `id` on `vote` named. They are
/// read from the transaction that emitted the challenge's `Challenged` event, and decoded as the contract declares the
/// call.
async fn guard_of(chain: &Chain, vote: Address, id: u64) -> (U256, U256) {
    let topics = [format!("{:#x}", Challenged::SIGNATURE_HASH), format!("{:#x}", B256::from(U256::from(id)))];
    let filter = json!({ "address": format!("{vote:#x}"), "fromBlock": "0x0", "toBlock": "latest", "topics": topics });
    let logs = chain.rpc_result("eth_getLogs", json!([filter])).await;
    let hash = logs[0]["transactionHash"].as_str().expect("the challenge's transaction").to_owned();
    let transaction = chain.rpc_result("eth_getTransactionByHash", json!([hash])).await;
    let input: Bytes = transaction["input"].as_str().expect("its input").parse().expect("hex");
    let call = challengeCall::abi_decode(&input).expect("the guarded challenge");
    (call.expectedRules, call.maxBond)
}

/// Returns the ids of the challenges that the price vote holds, from the first.
async fn challenges(chain: &Chain, vote: Address) -> Vec<u64> {
    let mut ids = Vec::new();
    while challenge_of(chain, vote, ids.len() as u64 + 1).await.opening.challenger != Address::ZERO {
        ids.push(ids.len() as u64 + 1);
    }
    ids
}
