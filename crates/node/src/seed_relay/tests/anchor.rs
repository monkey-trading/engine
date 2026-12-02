//! The block a relay anchors on: the finalized block at the first slot it accepts, or that block's child
//! when the child carries no execution payload.

use super::*;

#[tokio::test]
async fn a_turn_is_relayed_from_the_finalized_block_at_the_first_slot_after_its_seed_epoch() {
    // Turn T with seed epoch e is first ready with a header at slot (e + 1) * 32, the finalized
    // checkpoint block of the next epoch: the first slot the relay takes.
    let first = (seed_epoch(FINAL + 1, GENESIS).unwrap() + 1) * SLOTS_PER_EPOCH;
    let fake = Fake::new(first);
    relayer(&fake).poll().await;
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let call = ISeedRelay::relayCall::abi_decode(&sent[0].0).unwrap();
    assert_eq!((call.turn, call.witness.header.slot), (FINAL + 1, first));
}

#[tokio::test]
async fn a_finalized_block_whose_child_carries_no_payload_is_anchored_through_the_child() {
    // Under Gloas a block's builder may withhold its payload: no execution block follows the child, and
    // the next one names the child, whose state holds the same mix.
    let finalized = slot_past(FINAL + 1);
    let mut fake = Fake::of(Layout::Gloas, GLOAS, finalized + 1);
    let parent = BeaconBlockHeader { slot: finalized, ..fake.header };
    fake.header.parent_root = parent.root();
    fake.finalized = Some(parent);
    let anchor = GENESIS + 12 * (finalized + 2);
    fake.roots = BTreeMap::from([(anchor, fake.header.root())]);
    let fake = Arc::new(fake);
    relayer(&fake).poll().await;
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let call = ISeedRelay::relayCall::abi_decode(&sent[0].0).unwrap();
    assert_eq!((call.witness.header.slot, call.witness.timestamp), (finalized + 1, anchor));
    assert_eq!(call.witness.header.parentRoot, parent.root());
    assert_eq!(call.witness.seed.0, mix(seed_epoch(FINAL + 1, GENESIS).unwrap()));
}

#[tokio::test]
async fn a_named_block_that_is_not_the_finalized_ones_child_is_refused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let finalized = slot_past(FINAL + 1);
    // A block at the next slot with another parent, then one on the finalized block at the slot of the
    // execution block that names it, which no chain holds.
    for (child_slot, on_finalized) in [(finalized + 1, false), (finalized + 2, true)] {
        let mut fake = Fake::of(Layout::Gloas, GLOAS, child_slot);
        let parent = BeaconBlockHeader { slot: finalized, ..fake.header };
        fake.header.parent_root = if on_finalized { parent.root() } else { B256::repeat_byte(9) };
        fake.finalized = Some(parent);
        fake.roots = BTreeMap::from([(GENESIS + 12 * (finalized + 2), fake.header.root())]);
        let fake = Arc::new(fake);
        relayer(&fake).poll().await;
        assert!(fake.sent.lock().unwrap().is_empty(), "child at {child_slot}");
        let failed = named(&mut alerts, "seed_relay_failed");
        assert!(failed.iter().any(|a| a["message"].contains("as its parent")), "{failed:?}");
    }
}

#[tokio::test]
async fn a_child_header_that_does_not_hash_to_the_named_root_is_refused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let finalized = slot_past(FINAL + 1);
    let mut fake = Fake::of(Layout::Gloas, GLOAS, finalized + 1);
    let parent = BeaconBlockHeader { slot: finalized, ..fake.header };
    fake.header.parent_root = parent.root();
    fake.finalized = Some(parent);
    fake.roots = BTreeMap::from([(GENESIS + 12 * (finalized + 2), fake.header.root())]);
    // The beacon node answers the named root with another block on the finalized one, in the window.
    fake.served = Some(BeaconBlockHeader { proposer_index: fake.header.proposer_index + 1, ..fake.header });
    let fake = Arc::new(fake);
    relayer(&fake).poll().await;
    assert!(fake.sent.lock().unwrap().is_empty());
    assert_eq!(*fake.states.lock().unwrap(), 0, "no state is read for a block the chain does not name");
    let failed = named(&mut alerts, "seed_relay_failed");
    assert!(failed.iter().any(|a| a["message"].contains("as its parent")), "{failed:?}");
}
