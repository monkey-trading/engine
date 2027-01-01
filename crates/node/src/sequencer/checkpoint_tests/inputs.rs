//! From `V121`, a gated checkpoint signs the engine's inputs digest, which the replay checks, and is held while a proof
//! against its input counters could strike it: before the log records its counters, and with an `InputProof` named
//! while a counted source may hold an event older than the lag less its margin unconsumed, the vault's bounded by its
//! receipts at the ids its counter has yet to consume, finalised or not, and by the block the deposit scan read through.

use std::time::Duration;

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, ReceiptEvent};
use engine_core::staking::StakingConfig;
use k256::ecdsa::SigningKey;

use super::v3::{gated_with, v3_checkpoints};
use crate::custody::Provable;
use crate::sequencer::checkpoints::Withheld;
use crate::sequencer::fixture_tests::replay_trusted as replay;
use crate::sequencer::{InputHold, Sequencer};
use crate::test_support::log_entries;

/// The allowed lag the tests' `InputProof` names.
const LAG: Duration = Duration::from_secs(12 * 60 * 60);
/// The block the tests' staking scan completes through.
const FRONTIER: u64 = 5;

/// Initialises staking and completes its scan through `FRONTIER`, a block stamped `age` before the engine's time.
fn scan_staking(seq: &mut Sequencer, age: Duration) {
    let start_ms = seq.engine.now() + 60_000;
    let config =
        StakingConfig { liquidity_floor: Fixed::ONE, epoch_ms: 30 * 60_000, start_ms, cooldown_ms: 86_400_000 };
    // The genesis credits house capital, so the operator signs it.
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let nonce = seq.engine.next_request_nonce(engine_core::eip712::address(key.verifying_key()));
    let expires_at = seq.engine.now() + 150_000;
    let signed = crate::admin::sign(&key, &seq.operator, AdminCommand::InitStaking(config), nonce, expires_at);
    applied(seq, Command::SignedAdmin(Box::new(signed)));
    progress(seq, age);
}

/// Completes the staking scan through `FRONTIER` again, its block stamped `age` before the engine's time.
fn progress(seq: &mut Sequencer, age: Duration) {
    let block_time = Some(seq.engine.now() - i64::try_from(age.as_millis()).unwrap());
    let progress =
        Command::StakingProgress { block: FRONTIER, block_hash: frontier_hash(), block_time, named_turn: None };
    applied(seq, progress);
}

fn frontier_hash() -> B256 {
    B256::repeat_byte(0x5f)
}

/// Records the staking contract counted from zero at `FRONTIER` and the vault at the empty custody frontier, the
/// deposit scan having read through a block stamped at the engine's time and the input proof resolving no source.
fn count(seq: &mut Sequencer) {
    scanned(seq, Duration::ZERO);
    seq.inputs.provable.publish(Default::default(), std::time::Instant::now());
    let counters = InputCounters {
        vault: Some(InputCounter::default()),
        staking: Some(InputCounter::default()),
        ..Default::default()
    };
    let init = InputCountersInit { block: FRONTIER, block_hash: frontier_hash(), counters };
    applied(seq, Command::Admin(AdminCommand::InitInputCounters(init)));
}

/// Publishes the deposit scan's read through a block stamped `age` before the engine's time.
fn scanned(seq: &mut Sequencer, age: Duration) {
    seq.inputs.scanned.publish(seconds(seq) - age.as_secs());
}

/// The engine's time, in seconds.
fn seconds(seq: &Sequencer) -> u64 {
    u64::try_from(seq.engine.now() / 1_000).unwrap()
}

/// A trader's first deposit, its event emitted `age` before the engine's time.
fn deposit(seq: &Sequencer, age: Duration) -> DepositReceipt {
    DepositReceipt {
        block: 1,
        block_hash: B256::repeat_byte(1),
        tx_hash: B256::repeat_byte(2),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: 0,
        beneficiary: DepositBeneficiary::Trader { account: crate::test_support::TRADER },
        amount: Fixed::from_int(10),
        event: Some(ReceiptEvent { time: seconds(seq) - age.as_secs(), from: Some(crate::test_support::TRADER) }),
    }
}

/// Takes a checkpoint after a tick; whether it signed one.
fn signs(dir: &std::path::Path, seq: &mut Sequencer) -> bool {
    let before = signed(dir);
    seq.sequence(Command::Tick).unwrap();
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    signed(dir) > before
}

/// Sequences `cmd`, which the engine must apply.
fn applied(seq: &mut Sequencer, cmd: Command) {
    let events = seq.sequence(cmd).unwrap().expect("trusted time stamps it");
    let refused: Vec<_> = events.iter().filter(|event| matches!(event, Event::AdminRejected { .. })).collect();
    assert!(refused.is_empty(), "{refused:?}");
}

fn signed(dir: &std::path::Path) -> usize {
    v3_checkpoints(&log_entries(dir)).len()
}

fn inputs_withheld(seq: &Sequencer) -> bool {
    seq.gate.as_ref().unwrap().withheld.contains(&Withheld::Inputs)
}

#[test]
fn a_checkpoint_signs_the_inputs_digest_once_the_counters_are_recorded_and_the_replay_checks_it() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-digest", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, Duration::from_secs(60));
    // With an InputProof named, no checkpoint signs a digest of zero counters while none are recorded.
    let before = signed(&dir);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    assert_eq!(signed(&dir), before, "held while the log records no counters");
    assert!(inputs_withheld(&seq));

    count(&mut seq);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    let entries = log_entries(&dir);
    let last = *v3_checkpoints(&entries).last().unwrap();
    assert_eq!(signed(&dir), before + 1);
    let digest = seq.engine.inputs_digest();
    assert_ne!(digest, B256::ZERO);
    assert_eq!(last.v3.unwrap().inputs, digest, "the engine's inputs digest at the checkpoint");
    assert!(!inputs_withheld(&seq), "signing goes on");
    replay(&entries).unwrap();
}

#[test]
fn a_checkpoint_is_held_while_a_counted_source_may_hold_an_event_past_the_lag_less_its_margin() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-lag", InputHold::new(Some(LAG)));
    // The staking scan last completed a block stamped eleven hours and fifty-five minutes ago: an event after it may
    // be unconsumed for longer than twelve hours less ten minutes.
    scan_staking(&mut seq, LAG - Duration::from_secs(5 * 60));
    count(&mut seq);
    let before = signed(&dir);
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    assert_eq!(signed(&dir), before, "held near the lag");
    assert!(inputs_withheld(&seq));
    // A scan past a block stamped twenty minutes ago leaves the next checkpoint well inside the lag.
    progress(&mut seq, Duration::from_secs(20 * 60));
    seq.checkpoint().unwrap();
    seq.flush().unwrap();
    assert_eq!(signed(&dir), before + 1, "signed once the scan is recent");
    assert!(!inputs_withheld(&seq));
}

#[test]
fn with_no_input_proof_named_a_checkpoint_still_waits_for_the_counters_and_then_for_no_lag() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-unnamed", InputHold::new(None));
    // An input proof the config does not name may still read a zero digest as six zero counters.
    assert!(!signs(&dir, &mut seq), "no zero digest signed");
    assert!(inputs_withheld(&seq));
    scan_staking(&mut seq, 2 * LAG);
    count(&mut seq);
    seq.inputs.scanned = Default::default();
    assert!(signs(&dir, &mut seq), "with no lag named, an old scan holds nothing");
    let entries = log_entries(&dir);
    assert_eq!(v3_checkpoints(&entries).last().unwrap().v3.unwrap().inputs, seq.engine.inputs_digest());
}

#[test]
fn a_finalised_deposit_the_vault_counter_has_yet_to_consume_holds_a_checkpoint_near_the_lag() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-receipt", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, Duration::from_secs(60));
    count(&mut seq);
    let receipt = deposit(&seq, LAG - Duration::from_secs(5 * 60));
    applied(&mut seq, Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })));
    let observed_at_seq = seq.engine.recorded_deposit(&receipt.reference()).unwrap().updated_at_seq;
    let finalise = DepositUpdate::Finalise { receipt: receipt.clone(), observed_at_seq };
    applied(&mut seq, Command::CustodyDeposit(Box::new(finalise)));
    // Final on Ethereum, its id is still above the custody frontier, which the vault's counter has not passed.
    assert!(!signs(&dir, &mut seq), "held by a deposit near the lag the counter has yet to consume");
    assert!(inputs_withheld(&seq));
    let frontier = CustodyCheckpoint { block: receipt.block, block_hash: receipt.block_hash, deposit_count: 1 };
    applied(&mut seq, Command::CustodyFinalised(frontier));
    assert_eq!(seq.engine.input_counters().and_then(|counters| counters.vault).map(|vault| vault.count), Some(1));
    assert!(signs(&dir, &mut seq), "signed once the counter consumes it");
}

#[test]
fn a_checkpoint_is_held_while_the_deposit_scan_has_not_read_past_the_lag_less_its_margin() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-scan", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, Duration::from_secs(60));
    count(&mut seq);
    seq.inputs.scanned = Default::default();
    assert!(!signs(&dir, &mut seq), "held before the scan has read a block");
    scanned(&mut seq, LAG - Duration::from_secs(5 * 60));
    assert!(!signs(&dir, &mut seq), "held while a deposit after the scan's block may be unconsumed near the lag");
    scanned(&mut seq, Duration::from_secs(20 * 60));
    assert!(signs(&dir, &mut seq), "signed once the scan is recent");
}

#[test]
fn a_checkpoint_is_held_while_the_input_proof_resolves_a_counting_source_the_log_does_not_count() {
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-sources", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, Duration::from_secs(60));
    count(&mut seq);
    seq.inputs.provable = Default::default();
    assert!(!signs(&dir, &mut seq), "held until the input proof's sources are read");
    let vote = alloy::primitives::Address::repeat_byte(0x70);
    let resolving = |vote: Provable| {
        let mut sources = [Provable::None; 6];
        sources[1] = Provable::Configured(alloy::primitives::Address::repeat_byte(0x5a));
        sources[4] = vote;
        sources
    };
    for unproven in [Provable::Unconfigured(vote), Provable::Configured(vote)] {
        seq.inputs.provable.publish(resolving(unproven), std::time::Instant::now());
        assert!(!signs(&dir, &mut seq), "held for {unproven:?}, which the log does not count");
        assert!(inputs_withheld(&seq));
    }
    // The staking contract the log counts holds nothing.
    seq.inputs.provable.publish(resolving(Provable::None), std::time::Instant::now());
    assert!(signs(&dir, &mut seq), "signed once every counting source is counted");
    // A list no read has refreshed for three of the watcher's reads holds again.
    let stale = std::time::Instant::now().checked_sub(Duration::from_secs(31 * 60)).expect("an earlier instant");
    seq.inputs.provable.publish(resolving(Provable::None), stale);
    assert!(!signs(&dir, &mut seq), "held once the sources were last read 31 minutes ago");
}

/// A rebuilt link holds the oldest receipt from its vault count up that its replay saw after its seq, though the
/// frontier has covered that receipt since and the live state no longer holds it. A frontier that covered it after the
/// rebuild's last read sends the gate to rebuild again.
#[test]
fn a_receipt_the_frontier_covered_after_a_links_seq_still_holds_the_link() {
    use crate::sequencer::checkpoints::rebuild::{Rebuild, Rebuilt, deposits_held};
    use crate::sequencer::replay::links::LinkPlan;
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-link", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, Duration::from_secs(60));
    count(&mut seq);
    assert!(signs(&dir, &mut seq), "a checkpoint before the deposit");
    let entries = log_entries(&dir);
    let anchor = (*v3_checkpoints(&entries).last().unwrap()).clone();
    for _ in 0..4 {
        applied(&mut seq, Command::Tick);
    }
    let boundary = seq.last_seq().unwrap();
    let receipt = deposit(&seq, LAG - Duration::from_secs(5 * 60));
    applied(&mut seq, Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })));
    let observed_at_seq = seq.engine.recorded_deposit(&receipt.reference()).unwrap().updated_at_seq;
    let finalise = DepositUpdate::Finalise { receipt: receipt.clone(), observed_at_seq };
    applied(&mut seq, Command::CustodyDeposit(Box::new(finalise)));
    let frontier = CustodyCheckpoint { block: receipt.block, block_hash: receipt.block_hash, deposit_count: 1 };
    applied(&mut seq, Command::CustodyFinalised(frontier));
    seq.flush().unwrap();
    assert!(seq.engine.oldest_deposit_from(0).is_none(), "the live state holds the receipt no longer");

    let (max, through) = (boundary - anchor.seq, seq.last_seq().unwrap());
    assert!(through < boundary + max, "one link, at the boundary before the deposit");
    let parent =
        crate::log::CheckpointParent { has_checkpoint: true, seq: anchor.seq, root: anchor.root.parse().unwrap() };
    let rebuild = Rebuild {
        log: dir.clone(),
        snapshots: None,
        domain: crate::log::CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault },
        key: seq.key.clone(),
        plan: LinkPlan { anchor: parent, max, through, epoch: seq.signer_epoch, assignment: Default::default() },
        inputs: seq.inputs.clone(),
        signers: Default::default(),
        prefix: B256::from(seq.command_prefix),
    };
    let links = rebuild.run().unwrap();
    let [link] = links.as_slice() else { panic!("one link") };
    let emitted = receipt.event.as_ref().unwrap().time;
    assert_eq!(link.vault.map(|vault| (vault.count, vault.oldest)), Some((0, Some(emitted))), "the replay saw it");
    assert!(deposits_held(&seq.engine, &seq.inputs, link).is_some(), "held by the receipt the replay saw");
    assert!(!link.covered_after_read(&seq.engine), "the replay read past the frontier that covered it");
    let early = Rebuilt {
        link: link.link.clone(),
        vault: link.vault,
        chain: link.chain.clone(),
        count_through: Some(0),
        end: None,
    };
    assert!(early.covered_after_read(&seq.engine), "a frontier past the rebuild's last read");
}

/// A link whose state stands behind a lagging watcher's staking frontier is rebuilt, though a checkpoint there was
/// held: no event was left out, so the live frontier alone bounds it. It is held while the live frontier is as stale,
/// and released once the watcher has mirrored a recent block.
#[test]
fn a_link_is_held_by_the_live_frontier_and_not_by_the_frontier_at_its_own_state() {
    use crate::sequencer::checkpoints::rebuild::{Rebuild, chain_held};
    use crate::sequencer::checkpoints::{frontier_secs, input_hold};
    use crate::sequencer::replay::links::LinkPlan;
    let (dir, mut seq, _queued) = gated_with("checkpoint-inputs-chain-link", InputHold::new(Some(LAG)));
    scan_staking(&mut seq, LAG - Duration::from_secs(5 * 60));
    count(&mut seq);
    for _ in 0..3 {
        applied(&mut seq, Command::Tick);
    }
    seq.flush().unwrap();
    assert!(input_hold(&seq.engine, &seq.inputs).is_some(), "a checkpoint at the link's state is held");
    let through = seq.last_seq().unwrap();
    let rebuild = Rebuild {
        log: dir.clone(),
        snapshots: None,
        domain: crate::log::CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault },
        key: seq.key.clone(),
        plan: LinkPlan {
            anchor: Default::default(),
            max: through + 1,
            through,
            epoch: seq.signer_epoch,
            assignment: Default::default(),
        },
        inputs: seq.inputs.clone(),
        signers: Default::default(),
        prefix: B256::from(seq.command_prefix),
    };
    let links = rebuild.run().expect("the link is no longer refused for a frontier that stood still");
    let [link] = links.as_slice() else { panic!("one link") };
    assert!(link.chain.iter().any(|chain| chain.oldest.is_none()), "no event after it was mirrored");
    let stale = frontier_secs(&seq.engine);
    assert!(chain_held(stale, &seq.inputs, link).is_some(), "held while the live frontier is as stale");
    progress(&mut seq, Duration::from_secs(20 * 60));
    let recent = frontier_secs(&seq.engine);
    assert!(chain_held(recent, &seq.inputs, link).is_none(), "released once the watcher mirrors a recent block");
}
