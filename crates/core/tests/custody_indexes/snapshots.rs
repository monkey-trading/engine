//! One activation from `V117` over a captured dividend's holders and receipts above the frontier: `V118`'s split moves
//! each holder into its leaf, then `V119`'s build takes the receipts, in the one command, whole and unit by unit to the
//! same root and to the coverage and exit terms the derived indexes gave; each unit of the split proves from its
//! witness, while every unit of the build is refused.

use engine_core::machine::{Phase, Read, ReadMode};
use engine_core::protocol::ProtocolVersion;

use super::common::Client;
use super::common::close_spread::attest;
use super::common::micro::step_through;
use super::common::witness::prove_log;
use super::corporate::{capture_at, dividend, ex_open, friday_close, genesis, holders, schedule};
use super::reorg::{credit, receipt, rejected};
use super::{activate, decoded, terms, unit_reads};

/// The dividend's holders.
const HOLDERS: usize = 3;
/// The receipts above the frontier.
const RECEIPTS: u64 = 12;

/// What an early unit of the activation does: splits a holder, takes a receipt, or neither.
#[derive(Debug, PartialEq, Eq)]
enum Walked {
    Holder,
    Receipt,
    Other,
}

#[test]
fn an_activation_across_v118_splits_the_snapshots_then_builds_the_indexes() {
    let mut h = genesis(ProtocolVersion::V117);
    holders(&mut h, HOLDERS as u32);
    let client = Client::new(0x6b);
    attest(&mut h, &client);
    for id in 0..RECEIPTS {
        let deposit = receipt(id, 1_000 + id, 0x6c, 0x70 + id as u8, client.account, "10");
        assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    }
    schedule(&mut h, dividend("cash", friday_close(), ex_open()));
    capture_at(&mut h, friday_close(), HOLDERS);
    h.advance(60_000);
    let (coverage, terms) = (h.engine.custody_deposit_coverage(), terms(&mut h.engine));

    let activation = activate(&h, ProtocolVersion::V119);
    let order: Vec<Walked> = unit_reads(&mut decoded(&h.engine), &activation)
        .iter()
        .filter(|(phase, _)| *phase == Phase::Early)
        .map(|(_, reads)| walked(reads))
        .collect();
    // Every holder, then the receipts, each walked over twice, before the build names the exit terms' gaps in its last
    // unit.
    let first_receipt = order.iter().position(|unit| *unit == Walked::Receipt).expect("the build takes the receipts");
    let build = &order[first_receipt..];
    assert_eq!(order.iter().filter(|unit| **unit == Walked::Holder).count(), HOLDERS, "{order:?}");
    assert!(!build.contains(&Walked::Holder), "the split ends before the build: {order:?}");
    assert_eq!(build.iter().filter(|unit| **unit == Walked::Receipt).count() as u64, 2 * RECEIPTS, "{order:?}");
    assert_eq!(build.last(), Some(&Walked::Other), "the build ends naming the gaps: {order:?}");

    let mut stepped = decoded(&h.engine);
    let units = step_through(&mut stepped, &activation, None, false, true);
    let whole = h.cmd(activation.cmd.clone());
    assert_eq!(units.events, whole);
    assert_eq!(stepped.state_root(), h.engine.state_root(), "unit by unit, from rebuilt transients, to the same root");
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V119);
    assert_eq!(h.engine.custody_deposit_coverage(), coverage);
    assert_eq!(super::terms(&mut h.engine), terms, "the committed coverage gives the derived one's terms");

    // The units that prove from their witnesses; the step refuses every unit of the build as an activation's walk.
    let mut split = 0;
    let proved = prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq == activation.seq && unit.outcome.report.phase == Phase::Early {
            split += usize::from(walked(&unit.outcome.report.reads.reads) == Walked::Holder);
        }
    });
    assert_eq!(split, HOLDERS, "each split unit proves from its witness: {proved:?}");
    assert_eq!(proved.activation, build.len() as u64, "every unit of the build is refused: {proved:?}");
}

/// What the early unit whose reads are `reads` walked.
fn walked(reads: &[Read]) -> Walked {
    let by_key = |collection: &str| reads.iter().any(|r| r.collection == collection && r.mode == ReadMode::Key);
    if by_key("corporate_holdings") {
        Walked::Holder
    } else if by_key("deposits") {
        Walked::Receipt
    } else {
        Walked::Other
    }
}
