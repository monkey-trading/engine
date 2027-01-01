//! A watcher with `[availability.responder]` hands its availability responder the copy that each step leaves open.

use super::poll::{config, ticks, watcher};
use super::prove::{Proving, observed};
use crate::availability::Role;
use crate::test_support::scratch_dir;

#[tokio::test(flavor = "multi_thread")]
async fn a_step_hands_the_responder_the_copy_it_leaves_open_once() {
    let (operator, dir) = (scratch_dir("watch-answering-operator"), scratch_dir("watch-answering-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    let (feed, mut fed) = tokio::sync::watch::channel(None);
    watcher.answering = Some(feed);
    watcher.step().await.unwrap();
    let handed = fed.borrow_and_update().clone().expect("the step hands the copy");
    assert_eq!((handed.role, handed.dir.as_path()), (Role::Copy, operator.as_path()));
    watcher.step().await.unwrap();
    assert!(!fed.has_changed().unwrap(), "the next step leaves the copy it handed");
}
