//! The vault's latest checkpoint is read as one record: its seq and the store's record at it, never the vault's
//! `latestSeq` beside its `latestRoot`, which two reads straddling a new block would pair from two states.

use super::*;
use crate::checkpoints::View;

/// A seq read from the state before a posting takes its own root, never the newer checkpoint's; one read from the
/// state after it, whose record the store's read does not hold yet, is no observation to judge; and a checkpoint
/// posted with a zero root is posted all the same.
#[tokio::test]
async fn a_latest_checkpoint_is_one_seq_with_its_own_stored_root() {
    let dir = scratch_dir("latest-record-rpc");
    let server = Server::start(&dir).await;
    let (older, newer) = (checkpoint(10), with_root(checkpoint(20), "22"));
    {
        let mut state = server.state.lock().unwrap();
        state.latest = Some(newer.clone());
        state.accepted.insert(older.seq, (older.clone(), 1));
        state.seq_read = Some(older.seq);
    }
    let chain = rpc(&server.url, &dir);
    let at = chain.observe(View::Latest, &[]).await.unwrap();
    assert_eq!(at.state.checkpoint, Some((10, older.root.clone())), "the older seq's own root");

    server.state.lock().unwrap().seq_read = Some(30);
    let refused = chain.observe(View::Latest, &[]).await.unwrap_err();
    assert!(format!("{refused:#}").contains("latest checkpoint 30 has no record"), "{refused:#}");
    // The scenarios' waits read it again, through the vault's state as they read it.
    let missed = chain.state(View::Latest).await.unwrap_err();
    assert!(crate::checkpoints::rpc::missed_posting(&missed), "{missed:#}");
    assert!(!crate::checkpoints::rpc::missed_posting(&anyhow::anyhow!("the store has no code")));

    server.state.lock().unwrap().seq_read = None;
    let at = chain.observe(View::Latest, &[]).await.unwrap();
    assert_eq!(at.state.checkpoint, Some((20, newer.root)), "the vault's latest with its own root");

    let zero = with_root(checkpoint(20), "00");
    server.state.lock().unwrap().latest = Some(zero.clone());
    let at = chain.observe(View::Latest, &[]).await.unwrap();
    assert_eq!(at.state.checkpoint, Some((20, zero.root)), "a posted zero root");
}

// ── Helpers ──

/// `cp` with a root of the byte `byte`, in hex, repeated.
fn with_root(cp: Checkpoint, byte: &str) -> Checkpoint {
    Checkpoint { root: format!("0x{}", byte.repeat(32)), ..cp }
}
