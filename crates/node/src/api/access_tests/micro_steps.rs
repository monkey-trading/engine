//! The micro-steps dev scenario (`scripts/dev-micro-steps.sh`): a dev node on deterministic time trades through a
//! MONKEY period with 2,000 accounts, refuses a multi-order and a quote naming a 200 KiB source at its cap, and
//! `engine replay --micro-steps` runs every command of its log again unit by unit, as a replay dispute dissects
//! it, to the events, entry digests and checkpoint roots the log holds; claims inside the period close and the
//! multi-order agree when computed twice.

mod activation_steps;
mod corporate_snapshots;

use std::collections::BTreeMap;

use engine_core::bounds::MAX_SOURCE_NAME_BYTES;
use engine_core::command::{AdminCommand, Sequenced};
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::machine::Claim;
use engine_core::types::MarketId;

use super::batch::multi::{leg, multi_until, next_nonce, types};
use super::spreads::{Operator, price};
use super::volume_benefits::tick_at;
use super::*;
use crate::clock::Clock;
use crate::log::CommandEntry;
use crate::micro_steps;

const BTC: MarketId = 1;
const ETH: MarketId = 2;
const ACCOUNTS: u32 = 2_000;

impl Node {
    /// Runs the node's log again unit by unit, as `engine replay --micro-steps` does, to the events, entry digests
    /// and checkpoint roots it holds, and prints its units and the most entries one unit read.
    pub(super) fn replays_unit_by_unit(&self) {
        let (mut units, mut largest) = (0, 0);
        let commands = micro_steps::replay(&self.dir, |command| {
            units += command.units;
            largest = largest.max(command.largest_read);
        })
        .expect("the log replays unit by unit");
        println!(
            "    the log replays unit by unit: {commands} commands in {units} units, largest read {largest} entries"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_micro_steps_replay_every_command_unit_by_unit() {
    let genesis = dev_config().genesis;
    let node =
        Node::start_recording("micro-steps-dev-scenario", true, true, false, &genesis, ProtocolVersion::LATEST, false)
            .await;
    let operator = Operator::serving(&node).await;

    println!("==> 1. {ACCOUNTS} accounts are funded, MONKEY emissions start, and each loses on a BTC round trip");
    let clients: Vec<SigningKey> = (0..ACCOUNTS).map(client_key).collect();
    for client in &clients {
        onboard(&node, client).await;
    }
    let schedule = EmissionSchedule { start_ms: node.clock.now_ms(), period_budget: TokenUnits(9_000_000) };
    operator.applies(&node, AdminCommand::InitEmissions(schedule)).await;
    price(&node, BTC, "100000").await;
    price(&node, ETH, "3000").await;
    for client in &clients {
        trade(&node, client, Side::Buy, "100000").await;
    }
    price(&node, BTC, "99900").await;
    for client in &clients {
        trade(&node, client, Side::Sell, "99900").await;
    }

    println!("==> 2. the period closes at its end, allocating its budget to each of the {ACCOUNTS} accounts");
    let events = tick_at(&node, schedule.period_end(0)).await;
    let allocated = events.iter().filter(|event| matches!(event, Event::EmissionAllocated { .. })).count();
    assert_eq!(allocated, ACCOUNTS as usize);
    let close = last_seq(&node).await;

    println!(
        "==> 3. a multi-order whose ETH-USD leg slips is refused, and a quote naming a 200 KiB source is refused at its cap"
    );
    let first = &clients[0];
    let slipping = vec![leg(1, Side::Buy, "0.001", 99900), leg(2, Side::Sell, "1", 4000)];
    let nonce = next_nonce(&node, first).await;
    let expires_at = node.clock.now_ms() + 60_000;
    let (status, refused) =
        node.post("/v1/orders/multi", multi_until(first, first, nonce, slipping, false, expires_at)).await;
    assert_eq!((status, types(&refused)), (StatusCode::OK, vec!["multi_order_rejected"]), "{refused}");
    let multi = last_seq(&node).await;
    let source: String = (0..200 * 1024).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect();
    let quote = SourceQuote { source: source.clone(), mid: "99900".parse().unwrap(), ts: -1, contract: None };
    let events = node.state.submit(Command::Prices { market: BTC, quotes: vec![quote] }).await.unwrap();
    let reason = format!("a quote source's name is over {MAX_SOURCE_NAME_BYTES} bytes");
    assert!(events.contains(&Event::PricesRejected { market: BTC, reason }), "the quote is refused at its cap");
    let malformed = last_seq(&node).await;
    // A checkpoint after the last command, so the replay checks a root past every case.
    node.state.submit(Command::Tick).await.unwrap();

    println!("==> 4. engine replay --micro-steps runs every command unit by unit to its logged events and digest,");
    println!("       and the state at each checkpoint to its root");
    let mut stepped = BTreeMap::new();
    let commands = micro_steps::replay(&node.dir, |command| {
        stepped.insert(command.seq, command.clone());
    })
    .expect("every command replays unit by unit");
    let total: u64 = stepped.values().map(|command| command.units).sum();
    println!("    {commands} commands in {total} units");
    for (name, seq) in
        [("the period close", close), ("the refused multi-order", multi), ("the quote past its cap", malformed)]
    {
        let command = &stepped[&seq];
        let (units, read, drains) = (command.units, command.largest_read, command.drains);
        println!(
            "    {name}, seq {seq}: {units} units, {drains} of them streaming events, largest read {read} entries"
        );
    }
    assert!(stepped[&close].units > 2 * u64::from(ACCOUNTS), "the close weighs and allocates one account a unit");
    // The refusal echoes none of the source, so its event fits a unit.
    assert_eq!(stepped[&malformed].drains, 0, "the refusal of a quote past its cap streams no event bytes");

    println!("==> 5. claims inside the period close and the multi-order agree when computed twice");
    let entries: Vec<CommandEntry> = node
        .entries()
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command),
            _ => None,
        })
        .collect();
    for seq in [close, multi] {
        let units = stepped[&seq].units;
        for step in [1, units / 2, units - 1] {
            let (first, second) = (claim(&entries, seq, step), claim(&entries, seq, step));
            assert_eq!(first, second, "seq {seq} step {step}");
            println!("    seq {seq} step {step}: root {}, continuation {}", first.root, first.continuation);
        }
    }
    println!("PASS: every command replays unit by unit to its events, digest and roots, and claims agree");
}

/// The claim at `step` of the command at `seq`, from a fresh replay of the commands before it.
fn claim(entries: &[CommandEntry], seq: u64, step: u64) -> Claim {
    let mut engine = Engine::new();
    let before: Vec<&Sequenced> = entries.iter().map(|entry| &entry.sequenced).take_while(|s| s.seq < seq).collect();
    before.into_iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("the log applies")));
    let command = entries.iter().find(|entry| entry.sequenced.seq == seq).expect("the command");
    let (input, chunked) = micro_steps::input_of(command).expect("its input");
    engine.claim_at(&input, chunked, step).expect("a claim").0
}

/// `client`'s eligibility declaration, then its deposit of 100,000, each screened clear and sequenced as the API and
/// the custody adapter sequence them, past the API's budget for new wallets, which one client's 2,000 would pass.
pub(super) async fn onboard(node: &Node, client: &SigningKey) {
    let key = client.clone();
    let declared = node.state.query(move |engine| declaration(engine, &key)).await.unwrap();
    let events = node.state.submit(declared).await.unwrap();
    assert!(matches!(events.as_slice(), [Event::EligibilityAttested { .. }]), "{events:?}");
    let account = eip712::address(client.verifying_key());
    let funding = node
        .state
        .query(move |engine| {
            let reference = format!("0xmicro:{account}");
            crate::test_support::access::funding(
                engine,
                Some(account),
                Some(account),
                Fixed::from_int(100_000),
                &reference,
            )
        })
        .await
        .unwrap();
    let events = node.state.submit(funding).await.unwrap();
    assert!(matches!(events.as_slice(), [Event::Deposited { .. }]), "{events:?}");
}

/// `client`'s screened market order of 0.001 BTC on `side`, quoted at `quoted`, which must fill.
pub(super) async fn trade(node: &Node, client: &SigningKey, side: Side, quoted: &str) {
    let (key, quoted) = (client.clone(), quoted.parse().unwrap());
    let order = node
        .state
        .query(move |engine| {
            let account = eip712::address(key.verifying_key());
            let nonce = engine.next_request_nonce(account);
            let expires_at = engine.now() + 60_000;
            let mut request = OrderRequest {
                account,
                client_id: nonce,
                market: BTC,
                side,
                qty: "0.001".parse().unwrap(),
                kind: OrderKind::Market { quoted, max_slippage_bps: None },
                reduce_only: false,
                auth: None,
                take_profit: None,
                stop_loss: None,
                trail_bps: None,
                guaranteed_stop: false,
            };
            let hash = eip712::order_hash(&engine.access_domain().unwrap(), &request, nonce, expires_at);
            request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&key, &hash), pq: None });
            let evidence = crate::test_support::access::proof(engine, hash, Some(account), None);
            Command::AccessOrder { request, evidence }
        })
        .await
        .unwrap();
    let events = node.state.submit(order).await.unwrap();
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
}

/// `client`'s signed eligibility declaration, screened clear.
fn declaration(engine: &Engine, client: &SigningKey) -> Command {
    let account = eip712::address(client.verifying_key());
    let nonce = engine.next_request_nonce(account);
    let expires_at = engine.now() + 60_000;
    let class = EligibilityClass::Professional;
    let hash = eip712::eligibility_hash(&engine.access_domain().unwrap(), account, class, nonce, expires_at);
    let request = EligibilityRequest {
        account,
        class,
        auth: RequestAuth { nonce, expires_at, signature: eip712::sign(client, &hash), pq: None },
    };
    let evidence = crate::test_support::access::proof(engine, hash, Some(account), None);
    Command::AttestEligibility { request, evidence }
}

/// The seq of the last command the node applied.
async fn last_seq(node: &Node) -> u64 {
    node.state.query(|engine| engine.last_seq().expect("a command")).await.unwrap()
}

/// The scenario's `index`th client key, distinct for each index.
pub(super) fn client_key(index: u32) -> SigningKey {
    let mut secret = [0x5a; 32];
    secret[28..].copy_from_slice(&(index + 1).to_be_bytes());
    SigningKey::from_bytes(&secret.into()).expect("a valid secret")
}
