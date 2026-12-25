//! The corporate snapshots dev scenario (`scripts/dev-corporate-actions.sh`): a dev node on deterministic time under
//! `V117` has 2,000 AAPL holders, a dividend across one weekend, a dividend and a split across the next and a dividend
//! the week after. The first dividend's capture keeps its snapshot in the action's leaf; the node's next boot activates
//! the latest version, which splits that snapshot into its holders' leaves one holder a unit, and the open pays from
//! them. The next weekend's dividend and split capture each holder into a leaf of its own, a command between those
//! captures and their open that finds none of the three actions left due walks them one a unit and reads no holder's
//! leaf, and the open reads them; `engine replay --micro-steps` runs every command again unit by unit, the activation's
//! included; and a restart and a replay of the log reach the same root.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::command::{AdminCommand, Sequenced};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::machine::{CommandInput, Continuation, Phase, ReadMode};
use engine_core::types::{MarketId, Millis};

use super::super::spreads::{Operator, price};
use super::super::volume_benefits::tick_at;
use super::super::*;
use super::{client_key, onboard};
use crate::log::CommandEntry;
use crate::micro_steps;

const AAPL: MarketId = 40;
const HOLDERS: u32 = 2_000;
const PRICE: &str = "200";
/// Friday 23 October 2026's close in New York and the open after the weekend.
const FIRST_CLOSE: Millis = 1_792_785_600_000;
const FIRST_OPEN: Millis = 1_793_021_400_000;
/// Friday 30 October 2026's close and the open after the weekend, on standard time.
const SECOND_CLOSE: Millis = 1_793_390_400_000;
const SECOND_OPEN: Millis = 1_793_629_800_000;
/// Thursday 5 November 2026's close and Friday's open.
const THIRD_CLOSE: Millis = 1_793_912_400_000;
const THIRD_OPEN: Millis = 1_793_975_400_000;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_corporate_snapshots_per_holder_and_the_activation_between_a_capture_and_its_open() {
    let genesis = dev_config().genesis;
    let mut node =
        Node::start_recording("corporate-snapshots", true, true, false, &genesis, ProtocolVersion::V117, false).await;
    let operator = Operator::serving(&node).await;

    println!("==> 1. under V117, {HOLDERS} accounts each hold AAPL, long and short in turn");
    price(&node, AAPL, PRICE).await;
    let clients: Vec<SigningKey> = (0..HOLDERS).map(client_key).collect();
    for (n, client) in clients.iter().enumerate() {
        onboard(&node, client).await;
        let side = if n % 2 == 0 { Side::Buy } else { Side::Sell };
        trade(&node, client, side).await;
    }

    println!(
        "==> 2. a dividend across this weekend, a dividend and a split across the next, and one after are scheduled"
    );
    for action in [
        dividend("first-dividend", FIRST_CLOSE, FIRST_OPEN),
        dividend("second-dividend", SECOND_CLOSE, SECOND_OPEN),
        split("second-split", SECOND_CLOSE, SECOND_OPEN),
        dividend("third-dividend", THIRD_CLOSE, THIRD_OPEN),
    ] {
        operator.applies(&node, AdminCommand::ScheduleCorporateAction(action)).await;
    }

    println!("==> 3. Friday's close captures the first dividend's {HOLDERS} holders into the action's snapshot");
    let events = tick_at(&node, FIRST_CLOSE).await;
    let captured =
        |e: &Event| matches!(e, Event::CorporateEntitlementsCaptured { accounts, .. } if *accounts == HOLDERS as usize);
    assert!(events.iter().any(captured), "{events:?}");
    let snapshot = node
        .state
        .query(|engine| engine.corporate_actions()["first-dividend"].quantities.as_ref().map(|held| held.len()))
        .await
        .unwrap();
    assert_eq!(snapshot, Some(HOLDERS as usize));

    println!("==> 4. on Saturday the node's next boot activates the latest version, splitting the snapshot");
    node.clock.advance(Duration::from_millis(12 * 3_600_000));
    let activated_from = node.commands();
    let root = boot(&mut node, &genesis, true).await;
    let (version, split, holdings) = node
        .state
        .query(|engine| {
            let pending = engine.corporate_actions()["first-dividend"].clone();
            (engine.protocol_version(), pending, engine.captured_quantities("first-dividend").len())
        })
        .await
        .unwrap();
    assert_eq!(version, ProtocolVersion::LATEST);
    assert_eq!((split.holders, split.quantities, holdings), (Some(u64::from(HOLDERS)), None, HOLDERS as usize));
    println!("    root after the activation: 0x{}", hex::encode(root));

    println!("==> 5. Monday's open pays each holder from its leaf");
    let events = tick_at(&node, FIRST_OPEN).await;
    let paid = events.iter().filter(|e| matches!(e, Event::CorporateDividend { .. })).count();
    assert_eq!(paid, HOLDERS as usize);

    println!("==> 6. the next Friday's close captures the dividend and the split into each holder's leaf");
    let events = tick_at(&node, SECOND_CLOSE).await;
    assert_eq!(events.iter().filter(|e| captured(e)).count(), 2, "{events:?}");
    let counts = node
        .state
        .query(|engine| {
            let actions = engine.corporate_actions();
            let leaves = ["second-dividend", "second-split"].map(|id| engine.captured_quantities(id).len());
            (actions.values().all(|pending| pending.quantities.is_none()), leaves)
        })
        .await
        .unwrap();
    assert_eq!(counts, (true, [HOLDERS as usize; 2]));

    println!("==> 7. on Saturday, with those leaves in the root, a command that finds none of the three actions due");
    println!("       walks them all");
    let quiet = tick_at(&node, SECOND_CLOSE + 12 * 3_600_000).await;
    assert!(!quiet.iter().any(|e| matches!(e, Event::CorporateEntitlementsCaptured { .. })), "{quiet:?}");
    let pending = node.state.query(|engine| engine.corporate_actions().len()).await.unwrap();
    assert_eq!(pending, 3);
    let quiet_seq = last_seq(&node).await;

    println!("==> 8. Monday's open pays the dividend from the leaves, then splits each position two for one");
    let before = position(&node, &clients[0]).await;
    let events = tick_at(&node, SECOND_OPEN).await;
    let paid = events.iter().filter(|e| matches!(e, Event::CorporateDividend { .. })).count();
    assert_eq!(paid, HOLDERS as usize);
    assert!(events.iter().any(|e| matches!(e, Event::CorporateSplit { new_units: 2, .. })), "{events:?}");
    assert_eq!(position(&node, &clients[0]).await, before.mul_int(2));
    let left: Vec<String> =
        node.state.query(|engine| engine.corporate_actions().keys().cloned().collect()).await.unwrap();
    assert_eq!(left, ["third-dividend"]);

    println!("==> 9. engine replay --micro-steps runs every command unit by unit, the activation's included");
    let entries = commands(&node);
    let activation = entries[activated_from..]
        .iter()
        .find(|entry| entry.sequenced.cmd.is_activation())
        .map(|entry| entry.sequenced.seq)
        .expect("the boot's activation");
    let mut units = BTreeMap::new();
    let total = micro_steps::replay(&node.dir, |command| {
        units.insert(command.seq, command.units);
    })
    .expect("every command replays unit by unit");
    println!("    {total} commands; the activation, seq {activation}, in {} units", units[&activation]);
    assert!(units[&activation] > u64::from(HOLDERS), "the activation moves one holder a unit");
    let walked = walked_reads(&entries, quiet_seq);
    assert_eq!(walked, (3, 1, 0), "the quiet command walks the three actions one a unit and reads no holder's leaf");

    println!("==> 10. a restart and the log's replay reach the same root");
    let restarted = boot(&mut node, &genesis, false).await;
    let mut replayed = replay(&node.entries()).expect("the log replays").engine;
    assert_eq!(replayed.state_root(), restarted);
    println!("PASS: corporate snapshots are kept per holder, and the activation replays unit by unit");
}

/// A dividend of a dollar a share on AAPL, a quarter withheld from longs, from `close` to `open`.
fn dividend(id: &str, close: Millis, open: Millis) -> CorporateAction {
    let adjustment = Adjustment::Dividend { gross_per_unit: Fixed::ONE, withholding_rate: "0.25".parse().unwrap() };
    CorporateAction { id: id.into(), market: AAPL, previous_close: close, ex_open: open, adjustment }
}

/// A two-for-one split of AAPL from `close` to `open`.
fn split(id: &str, close: Millis, open: Millis) -> CorporateAction {
    let adjustment = Adjustment::Split { new_units: 2, old_units: 1 };
    CorporateAction { id: id.into(), market: AAPL, previous_close: close, ex_open: open, adjustment }
}

/// `client`'s screened market order of one AAPL share on `side`, which must fill.
async fn trade(node: &Node, client: &SigningKey, side: Side) {
    let key = client.clone();
    let order = node
        .state
        .query(move |engine| {
            let account = eip712::address(key.verifying_key());
            let nonce = engine.next_request_nonce(account);
            let expires_at = engine.now() + 60_000;
            let mut request = OrderRequest {
                account,
                client_id: nonce,
                market: AAPL,
                side,
                qty: Fixed::ONE,
                kind: OrderKind::Market { quoted: PRICE.parse().unwrap(), max_slippage_bps: None },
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

/// `client`'s AAPL quantity.
async fn position(node: &Node, client: &SigningKey) -> Fixed {
    let account = eip712::address(client.verifying_key());
    node.state.query(move |engine| engine.accounts()[&account].position(AAPL).qty).await.unwrap()
}

/// The seq of the last command the node applied.
async fn last_seq(node: &Node) -> u64 {
    node.state.query(|engine| engine.last_seq().expect("a command")).await.unwrap()
}

/// The commands the node's log holds, in order.
fn commands(node: &Node) -> Vec<CommandEntry> {
    node.entries()
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command),
            _ => None,
        })
        .collect()
}

/// The command at `seq`, run unit by unit from a replay of the commands before it: how many corporate actions its
/// timeline walked, the most one read of them covered, and how many of its reads were of a holder's leaf.
fn walked_reads(entries: &[CommandEntry], seq: u64) -> (usize, u64, usize) {
    let mut engine = Engine::new();
    let before: Vec<&Sequenced> = entries.iter().map(|entry| &entry.sequenced).take_while(|s| s.seq < seq).collect();
    before.into_iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("the log applies")));
    let command = entries.iter().find(|entry| entry.sequenced.seq == seq).expect("the command");
    let (input, chunked): (CommandInput, bool) = micro_steps::input_of(command).expect("its input");
    let mut continuation = Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
    let (mut walked, mut widest, mut holdings) = (BTreeSet::new(), 0, 0);
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        for read in &report.reads.reads {
            if report.phase == Phase::Timeline
                && read.collection == "corporate_actions"
                && read.mode == ReadMode::Iteration
            {
                walked.extend(read.key.clone());
                widest = widest.max(read.entries);
            }
            holdings += usize::from(read.collection == "corporate_holdings");
        }
    }
    (walked.len(), widest, holdings)
}

/// Stops `node`'s sequencer and serves its API from one recovered from its log, as the node's next boot does: with
/// `activate`, sequencing the activation of the latest version. The recovered root.
async fn boot(node: &mut Node, genesis: &Genesis, activate: bool) -> [u8; 32] {
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    let (operator, clock, dir) = (node.state.operator, node.clock.clone(), node.dir.clone());
    let (published, manifest) = watch::channel(Manifest::default());
    let cfg = sequencer::SequencerConfig {
        access_policy: policy,
        chain_id: 31_337,
        vault: super::super::VAULT,
        operator,
        clock: clock.clone(),
        genesis: sequencer::genesis_commands(genesis),
        ..sequencer_config(&dir, published)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, node.state.stream.clone(), mpsc::unbounded_channel().0).unwrap();
    if activate {
        recovered.activate_protocol().unwrap();
    }
    recovered.trust(sample_around(clock.as_ref())).unwrap();
    let root = recovered.state_root();
    let (tx, rx) = mpsc::channel(64);
    node.tasks.push(tokio::spawn(async move { recovered.run(rx).await.unwrap() }));
    (node.state.tx, node.state.manifest) = (tx, manifest);
    node.app = router(node.state.clone()).layer(Extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)))));
    root
}
