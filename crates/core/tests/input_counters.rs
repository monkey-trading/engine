//! From `V121`, the input counters through `Engine::apply`: the node's `InitInputCounters`, each counted source's
//! mirrored commands moving its counter over the record its contract keeps only at the next index, the vault's counter
//! at each finalised custody frontier, one deposit id a unit, the inputs digest, and a scan frontier stamped no later
//! than its command. A witness of the vault counter gives every receipt the root holds (`witness`).

mod common;

#[path = "input_counters/init.rs"]
mod init;
#[path = "input_counters/order.rs"]
mod order;
#[path = "input_counters/stepping.rs"]
mod stepping;
#[path = "input_counters/support.rs"]
mod support;
#[path = "input_counters/vault.rs"]
mod vault;
#[path = "input_counters/witness.rs"]
mod witness;

use alloy_primitives::{B256, b256, keccak256};
use common::micro::replay_both_ways;
use common::{Harness, acct};
use engine_core::command::Command;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputSource};
use engine_core::protocol::ProtocolVersion;
use support::{
    adopt, assign, block_hash, counted, counted_harness, counter, elect, fault, harness, install, next, pass, slash,
    stake, switch, unstake,
};

#[test]
fn each_source_counts_its_mirrored_events_in_order() {
    let mut h = counted_harness();
    let staker = acct(1);
    let cmd = stake(&h, staker, 1_000, next(&h, InputSource::Staking));
    let events = counted(&mut h, cmd);
    assert_eq!(events, [Event::Staked { account: staker, amount: TokenUnits(1_000) }]);
    let cmd = Command::Slash(slash(&h, staker, 100, next(&h, InputSource::Staking)));
    let events = counted(&mut h, cmd);
    assert_eq!(events, [Event::Slashed { account: staker, amount: TokenUnits(100) }]);
    let cmd = unstake(&h, staker, 400, next(&h, InputSource::Staking));
    let events = counted(&mut h, cmd);
    assert_eq!(events, [Event::Unstaked { account: staker, amount: TokenUnits(400) }]);
    assert_eq!(h.engine.staked(staker), TokenUnits(500));

    let cmd = switch(&h, true, next(&h, InputSource::Registry));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::RotationSwitched { enabled: true, .. }]), "{events:?}");
    let cmd = elect(&h, 1, acct(2), next(&h, InputSource::Registry));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::OperatorElected { .. }]), "{events:?}");
    let cmd = switch(&h, false, next(&h, InputSource::Registry));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::RotationSwitched { enabled: false, .. }]), "{events:?}");
    let cmd = install(&h, acct(3), next(&h, InputSource::Registry));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::OperatorInstalled { .. }]), "{events:?}");

    let cmd = adopt(&h, 1, next(&h, InputSource::Schedule));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::RotationSetAdopted { set: 1, .. }]), "{events:?}");
    // The set was logged now, less than its notice before the turn, which is credited and refused.
    let cmd = assign(&h, 20_000, 1, next(&h, InputSource::Schedule));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::TurnRefused { turn: 20_000, .. }]), "{events:?}");

    let cmd = pass(&h, 1, next(&h, InputSource::Vote));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::ProposalRefused { proposal: 1, .. }]), "{events:?}");
    let cmd = fault(&h, acct(4), next(&h, InputSource::FaultProof));
    let events = counted(&mut h, cmd);
    assert!(matches!(events[..], [Event::OperatorFaultProven { .. }]), "{events:?}");

    let counts = InputSource::ALL.map(|source| counter(&h, source).count);
    assert_eq!(counts, [0, 3, 4, 2, 1, 1]);
    assert_eq!(counter(&h, InputSource::Vault), InputCounter::default());
    assert_eq!(h.engine.inputs_digest(), h.engine.input_counters().expect("recorded").digest());
    replay_both_ways(&h.log);
}

#[test]
fn the_digest_commits_each_source_count_and_hash_in_order() {
    let counted = |count: u64, byte: u8| Some(InputCounter { count, hash: B256::repeat_byte(byte) });
    let counters = InputCounters {
        vault: counted(3, 0x11),
        staking: None,
        registry: counted(1, 0x22),
        schedule: None,
        vote: counted(7, 0x33),
        fault_proof: counted(u64::MAX, 0x44),
    };
    let mut preimage = b"engine.inputs.v1".to_vec();
    for (count, byte) in [(3u64, 0x11), (0, 0), (1, 0x22), (0, 0), (7, 0x33), (u64::MAX, 0x44)] {
        preimage.extend_from_slice(&count.to_be_bytes());
        preimage.extend_from_slice(B256::repeat_byte(byte).as_slice());
    }
    assert_eq!(preimage.len(), 16 + 6 * (8 + 32));
    assert_eq!(counters.digest(), keccak256(&preimage));
    // As `cast keccak` gives it over the same bytes; `contracts/test/InputProof.t.sol` holds `InputProof` to both.
    assert_eq!(counters.digest(), b256!("1ae7363a8adcab8557f88aeeb17353be702c147d94812e7e1cd48f4498b79fb5"));
    let none = InputCounters::default().digest();
    assert_eq!(none, b256!("6516e02865e4d4a90daa38828977a881fad9f2b69560c2443f148358746dde22"));

    // An engine with no counters signs a zero digest, and one counting nothing yet the digest of six zero counters.
    let mut h = harness();
    assert_eq!(h.engine.inputs_digest(), B256::ZERO);
    let zero = support::every(InputCounter::default());
    assert_eq!(support::init(&mut h, zero.clone()), [Event::AdminApplied]);
    assert_eq!(h.engine.inputs_digest(), zero.digest());
    assert_eq!(h.engine.inputs_digest(), none);
}

#[test]
fn a_scan_frontier_stamped_after_its_command_is_refused() {
    let ahead = |h: &Harness, block: u64| Command::StakingProgress {
        block,
        block_hash: block_hash(block),
        block_time: Some(h.ts + 1),
        named_turn: None,
    };
    let mut before = support::unscanned(ProtocolVersion::V116);
    let cmd = ahead(&before, support::FRONTIER);
    assert!(before.cmd(cmd).is_empty(), "before V121 a frontier ahead of its stamp applies");

    let mut h = harness();
    let block = support::FRONTIER + 1;
    let ahead = ahead(&h, block);
    let reason = format!("the frontier's block time {} is after the command's stamp {}", h.ts + 1, h.ts);
    assert_eq!(h.cmd(ahead.clone()), [Event::AdminRejected { reason }]);
    let completed = h.engine.staking().and_then(|staking| staking.completed_through).map(|through| through.block);
    assert_eq!(completed, Some(support::FRONTIER), "the refused frontier moved nothing");
    h.advance(1);
    assert!(h.cmd(ahead).is_empty(), "a frontier stamped at its command's time applies");
}
