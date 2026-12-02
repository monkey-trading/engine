//! A fill the engine books while it walks a boundary (a rollover, a weekend gap, a corporate action) is timed at
//! the boundary, as the engine times its markout, not at the stamp of the command that walks it.

use engine_core::command::{Command, OrderKind, OrderRequest};
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::types::Side;
use engine_core::{Fixed, index_markout_bps};
use serde_json::Value;

use super::support::*;
use super::*;

/// A log in which A's resting sell limit fills at the daily rollover, in the catch-up of a tick stamped 3 s after
/// it, and the index is set 6 s and 9 s after the rollover. Returns the log's path and the rollover's time.
fn rollover_fill(name: &str) -> (PathBuf, Millis) {
    let mut s = Session::new();
    let rollover = s.engine.next_rollover().expect("the dev genesis schedules a rollover");
    let quote = |source: &str, mid: i64, ts: Millis| SourceQuote {
        source: source.into(),
        mid: Fixed::from_int(mid),
        ts,
        contract: None,
    };
    // Three venues quote BTC within 10 bp of each other, so no stress level rises, and a sell limit above the index
    // less its spread rests.
    let start = rollover - 1_200;
    let quotes = vec![quote("a", 99_960, start), quote("b", 100_000, start), quote("c", 100_040, start)];
    s.apply(start, Command::Prices { market: BTC, quotes });
    let order = OrderRequest {
        account: A,
        client_id: 1,
        market: BTC,
        side: Side::Sell,
        qty: "0.1".parse().unwrap(),
        kind: OrderKind::Limit { price: Fixed::from_int(99_990) },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let events = s.apply(start, Command::PlaceOrder(order));
    assert!(matches!(events[..], [Event::OrderAccepted { .. }]), "{events:?}");
    // The lowest venue's quote ages out before the rollover, which leaves 100,020 there: past the limit and its spread.
    let quotes = vec![quote("b", 100_000, start + 500), quote("c", 100_040, start + 500)];
    s.apply(start + 500, Command::Prices { market: BTC, quotes });
    let events = s.apply(rollover + 3 * SECOND, Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    // 100,100 at the first price past the engine's 5 s, which falls due at 5 s after the rollover, and 100,300 at
    // the next, which 5 s after the tick's stamp would reach.
    s.price(BTC, rollover + 6 * SECOND, 100_100);
    s.price(BTC, rollover + 9 * SECOND, 100_300);
    (s.write(name), rollover)
}

fn sell_leg(path: &Path, published: Millis) -> Value {
    let window = Window::new(published, NonZeroU32::new(24).unwrap()).unwrap();
    serde_json::to_value(build(path, &[leg("BTC-USD:sell")], window).unwrap()).unwrap()
}

#[test]
fn a_fill_booked_at_a_boundary_is_marked_from_the_boundary() {
    let (path, rollover) = rollover_fill("flow-report-boundary-horizon");
    let report = sell_leg(&path, rollover - HOUR);
    let row = &report["legs"][0]["after"]["fills"][0];
    assert_eq!(row["ts_ms"], rollover, "{row}");
    // 5 s after the boundary is 100,100; the tick's stamp would reach 100,300.
    let index: Fixed = row["index"].as_str().unwrap().parse().unwrap();
    let expected = index_markout_bps(Side::Sell, index, Fixed::from_int(100_100));
    assert_eq!(markouts(row)[0], expected.to_string(), "{row}");
}

#[test]
fn a_fill_booked_before_publication_in_a_catch_up_after_it_is_in_the_baseline() {
    let (path, rollover) = rollover_fill("flow-report-boundary-period");
    // The rollover is 1 s before publication, which the tick that walks it, 3 s after the rollover, follows.
    let report = sell_leg(&path, rollover + SECOND);
    let leg = &report["legs"][0];
    assert_eq!((leg["baseline"]["fill_count"].as_u64(), leg["after"]["fill_count"].as_u64()), (Some(1), Some(0)));
}
