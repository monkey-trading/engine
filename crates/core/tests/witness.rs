//! A micro-step's complete witness (`engine_core::witness`), from `V116`: every unit of a log runs from the witness of
//! an honest side's list to the claim the whole engine reaches; padding the lists with genuine accounts before and after
//! the ones listed, with addresses no account holds and with whole families gives the same claim; a witness that
//! leaves out any member it gives of a set its unit reads is refused or reaches the same claim; and the accounts a
//! command's fills touched prove from the parts of their trees the witness gives.
//!
//! A unit that reads no market gets no market from its witness. A price unit whose witness leaves out the priced market
//! ends the step. An operator's check of whether a market holds positions proves from the market's holder count, with
//! no holder listed. A witness that forges the notes' market leaf's mark is rejected.
//!
//! The units of the latest reference log under `V116` and later prove from their witnesses. The exceptions are the
//! units that the step rejects. Those are the units of three activation walks, and custody changes in protocol
//! versions up to `V118`. The three walks are `V114`'s relayout, `V116`'s count walk and `V119`'s custody build. In
//! `V119` and later, every unit of a custody command proves. These tests check the rejection for two of the walks. One
//! is the activation to `V116`, whose units each write one account's count leaf until a last unit ends the walk. The
//! other is an activation that starts in protocol version `V113` or earlier, which first moves the records into leaves
//! of their own.

#[path = "witness/accounts.rs"]
mod accounts;
#[path = "witness/bounds.rs"]
mod bounds;
mod common;
#[path = "witness/filled.rs"]
mod filled;
#[path = "witness/forged.rs"]
mod forged;
#[path = "witness/splits.rs"]
mod splits;

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use common::close_spread::{self, attest, fund};
use common::levels::{open_with, trailing};
use common::notes::{governed, holder, redeem, set_terms, subscribe, terms};
use common::session_keys::funded_at;
use common::sub_accounts::{factory, open, rest_for, sub, trade, transfer, withdraw_as};
use common::witness::{Unit, address, prove_log, quiet_missing};
use common::{BTC, Client, ETH, Harness};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};
use engine_core::witness::{Builder, Listed};

#[test]
fn every_unit_of_a_session_with_a_family_resting_orders_markouts_and_a_trail_proves_from_its_witness() {
    let (h, _) = family_session(ProtocolVersion::LATEST);
    let proved = prove_log(&h.log, |_| {});
    assert!(proved.sparse > 100, "{proved:?}");
    assert_eq!(proved.custody, 0, "every custody change proves from its witness: {proved:?}");
}

#[test]
fn every_unit_of_an_emission_close_and_a_withdrawal_walk_proves_from_its_witness() {
    let h = emission_close();
    let mut phases = BTreeSet::new();
    let proved = prove_log(&h.log, |unit| {
        phases.insert(unit.outcome.report.phase);
    });
    assert!(proved.sparse > 50, "{proved:?}");
    for phase in [Phase::EmissionWeigh, Phase::EmissionAllocate, Phase::StressMarkets, Phase::Withdrawals] {
        assert!(phases.contains(&phase), "no {phase:?} unit proved from its witness: {phases:?}");
    }
}

/// Five accounts that each lost on BTC, three of them with a withdrawal queued, and the tick that closes the MONKEY
/// period they lost in.
fn emission_close() -> Harness {
    let mut h = Harness::emitting_at(ProtocolVersion::LATEST, 1_000_000);
    let clients: Vec<Client> = (11..16).map(Client::new).collect();
    for client in &clients {
        attest(&mut h, client);
        fund(&mut h, client, "50000");
    }
    h.price(BTC, "100000");
    for client in &clients {
        close_spread::trade(&mut h, client, BTC, Side::Buy, "0.1", "100000");
    }
    h.price(BTC, "99000");
    for client in &clients {
        close_spread::trade(&mut h, client, BTC, Side::Sell, "0.1", "99000");
    }
    for client in &clients[..3] {
        withdraw_as(&mut h, client, client.account, "1000", client.account);
    }
    let end = h.engine.emissions().expect("initialised").schedule.period_end(0);
    h.advance_to(end);
    h.cmd(engine_core::command::Command::Tick);
    h
}

#[test]
fn every_unit_of_senior_notes_redeemed_one_a_unit_proves_from_its_witness() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    for seed in 0x80..0x83 {
        let lp = holder(&mut h, seed, "10");
        subscribe(&mut h, &lp, "10");
        redeem(&mut h, &lp, "10");
    }
    h.advance(28 * 86_400_000);
    h.cmd(engine_core::command::Command::Tick);
    let mut payments = 0;
    let proved = prove_log(&h.log, |unit| payments += u32::from(unit.outcome.report.phase == Phase::NotePayments));
    assert!(proved.sparse > 0 && payments >= 3, "{proved:?}: {payments} payment units");
}

/// The notes' market leaf takes the mark the witness gives while a unit leaves what a note's value reads as it was; the
/// check binds that mark to the root, so a witness forging it is refused.
#[test]
fn a_witness_forging_the_notes_mark_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0x80, "10");
    subscribe(&mut h, &lp, "10");
    h.advance(1_000);
    h.cmd(engine_core::command::Command::Tick);
    let notes_leaf = engine_core::merkle::market_key(engine_core::notes::NOTES_MARKET);
    let mut forged = 0;
    prove_log(&h.log, |unit| {
        let (mut header, engine, markets, part) = forged::sections(unit.witness);
        if header["given"]["notes_mark"].is_null() {
            return;
        }
        header["given"]["notes_mark"] = serde_json::json!("1.5");
        let refused = forged::joined(&header, &engine, &markets, &part).step(unit.input).err();
        assert_eq!(refused, Some(engine_core::witness::WitnessError::LeafMismatch(notes_leaf)), "a forged mark");
        forged += 1;
    });
    assert!(forged > 0, "no unit's witness gave the notes' mark");
}

#[test]
fn every_unit_of_the_latest_reference_log_under_v116_proves_from_its_witness() {
    let name = format!("{:?}.jsonl", ProtocolVersion::LATEST).to_lowercase();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let log: Vec<_> = text
        .lines()
        .map(|line| serde_json::from_str::<common::reference::ReferenceEntry>(line).expect("an entry").sequenced)
        .collect();
    // In `V119` and later every custody command's units prove, the log's deposits, credits and frontiers among them.
    let mut custody = 0;
    let proved = prove_log(&log, |unit| {
        let indexed = unit.engine.protocol_version() >= ProtocolVersion::V119;
        custody += u64::from(indexed && is_custody(&unit.input.sequenced().cmd));
    });
    assert!(proved.sparse > 100 && custody > 20, "{proved:?}: {custody} custody units");
}

/// Whether `command` is one the custody adapter sequences for a receipt or the finalised frontier.
fn is_custody(command: &Command) -> bool {
    matches!(
        command,
        Command::CustodyDeposit(_)
            | Command::AccessCustodyDeposit { .. }
            | Command::AccessCustodyReplacement { .. }
            | Command::CustodyFinalised(_)
            | Command::CustodyReorganisation { .. }
    )
}

/// A witness gives the markets its unit reads and names the rest: a unit that reads none gets none, and a price unit
/// whose witness leaves its own market out ends the step with `Missing::Entries`.
#[test]
fn a_witness_gives_the_markets_its_unit_reads_and_a_read_of_one_left_out_ends_the_step() {
    use engine_core::command::Command;
    use engine_core::witness::Missing;
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    h.advance(1_000);
    h.price(BTC, "100500");
    let (mut bare, mut ended) = (0, 0);
    let proved = prove_log(&h.log, |unit| {
        let given = unit.witness.members().iter().filter(|path| path[0] == "markets").count();
        if unit.outcome.report.phase == Phase::Input && !unit.engine.markets().is_empty() && given == 0 {
            bare += 1;
        }
        let pricing = matches!(unit.input.sequenced().cmd, Command::Prices { market: BTC, .. });
        if !pricing || unit.outcome.report.phase != Phase::Prices {
            return;
        }
        let left_out = unit.witness.without(&["markets", &BTC.to_string()]).expect("the unit's witness gives BTC");
        let payload = catch_unwind(AssertUnwindSafe(|| left_out.step(unit.input))).expect_err("the step ends");
        assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Entries), "the panic's payload");
        ended += 1;
    });
    assert!(proved.sparse > 0 && bare > 0, "{proved:?}: {bare} units read no market and were given none");
    assert!(ended > 0, "no price unit of BTC was proved");
}

#[test]
fn a_held_markets_operator_check_proves_from_its_count_with_no_holder_listed() {
    let mut h = Harness::emitting_at(ProtocolVersion::LATEST, 1_000_000);
    let client = Client::new(11);
    attest(&mut h, &client);
    fund(&mut h, &client, "50000");
    h.price(BTC, "100000");
    close_spread::trade(&mut h, &client, BTC, Side::Buy, "0.1", "100000");
    let first = AdminCommand::SetBenchmarkRate { benchmark: "FRESH".into(), annual_bps: 10_000 };
    assert_eq!(h.operate(first).last(), Some(&Event::AdminApplied));
    let moved = |h: &mut Harness, market| {
        let mut spec = h.engine.markets()[&market].spec.clone();
        spec.financing.benchmark = "FRESH".into();
        h.operate(AdminCommand::UpsertMarket(spec))
    };
    let held = moved(&mut h, BTC);
    assert!(close_spread::rejected(&held).contains("has open positions"), "{held:?}");
    assert_eq!(moved(&mut h, ETH).last(), Some(&Event::AdminApplied));
    let mut refused = 0;
    let proved = prove_log(&h.log, |unit| {
        if unit.outcome.report.events.iter().any(|e| matches!(e, Event::AdminRejected { .. })) {
            assert!(!unit.list.contains(&Listed::Account(client.account)), "the step reads no holder");
            refused += 1;
        }
    });
    assert_eq!(refused, 1, "{proved:?}");
}

#[test]
fn padding_the_honest_list_with_genuine_accounts_absent_addresses_and_families_gives_the_same_claim() {
    let (h, owner) = family_session(ProtocolVersion::LATEST);
    let genuine: Vec<AccountId> = h.engine.accounts().keys().copied().collect();
    let mut padded = 0;
    prove_log(&h.log, |unit| {
        for padding in paddings(unit, &genuine, owner) {
            let lists = [unit.list.to_vec(), padding.clone()];
            let (_, outcome) = Builder::new(unit.engine)
                .prove(unit.continuation, unit.input, lists, unit.keep.clone())
                .unwrap_or_else(|e| panic!("padded with {padding:?}: {e}"));
            assert_eq!(outcome.claim, unit.outcome.claim, "padded with {padding:?}");
            assert_eq!(outcome.weights[0], unit.outcome.weights[0], "padding one list weighs nothing on the other");
            padded += 1;
        }
    });
    assert!(padded > 300, "{padded} padded units");
}

#[test]
fn a_witness_missing_any_member_it_gives_is_refused_or_reaches_the_same_claim() {
    quiet_missing();
    let (h, _) = family_session(ProtocolVersion::LATEST);
    let (mut dropped, mut refused) = (0, 0);
    prove_log(&h.log, |unit| {
        // Each unit that walks, scans, counts or tests a set, and the dispatch of each command, which reads accounts.
        if !matches!(
            unit.outcome.report.phase,
            Phase::Dispatch | Phase::Markouts | Phase::StressMarkets | Phase::Prices
        ) {
            return;
        }
        for path in unit.witness.members() {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            let Some(pruned) = unit.witness.without(&path) else { continue };
            dropped += 1;
            match catch_unwind(AssertUnwindSafe(|| pruned.step(unit.input))) {
                Ok(Ok(outcome)) => assert_eq!(outcome.claim, unit.outcome.claim, "without {path:?}"),
                Ok(Err(_)) | Err(_) => refused += 1,
            }
        }
    });
    assert!(dropped > 100 && refused * 10 > dropped * 9, "{refused} of {dropped} omissions refused");
}

#[test]
fn v116s_activation_counts_one_account_a_unit_and_refuses_each_from_a_witness() {
    let (mut h, _) = family_session(ProtocolVersion::V115);
    let counted = h.engine.accounts().keys().filter(|account| !h.engine.account_counts(**account).is_zero()).count();
    assert!(counted >= 2, "the session holds accounts with orders, markouts or bets: {counted}");
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V116 });
    h.price(BTC, "100000");
    let proved = prove_log(&h.log, |_| {});
    // One unit an account with orders, markouts or bets, and the one that finds none is left; the price after it
    // runs from its witness.
    let walked = proved.activation;
    assert_eq!(walked, counted as u64 + 1, "{walked} walk units for {counted} accounts with counts: {proved:?}");
    assert!(proved.sparse > 0, "{proved:?}");
}

/// One activation from before `V114` moves the records into leaves of their own, then writes the count leaves, unit by
/// unit to the root it reaches whole, the count walk never moving while the relayout runs; a witness refuses each unit
/// of either walk, a relayout with no count walk after it among them.
#[test]
fn an_activation_from_before_v114_moves_the_records_before_it_counts_and_refuses_each_walk_unit() {
    use engine_core::command::{OrderKind, Sequenced};
    use engine_core::machine::{CommandInput, Continuation, UnitReads};
    use engine_core::witness::{WitnessError, honest_lists};
    for resting in [true, false] {
        let mut h = governed(ProtocolVersion::V113, "90000000");
        common::notes::switch_rotation(&mut h, false);
        if resting {
            let client = Client::new(21);
            attest(&mut h, &client);
            fund(&mut h, &client, "50000");
            h.price(BTC, "100000");
            close_spread::rest(&mut h, &client, BTC, Side::Buy, "0.01", OrderKind::Limit { price: common::f("90000") });
        }
        let encoded = serde_json::to_string(&h.engine).unwrap();
        h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V116 });
        let sequenced: Sequenced = h.log.last().unwrap().clone();
        let mut stepped: engine_core::Engine = serde_json::from_str(&encoded).unwrap();
        stepped.rebuild_resting();
        stepped.restore_indexes();
        let input = CommandInput::new(sequenced.clone(), None);
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
        let (mut moving, mut counting, mut refused) = (0, 0, 0);
        while continuation.halted().is_none() {
            let state = serde_json::to_value(&stepped).unwrap();
            let (relayout, walk) = (state.get("relayout").is_some(), state.get("counts_walk").cloned());
            if stepped.protocol_version() >= ProtocolVersion::V116 && (relayout || walk.is_some()) {
                stepped.state_root();
                let (list, keep) = honest_lists(&stepped, sequenced.ts, &UnitReads::default());
                let outcome = Builder::new(&stepped).prove(&continuation, &input, [list, Vec::new()], keep);
                assert!(matches!(outcome, Err(WitnessError::Activation)), "a walk unit from a witness: {outcome:?}");
                refused += 1;
            }
            continuation = stepped.step(continuation, &input).expect("a unit").0;
            let after = serde_json::to_value(&stepped).unwrap().get("counts_walk").cloned();
            if relayout {
                moving += 1;
                assert_eq!(after, walk, "the count walk waits for the relayout");
            } else if walk.is_some() {
                counting += 1;
            }
        }
        assert_eq!(stepped.state_root(), h.engine.state_root(), "unit by unit, as whole");
        assert!(moving > 0 && refused >= moving + counting, "{moving} moving, {counting} counting, {refused} refused");
        assert_eq!(counting > 0, resting, "{counting} counting units with an order resting: {resting}");
    }
}

// ── Helpers ──

/// An owner with two sub-accounts, one funded by a transfer, trading BTC from each, resting an ETH limit, holding a
/// trailing stop, and the prices that fill, mark and move the trail; a second client trades beside them. Returns the
/// owner's address.
fn family_session(version: ProtocolVersion) -> (Harness, AccountId) {
    let (mut h, owner, _) = funded_at(version);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    let other = Client::new(9);
    attest(&mut h, &other);
    fund(&mut h, &other, "50000");
    h.price(ETH, "3000");
    for index in 0..2 {
        open(&mut h, &owner, index);
    }
    let first = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, first, "20000");
    trade(&mut h, &owner, first, Side::Buy, "0.1", "100000");
    trade(&mut h, &owner, owner.account, Side::Sell, "0.05", "100000");
    trade(&mut h, &other, other.account, Side::Buy, "0.2", "100000");
    rest_for(&mut h, &owner, owner.account, (ETH, Side::Buy, "1"), "2900");
    rest_for(&mut h, &other, other.account, (ETH, Side::Sell, "1"), "3100");
    open_with(&mut h, &owner, BTC, Side::Buy, "0.02", "100000", trailing(None, Some(100)));
    h.advance(1_000);
    h.price(BTC, "100500");
    h.advance(6_000);
    h.price(ETH, "2890");
    h.price(BTC, "99000");
    h.advance(6_000);
    h.price(BTC, "99500");
    (h, owner.account)
}

/// The paddings a unit's list must prove the same claim under: the genuine accounts just before and after each it
/// lists, addresses no account holds, and the family of `owner`.
fn paddings(unit: &Unit<'_>, genuine: &[AccountId], owner: AccountId) -> Vec<Vec<Listed>> {
    let listed: BTreeSet<AccountId> = unit
        .list
        .iter()
        .filter_map(|listed| if let Listed::Account(account) = listed { Some(*account) } else { None })
        .collect();
    let neighbours: BTreeSet<AccountId> = listed
        .iter()
        .flat_map(|account| {
            let before = genuine.iter().rev().find(|other| *other < account && !listed.contains(other));
            let after = genuine.iter().find(|other| *other > account && !listed.contains(other));
            before.into_iter().chain(after).copied()
        })
        .collect();
    let absent = [AccountId([0x01; 20]), AccountId([0xfe; 20])];
    [
        neighbours.into_iter().map(Listed::Account).collect(),
        absent.into_iter().map(Listed::Account).collect(),
        vec![Listed::Account(owner)],
    ]
    .into_iter()
    .filter(|padding: &Vec<Listed>| !padding.is_empty())
    .collect()
}
