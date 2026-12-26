//! A held head a member's mark overtakes between the poster's turn read and its post (`BlockBeforeMark`): signed
//! again over the newer block and posted a pause later, within its retries, and never past the gate.

use super::*;
use crate::log_heads::marks::{MARK_RETRIES, MARK_RETRY_PAUSE};

/// The race: a member's `Witness` lands in the block after the one the poster read, so the chain refuses the held
/// head bound to that block. The poster reads the turn again and posts the same head over the newer block a pause
/// after the refusal, not a pace after it, and the signed stream carries the head that landed.
#[tokio::test(start_paused = true)]
async fn a_held_head_a_mark_overtook_goes_out_again_over_the_newer_block_at_once() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(1);
    tokio::time::sleep(Duration::from_secs(25)).await;
    let attempts = chain.v2_attempts();
    assert_eq!(attempts.len(), 3, "the live head, the refused held head and its retry");
    assert_eq!(attempts[2] - attempts[1], MARK_RETRY_PAUSE, "a pause after the refusal, not a pace");
    let held: Vec<_> = chain.posts_v2().into_iter().skip(1).map(|(_, head)| head).collect();
    assert_eq!(held.len(), 1, "{held:?}");
    let landed = held[0];
    assert_eq!((landed.head, landed.hold, landed.block_number), (at(4), Hold::TimeHalt, 111), "the marked block");
    assert_eq!(landed.parent, Some(at(4)), "the same head, repeating the one it extends");
    assert_eq!(drive.signed.borrow().as_ref().map(|signed| signed.head), Some(landed), "the stream carries it");
    drive.stop().await;
}

/// A mark that overtakes every post: the poster tries the head `MARK_RETRIES` more times, each over the block the
/// last witness marked, then leaves it to the next head, which goes out at its pace.
#[tokio::test(start_paused = true)]
async fn a_mark_that_overtakes_every_retry_leaves_the_head_to_the_next_one_at_its_pace() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(MARK_RETRIES + 1);
    tokio::time::sleep(Duration::from_secs(45)).await;
    let attempts = chain.v2_attempts();
    assert_eq!(attempts.len(), MARK_RETRIES + 3, "the live head, the refused tries and the next head");
    let refused = &attempts[1..=MARK_RETRIES + 1];
    assert!(refused.windows(2).all(|pair| pair[1] - pair[0] == MARK_RETRY_PAUSE), "{refused:?}");
    assert!(attempts[MARK_RETRIES + 2] - attempts[MARK_RETRIES + 1] >= Duration::from_secs(20), "at the pace");
    let held: Vec<_> = chain.posts_v2().into_iter().skip(1).map(|(_, head)| head).collect();
    assert_eq!(held.len(), 1, "{held:?}");
    let block = 110 + u64::try_from(MARK_RETRIES).unwrap() + 1;
    assert_eq!((held[0].head, held[0].block_number), (at(4), block), "over the block the last witness marked");
    drive.stop().await;
}

/// A turn read whose agreed block still trails the mark gives no newer block: it uses a try and sends nothing, and
/// the first read past the mark posts the head.
#[tokio::test(start_paused = true)]
async fn a_read_that_trails_the_mark_uses_a_try_and_a_later_read_posts_the_head() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(1);
    chain.trail_turn_reads_after_witnesses(2);
    tokio::time::sleep(Duration::from_secs(25)).await;
    let attempts = chain.v2_attempts();
    assert_eq!(attempts.len(), 3, "the live head, the refused held head and the try after two trailing reads");
    assert_eq!(attempts[2] - attempts[1], MARK_RETRY_PAUSE * 3, "a try for each read");
    let (_, landed) = *chain.posts_v2().last().expect("the held head landed");
    assert_eq!((landed.head, landed.block_number), (at(4), 111));
    drive.stop().await;
}

/// Only a refusal for a later mark is tried again at once: any other waits for the next head, though a newer block
/// is there to bind.
#[tokio::test(start_paused = true)]
async fn another_refusal_of_a_held_head_waits_for_the_next_head() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.fail_v2_posts();
    refused(&chain).await;
    chain.change_turn(|turn| turn.block_number = 111);
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert_eq!(chain.v2_attempts().len(), 2, "the live head and the refused held head");
    drive.stop().await;
}

/// A live head binds no block, so a refusal naming the mark is no race to win: it waits for the next head.
#[tokio::test(start_paused = true)]
async fn a_live_head_refused_for_a_mark_waits_for_the_next_head() {
    let chain = FakeChain::new(None);
    chain.name_turn(turn(GENERATION));
    chain.refuse_v2_posts_with("execution reverted: custom error 0x8603c52f: BlockBeforeMark(0, 90)");
    let drive = spawn(chain.clone(), Some((RELEASE, GENERATION)));
    drive.release(4);
    drive.confirm(4, 0xc1);
    tokio::time::sleep(Duration::from_secs(25)).await;
    assert_eq!(chain.v2_attempts().len(), 1, "the refused live head alone");
    drive.stop().await;
}

/// A confirmation that moves the head during the pause ends the retries: the newer head goes at its pace, once the
/// poster's loop has recorded it as an anchor.
#[tokio::test(start_paused = true)]
async fn a_head_that_moves_after_the_refusal_goes_at_its_pace() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(1);
    refused(&chain).await;
    drive.release(5);
    drive.confirm(5, 0xc1);
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert_eq!(chain.v2_attempts().len(), 2, "no retry of a head that moved");
    assert_eq!(drive.signed.borrow().as_ref().map(|signed| signed.head.head), Some(at(4)), "nor a newer one signed");
    tokio::time::sleep(Duration::from_secs(20)).await;
    let (_, next) = *chain.posts_v2().last().expect("the next head");
    assert_eq!((next.head, next.block_number), (at(5), 111), "the moved head at its pace");
    drive.stop().await;
}

/// A turn read that fails after the refusal ends the retries, and the next head goes at its pace.
#[tokio::test(start_paused = true)]
async fn a_failed_read_after_the_refusal_leaves_the_head_to_the_next_one() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(1);
    refused(&chain).await;
    chain.fail_next_turn_reads(1);
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert_eq!(chain.v2_attempts().len(), 2, "no retry without a read");
    drive.stop().await;
}

/// A fence that falls between the refusal and its retry signs nothing more: the gate is checked again before each.
#[tokio::test(start_paused = true)]
async fn the_fence_stops_a_retry() {
    let (chain, drive) = held_after_a_live_head().await;
    chain.witness_before_next_v2_posts(1);
    refused(&chain).await;
    drive.gate.fence(true);
    let streamed = drive.signed.borrow().as_ref().map(|signed| signed.head);
    tokio::time::sleep(Duration::from_secs(25)).await;
    assert_eq!(chain.v2_attempts().len(), 2, "no retry past the fence");
    assert_eq!(drive.signed.borrow().as_ref().map(|signed| signed.head), streamed, "nor a head on the stream");
    drive.stop().await;
}

/// A poster whose live head at seq 4 landed, then held by a trusted-time halt with its turn read at block 110.
async fn held_after_a_live_head() -> (FakeChain, Drive) {
    let chain = FakeChain::new(None);
    chain.name_turn(turn(GENERATION));
    let drive = spawn(chain.clone(), Some((RELEASE, GENERATION)));
    drive.release(4);
    drive.confirm(4, 0xc1);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(chain.posts_v2().len(), 1, "the live head");
    drive.hold.send_replace(Hold::TimeHalt);
    chain.change_turn(|turn| turn.block_number = 110);
    (chain, drive)
}

/// Waits until the held head after the live one has been sent, within the pause before any retry.
async fn refused(chain: &FakeChain) {
    while chain.v2_attempts().len() < 2 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
