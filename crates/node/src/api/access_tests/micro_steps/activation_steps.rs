//! The activation steps dev scenario (`scripts/dev-activation-steps.sh`): a dev node on deterministic time under
//! `V97` populates a book, 400 traders holding BTC and each of 16 sub-accounts losing on a BTC round trip in an open
//! MONKEY period and taking a toxicity score, and then activates the latest version. `engine replay --micro-steps` runs every command of
//! its log again unit by unit, to the events, entry digests and checkpoint roots the log holds, the activation taking
//! `V98`'s join of each sub-account's standing to its owner's one sub-account a unit and `V103`'s pass over the
//! markets one market a unit.

use std::collections::BTreeMap;

use engine_core::command::AdminCommand;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::machine::{Continuation, MigrationStep};
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::MarketId;

use super::{client_key, onboard, trade};
use crate::api::access_tests::earned_leverage::wait;
use crate::api::access_tests::spreads::{Operator, price};
use crate::api::access_tests::sub_accounts::standing::fill_for;
use crate::api::access_tests::sub_accounts::{factory, open, transfer};
use crate::api::access_tests::*;
use crate::clock::Clock;
use crate::log::CommandEntry;
use crate::micro_steps;

const BTC: MarketId = 1;
/// Owners, each opening `SUBS` sub-accounts through the signed routes, whose per-address limits a few owners fit.
const OWNERS: u8 = 8;
const SUBS: u8 = 2;
/// Traders holding a BTC position each, funded and trading on commands sequenced as the API sequences them.
const TRADERS: u32 = 400;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_activation_steps_replay_unit_by_unit() {
    let genesis = genesis_under_v97();
    let node = Node::start_recording(
        "activation-steps-dev-scenario",
        true,
        true,
        false,
        &genesis,
        ProtocolVersion::V97,
        false,
    )
    .await;
    let operator = Operator::serving(&node).await;

    let subs = u32::from(OWNERS) * u32::from(SUBS);
    println!("==> 1. under V97, {TRADERS} traders hold BTC, and {OWNERS} owners open {subs} sub-accounts, each losing");
    println!("       on a BTC round trip");
    let recorded = node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(recorded, [Event::AdminApplied]);
    let schedule = EmissionSchedule { start_ms: node.clock.now_ms(), period_budget: TokenUnits(9_000_000) };
    operator.applies(&node, AdminCommand::InitEmissions(schedule)).await;
    let owners: Vec<SigningKey> = (0..OWNERS).map(|seed| key(0x10 + seed)).collect();
    let mut accounts = Vec::new();
    for owner in &owners {
        node.onboard(owner).await;
        let id = eip712::address(owner.verifying_key());
        for index in 0..SUBS {
            assert_eq!(open(&node, owner, index).await.0, StatusCode::OK);
            let sub = factory().address(id, index);
            assert_eq!(transfer(&node, owner, id, sub, "20000").await.0, StatusCode::OK);
            accounts.push((owner, sub));
        }
    }
    price(&node, BTC, "100000").await;
    let traders: Vec<SigningKey> = (0..TRADERS).map(client_key).collect();
    for trader in &traders {
        onboard(&node, trader).await;
        trade(&node, trader, Side::Buy, "100000").await;
    }
    for (owner, sub) in &accounts {
        fill_for(&node, owner, *sub, (BTC, Side::Buy, "0.01"), "100000").await;
    }
    price(&node, BTC, "99900").await;
    for (owner, sub) in &accounts {
        fill_for(&node, owner, *sub, (BTC, Side::Sell, "0.01"), "99900").await;
    }
    // Past the markout horizon, so each sub-account's fills score it.
    wait(&node, HORIZON_MS as u64 + 1).await;
    price(&node, BTC, "99900").await;
    let subs_of = |accounts: &[(&SigningKey, AccountId)]| accounts.iter().map(|(_, sub)| *sub).collect::<Vec<_>>();
    let (held, before) = (subs_of(&accounts), subs_of(&accounts));
    let scored_subs = node.state.query(move |engine| scored(engine, &held)).await.unwrap();
    assert!(scored_subs > 0, "the sub-accounts' fills score them under V97");
    println!("    {scored_subs} sub-accounts hold a toxicity score of their own");
    let markets = node.state.query(|engine| engine.markets().len() as u64).await.unwrap();

    println!("==> 2. the node activates the latest version over the book");
    let events = node
        .state
        .submit(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST }))
        .await
        .unwrap();
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    let activation = last_seq(&node).await;
    // A checkpoint after the activation, so the replay checks a root past it.
    node.state.submit(Command::Tick).await.unwrap();

    println!("==> 3. engine replay --micro-steps runs every command unit by unit to its logged events and digest,");
    println!("       and the state at each checkpoint to its root");
    let mut stepped = BTreeMap::new();
    let commands = micro_steps::replay(&node.dir, |command| {
        stepped.insert(command.seq, command.clone());
    })
    .expect("every command replays unit by unit");
    let total: u64 = stepped.values().map(|command| command.units).sum();
    println!("    {commands} commands in {total} units");
    let command = &stepped[&activation];
    println!(
        "    the activation, seq {activation}: {} units, largest read {} entries",
        command.units, command.largest_read
    );
    assert!(command.units > u64::from(subs) + markets, "the activation walks each sub-account and market a unit");

    println!("==> 4. the migration's walks took one member a unit");
    let entries: Vec<CommandEntry> = node
        .entries()
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command),
            _ => None,
        })
        .collect();
    let walked = walked(&entries, activation);
    println!("    units by step: {walked:?}");
    assert_eq!(walked.get(&MigrationStep::OwnerStanding).copied(), Some(u64::from(subs)));
    assert_eq!(walked.get(&MigrationStep::KnockOuts).copied(), Some(markets));
    let still_scored = node.state.query(move |engine| scored(engine, &before)).await.unwrap();
    assert_eq!(still_scored, 0, "every sub-account's score joined its owner's");
    println!("PASS: the activation from V97 to the latest replays unit by unit, one sub-account and market a unit");
}

/// The dev genesis as a log under `V97` takes it: none of the parameters or listing fields later versions add, and no
/// knock-out market, which `V103` lists.
fn genesis_under_v97() -> Genesis {
    let mut genesis = dev_config().genesis;
    genesis.knock_outs = Default::default();
    (genesis.params.options, genesis.params.binaries, genesis.params.pre_open) = (None, None, None);
    genesis.params.volume_tiers.iter_mut().for_each(|tier| tier.margin_discount_bps = 0);
    for spec in genesis.markets.iter_mut().filter_map(|market| market.guaranteed_stop.as_mut()) {
        (spec.max_distance_bps, spec.stress_multiples, spec.premium_slope_milli) = (None, None, None);
    }
    genesis
}

/// The units of the command at `seq` that started at each migration step, run unit by unit on a fresh replay of the
/// commands before it, but for the units that only streamed event bytes.
fn walked(entries: &[CommandEntry], seq: u64) -> BTreeMap<MigrationStep, u64> {
    let mut engine = Engine::new();
    entries
        .iter()
        .take_while(|entry| entry.sequenced.seq < seq)
        .for_each(|entry| drop(engine.apply(&entry.sequenced).expect("the log applies")));
    let command = entries.iter().find(|entry| entry.sequenced.seq == seq).expect("the activation");
    let (input, chunked) = micro_steps::input_of(command).expect("its input");
    let sequenced = &command.sequenced;
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), chunked);
    let mut walked = BTreeMap::new();
    while continuation.halted().is_none() {
        let step = continuation.migration_step();
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if let Some(step) = step.filter(|_| !report.drain) {
            *walked.entry(step).or_default() += 1;
        }
    }
    walked
}

/// How many of `accounts` hold a toxicity score of their own, as the engine's encoding keeps them.
fn scored(engine: &Engine, accounts: &[AccountId]) -> usize {
    let encoded = serde_json::to_value(engine).expect("an engine encodes");
    let scores = &encoded["toxicity_scores"];
    accounts
        .iter()
        .filter(|account| !scores[serde_json::to_value(account).unwrap().as_str().unwrap()].is_null())
        .count()
}

/// The seq of the last command the node applied.
async fn last_seq(node: &Node) -> u64 {
    node.state.query(|engine| engine.last_seq().expect("a command")).await.unwrap()
}
