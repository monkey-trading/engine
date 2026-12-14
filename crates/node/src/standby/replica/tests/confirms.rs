//! What a copied page confirms.

use super::*;

/// A page whose last command its signer's seal does not follow confirms the command its last clean seal names, as the
/// stream does: the commands after that seal are provisional.
#[tokio::test]
async fn a_page_confirms_only_through_its_last_clean_seal() {
    let operator = scratch_dir("replica-page-confirms");
    crate::standby::tests::ticks(&operator, 6).await;
    crate::test_support::forge_command(&operator);
    let entries = log_entries(&operator);
    let seal = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Pq(seal) => Some(seal.clone()),
        _ => None,
    });
    let seal = seal.expect("the log holds a seal");
    let mut whole = Vec::new();
    for entry in &entries {
        whole.extend(serde_json::to_vec(entry).unwrap());
        whole.push(b'\n');
    }
    let dir = scratch_dir("replica-page-confirms-copy");
    let mut follower =
        Follower::open(&dir, SEGMENT_COMMANDS, DOMAIN, signer(), [signer()].into(), None, |_| {}).unwrap();
    let copy = crate::liveness::link::Copy::default();
    follower.link_with(copy.clone());
    assert!(follower.take_entries(None, &whole).unwrap() > 0);
    let durable = copy.status(1).unwrap().durable.expect("a durable head");
    assert_eq!(
        durable,
        crate::log_heads::Head { seq: seal.seq, link: seal.prefix },
        "the page confirmed past its seal"
    );
    assert!(follower.replica().last_seq() > Some(seal.seq), "the copy holds the command past the seal");
}

/// A `signer` line a host or a mirror puts in the log of an operator whose identity the follower checked names no
/// ML-DSA key is a candidate no seal adopts, and no sealing: the copy's tip stays final, as a release from before the
/// seals writes it, and a page confirms through its last command.
#[tokio::test]
async fn a_planted_signer_line_under_a_classical_identity_leaves_the_tip_final() {
    let operator = scratch_dir("replica-classical-planted");
    let node = crate::test_support::TestSequencer::start_before_journal(&operator, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let planted = crate::log::SignerKey::of(signer(), EnclaveKey::generate().pq_public_key());
    crate::test_support::plant_signer_entry(&operator, &planted);
    let entries = log_entries(&operator);
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    let mut whole = Vec::new();
    for entry in &entries {
        whole.extend(serde_json::to_vec(entry).unwrap());
        whole.push(b'\n');
    }
    let dir = scratch_dir("replica-classical-planted-copy");
    let records = (None, None, None, None, vec![(signer(), None)], None);
    let (workers, pins, signers) = (crate::log::ReplayWorkers::available(), (None, &[][..]), [signer()].into());
    let mut follower =
        Follower::open_pinned(&dir, SEGMENT_COMMANDS, workers, DOMAIN, signer(), signers, records, pins, None, |_| {
            Ok(())
        })
        .unwrap();
    let copy = crate::liveness::link::Copy::default();
    follower.link_with(copy.clone());
    assert!(follower.take_entries(None, &whole).unwrap() > 0);
    assert!(!follower.replica().seals(&signer()), "a candidate is no sealing");
    let durable = copy.status(1).unwrap().durable.expect("a durable head");
    assert_eq!(Some(durable.seq), last, "the page confirmed through its last command");
}
