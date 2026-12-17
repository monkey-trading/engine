//! The session's `V103` part: knock-outs, while votes govern. Votes adopt a close-spread ceiling for a bull and a
//! bear knock-out market of BTC and list them, each as BTC is listed with one 1 bp margin band, and a last
//! activates the version. A trader buys the bull naming its level, which is the position's guaranteed stop, with
//! its premium and the most it can lose held back; a buy at another level on top, a limit order and a sell with
//! nothing to reduce are refused; a sell of part releases that part. A price gaps through the level, which closes
//! the position at it and charges the premium. The trader buys the bear too, which the engine holds as a short.
//!
//! The session ends frozen, as `V93`'s does, for the carried log's source.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{Event, Reject};
use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::levels::PositionLevels;
use engine_core::market::{MarketSpec, Tier};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};

use crate::common::close_spread::{attest, fund};
use crate::common::levels::order_with;
use crate::common::oco::{accepted, oco, stop};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, scheduled};

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xa3;
/// BTC's bull knock-out market.
const BULL: MarketId = 191;
/// BTC's bear knock-out market.
const BEAR: MarketId = 192;
/// The first of this part's proposal ids.
const PROPOSAL: u64 = 960;

/// Lists the two markets and activates the version by vote; then the trades described above.
pub(crate) fn session(h: &mut Harness) {
    let btc = h.engine.markets()[&BTC].spec.clone();
    let ceiling = h.engine.close_spread_ceilings().expect("V40 adopted a registry")[&BTC];
    let (bull, bear) = (
        knock_out(&btc, BULL, "BTC-USD-BULL", KnockOutDirection::Bull),
        knock_out(&btc, BEAR, "BTC-USD-BEAR", KnockOutDirection::Bear),
    );
    let adopt = |spec: &MarketSpec| AdminCommand::AdoptCloseSpreadCeiling {
        market: spec.id,
        max_close_spread_bps: ceiling,
        effective_at: 0,
        listing: Some(spec.clone()),
    };
    let commands = [
        adopt(&bull),
        adopt(&bear),
        AdminCommand::UpsertMarket(bull),
        AdminCommand::UpsertMarket(bear),
        AdminCommand::ActivateProtocol { version: ProtocolVersion::V103 },
    ];
    for (proposal, command) in (PROPOSAL..).zip(&commands) {
        scheduled(h, proposal, command);
    }
    h.advance(NOTICE_MS);
    // The week's boundaries are caught up a few at a time, ahead of the commands that apply the votes.
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
    for (proposal, command) in (PROPOSAL..).zip(commands) {
        applied(h, proposal, command);
    }
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V103);
    // An activation leaves the rollovers its notice spanned to the next command.
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
    let start = h.engine.markets()[&BTC].mark.expect("BTC has traded");
    h.price(BTC, &start.to_string());

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "1000000");
    let level = away(start, -600);
    let named = PositionLevels {
        take_profit: None,
        stop_loss: Some(level),
        trail: None,
        guaranteed: true,
        premium_tenth_bps: None,
        sequence: None,
    };

    // The bull's buy names its level and holds back its premium and loss; the refusals the rules name leave it as it is.
    let events = order_with(h, &client, BULL, Side::Buy, "0.2", market(start), false, named);
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    assert!(h.engine.knock_out_standing(client.account)[&BULL].margin.is_positive());
    assert_eq!(held(h, &client), Some(named));
    let other = PositionLevels { stop_loss: Some(away(start, -700)), ..named };
    let events = order_with(h, &client, BULL, Side::Buy, "0.1", market(start), false, other);
    assert!(matches!(refusal(&events), Reject::KnockOutUnavailable { .. }), "{events:?}");
    let limit = OrderKind::Limit { price: away(start, -100) };
    let events = order_with(h, &client, BULL, Side::Buy, "0.1", limit, false, named);
    assert!(matches!(refusal(&events), Reject::KnockOutUnavailable { .. }), "{events:?}");
    let events = order_with(h, &client, BEAR, Side::Sell, "0.1", market(start), false, PositionLevels::default());
    assert!(matches!(refusal(&events), Reject::KnockOutUnavailable { .. }), "{events:?}");

    // A sell of half closes that half, which pays nothing; the rest stays held with the level.
    let events = order_with(h, &client, BULL, Side::Sell, "0.1", market(start), false, PositionLevels::default());
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    assert_eq!(held(h, &client), Some(named));

    // A price gapping through the level closes the rest at it and charges the premium.
    let events = h.price(BTC, &away(start, -1000).to_string());
    assert!(
        events.iter().any(
            |event| matches!(event, Event::GuaranteedStopFilled(fill) if fill.level == level && fill.premium.is_positive())
        ),
        "{events:?}"
    );

    // The bear's buy is a short in the underlying's direction, held with its level at the session's end.
    h.price(BTC, &start.to_string());
    let above = PositionLevels { stop_loss: Some(away(start, 600)), ..named };
    let events = order_with(h, &client, BEAR, Side::Buy, "0.2", market(start), false, above);
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    assert!(h.engine.accounts()[&client.account].positions[&BEAR].qty < Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
    // The session ends holding a pair of resting orders, whose link the root binds, as every part's does.
    let now = h.engine.markets()[&BTC].mark.expect("BTC has traded");
    let resting = [
        stop(7, BTC, Side::Buy, "0.1", &away(now, 100).to_string()),
        crate::common::oco::limit(8, BTC, Side::Buy, "0.1", &away(now, -300).to_string()),
    ];
    assert_eq!(accepted(&oco(h, &client, resting)).len(), 2);
    crate::v93::freeze(h);
}

/// The levels `client` holds in the bull market, without the premium rate recorded with them.
fn held(h: &Harness, client: &Client) -> Option<PositionLevels> {
    let levels = h.engine.accounts()[&client.account].levels.get(&BULL)?;
    Some(PositionLevels { premium_tenth_bps: None, ..*levels })
}

/// `btc` as a knock-out market `id` of `direction`: its terms with one 1 bp margin band.
fn knock_out(btc: &MarketSpec, id: MarketId, symbol: &str, direction: KnockOutDirection) -> MarketSpec {
    MarketSpec {
        id,
        symbol: symbol.into(),
        margin_tiers: vec![Tier { up_to: None, bps: 1 }],
        weekend_margin_bps: 0,
        knock_out: Some(KnockOutSpec { direction, underlying: BTC }),
        ..btc.clone()
    }
}

/// The reason `events` refuse the order.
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
