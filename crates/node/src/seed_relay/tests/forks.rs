//! The state's fork: the layout the relay reads it in, and a state that is not the header's.

use crate::seed_relay::ssz::is_valid_merkle_branch;

use super::*;

#[tokio::test]
async fn a_gloas_state_is_proven_in_the_layout_the_relay_reads_its_fork_in() {
    let fake = Arc::new(Fake::of(Layout::Gloas, GLOAS, slot_past(FINAL + 1)));
    relayer(&fake).poll().await;
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let call = ISeedRelay::relayCall::abi_decode(&sent[0].0).unwrap();
    let epoch = seed_epoch(FINAL + 1, GENESIS).unwrap();
    let (witness, root) = (call.witness, fake.header.state_root.0);
    assert_eq!((witness.forkVersion.0, witness.seed.0), (GLOAS, mix(epoch)));
    assert_eq!((witness.forkProof.len(), witness.seedProof.len()), (7, 24));
    // `SeedRelay`'s Gloas indices: `fork.current_version` at 169, and `randao_mixes` at 360.
    let mut version = [0u8; 32];
    version[..4].copy_from_slice(&GLOAS);
    assert!(is_valid_merkle_branch(version, &witness.forkProof, 169, root));
    let mix_index = (360 << 16) | (epoch % 65536) as usize;
    assert!(is_valid_merkle_branch(witness.seed.0, &witness.seedProof, mix_index, root));
}

#[tokio::test]
async fn a_fork_the_relay_refuses_or_reads_in_another_layout_is_not_sent() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let mut fake = Fake::of(Layout::Gloas, GLOAS, slot_past(FINAL + 2));
    fake.forks = vec![(FULU, Layout::Electra)];
    let fake = Arc::new(fake);
    relayer(&fake).poll().await;
    assert!(fake.sent.lock().unwrap().is_empty());
    let refused = named(&mut alerts, "seed_relay_failed");
    assert!(refused.iter().any(|a| a["message"].contains("the relay refuses fork 0x07000000")), "{refused:?}");
    // The fork is refused before the state downloads, on every poll.
    relayer(&fake).poll().await;
    assert_eq!(*fake.states.lock().unwrap(), 0, "a refused fork's state is never downloaded");
    // A relay that reads the Gloas version in the Electra layout gets no proof: the state does not
    // split into Fulu's fields.
    let mut fake = Fake::of(Layout::Gloas, GLOAS, slot_past(FINAL + 2));
    fake.forks = vec![(GLOAS, Layout::Electra)];
    let fake = Arc::new(fake);
    relayer(&fake).poll().await;
    assert!(fake.sent.lock().unwrap().is_empty());
    assert!(!named(&mut alerts, "seed_relay_failed").is_empty());
}

#[tokio::test]
async fn a_state_that_is_not_the_headers_is_not_sent() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    for (layout, version) in [(Layout::Electra, FULU), (Layout::Gloas, GLOAS)] {
        let mut fake = Fake::of(layout, version, slot_past(FINAL + 2));
        fake.header.state_root = B256::repeat_byte(3);
        fake.roots = BTreeMap::from([(GENESIS + 12 * (fake.header.slot + 1), fake.header.root())]);
        let fake = Arc::new(fake);
        relayer(&fake).poll().await;
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(named(&mut alerts, "seed_relay_failed").iter().any(|a| a["message"].contains("hashes to")));
    }
}

#[tokio::test]
async fn a_state_that_names_another_fork_than_its_beacon_node_did_is_not_sent() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    // The beacon node names Fulu, which the relay reads in the Electra layout, for a Gloas state.
    let mut fake = Fake::of(Layout::Gloas, GLOAS, slot_past(FINAL + 2));
    fake.fork = Some(FULU);
    let fake = Arc::new(fake);
    relayer(&fake).poll().await;
    assert!(fake.sent.lock().unwrap().is_empty());
    let failed = named(&mut alerts, "seed_relay_failed");
    assert!(failed.iter().any(|a| a["message"].contains("names fork 0x07000000, not the 0x06000000")), "{failed:?}");
}
