//! The checkpoint a start anchors on where the log holds another key's copy of the vault's checkpoint beside the one
//! the vault took (`node::recovery::start_anchor`).

use super::*;
use crate::node::recovery::start_anchor;

/// The outgoing key's checkpoint entry at the vault's seq and root, which the vault replaced with a promoted key's
/// link, fails the start's check against the vault's record. A start anchors on the replay's checkpoint there, the
/// promoted key's, which passes it. An unsigned replay anchor gives way to an entry the log holds.
#[tokio::test]
async fn a_start_anchors_on_the_replays_checkpoint_over_a_replaced_copy() {
    let (poster, work, _key) = poster();
    poster.chain.post(&work.checkpoint).await.unwrap();
    let (seq, taken) = (work.checkpoint.seq, &work.checkpoint);
    let copy = checkpoint(&EnclaveKey::generate(), seq, [3; 32]);
    assert_eq!((copy.seq, &copy.root), (seq, &taken.root), "the copy is at the vault's seq and root");
    let refused = poster.startup(Some(&copy)).await.unwrap_err();
    assert!(format!("{refused:#}").contains("accepted historical authority"), "{refused:#}");

    let anchor = start_anchor(Some(seq), Some(copy.clone()), Some(taken));
    assert_eq!(anchor.as_ref(), Some(taken), "the replay's checkpoint, not the copy the log holds");
    poster.startup(anchor.as_ref()).await.unwrap();

    let unsigned = Checkpoint { signature: String::new(), ..taken.clone() };
    assert_eq!(start_anchor(Some(seq), Some(taken.clone()), Some(&unsigned)).as_ref(), Some(taken));
    assert_eq!(start_anchor(Some(seq), None, Some(&unsigned)), Some(unsigned));
    assert_eq!(start_anchor(Some(seq + 1), Some(copy.clone()), Some(taken)), Some(copy), "a replay anchor elsewhere");
    assert_eq!(start_anchor(Some(seq), None, None), None);
}
