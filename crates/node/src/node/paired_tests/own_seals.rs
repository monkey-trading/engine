//! A start from a paired cache holds this enclave's run ends after the cache's checkpoint to its seals, as every start
//! does, the cache carrying the replay state and so this enclave's last seal before it: a host that strips the seal
//! before the last checkpoint in the cache's suffix, which no later seal names, is refused, and only for the enclave's
//! own key the start expects (`Expected::Own`).

use std::time::Duration;

use tokio::time::timeout;

use crate::node::paired_tests::harness::{Node, configuration};
use crate::snapshot;
use crate::test_support::{deposit, strip_last_checkpoint_seal};

#[tokio::test]
async fn a_paired_start_refuses_a_run_end_whose_seal_the_host_stripped() {
    let (cfg, base) = written("paired-own-seals").await;
    let stripped = strip_last_checkpoint_seal(&cfg.node.log_dir);
    assert!(stripped > base, "the stripped seal is after the cache's checkpoint");
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let refused = Node::start(cfg).await.err();
    let refused = refused.unwrap_or_else(|| panic!("the start took the run end at seq {stripped} with no seal"));
    let refused = format!("{refused:#}");
    assert!(refused.contains("with no pq seal on its last command"), "{refused}");
    // The cache's own suffix refused it, before the whole replay the start falls back to refused it again.
    let rejected = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert.get("alert").map(String::as_str) == Some("snapshot_rejected"))
        .map(|alert| format!("{alert:?}"))
        .collect::<Vec<_>>();
    assert!(rejected.iter().any(|alert| alert.contains("with no pq seal on its last command")), "{rejected:?}");
}

/// How long `written` goes on depositing for its three caches.
const CACHES_WITHIN: Duration = Duration::from_secs(60);

/// A node under `[daily_snapshots]` whose log holds deposits past the cache a start then goes on from, the third
/// newest, the two newer ones removed: its config, and the seq of that cache's checkpoint.
async fn written(name: &str) -> (crate::config::NodeConfig, u64) {
    let mut cfg = configuration(name);
    let daily = cfg.node.log_dir.with_file_name("daily");
    cfg.daily_snapshots = Some(crate::config::DailySnapshotsSection::at(daily));
    let caches = cfg.snapshots.clone().expect("the configuration keeps caches");
    let node = Node::start(cfg).await.unwrap();
    // A cache is written beside the history index, and a capture that finds the last still in flight is skipped, so
    // the deposits go on, each indexed before the next, until three caches are written.
    let depositing = async {
        let mut n = 0;
        while n < 12 || snapshot::candidates_readonly(&caches).unwrap().len() < 3 {
            node.submit(deposit(3, &format!("own-seals-{n}"))).await;
            node.history_caught_up().await;
            n += 1;
        }
    };
    let deposited = timeout(CACHES_WITHIN, depositing).await;
    deposited.unwrap_or_else(|_| panic!("the deposits wrote fewer than three caches within {CACHES_WITHIN:?}"));
    let (cfg, reader) = node.stop().await;
    drop(reader);
    let candidates = snapshot::candidates_readonly(cfg.snapshots.as_ref().unwrap()).unwrap();
    assert!(candidates.len() >= 3, "a start from the third newest cache needs three, found {candidates:?}");
    candidates.iter().take(2).for_each(|path| std::fs::remove_file(path).unwrap());
    let name = candidates[2].file_name().and_then(|name| name.to_str()).expect("a cache file name");
    let base = name.get(..20).and_then(|seq| seq.parse().ok()).expect("a cache named by its seq");
    (cfg, base)
}
