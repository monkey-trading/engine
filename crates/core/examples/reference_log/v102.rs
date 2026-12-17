//! The session's `V102` part: a guaranteed stop's maximum distance and stress multiples. A vote activates the
//! version, and a second names BTC's maximum distance, a premium slope and multiples of its minimum distance at stress levels 1
//! and 2, which become its launch values; a third naming a maximum past twice that is refused. A guaranteed stop
//! beyond the maximum distance is refused on an order and on a levels request, and one 5% away is taken. A fast move up
//! takes BTC to a stress level, and a stop nearer than the level's multiple of the minimum distance is refused
//! while one beyond it is taken.
//!
//! The session ends frozen, as `V93`'s does, for the carried log's source.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{Event, Reject};
use engine_core::governance::VotedChange;
use engine_core::guaranteed_stop::{GuaranteedStopSpec, StressMultiples};
use engine_core::levels::PositionLevels;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::levels::{closing_price, order_with, set};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xb1;
/// This part's first proposal id; the two that follow use the next ids.
const PROPOSAL: u64 = 950;
/// BTC's maximum distance: 10% of the closing price.
const MAX_DISTANCE_BPS: i64 = 1_000;
/// BTC's premium slope: 0.2 bp of premium for each bp of distance beyond the minimum.
const SLOPE_MILLI: i64 = 2_000;
/// BTC's multiples of its 100 bp minimum distance at stress levels 1 and 2: 3 and 5 times.
const MULTIPLES: StressMultiples = StressMultiples { level_1_bps: 30_000, level_2_bps: 50_000 };

/// Activates the version and names the distances by vote; then the refusals and stops described above.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let launch = h.engine.markets()[&BTC].spec.guaranteed_stop.expect("the V97 part named BTC's spec");
    assert_eq!((launch.max_distance_bps, launch.stress_multiples), (None, None));
    let named = GuaranteedStopSpec {
        max_distance_bps: Some(MAX_DISTANCE_BPS),
        stress_multiples: Some(MULTIPLES),
        premium_slope_milli: Some(SLOPE_MILLI),
        ..launch
    };
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V102 };
    let listing = AdminCommand::UpsertMarket(spec_of(h, named));
    for (proposal, command) in [(PROPOSAL, &activation), (PROPOSAL + 1, &listing)] {
        scheduled(h, proposal, command);
    }
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V102);
    // An activation leaves the rollovers its notice spanned to the next command.
    settle(h);
    applied(h, PROPOSAL + 1, listing);
    let launch_spec = h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop;
    assert_eq!(
        launch_spec.map(|spec| (spec.max_distance_bps, spec.stress_multiples)),
        Some((named.max_distance_bps, named.stress_multiples))
    );

    // A maximum past twice the launch value is refused when the vote applies.
    let past = AdminCommand::UpsertMarket(spec_of(
        h,
        GuaranteedStopSpec { max_distance_bps: Some(2 * MAX_DISTANCE_BPS + 1), ..named },
    ));
    scheduled(h, PROPOSAL + 2, &past);
    h.advance(NOTICE_MS);
    settle(h);
    let events = h.cmd(Command::ApplyProposal(Box::new(VotedChange { proposal: PROPOSAL + 2, command: past })));
    assert!(matches!(events.last(), Some(Event::AdminRejected { .. })), "{events:?}");

    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "1000000");

    // A guaranteed stop beyond the maximum distance is refused on an order, and one at 5% is taken.
    let stop = |bps: i64, guaranteed| PositionLevels {
        take_profit: None,
        stop_loss: Some(away(start, -bps)),
        trail: None,
        guaranteed,
        premium_tenth_bps: None,
        sequence: None,
    };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", market(start), false, stop(MAX_DISTANCE_BPS + 50, true));
    assert!(
        matches!(refusal(&events), Reject::GuaranteedStopTooFar { max_distance_bps: MAX_DISTANCE_BPS, .. }),
        "{events:?}"
    );
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", market(start), false, stop(500, true));
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    let held = h.engine.accounts()[&client.account].levels.get(&BTC).copied().expect("the stop is held");
    // Its premium rate was set with it: the spec's base plus the slope on the distance beyond the minimum.
    assert!(held.premium_tenth_bps.is_some_and(|rate| rate > launch.premium_tenth_bps), "{held:?}");

    // A levels request moving it beyond the maximum is refused, and the stop stays.
    let reference = closing_price(h, &client, BTC);
    let beyond = PositionLevels { stop_loss: Some(reference - reference.mul_bps(MAX_DISTANCE_BPS + 50)), ..held };
    let events = set(h, &client, BTC, beyond);
    assert!(matches!(refusal(&events), Reject::GuaranteedStopTooFar { .. }), "{events:?}");
    assert_eq!(h.engine.accounts()[&client.account].levels.get(&BTC), Some(&held));

    // A fast move up of 2.5% takes BTC to stress level 1 or 2, whose minimum distance is 3 or 5 times 100 bp: a
    // stop 250 bp away is refused, the stop set before keeps its place, and one 600 bp away is taken.
    h.price(BTC, &away(start, 250).to_string());
    let level = h.engine.markets()[&BTC].stress.level;
    assert!((1..=2).contains(&level), "{level}");
    let minimum = [100, 300, 500][level];
    let reference = closing_price(h, &client, BTC);
    let at = |bps: i64| PositionLevels { stop_loss: Some(reference - reference.mul_bps(bps)), ..held };
    let events = set(h, &client, BTC, at(250));
    assert!(
        matches!(refusal(&events), Reject::GuaranteedStopTooClose { min_distance_bps, .. } if *min_distance_bps == minimum),
        "{events:?}"
    );
    assert_eq!(h.engine.accounts()[&client.account].levels.get(&BTC), Some(&held));
    let events = set(h, &client, BTC, at(600));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelsSet { .. })), "{events:?}");
    // Its rate is the base plus the slope on the 600 bp less the level's minimum distance.
    let rate = launch.premium_tenth_bps + SLOPE_MILLI * (600 - minimum) / 1_000;
    let expected = PositionLevels { premium_tenth_bps: Some(rate), ..at(600) };
    assert_eq!(h.engine.accounts()[&client.account].levels.get(&BTC), Some(&expected));
    assert!(h.engine.guaranteed_notional_matches());
    crate::v93::freeze(h);
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}

/// BTC's listing as it stands, naming `spec`.
fn spec_of(h: &Harness, spec: GuaranteedStopSpec) -> MarketSpec {
    MarketSpec { guaranteed_stop: Some(spec), ..h.engine.markets()[&BTC].spec.clone() }
}

/// The reason `events` refuse the order or request.
fn refusal(events: &[Event]) -> &Reject {
    match events {
        [Event::OrderRejected { reason, .. }] => reason,
        other => panic!("not refused: {other:?}"),
    }
}

/// `price` moved `bps` either way.
fn away(price: Fixed, bps: i64) -> Fixed {
    price + price.mul_bps(bps)
}

/// A market order quoting `price`.
fn market(price: Fixed) -> OrderKind {
    OrderKind::Market { quoted: price, max_slippage_bps: None }
}
