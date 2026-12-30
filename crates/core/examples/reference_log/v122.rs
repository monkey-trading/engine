//! The session's `V122` part: listed sources. One vote activates the version and a second relists BTC, which the
//! session's genesis listed naming no sources, with the two its prices come from, which moves its knock-out markets'
//! with it; a price from those two and a third then stores the two and refuses the third. Each vote is mirrored at the
//! vote contract's next event, after every block the staking mirror has passed, as the `V121` part's counters require.
//! Two of the client's deposits are then credited above the frontier and the first reversed, as in the `V119` part,
//! and the session ends as the `V121` part's does, holding contracts of the next binary ladders and in the window of a
//! rollback, so the latest version's states hold every record the root binds (`tests/root_coverage.rs`).

use std::collections::BTreeMap;

use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositStatus, DepositUpdate};
use engine_core::eip712::B256;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::governance::{PassedProposal, command_hash};
use engine_core::inputs::{InputSource, MirroredInput, ReceiptEvent};
use engine_core::market::{ListedSource, MarketSpec};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;

use crate::common::{BTC, Client, Harness, f};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v119::{changed, credit, revision};

/// This part's proposal ids: the activation and BTC's relisting.
const PROPOSAL: u64 = 1_220;

/// Activates `V122` by vote and names BTC's sources, as described above.
pub(crate) fn session(h: &mut Harness) {
    // The `V121` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V122 };
    let source = |name: &str| ListedSource { name: name.into(), product: "BTC-USD".into(), contracts: BTreeMap::new() };
    let listed = h.engine.baseline_spec(BTC).expect("listed at genesis");
    assert!(listed.sources.is_empty(), "the genesis named none");
    let sourced =
        AdminCommand::UpsertMarket(MarketSpec { sources: vec![source("venue0"), source("venue1")], ..listed });
    scheduled(h, PROPOSAL, &activation);
    scheduled(h, PROPOSAL + 1, &sourced);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V122);
    applied(h, PROPOSAL + 1, sourced);

    let start = mark(h, BTC);
    let quotes = ["venue0", "venue1", "venue2"]
        .map(|source| SourceQuote { source: source.into(), mid: start, ts: h.ts, contract: None })
        .to_vec();
    let events = h.cmd(Command::Prices { market: BTC, quotes });
    let refused = |e: &Event| matches!(e, Event::PricesRejected { reason, .. } if reason.contains("venue2"));
    assert_eq!(events.iter().filter(|e| refused(e)).count(), 1, "{events:?}");
    gap(h, &client(h));
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Mirrors `proposal` passing with `command`, at the vote contract's next event with the set that voted and its weights,
/// at the block after the staking mirror's frontier, which the vote moves. The command then waits out its notice.
pub(crate) fn scheduled(h: &mut Harness, proposal: u64, command: &AdminCommand) {
    let staking = h.engine.staking().expect("the session staked");
    let frontier = staking.mirrored_through.unwrap_or(0).max(staking.completed_through.map_or(0, |c| c.block));
    let counter = h.engine.input_counters().and_then(|counters| counters.get(InputSource::Vote)).expect("counted");
    let input = Some(MirroredInput { index: counter.count + 1, time: (h.ts / 1_000) as u64 });
    // A counted proposal names the set that voted and its weights, as its event carries them.
    let set = *h.engine.daily_turns().sets.keys().next().expect("the session's schedule adopted sets");
    let events = h.cmd(Command::PassProposal(Box::new(PassedProposal {
        proposal,
        fast: false,
        command_hash: command_hash(command),
        command: Some(command.clone()),
        block: frontier + 1,
        chain_ref: format!("0xvote:122:{proposal}"),
        set: Some(set),
        yes_weight: Some(TokenUnits(70)),
        total_weight: Some(TokenUnits(100)),
        command_bytes: None,
        input,
    })));
    assert!(matches!(events.last(), Some(Event::ProposalScheduled { .. })), "{events:?}");
}

/// Credits two of `depositor`'s deposits above the frontier, at the vault's next two ids and each carrying its vault
/// event, and reverses the first, so the session ends with a receipt above the frontier and an id below the exit's
/// cursor that no receipt holds, at its recorded principal.
fn gap(h: &mut Harness, depositor: &Client) {
    let frontier = h.engine.custody_checkpoint().expect("the session's frontier");
    let at = |offset: u64| DepositReceipt {
        block: frontier.block + 10 * offset,
        block_hash: B256::repeat_byte(0xd0 + offset as u8),
        tx_hash: B256::repeat_byte(0xd8 + offset as u8),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: frontier.deposit_count + offset - 1,
        beneficiary: DepositBeneficiary::Trader { account: depositor.account },
        amount: f("50"),
        event: Some(ReceiptEvent { time: (h.ts / 1_000) as u64, from: Some(depositor.account) }),
    };
    let (dropped, kept) = (at(1), at(2));
    for receipt in [&dropped, &kept] {
        changed(&h.cmd(credit(h, receipt, depositor)), DepositStatus::Unfinalised);
    }
    let reverse = DepositUpdate::Reverse { receipt: dropped.clone(), observed_at_seq: revision(h, &dropped) };
    changed(&h.cmd(Command::CustodyDeposit(Box::new(reverse))), DepositStatus::Reversed);
}
