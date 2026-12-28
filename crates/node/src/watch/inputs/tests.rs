//! The input judgment's rules: each kind as `InputProof` judges it, a source that resolves to no counting contract, an
//! uncounted source, a fall paired by signer epoch, turn and position, which postings are judged at all, and the calls
//! and commitments a fault's proof takes. `judged` holds the judgment over a scripted chain.

use alloy::primitives::{Address, B256, address};
use alloy::sol_types::SolCall;
use engine_core::inputs::InputCounter;

use super::rules::{Proof, SOURCES, Shown, faults, needs};
use super::*;
use crate::checkpoints::store::StoredCheckpoint;

mod judged;

const LAG: u64 = 3_600;
const RECIPIENT: Address = address!("0x00000000000000000000000000000000000000aa");
const COUNTER: Address = address!("0x00000000000000000000000000000000000000d1");

/// A counter of `count` events whose hash is `byte` repeated, zero for none.
fn counter(count: u64, byte: u8) -> InputCounter {
    InputCounter { count, hash: if count == 0 { B256::ZERO } else { B256::repeat_byte(byte) } }
}

/// A checkpoint at `seq` signed under `assignment`, stamped at `secs` seconds and some milliseconds, counting `vault`
/// and `staking` of the first two sources and nothing of the rest.
fn checkpoint(
    seq: u64,
    assignment: (u64, u64, u16),
    secs: u64,
    (vault, staking): (InputCounter, InputCounter),
) -> Counted {
    let mut counters = [InputCounter::default(); SOURCES];
    (counters[0], counters[1]) = (vault, staking);
    let (epoch, turn, position) = assignment;
    let stamp = secs * 1_000 + 999;
    Counted { seq, root: B256::repeat_byte(seq as u8), epoch, turn, position, stamp, inputs: B256::ZERO, counters }
}

/// A source counting `count` events, whose hash after each of `hashes`' counts and time of each of `times`' indices are
/// read.
fn shown(count: u64, hashes: &[(u64, u8)], times: &[(u64, u64)]) -> Shown {
    Shown {
        contract: COUNTER,
        count,
        hashes: hashes.iter().map(|(n, byte)| (*n, B256::repeat_byte(*byte))).collect(),
        times: times.iter().copied().collect(),
    }
}

/// The vault source shown as `vault`, and no other source resolved.
fn vault_only(vault: Shown) -> [Option<Shown>; SOURCES] {
    let mut sources: [Option<Shown>; SOURCES] = Default::default();
    sources[0] = Some(vault);
    sources
}

#[test]
fn a_count_past_the_contracts_or_another_hash_after_that_many_is_a_mismatch() {
    let honest = checkpoint(10, (2, 0, 0), 10_000, (counter(3, 7), counter(0, 0)));
    assert!(faults(&honest, None, &vault_only(shown(4, &[(3, 7)], &[(4, 9_999)])), LAG).is_empty());

    let past = checkpoint(10, (2, 0, 0), 10_000, (counter(5, 7), counter(0, 0)));
    let found = faults(&past, None, &vault_only(shown(4, &[], &[])), LAG);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].source, &found[0].proof), (0, &Proof::Mismatch));
    assert!(found[0].why.contains("counts 5") && found[0].why.contains("emitted 4"), "{}", found[0].why);

    let forged = checkpoint(10, (2, 0, 0), 10_000, (counter(3, 8), counter(0, 0)));
    let found = faults(&forged, None, &vault_only(shown(4, &[(3, 7)], &[(4, 9_999)])), LAG);
    assert_eq!(found.iter().map(|fault| fault.kind()).collect::<Vec<_>>(), [rules::Kind::Mismatch]);

    // A count of zero with a hash other than zero is a mismatch with nothing read.
    let mut zero = checkpoint(10, (2, 0, 0), 10_000, (counter(0, 0), counter(0, 0)));
    zero.counters[0].hash = B256::repeat_byte(1);
    assert_eq!(faults(&zero, None, &vault_only(shown(0, &[], &[])), LAG)[0].proof, Proof::Mismatch);
}

#[test]
fn the_first_event_left_out_makes_a_checkpoint_stale_only_past_the_allowed_lag_before_its_stamp() {
    let stamp = 10_000;
    let behind = checkpoint(10, (2, 0, 0), stamp, (counter(3, 7), counter(0, 0)));
    // Event 4, the first left out, emitted exactly the lag before the stamp's second: not stale.
    let at_lag = vault_only(shown(5, &[(3, 7)], &[(4, stamp - LAG)]));
    assert!(faults(&behind, None, &at_lag, LAG).is_empty());
    // A second earlier, it is, at index 4.
    let past_lag = vault_only(shown(5, &[(3, 7)], &[(4, stamp - LAG - 1)]));
    let found = faults(&behind, None, &past_lag, LAG);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].proof, Proof::Stale { index: 4 });
    // A checkpoint that counts every event is never stale, and a mismatch is reported in its place.
    let current = checkpoint(10, (2, 0, 0), stamp, (counter(5, 7), counter(0, 0)));
    assert!(faults(&current, None, &vault_only(shown(5, &[(5, 7)], &[])), LAG).is_empty());
    let forged = checkpoint(10, (2, 0, 0), stamp, (counter(3, 8), counter(0, 0)));
    assert_eq!(faults(&forged, None, &past_lag, LAG)[0].proof, Proof::Mismatch);
}

#[test]
fn needs_reads_the_hash_at_the_count_and_the_time_of_the_first_event_left_out() {
    assert_eq!(needs(counter(3, 7), 5), (Some(3), Some(4)));
    assert_eq!(needs(counter(5, 7), 5), (Some(5), None));
    assert_eq!(needs(counter(0, 0), 2), (None, Some(1)), "the hash at zero is zero, read from nothing");
    assert_eq!(needs(counter(6, 7), 5), (None, None), "a count past the contract's needs nothing read");
}

#[test]
fn a_source_that_resolves_to_no_counting_contract_is_never_judged_and_an_uncounted_one_counts_zero() {
    // The staking source counts 9 events the checkpoint knows nothing of, and is not resolved: nothing.
    let checkpoint = checkpoint(10, (2, 0, 0), 10_000, (counter(3, 7), counter(0, 0)));
    let vault = shown(3, &[(3, 7)], &[]);
    assert!(faults(&checkpoint, None, &vault_only(vault.clone()), LAG).is_empty());
    // Resolved, the engine's zero count is stale once the source's first event is past the lag, and fine before.
    let mut sources = vault_only(vault);
    sources[1] = Some(shown(9, &[], &[(1, 10_000 - LAG - 1)]));
    let found = faults(&checkpoint, None, &sources, LAG);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].source, &found[0].proof), (1, &Proof::Stale { index: 1 }));
    assert_eq!(found[0].source_name(), "staking");
    sources[1] = Some(shown(9, &[], &[(1, 10_000 - LAG)]));
    assert!(faults(&checkpoint, None, &sources, LAG).is_empty());
}

#[test]
fn a_fall_is_judged_against_the_earlier_checkpoint_of_the_same_epoch_turn_and_position_only() {
    let dir = crate::test_support::scratch_dir("watch-inputs-fall");
    std::fs::create_dir_all(&dir).unwrap();
    let mut inputs = Inputs::open(&dir, (31_337, Address::ZERO), COUNTER, LAG).unwrap();
    let earlier = checkpoint(10, (2, 7, 1), 10_000, (counter(4, 7), counter(2, 3)));
    let other_turn = checkpoint(11, (2, 8, 1), 10_000, (counter(5, 7), counter(2, 3)));
    let other_epoch = checkpoint(12, (3, 7, 1), 10_000, (counter(5, 7), counter(2, 3)));
    for held in [&earlier, &other_turn, &other_epoch] {
        inputs.take((held.seq, held.root), Capture::Held(Box::new(held.clone())), false);
    }
    let later = checkpoint(13, (2, 7, 1), 10_000, (counter(3, 6), counter(2, 3)));
    inputs.take((later.seq, later.root), Capture::Held(Box::new(later.clone())), false);
    let paired = inputs.earlier(&later).expect("the earlier checkpoint of its assignment");
    assert_eq!(paired.seq, 10, "neither another turn's nor another epoch's checkpoint pairs with it");
    let found = faults(&later, Some(paired), &Default::default(), LAG);
    assert_eq!(found.len(), 1, "a fall reads no source: {found:?}");
    assert_eq!(found[0].source, 0);
    assert!(matches!(&found[0].proof, Proof::Below { earlier } if earlier.seq == 10));
    assert!(inputs.earlier(&earlier).is_none(), "nothing before the first");
    // A later checkpoint is never the earlier one, and an equal count is no fall.
    assert!(faults(&earlier, Some(&later), &Default::default(), LAG).is_empty());
    let level = checkpoint(14, (2, 7, 1), 10_000, (counter(4, 7), counter(2, 3)));
    assert!(faults(&level, Some(&earlier), &Default::default(), LAG).is_empty());
}

#[test]
fn a_posting_is_judged_only_once_the_vault_holds_it_and_the_copy_holds_its_digest() {
    let counters = [counter(1, 2); SOURCES];
    let digest = B256::repeat_byte(9);
    let stored = StoredCheckpoint {
        root: B256::ZERO,
        prefix: B256::ZERO,
        inputs: digest,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer: address!("0x0000000000000000000000000000000000000001"),
        epoch: 2,
        position: 1,
        stamp: 5_000,
        turn: 7,
        generation: 0,
        postedAt: 0,
    };
    let posting = (10, B256::repeat_byte(3));
    assert_eq!(
        capture(posting, None, (Some(digest), Some(counters))),
        Capture::Waiting,
        "the store's record is unread"
    );
    assert_eq!(capture(posting, Some(&stored), (None, None)), Capture::Waiting, "the copy has not passed the seq");
    let unheld = capture(posting, Some(&stored), (Some(digest), None));
    assert_eq!(unheld, Capture::Unheld, "the copy holds the digest without its counters");
    let held = capture(posting, Some(&stored), (Some(digest), Some(counters)));
    let Capture::Held(counted) = held else { panic!("held: {held:?}") };
    assert_eq!((counted.seq, counted.root, counted.epoch, counted.turn, counted.position), (10, posting.1, 2, 7, 1));
    assert_eq!((counted.stamp, counted.inputs, counted.counters), (5_000, digest, counters));
    let other = capture(posting, Some(&stored), (Some(B256::repeat_byte(8)), Some(counters)));
    assert!(matches!(other, Capture::Skipped(_)), "another digest has no preimage here: {other:?}");
    let gone = StoredCheckpoint { signer: Address::ZERO, ..stored };
    assert!(matches!(capture(posting, Some(&gone), (Some(digest), Some(counters))), Capture::Skipped(_)));
}

#[test]
fn a_faults_proof_names_its_checkpoint_counters_and_source_and_its_commitment_names_nothing_of_it() {
    let checkpoint = checkpoint(10, (2, 7, 1), 10_000, (counter(3, 7), counter(1, 2)));
    let stale =
        InputFault { checkpoint: checkpoint.clone(), source: 1, proof: Proof::Stale { index: 2 }, why: String::new() };
    let call = abi::proveStaleCall::abi_decode(&stale.call(RECIPIENT)).expect("a proveStale call");
    assert_eq!((call.seq, call.epoch, call.source, call.index, call.recipient), (10, 2, 1, 2, RECIPIENT));
    assert_eq!((call.counters[0].count, call.counters[1].hash), (3, B256::repeat_byte(2)));
    let mismatch = InputFault { proof: Proof::Mismatch, ..stale.clone() };
    assert!(abi::proveMismatchCall::abi_decode(&mismatch.call(RECIPIENT)).is_ok());
    let earlier = Box::new(checkpoint.clone());
    let below = InputFault { proof: Proof::Below { earlier }, ..stale.clone() };
    assert!(abi::proveBelowCall::abi_decode(&below.call(RECIPIENT)).is_ok());
    // One identity whatever the recipient; one commitment per recipient, naming neither the proof's call nor its id.
    assert_eq!(stale.id(), InputFault { why: "another".into(), ..stale.clone() }.id());
    assert_ne!(stale.id(), mismatch.id());
    let (ours, theirs) = (stale.commitment(RECIPIENT), stale.commitment(COUNTER));
    assert_ne!(ours, theirs);
    assert_ne!(ours, stale.id());
    assert_ne!(stale.commitment(RECIPIENT), mismatch.commitment(RECIPIENT));
}
