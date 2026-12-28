//! From `V114` the waiting elections, the rotation sets, turn assignments and refused turns, each penalised member's
//! haircut and withheld share, the time in office, the frozen binary models, each market's bounds, each pending
//! governance change and each reversed deposit take leaves of their own. The activation moves them one a unit, run
//! whole or unit by unit to the same events and root, and every root after it, kept up command by command, is the
//! root a tree built afresh from the state takes.

use std::collections::BTreeSet;

use engine_core::Engine;
use engine_core::command::{AdminCommand, Command};
use engine_core::election::RegistryElection;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{RegistryRotationSet, SetMember};
use engine_core::types::{AccountId, Millis};

use crate::common::micro::step_through;
use crate::common::notes::{DAY_MS, apply, governed, pass, switch_rotation, voting};
use crate::common::{BTC, Client, ETH, Harness};

#[test]
fn queued_elections_move_one_a_unit_to_the_root_a_fresh_tree_takes() {
    let mut h = voting(ProtocolVersion::V113, "1000000");
    switch_rotation(&mut h, true);
    for epoch in 1..=3 {
        let at = h.ts + 30 * DAY_MS;
        elect(&mut h, epoch, at);
    }
    assert_eq!(h.engine.operator_election().waiting.len(), 2);
    let entries = relaid(&h);
    let moved = activate(&mut h, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V114 }));
    assert_eq!(moved, entries);
    // The mirror goes on adding to and taking from the queue in its leaves.
    let at = h.ts + 30 * DAY_MS;
    elect(&mut h, 4, at);
    assert_eq!(h.engine.operator_election().waiting.len(), 3);
    assert_fresh(&mut h);
    let (block, chain_ref) = (h.log.len() as u64, "0xcancel".to_owned());
    h.cmd(Command::SwitchRotation { enabled: false, election_cancelled: true, block, chain_ref, input: None });
    assert_eq!(h.engine.operator_election().waiting.len(), 2);
    assert_fresh(&mut h);
}

#[test]
fn pending_changes_and_sets_move_one_a_unit_to_the_root_a_fresh_tree_takes() {
    let mut h = governed(ProtocolVersion::V113, "1000000");
    let at = h.ts + DAY_MS;
    adopt(&mut h, 2, at);
    let baseline = AdminCommand::SetParams(h.engine.baseline_params().expect("set"));
    for proposal in 11..=13 {
        assert!(matches!(pass(&mut h, proposal, false, &baseline).last(), Some(Event::ProposalScheduled { .. })));
    }
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V114 };
    pass(&mut h, 20, false, &activation);
    h.advance(NOTICE_MS);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let voted =
        Command::ApplyProposal(Box::new(engine_core::governance::VotedChange { proposal: 20, command: activation }));
    let moved = activate(&mut h, voted);
    // The three changes still pending, the sets the schedule keeps and the rest, as the activation left them.
    assert_eq!(moved, relaid(&h));
    assert!(moved >= 3 + h.engine.daily_turns().sets.len());
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V114);
    // A change waiting out its notice joins the leaves, and one applied leaves them, the rest moving up a place.
    pass(&mut h, 14, false, &baseline);
    assert_fresh(&mut h);
    assert_eq!(apply(&mut h, 11, &baseline), [Event::AdminApplied]);
    assert_eq!(h.engine.governance().pending.iter().map(|change| change.proposal).collect::<Vec<_>>(), [12, 13, 14]);
    assert_fresh(&mut h);
    let at = h.ts + DAY_MS;
    adopt(&mut h, 3, at);
    assert_fresh(&mut h);
}

#[test]
fn each_market_s_bounds_move_one_a_unit_to_the_root_a_fresh_tree_takes() {
    let mut h = super::harness(ProtocolVersion::V113);
    let markup = |market, effective_at| AdminCommand::AnnounceMarkup { market, markup_bps: 50, effective_at };
    let at = h.ts + NOTICE_MS;
    h.operator_admin(markup(BTC, at));
    let entries = relaid(&h);
    let moved = activate(&mut h, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V114 }));
    // Each listed market's launch bands, BTC's notice beside its own.
    assert_eq!(moved, entries);
    assert_eq!(entries, h.engine.markets().len());
    h.operator_admin(markup(ETH, at));
    assert_fresh(&mut h);
    let listed = h.engine.markets()[&ETH].spec.clone();
    h.operator_admin(AdminCommand::UpsertMarket(listed));
    assert_fresh(&mut h);
}

// ── Helpers ──

/// How many entries the collections in leaves of their own hold, but for the reversed deposits no log here keeps.
fn relaid(h: &Harness) -> usize {
    let engine = &h.engine;
    let turns = engine.daily_turns();
    let faults = engine.operator_faults();
    let penalised: BTreeSet<_> = faults.haircuts.keys().chain(faults.withheld.keys()).collect();
    let office = engine.staking().and_then(|staking| staking.office.as_ref());
    let bounds = engine.operator_bounds();
    let markets: BTreeSet<_> =
        bounds.markups.keys().chain(bounds.launch_bands.keys()).chain(bounds.proposed_listings.keys()).collect();
    engine.operator_election().waiting.len()
        + turns.sets.len()
        + turns.assigned.len()
        + turns.refused.len()
        + penalised.len()
        + office.map_or(0, |office| office.served.len() + office.later.len())
        + engine.binary_models().count()
        + markets.len()
        + engine.governance().pending.len()
}

/// Applies `activation`, a `V114` activation, live and, from the same state, unit by unit, and checks both give the
/// same events and the root a tree built afresh takes. Returns how many entries it moved.
fn activate(h: &mut Harness, activation: Command) -> usize {
    // The live engine keeps its tree from a root before the activation, so its next root is kept up, not rebuilt.
    h.engine.state_root();
    let mut stepped = decoded(&h.engine);
    let events = h.cmd(activation);
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    let sequenced = h.log.last().expect("applied").clone();
    let units = step_through(&mut stepped, &sequenced, None, false, true);
    assert_eq!(units.events, events);
    assert_eq!(stepped.state_root(), h.engine.state_root());
    assert_fresh(h);
    // The activation's own unit, then one a moved entry.
    units.phases.iter().filter(|phase| **phase == Phase::Early).count() - 1
}

/// Checks the root kept up command by command is the root of a tree built afresh from the state.
fn assert_fresh(h: &mut Harness) {
    let kept = h.engine.state_root();
    assert_eq!(decoded(&h.engine).state_root(), kept);
}

/// `engine` decoded from its encoding, with no tree.
fn decoded(engine: &Engine) -> Engine {
    serde_json::from_str(&serde_json::to_string(engine).expect("the engine encodes")).expect("and decodes")
}

/// Mirrors the registry's election of epoch `epoch`, taking effect at `effective_at`.
fn elect(h: &mut Harness, epoch: u64, effective_at: Millis) {
    let block = h.log.len() as u64;
    let events = h.cmd(Command::ElectOperator(RegistryElection {
        epoch,
        candidate: AccountId([0xe0 + epoch as u8; 20]),
        admin_key: Client::new(0x60 + epoch as u8).account,
        admin_pq_key_id: None,
        effective_at,
        block,
        chain_ref: format!("0xelect:{epoch}"),
        release: None,
        input: None,
    }));
    assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
}

/// Mirrors the schedule's adoption of set `set`, of the operator alone, in effect from `effective_at`.
fn adopt(h: &mut Harness, set: u32, effective_at: Millis) {
    let member = SetMember {
        candidate: AccountId([0xc1; 20]),
        admin_key: Client::operator().account,
        admin_pq_key_id: None,
        weight: TokenUnits(1),
    };
    let adoption = RegistryRotationSet {
        set,
        epoch: u64::from(set),
        effective_at,
        quorum: true,
        members: vec![member],
        block: h.log.len() as u64,
        chain_ref: format!("0xset:{set}"),
        input: None,
    };
    let events = h.cmd(Command::AdoptRotationSet(adoption));
    assert!(events.iter().any(|e| matches!(e, Event::RotationSetAdopted { .. })), "{events:?}");
}
