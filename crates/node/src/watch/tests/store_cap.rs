//! The watcher's read of the checkpoint store's interval cap: the reader task's retries, the Warning the poll loop
//! pages while the cap is unread and resolves when it is read, and the replica's places for a link once it is told
//! what was read.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use super::links::operator_and_copy;
use crate::alerts::{AlertLine, Severity, capture_until_dropped};
use crate::watch::store_cap::{CapRead, spawn_reader};

const RETRY: Duration = Duration::from_secs(10);
const NAME: &str = "watch_store_cap_unread";

/// A reader that hangs for a long while on its first call, fails each call after it until `open` is set, and then
/// answers `answer`. `calls` counts its calls.
fn controlled(
    answer: Option<u64>,
    open: &Arc<AtomicBool>,
    calls: &Arc<AtomicUsize>,
) -> tokio::sync::oneshot::Receiver<Option<u64>> {
    let (open, calls) = (open.clone(), calls.clone());
    spawn_reader(
        move || {
            let (open, calls) = (open.clone(), calls.clone());
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_secs(25)).await;
                }
                anyhow::ensure!(open.load(Ordering::SeqCst), "the providers do not answer");
                Ok(answer)
            }
        },
        RETRY,
    )
}

/// One poll of the loop, then a retry interval of the test's clock, with the reader task let run.
async fn poll_then_wait(read: &mut CapRead) -> Option<Option<u64>> {
    let read_now = read.poll();
    tokio::time::advance(RETRY).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    read_now
}

/// The alert lines named `NAME` in `lines`, as whether each pages.
fn pages(lines: &[AlertLine]) -> Vec<bool> {
    lines.iter().filter(|line| line.name == NAME).map(|line| line.severity == Some(Severity::Warning)).collect()
}

/// Reads that hang and fail for the first polls leave the polls going on. The Warning pages once, at the third poll,
/// and the read that then succeeds installs the cap and resolves the Warning once.
#[tokio::test(start_paused = true)]
async fn a_cap_unread_for_three_polls_pages_once_and_resolves_when_read() {
    let (_guard, mut router) = capture_until_dropped();
    let (open, calls) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let mut read = CapRead::new(controlled(Some(1 << 20), &open, &calls));

    let mut paged = Vec::new();
    for poll in 1..=6 {
        assert_eq!(poll_then_wait(&mut read).await, None, "no answer at poll {poll}");
        paged.push(pages(&router.take()));
    }
    assert_eq!(paged, [vec![], vec![], vec![true], vec![], vec![], vec![]], "one page, at the third poll");
    assert!(calls.load(Ordering::SeqCst) >= 3, "the task read again after its failures");

    open.store(true, Ordering::SeqCst);
    let mut answer = None;
    let mut resolved = Vec::new();
    for _ in 0..4 {
        answer = poll_then_wait(&mut read).await;
        resolved.extend(pages(&router.take()));
        if answer.is_some() {
            break;
        }
    }
    assert_eq!(answer, Some(Some(1 << 20)), "the cap the read found");
    assert_eq!(resolved, [false], "the Warning resolves once");
}

/// A read that answers at once pages nothing and resolves nothing.
#[tokio::test(start_paused = true)]
async fn a_cap_read_within_two_polls_pages_nothing() {
    let (_guard, mut router) = capture_until_dropped();
    let (open, calls) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(1)));
    let mut read = CapRead::new(controlled(Some(7), &open, &calls));
    let mut answer = None;
    for _ in 0..2 {
        answer = answer.or(poll_then_wait(&mut read).await);
    }
    assert_eq!(answer, Some(Some(7)));
    assert!(pages(&router.take()).is_empty(), "no page and no resolve");
}

/// The cap a read finds is the one the replica places links by, and a store with no cap leaves no seq for a link.
#[tokio::test(start_paused = true)]
async fn the_replica_follows_what_the_read_found() {
    let (_operator, copy, first) = operator_and_copy("watch-store-cap-follows", 14).await;
    let mut follower = super::copy::open(&copy);
    let at = |cap: Option<u64>| {
        let (open, calls) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(1)));
        (CapRead::new(controlled(cap, &open, &calls)), open)
    };
    assert!(follower.replica().may_hold_link(first.0 + 2), "any seq while no cap is read");

    let (mut read, _open) = at(Some(3));
    let cap = loop {
        if let Some(cap) = poll_then_wait(&mut read).await {
            break cap;
        }
    };
    assert_eq!(cap, Some(3));
    follower.want_link_roots(cap);
    assert!(follower.replica().may_hold_link(first.0 + 3), "a whole cap after the checkpoint entry");
    assert!(!follower.replica().may_hold_link(first.0 + 2), "not between");

    let (mut read, _open) = at(None);
    let cap = loop {
        if let Some(cap) = poll_then_wait(&mut read).await {
            break cap;
        }
    };
    assert_eq!(cap, None, "a store with no cap answers none");
    follower.want_link_roots(cap);
    assert!(!follower.replica().may_hold_link(first.0 + 3), "no seq holds a link under a store with no cap");
}
