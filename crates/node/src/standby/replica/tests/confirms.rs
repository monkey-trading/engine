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
