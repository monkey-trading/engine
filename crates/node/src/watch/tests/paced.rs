//! A watcher that starts with `[availability.challenger]` gives its challenger the configured poll interval.

use std::time::Duration;

use super::copy::open;
use super::poll::{Scripted, config, ticks};
use super::prove::observed;
use crate::test_support::scratch_dir;
use crate::watch::Watcher;
use crate::watch::availability::{AvailabilityWatch, ChallengerSection};

/// The challenger keeps two polls in hand before its window closes, so it needs the poll interval the config names. A
/// start that left it at zero would let a slow poll's challenge land after the window.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_paces_the_challenger_with_the_configured_poll_interval() {
    let (operator, dir) = (scratch_dir("watch-paced-operator"), scratch_dir("watch-paced-data"));
    ticks(&operator, 2).await;
    let mut cfg = config(&dir);
    let key_file = dir.join("challenger.key");
    std::fs::write(&key_file, format!("0x{}", "55".repeat(32))).unwrap();
    cfg.availability = Some(AvailabilityWatch {
        contract: alloy::primitives::Address::repeat_byte(0xa1),
        grace: Duration::from_secs(300),
        challenger: Some(ChallengerSection { key_file }),
        responder: None,
    });
    cfg.poll_interval = Duration::from_secs(45);
    let chain = Scripted { observed: observed(None), events: Vec::new(), verdict: None, asked: Default::default() };
    let watcher = Watcher::open_over(&cfg, chain, open(&operator)).await.expect("the watcher opens");
    let challenger = watcher.availability.as_ref().expect("the watcher has a challenger");
    assert_eq!(challenger.kept_poll(), Duration::from_secs(45));
}
