//! The walk over the vault's posted checkpoints, against a chain a test scripts.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::watch::chain::{MAX_WINDOWS_PER_POLL, Scan, WatchChain};

/// A chain whose events are listed by the test, and which counts the windows it was asked for.
struct Scripted {
    events: RefCell<Vec<PostedCheckpoint>>,
    windows: Cell<usize>,
    /// Whether the chain has reorganised: every block's hash is another.
    forked: Cell<bool>,
}

impl Scripted {
    fn hash_of(&self, number: u64) -> BlockRef {
        BlockRef { number, hash: B256::from([if self.forked.get() { 0xf0 } else { 0x0f }; 32]) }
    }
}

impl WatchChain for Scripted {
    async fn observe(&self) -> anyhow::Result<Observed> {
        unreachable!("the walk reads windows only")
    }

    async fn checkpoints(
        &self,
        from: u64,
        to: u64,
        _agreed: BlockRef,
    ) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        self.windows.set(self.windows.get() + 1);
        let found = self.events.borrow().iter().filter(|event| (from..=to).contains(&event.block)).copied().collect();
        Ok((found, self.hash_of(to)))
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(self.hash_of(number))
    }

    async fn signers(&self, _at: BlockRef, _epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        unreachable!("the walk reads windows only")
    }

    async fn stored(&self, _: BlockRef, _: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        Ok(crate::checkpoints::store::StoredCheckpoint::absent())
    }

    async fn head_verdict(
        &self,
        _at: BlockRef,
        _head: (u64, (u64, B256)),
        _key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::watch::chain::HeadVerdict> {
        unreachable!("the walk reads windows only")
    }
}

fn event(seq: u64, block: u64) -> PostedCheckpoint {
    PostedCheckpoint { seq, root: B256::from([seq as u8; 32]), block, block_hash: B256::ZERO, log_index: 0 }
}

fn at(number: u64) -> BlockRef {
    BlockRef { number, hash: B256::ZERO }
}

#[tokio::test]
async fn a_pass_reads_the_blocks_after_the_settled_one_in_windows_of_the_range() {
    let chain = Scripted {
        events: RefCell::new(vec![event(1, 3), event(2, 12), event(3, 25)]),
        windows: Cell::new(0),
        forked: Cell::new(false),
    };
    let mut scan = Scan::after(0);
    scan.read(&chain, at(30), 10).await.unwrap();
    assert_eq!(chain.windows.get(), 3, "blocks 1-10, 11-20 and 21-30");
    assert_eq!(scan.events().iter().map(|event| event.seq).collect::<Vec<_>>(), [1, 2, 3]);
}

#[tokio::test]
async fn a_long_history_is_read_over_several_polls() {
    let chain = Scripted { events: RefCell::new(vec![event(1, 1)]), windows: Cell::new(0), forked: Cell::new(false) };
    let mut scan = Scan::after(0);
    let tip = (MAX_WINDOWS_PER_POLL as u64 + 2) * 10;
    scan.read(&chain, at(tip), 10).await.unwrap();
    assert_eq!(chain.windows.get(), MAX_WINDOWS_PER_POLL, "one poll reads no more windows than the cap");
    scan.read(&chain, at(tip), 10).await.unwrap();
    assert_eq!(chain.windows.get(), MAX_WINDOWS_PER_POLL + 2, "the next poll goes on where it stopped");
    assert_eq!(scan.events().len(), 1, "the events of the first windows are kept while the pass goes on");
}

#[tokio::test]
async fn settling_stops_before_the_first_event_that_did_not_match() {
    let chain = Scripted {
        events: RefCell::new(vec![event(1, 5), event(2, 15), event(3, 25)]),
        windows: Cell::new(0),
        forked: Cell::new(false),
    };
    let mut scan = Scan::after(0);
    scan.read(&chain, at(30), 10).await.unwrap();
    let moved = scan.settle(Some(30), |event| event.seq != 2);
    assert!(moved);
    assert_eq!(scan.settled_through(), 14, "the block before the one holding the unmatched event");
    assert!(!scan.settle(Some(30), |event| event.seq != 2), "nothing more settles while it stays unmatched");
    assert!(scan.settle(Some(30), |_| true));
    assert_eq!(scan.settled_through(), 30);
}

#[tokio::test]
async fn settling_never_passes_a_block_the_chain_has_not_finalized() {
    let chain = Scripted { events: RefCell::new(vec![event(1, 5)]), windows: Cell::new(0), forked: Cell::new(false) };
    let mut scan = Scan::after(0);
    scan.read(&chain, at(30), 10).await.unwrap();
    scan.settle(Some(12), |_| true);
    assert_eq!(scan.settled_through(), 12);
    scan.settle(None, |_| true);
    assert_eq!(scan.settled_through(), 12, "a chain with no final block settles nothing more");
}

#[tokio::test]
async fn the_blocks_past_the_settled_one_are_read_again_so_a_reorganisation_drops_what_it_undid() {
    let chain = Scripted {
        events: RefCell::new(vec![event(1, 5), event(2, 28)]),
        windows: Cell::new(0),
        forked: Cell::new(false),
    };
    let mut scan = Scan::after(0);
    scan.read(&chain, at(30), 10).await.unwrap();
    scan.settle(Some(20), |_| true);
    assert_eq!(scan.settled_through(), 20);
    // The chain reorganises: the event at block 28 is not in the chain any more.
    chain.events.borrow_mut().retain(|event| event.seq != 2);
    scan.read(&chain, at(31), 10).await.unwrap();
    assert_eq!(scan.events().iter().map(|event| event.seq).collect::<Vec<_>>(), Vec::<u64>::new());
}

#[tokio::test]
async fn a_pass_left_unfinished_starts_over_when_the_block_it_read_through_is_no_longer_the_chains() {
    let chain = Scripted { events: RefCell::new(vec![event(1, 5)]), windows: Cell::new(0), forked: Cell::new(false) };
    let mut scan = Scan::after(0);
    let tip = (MAX_WINDOWS_PER_POLL as u64 + 2) * 10;
    scan.read(&chain, at(tip), 10).await.unwrap();
    assert_eq!(scan.events().len(), 1);
    // The chain reorganises under the blocks read, and the event in them is not in the new chain.
    chain.forked.set(true);
    chain.events.borrow_mut().clear();
    scan.read(&chain, at(tip), 10).await.unwrap();
    assert!(scan.events().is_empty(), "what was read of the old chain is dropped: {:?}", scan.events());
    assert_eq!(chain.windows.get(), 2 * MAX_WINDOWS_PER_POLL, "the pass read its blocks again from the start");
}
