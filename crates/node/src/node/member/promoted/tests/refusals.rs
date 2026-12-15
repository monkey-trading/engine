//! Which failures of a promoted member's start refuse its copy for good, and the check that its copy, cut back to the
//! outgoing signer's last clean seal, reads back to that seal.

use super::*;
use crate::node::member::turn::{CopyRefused, Stopping};

/// A copy that does not replay is refused for good, under any further context; a stop, a segment that cannot be read
/// and a failed read of the chain are tried again, whether an open wrapped them as a copy it refused or not.
#[test]
fn only_a_copy_that_does_not_replay_is_refused_for_good() {
    let refused = anyhow::anyhow!("an entry the replay refuses").context(CopyRefused);
    assert!(refused_for_good(&refused), "a copy that does not replay");
    assert!(refused_for_good(&refused.context("the cut copy")), "under a further context");
    let stopped = anyhow::Error::new(Stopping).context(CopyRefused);
    assert!(!refused_for_good(&stopped), "a stop");
    let io = std::io::Error::other("a segment that cannot be read");
    let unreadable = anyhow::Error::new(io).context("reading the copy").context(CopyRefused);
    assert!(!refused_for_good(&unreadable), "a segment that cannot be read");
    assert!(!refused_for_good(&anyhow::anyhow!("reading the vault failed")), "a failed read of the chain");
}

/// A copy cut back to the outgoing signer's last clean seal reads back to that seal's command and prefix; one the host
/// added to after the cut, or a seal naming another prefix at that command, does not.
#[tokio::test]
async fn a_cut_copy_reads_back_only_to_the_seal_it_was_cut_to() {
    let dir = scratch_dir("promoted-read-back");
    let node = TestSequencer::start_sealing_every_batch(&dir, 1024);
    for _ in 0..6 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    crate::test_support::forge_command(&dir);
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let clean = provisional(expecting(&dir, Some(key.clone())).replica()).expect("a tail past the last clean seal");
    crate::standby::cut_to_seal(&dir, clean.seq).unwrap();
    read_back(expecting(&dir, Some(key.clone())).replica(), &clean).expect("the cut copy reads back to its seal");
    let other = crate::sequencer::journal::Sealable { prefix: B256::repeat_byte(1), ..clean };
    let refused = read_back(expecting(&dir, Some(key.clone())).replica(), &other).unwrap_err();
    assert!(refused.to_string().contains("changed on disk under the promotion's cut"), "{refused:#}");
    // The host adds to the copy after the cut.
    crate::test_support::forge_command(&dir);
    let refused = read_back(expecting(&dir, Some(key)).replica(), &clean).unwrap_err();
    assert!(refused.to_string().contains(&format!("held seq {}", clean.seq)), "{refused:#}");
}
