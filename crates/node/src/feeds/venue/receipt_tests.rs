//! A venue quote's receipt: the time its book was read, which its wait to its stamp is timed from,
//! carried to the sequencer with it; a repeat sent to refresh a held quote is timed from its send.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use engine_core::types::Millis;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::clock::now_ms;
use crate::feeds::venue::quiet_tests::{SYMBOL, at, emit_one, feed_with_rules, sequenced};
use crate::feeds::venue::quotes::Pending;
use crate::sequencer::Request;

#[tokio::test(start_paused = true)]
async fn a_sequenced_quote_carries_its_books_receipt_and_a_refreshed_repeat_its_send() {
    let (mut feed, mut rx) = feed_with_rules(true);
    // The wall clock `emit` reads moves with the paused monotonic clock, so no wait is real and no
    // pause of the test thread moves either.
    let (wall, started) = (now_ms(), Instant::now());
    feed.wall = Arc::new(move || wall + started.elapsed().as_millis() as Millis);
    // A repeat refreshes 20 ms after the quote it repeats.
    feed.max_age.insert(1, 40);
    let mut buffered = BTreeMap::from([(SYMBOL.to_owned(), Pending::default())]);
    // A new mid whose book was read 7 ms ago goes with that receipt.
    let read = std::time::Instant::now() - Duration::from_millis(7);
    pending(&mut buffered).add(at(100, wall - 10), wall).unwrap();
    pending(&mut buffered).note_received(read);
    assert_eq!(feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap(), None);
    assert_eq!(received(&mut rx), Some(read));
    // A repeat of that mid waits for its refresh, due 10 ms on, and goes timed from its send, not its read.
    pending(&mut buffered).add(at(100, wall), wall).unwrap();
    pending(&mut buffered).note_received(read);
    let wake = feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap().expect("a timer for the repeat");
    assert_eq!(wake - Instant::now(), Duration::from_millis(10), "the refresh falls due 20 ms after the first quote");
    assert_eq!(received(&mut rx), None, "the repeat waits");
    tokio::time::sleep_until(wake).await;
    let released = std::time::Instant::now();
    assert!(feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap().is_none());
    assert!(received(&mut rx).expect("the repeat goes") >= released, "timed from its send");
}

/// The one symbol's pending quote.
fn pending(buffered: &mut BTreeMap<String, Pending>) -> &mut Pending {
    buffered.get_mut(SYMBOL).expect("the symbol")
}

/// The receipt the next sequenced quote carries, if one went.
fn received(rx: &mut mpsc::Receiver<Request>) -> Option<std::time::Instant> {
    match rx.try_recv() {
        Ok(Request::Quote { received, .. }) => Some(received),
        Ok(_) => panic!("expected a price command"),
        Err(_) => None,
    }
}

/// The node holds an idle contract's quotes back; a feed told to send them (`Held::send_idle`, the watcher's) sends
/// them, and holds back what is held for other reasons as before.
#[tokio::test]
async fn a_feed_sends_an_idle_contracts_quotes_only_when_told_to() {
    let (mut feed, mut rx) = feed_with_rules(true);
    feed.idle.insert(SYMBOL.to_owned());
    assert!(feed.is_held(SYMBOL));
    emit_one(&mut feed, at(100, now_ms() - 10)).await;
    assert_eq!(sequenced(&mut rx), None, "the node's feed holds an idle symbol back");

    feed.send_idle = true;
    assert!(!feed.is_held(SYMBOL) && feed.held().is_empty());
    let sent = at(100, now_ms());
    emit_one(&mut feed, sent.clone()).await;
    assert_eq!(sequenced(&mut rx), Some(sent), "the watcher's feed sends it");

    feed.held_back.entry("venue_market_unlisted").or_default().insert(SYMBOL.to_owned());
    assert!(feed.is_held(SYMBOL), "a symbol held for another reason stays held");
}
