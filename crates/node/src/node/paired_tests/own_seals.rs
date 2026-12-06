//! A start from a paired cache holds this enclave's run ends after the cache's checkpoint to its seals, as every start
//! does: a host that strips the seal before a checkpoint in the cache's suffix is refused.

use crate::node::paired_tests::harness::{Node, configuration};
use crate::snapshot;
use crate::test_support::{deposit, strip_checkpoint_seal};

#[tokio::test]
async fn a_paired_start_refuses_a_run_end_whose_seal_the_host_stripped() {
    let node = Node::start(configuration("paired-own-seals")).await.unwrap();
    for n in 0..12 {
        node.submit(deposit(3, &format!("own-seals-{n}"))).await;
    }
    let (cfg, reader) = node.stop().await;
    drop(reader);
    // The start goes on from the third newest cache, so the checkpoints after it are its suffix.
    let candidates = snapshot::candidates_readonly(cfg.snapshots.as_ref().unwrap()).unwrap();
    candidates.iter().take(2).for_each(|path| std::fs::remove_file(path).unwrap());
    let name = candidates[2].file_name().and_then(|name| name.to_str()).expect("a cache file name");
    let base: u64 = name.get(..20).and_then(|seq| seq.parse().ok()).expect("a cache named by its seq");
    let stripped = strip_checkpoint_seal(&cfg.node.log_dir, (base, true));
    let refused = Node::start(cfg).await.err();
    let refused = refused.unwrap_or_else(|| panic!("the start took the run end at seq {stripped} with no seal"));
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("with no pq seal on its last command") || refused.contains("a seal was removed or added"),
        "{refused}"
    );
}
