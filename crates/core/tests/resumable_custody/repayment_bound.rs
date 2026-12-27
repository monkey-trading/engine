//! A reorganisation's move that loses its deposit's credit keeps the deposit against its account, and a later move
//! that credits that account again starts a repayment that walks every deposit kept so far, so the units grow with the
//! two groups together. The horizon's bound charges each move for the deposits earlier moves may keep for its account
//! beside those kept before the command, so it stays at or above the count: under a horizon between the bound from
//! the deposits kept before the command alone and the count, `apply` counts the command on a copy and refuses it,
//! where from that bound it would have counted the command in place and found the guard due (`unreachable!`).

use engine_core::access::{AccessEvidence, SourceFailure};
use engine_core::command::{Command, Sequenced};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, ReceiptMove};
use engine_core::event::Event;
use engine_core::machine::{Horizon, TAIL_UNITS_PER_FILLED_ACCOUNT};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::common::Client;
use crate::common::close_spread::attest;
use crate::common::micro::copy;
use crate::deposit;
use crate::reorg::{credit, moved, moves, rejected};

/// The moves that lose their deposit's credit, and as many after them that credit theirs: enough that the deposits
/// the later moves' repayments walk pass what the bound charges for a command of the largest size.
const SIDE: u64 = 1_100;

#[test]
fn a_reorganisations_bound_counts_the_deposits_its_earlier_moves_keep_for_its_later_repayments() {
    let mut h = crate::support::harness(ProtocolVersion::LATEST);
    let client = Client::new(0x51);
    attest(&mut h, &client);
    // `SIDE` deposits credited, then `SIDE` pending on a source that did not answer, each from a transaction of its
    // own: the client keeps no deposit.
    let other_payer = AccountId([0x5a; 20]);
    let unavailable = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let credited: Vec<DepositReceipt> = (0..SIDE).map(|id| deposit(id, 1_000 + id, &client)).collect();
    let pending: Vec<DepositReceipt> = (SIDE..2 * SIDE).map(|id| deposit(id, 1_000 + id, &client)).collect();
    for receipt in &credited {
        assert_eq!(rejected(&credit(&mut h, receipt, client.account)), None);
    }
    for receipt in &pending {
        let evidence = unavailable.clone();
        let events =
            h.cmd(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(other_payer), evidence });
        assert!(events.iter().any(|event| matches!(event, Event::DepositPending { .. })), "{events:?}");
    }
    // Each credited deposit moves first, screened for another payer on a source that did not answer, losing its credit
    // and kept against the client; then each pending one, screened, gaining its credit and walking every deposit kept.
    let losing: Vec<DepositReceipt> = credited.iter().map(|old| moved(old, old.deposit_id + 2 * SIDE, 0xc1)).collect();
    let gaining: Vec<DepositReceipt> = pending.iter().map(|old| moved(old, old.deposit_id + 2 * SIDE, 0xc2)).collect();
    let lose = moves(&h, credited.iter().zip(&losing).map(|(old, new)| (old, new, other_payer)))
        .into_iter()
        .map(|move_| ReceiptMove { evidence: Some(unavailable.clone()), ..move_ });
    let gain = moves(&h, pending.iter().zip(&gaining).map(|(old, new)| (old, new, client.account)));
    let batch: Vec<ReceiptMove> = lose.chain(gain).collect();
    let cmd = Command::CustodyReorganisation { moves: batch.clone() };
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: cmd.clone() };

    let (units, bound) = (h.engine.count_units(&sequenced), h.engine.trace_bound_at_own_size(&sequenced));
    assert!(units >= SIDE * SIDE, "each repayment walks every deposit kept before it: {units} units");
    assert!(units <= bound, "{units} units, past the bound of {bound}");
    // The same moves each crediting an account of its own, which keeps nothing: their bound for a command of the
    // largest size, which `apply` decides from, is the one charged from the deposits each account kept before the
    // command alone.
    let own_accounts: Vec<ReceiptMove> =
        batch.iter().enumerate().map(|(at, move_)| with_own_account(move_, at)).collect();
    let alone = Sequenced { cmd: Command::CustodyReorganisation { moves: own_accounts }, ..sequenced.clone() };
    let kept_before = h.engine.trace_bound(&alone);
    assert!(h.engine.trace_bound(&sequenced) >= units, "the bound `apply` decides from stays above the count");
    let room = h.engine.accounts().len() as u64 * TAIL_UNITS_PER_FILLED_ACCOUNT;
    // A horizon whose guard falls between that bound, every account's room taken, and the count, a sixteenth of which
    // that bound reaches: from it alone `apply` would count the command in place and find the guard due.
    let at = (kept_before + room + units) / 2;
    assert!(kept_before + room < at && at < units, "{kept_before} + {room} against {units} units");
    let horizon = Horizon { units: at + 16, reserve: 16 };
    assert!(kept_before >= horizon.near(), "{kept_before} against {}", horizon.near());
    let mut engine = copy(&h.engine);
    engine.set_horizon(horizon);
    let events = engine.apply(&sequenced).expect("in sequence");
    assert_eq!(events, vec![Event::TraceHorizonRefused { horizon: horizon.units, boundary: None }]);
    assert_eq!(engine.trace_units(), Some(at), "counted on a copy to the guard");
    // At the release's horizon every move applies.
    assert_eq!(rejected(&h.cmd(cmd)), None);
}

// ── Helpers ──

/// `move_` with its replacement crediting an account of its own, numbered `at`, which keeps no deposit.
fn with_own_account(move_: &ReceiptMove, at: usize) -> ReceiptMove {
    let mut key = [0xe0; 20];
    key[12..].copy_from_slice(&(at as u64).to_be_bytes());
    let beneficiary = DepositBeneficiary::Trader { account: AccountId(key) };
    ReceiptMove { replacement: DepositReceipt { beneficiary, ..move_.replacement.clone() }, ..move_.clone() }
}
