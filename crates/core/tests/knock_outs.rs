//! Knock-outs from `V103`, through `Engine::apply`: a bull or bear market of an underlying whose position is the
//! trader's level as a guaranteed stop, a premium paid only when the level fires and held back meanwhile with the margin
//! the position can lose.

mod common;

use common::f;
use common::knock_out::{BEAR, BULL, balance, funded, price_all, usd};
use common::levels::{guaranteed, levels, open_with, order_with, refused, set, set_event};
use engine_core::Fixed;
use engine_core::command::OrderKind;
use engine_core::event::{Event, Reject};
use engine_core::levels::PositionLevels;
use engine_core::types::Side;

fn unavailable(events: &[Event]) -> bool {
    matches!(refused(events), Reject::KnockOutUnavailable { .. })
}

fn position(h: &common::Harness, c: &common::Client, market: u32) -> Fixed {
    h.engine.accounts()[&c.account].positions.get(&market).map(|p| p.qty).unwrap_or_default()
}

/// The levels `c`'s position in `market` holds, but for their place in sequence (`PositionLevels::sequence`).
fn held(h: &common::Harness, c: &common::Client, market: u32) -> Option<PositionLevels> {
    common::levels::held(h, c, market).map(|levels| PositionLevels { sequence: None, ..levels })
}

#[test]
fn a_buy_of_the_bull_market_opens_a_long_at_the_traders_level_and_holds_back_its_premium_and_loss() {
    let (mut h, a) = funded();
    let before = balance(&h, &a);
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(fill) if fill.side == Side::Buy)), "{events:?}");
    assert_eq!(position(&h, &a, BULL), f("1"));
    assert_eq!(held(&h, &a, BULL), Some(guaranteed("90000")));
    // Nothing is taken from the account's cash: the premium, 2 bp of the notional at the level (90000 * 0.0002), is
    // held back with the most the position can lose, from its entry to its level.
    assert_eq!(balance(&h, &a), before);
    let standing = h.engine.knock_out_standing(a.account)[&BULL];
    assert_eq!((standing.level, standing.premium), (f("90000"), usd("18")));
    assert!(h.engine.withdrawable(a.account) <= balance(&h, &a) - standing.margin - standing.premium);
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_buy_of_the_bear_market_opens_a_short_in_the_underlying_direction() {
    let (mut h, a) = funded();
    let events = open_with(&mut h, &a, BEAR, Side::Buy, "1", "100000", guaranteed("110000"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(fill) if fill.side == Side::Sell)), "{events:?}");
    assert_eq!(position(&h, &a, BEAR), f("-1"));
    assert_eq!(held(&h, &a, BEAR), Some(guaranteed("110000")));
}

#[test]
fn a_sell_reduces_a_knock_out_and_releases_what_it_held_back_pro_rata_then_closes_it_for_nothing() {
    let (mut h, a) = funded();
    open_with(&mut h, &a, BULL, Side::Buy, "2", "100000", guaranteed("90000"));
    let before = balance(&h, &a);
    let standing = h.engine.knock_out_standing(a.account)[&BULL];
    assert_eq!(standing.premium, usd("36"));
    let sell = |h: &mut common::Harness, qty: &str| {
        let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
        order_with(h, &a, BULL, Side::Sell, qty, kind, false, levels(None, None))
    };
    sell(&mut h, "1");
    assert_eq!(position(&h, &a, BULL), f("1"));
    assert_eq!(held(&h, &a, BULL), Some(guaranteed("90000")));
    let half = h.engine.knock_out_standing(a.account)[&BULL];
    assert_eq!((half.premium, half.margin), (usd("18"), standing.margin.div_int(2)));
    sell(&mut h, "1");
    assert_eq!(position(&h, &a, BULL), Fixed::ZERO);
    assert_eq!(held(&h, &a, BULL), None);
    assert!(h.engine.knock_out_standing(a.account).is_empty());
    // The two sales cost their spreads and nothing else: no premium was ever taken.
    assert!(balance(&h, &a) > before - usd("100"), "{} from {}", balance(&h, &a), before);
    assert_eq!(h.engine.markets()[&BULL].guaranteed_notional, Fixed::ZERO);
}

#[test]
fn a_knock_out_market_takes_only_the_orders_its_rules_allow() {
    let (mut h, a) = funded();
    let market = || OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    // A sell with nothing to reduce, a limit order, a buy without its level or without the guarantee flag.
    assert!(unavailable(&order_with(&mut h, &a, BULL, Side::Sell, "1", market(), false, levels(None, None))));
    let limit = OrderKind::Limit { price: f("99000") };
    assert!(unavailable(&order_with(&mut h, &a, BULL, Side::Buy, "1", limit, false, guaranteed("90000"))));
    assert!(unavailable(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", levels(None, None))));
    assert!(unavailable(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", levels(None, Some("90000")))));
    assert!(unavailable(&order_with(&mut h, &a, BULL, Side::Buy, "1", market(), true, guaranteed("90000"))));
    assert_eq!(position(&h, &a, BULL), Fixed::ZERO);
    // An add names the held level, and a sell names none.
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(unavailable(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("91000"))));
    assert!(unavailable(&order_with(&mut h, &a, BULL, Side::Sell, "1", market(), false, guaranteed("90000"))));
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert_eq!(position(&h, &a, BULL), f("2"));
}

#[test]
fn only_the_take_profit_of_a_knock_out_can_be_set_and_its_level_stays() {
    let (mut h, a) = funded();
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    let events = set(&mut h, &a, BULL, levels(Some("110000"), None));
    let kept = set_event(&events);
    assert_eq!((kept.take_profit, kept.stop_loss, kept.guaranteed), (Some(f("110000")), Some(f("90000")), true));
    assert!(unavailable(&set(&mut h, &a, BULL, levels(None, Some("95000")))));
    assert!(unavailable(&set(&mut h, &a, BULL, guaranteed("95000"))));
    assert_eq!(held(&h, &a, BULL).and_then(|l| l.stop_loss), Some(f("90000")));
}

#[test]
fn a_gap_through_the_level_fills_at_the_level_charges_the_premium_and_loses_only_the_margin() {
    let (mut h, a) = funded();
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    let after_open = balance(&h, &a);
    let entry = h.engine.accounts()[&a.account].positions[&BULL].entry;
    let events = h.price(common::BTC, "80000");
    let fill = events.iter().find_map(|e| match e {
        Event::GuaranteedStopFilled(fill) => Some(fill.clone()),
        _ => None,
    });
    let fill = fill.unwrap_or_else(|| panic!("no knock-out: {events:?}"));
    assert_eq!((fill.level, fill.premium), (f("90000"), usd("18")));
    assert_eq!(position(&h, &a, BULL), Fixed::ZERO);
    // It lost what the margin held, its entry less its level, and paid the premium on the position.
    assert_eq!(balance(&h, &a), after_open - (entry - f("90000")) - usd("18"));
}

#[test]
fn a_bear_knock_out_gains_when_the_price_falls_and_closes_at_its_level_when_it_rises() {
    let (mut h, a) = funded();
    open_with(&mut h, &a, BEAR, Side::Buy, "1", "100000", guaranteed("110000"));
    let after_open = balance(&h, &a);
    let entry = h.engine.accounts()[&a.account].positions[&BEAR].entry;
    let events = h.price(common::BTC, "125000");
    assert!(events.iter().any(|e| matches!(e, Event::GuaranteedStopFilled(f) if f.level == self::f("110000"))));
    assert_eq!(balance(&h, &a), after_open - (f("110000") - entry) - usd("22"));
    // And a fresh one closes at a profit when the price falls.
    price_all(&mut h, "100000");
    open_with(&mut h, &a, BEAR, Side::Buy, "1", "100000", guaranteed("110000"));
    h.price(common::BTC, "90000");
    let kind = OrderKind::Market { quoted: f("90000"), max_slippage_bps: None };
    let events = order_with(&mut h, &a, BEAR, Side::Sell, "1", kind, false, levels(None, None));
    let fill = events.iter().find_map(|e| match e {
        Event::Fill(fill) => Some(fill.clone()),
        _ => None,
    });
    let fill = fill.unwrap_or_else(|| panic!("no fill: {events:?}"));
    assert!(fill.realised_pnl > usd("9000"), "{fill:?}");
}

#[test]
fn a_bear_level_beyond_twice_the_price_is_refused() {
    let (mut h, a) = funded();
    assert!(unavailable(&open_with(&mut h, &a, BEAR, Side::Buy, "0.1", "100000", guaranteed("210000"))));
    assert_eq!(position(&h, &a, BEAR), Fixed::ZERO);
}

#[test]
fn the_preview_shows_a_knock_outs_premium_margin_and_level_and_refuses_a_level_too_near() {
    let (h, a) = funded();
    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("90000"))).expect("credited");
    assert_eq!(preview.refused, None, "{preview:?}");
    let shown = preview.knock_out.expect("a knock-out's terms");
    assert_eq!((shown.level, shown.premium), (f("90000"), usd("18")));
    // Its margin is the most it can lose: its fill's price less its level.
    let fill = preview.fill.expect("it prices");
    assert_eq!(shown.margin, fill.price - f("90000"));
    // A bear's buy prices as the underlying's sell does, below the index.
    let bear = h.engine.preview_knock_out(a.account, BEAR, Side::Buy, f("1"), Some(f("110000"))).expect("credited");
    assert!(bear.fill.expect("it prices").price <= f("100000"));
    // A level inside the guaranteed-stop distance is refused, as is a sell with nothing to reduce.
    let near = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("99950"))).expect("credited");
    assert!(near.refused.is_some(), "{near:?}");
    let sell = h.engine.preview_knock_out(a.account, BULL, Side::Sell, f("1"), None).expect("credited");
    assert!(matches!(sell.refused, Some(Reject::KnockOutUnavailable { .. })), "{sell:?}");
}

#[test]
fn knock_outs_count_against_the_guaranteed_stops_cap_of_their_market() {
    use common::guaranteed::SPEC;
    use common::knock_out::funded_with;
    use engine_core::event::GuaranteedStopCapScope;
    use engine_core::guaranteed_stop::GuaranteedStopSpec;
    // A cap of 0.01% of the $50m house cap: $5000 of shortfall, $100k of notional at the level at a 5% budget.
    let (mut h, a) = funded_with(GuaranteedStopSpec { cap_bps: 1, ..SPEC });
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1.2", "100000", guaranteed("90000"));
    assert_eq!(refused(&events), &Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Market });
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert_eq!(h.engine.markets()[&BULL].guaranteed_notional, f("90000"));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_knock_out_listing_is_held_to_its_underlying_and_stays_what_it_was() {
    use common::knock_out::{funded, knock_out_of};
    use engine_core::command::AdminCommand;
    use engine_core::knock_out::KnockOutDirection;
    let (mut h, _) = funded();
    let btc = h.engine.markets()[&common::BTC].spec.clone();
    let rejected = |events: &[Event]| events.iter().any(|e| matches!(e, Event::AdminRejected { .. }));
    // Different price rules, margin bands, or underlying are refused; a new bull listed alike is accepted.
    let mut rules = knock_out_of(&btc, 13, "BTC-USD-BULL2", KnockOutDirection::Bull);
    rules.price_rules.min_sources += 1;
    assert!(rejected(&h.operate(AdminCommand::UpsertMarket(rules))));
    let mut margin = knock_out_of(&btc, 13, "BTC-USD-BULL2", KnockOutDirection::Bull);
    margin.margin_tiers[0].bps = 1_000;
    assert!(rejected(&h.operate(AdminCommand::UpsertMarket(margin))));
    let mut itself = knock_out_of(&btc, 13, "BTC-USD-BULL2", KnockOutDirection::Bull);
    itself.knock_out.as_mut().expect("a knock-out").underlying = 13;
    assert!(rejected(&h.operate(AdminCommand::UpsertMarket(itself))));
    // A listed knock-out cannot turn bear, or become an ordinary market.
    let mut turned = h.engine.markets()[&BULL].spec.clone();
    turned.knock_out.as_mut().expect("a knock-out").direction = KnockOutDirection::Bear;
    assert!(rejected(&h.operate(AdminCommand::UpsertMarket(turned))));
    let mut plain = h.engine.markets()[&BULL].spec.clone();
    plain.knock_out = None;
    assert!(rejected(&h.operate(AdminCommand::UpsertMarket(plain))));
}

#[test]
fn a_market_and_its_knock_outs_are_one_exposure_for_the_house_and_a_bull_and_a_bear_offset() {
    use common::BTC;
    use common::levels::levels;
    let (mut h, a) = funded();
    assert_eq!(h.engine.house_gross_exposure(), Fixed::ZERO);
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, None));
    let underlying = h.engine.house_gross_exposure();
    // A bull's long adds to the underlying's, and a bear's short of the same size takes it off.
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(h.engine.house_gross_exposure() > underlying);
    open_with(&mut h, &a, BEAR, Side::Buy, "2", "100000", guaranteed("110000"));
    assert_eq!(h.engine.house_gross_exposure(), Fixed::ZERO);
}

#[test]
fn a_knock_out_and_its_underlying_read_one_utilisation_and_settle_at_the_same_stress_level() {
    use common::BTC;
    use common::levels::levels;
    let (mut h, a) = funded();
    // Level 1 from a utilisation of 60 bps of the market's cap: 2 BTC is 40 bps of it, and 4 BTC 80.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["params"]["stress_levels"][1]["trigger"] = serde_json::json!({ "utilisation_bps": 60 });
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    price_all(&mut h, "100000");
    let level = |h: &common::Harness, market| h.engine.markets()[&market].stress.level;
    // 2 BTC of the underlying is 40 bps of its cap: every market stays at level 0.
    open_with(&mut h, &a, BTC, Side::Buy, "2", "100000", levels(None, None));
    price_all(&mut h, "100000");
    assert_eq!([BTC, BULL, BEAR].map(|market| level(&h, market)), [0, 0, 0]);
    // 2 BTC of the bull on top is 80 bps of the underlying's cap together, though 40 of each market alone.
    open_with(&mut h, &a, BULL, Side::Buy, "2", "100000", guaranteed("90000"));
    price_all(&mut h, "100000");
    assert_eq!([BTC, BULL, BEAR].map(|market| level(&h, market)), [1, 1, 1]);
}

#[test]
fn one_price_command_reprices_a_market_and_its_knock_outs_together() {
    use common::BTC;
    let (mut h, _) = funded();
    h.price(BTC, "99000");
    let marks = [BTC, BULL, BEAR].map(|market| h.engine.markets()[&market].mark);
    assert_eq!(marks, [Some(f("99000")); 3], "the knock-outs took the underlying's quotes in the same command");
}

#[test]
fn a_preview_refuses_what_an_order_would_and_never_panics() {
    let (h, a) = funded();
    let refused = |market, level: &str| {
        h.engine.preview_knock_out(a.account, market, Side::Buy, f("2"), Some(f(level))).expect("credited").refused
    };
    // A bear's level at the index, and one beyond twice it, a bull's inside the distance, and one past the input bound.
    assert!(refused(BEAR, "100000").is_some() && refused(BEAR, "250000").is_some());
    // A bull inside the tier's floor of the price it opens at.
    assert!(refused(BULL, "96000").is_some());
    assert!(refused(BULL, "99950").is_some());
    assert!(refused(BULL, "100000000000000000000000000000").is_some());
    assert!(refused(BULL, "0").is_some());
    assert_eq!(refused(BEAR, "106000"), None);
}

#[test]
fn an_account_never_credited_is_refused_not_panicked() {
    let (mut h, _) = funded();
    let stranger = common::Client::new(7);
    common::close_spread::attest(&mut h, &stranger);
    let events = open_with(&mut h, &stranger, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(
        matches!(refused(&events), Reject::InsufficientFunds { .. } | Reject::KnockOutUnavailable { .. }),
        "{events:?}"
    );
}

#[test]
fn a_previews_margin_is_its_own_position_and_a_sales_preview_equity_is_what_the_sale_leaves() {
    let (mut h, a) = funded();
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    let bear = h.engine.preview_knock_out(a.account, BEAR, Side::Buy, f("1"), Some(f("110000"))).expect("credited");
    let shown = bear.knock_out.expect("a knock-out's terms");
    assert_eq!(shown.margin, f("110000") - bear.fill.expect("it prices").price, "not the bull's margin too");
    // Selling the whole bull previews the equity it leaves, as the sale then leaves it.
    let sell = h.engine.preview_knock_out(a.account, BULL, Side::Sell, f("1"), None).expect("credited");
    let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    order_with(&mut h, &a, BULL, Side::Sell, "1", kind, false, levels(None, None));
    let (equity, _) = h.engine.equity_and_margin(&h.engine.accounts()[&a.account], None);
    assert_eq!(sell.equity, equity);
}

#[test]
fn the_ladders_quote_for_a_buy_is_checked_at_the_nearest_level_and_declined_when_it_cannot_be_afforded() {
    let (h, a) = funded();
    // 120 units is a $12m notional: its 1 bp band is affordable, the $600k at risk at tier 0's 5% level is not.
    let quote = h.engine.quote(a.account, BULL, Side::Buy, f("120")).expect("it prices");
    assert!(matches!(quote.declined, Some(Reject::InsufficientMargin { .. })), "{quote:?}");
    assert_eq!(h.engine.quote(a.account, BULL, Side::Buy, f("1")).expect("it prices").declined, None);
}

#[test]
fn a_relisting_that_parts_an_underlying_from_its_knock_outs_or_back_is_refused() {
    use common::knock_out::knock_out_of;
    use engine_core::knock_out::KnockOutDirection;
    let (mut h, _) = funded();
    // At V103 a relisting that moves an underlying's shared terms alone, or a dependent's alone, is refused.
    let btc = h.engine.markets()[&common::BTC].spec.clone();
    let loose = engine_core::market::MarketSpec { min_level_distance_bps: Some(31), ..btc.clone() };
    let events = h.operate(engine_core::command::AdminCommand::UpsertMarket(loose));
    assert!(events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
    let alone = knock_out_of(&btc, BULL, "BTC-USD-BULL", KnockOutDirection::Bull);
    let events = h.operate(engine_core::command::AdminCommand::UpsertMarket(engine_core::market::MarketSpec {
        min_level_distance_bps: Some(31),
        ..alone
    }));
    assert!(events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
}

#[test]
fn a_listed_knock_out_market_does_not_trade_before_its_version_is_active() {
    let (mut h, a) = common::knock_out::before_activation();
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(matches!(refused(&events), Reject::InvalidOrder { .. }), "{events:?}");
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", levels(None, None));
    assert!(matches!(refused(&events), Reject::InvalidOrder { .. }), "{events:?}");
    // The underlying trades as ever.
    let events = open_with(&mut h, &a, common::BTC, Side::Buy, "1", "100000", levels(None, None));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
}

#[test]
fn a_notice_for_an_underlying_moves_its_knock_outs_with_it_when_the_relisting_applies() {
    use engine_core::command::AdminCommand;
    use engine_core::operator_bounds::NOTICE_MS;
    let (mut h, _) = funded();
    let btc = h.engine.markets()[&common::BTC].spec.clone();
    let markup = btc.financing.markup_bps + 50;
    let at = h.ts + NOTICE_MS + 1;
    h.operator_admin(AdminCommand::AnnounceMarkup { market: common::BTC, markup_bps: markup, effective_at: at });
    let mut moved = btc.clone();
    moved.financing.markup_bps = markup;
    // Before the notice's time the relisting is refused, and the knock-outs stay with the underlying.
    let events = h.operate(AdminCommand::UpsertMarket(moved.clone()));
    assert!(events.iter().any(|e| matches!(e, Event::AdminRejected { .. })), "{events:?}");
    h.advance_to(at);
    h.operator_admin(AdminCommand::UpsertMarket(moved));
    for market in [common::BTC, BULL, BEAR] {
        assert_eq!(h.engine.markets()[&market].spec.financing.markup_bps, markup, "market {market}");
    }
}

#[test]
fn a_multi_leg_order_and_a_pair_of_resting_orders_refuse_a_knock_out_market_and_change_nothing() {
    use common::batch::{legs, multi_order};
    use common::oco::{limit, oco};
    let (mut h, a) = funded();
    let nonce = h.engine.next_request_nonce(a.account);
    let two = legs(&[(BULL, Side::Buy, "1", "100000"), (common::BTC, Side::Buy, "1", "100000")]);
    let events = h.cmd(multi_order(&h, &a, a.account, nonce, two, false, None));
    assert!(format!("{events:?}").contains("KnockOutUnavailable"), "{events:?}");
    let events = oco(&mut h, &a, [limit(1, BULL, Side::Buy, "1", "99000"), limit(2, BULL, Side::Buy, "1", "98000")]);
    assert!(format!("{events:?}").contains("KnockOutUnavailable"), "{events:?}");
    let acct = &h.engine.accounts()[&a.account];
    assert!(acct.positions.is_empty() && acct.orders.is_empty());
    // The preview of a multi-leg order refuses the same.
    let preview = h.engine.quoter().preview_multi(
        a.account,
        &[(BULL, Side::Buy, f("1")), (common::BTC, Side::Buy, f("1"))],
        false,
    );
    assert!(format!("{:?}", preview.expect("credited").refused).contains("KnockOutUnavailable"));
}

#[test]
fn an_underlyings_reduce_only_and_stress_floor_reach_its_knock_out_markets() {
    use engine_core::command::AdminCommand;
    let (mut h, a) = funded();
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    h.operator_admin(AdminCommand::SetReduceOnly { market: Some(common::BTC), reduce_only: true });
    // BTC-USD takes no new risk, so neither does its bull: a buy is refused and a sell still fills.
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100000", guaranteed("90000"));
    assert!(matches!(refused(&events), Reject::ReduceOnly), "{events:?}");
    let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    let events = order_with(&mut h, &a, BULL, Side::Sell, "1", kind, false, levels(None, None));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    h.operator_admin(AdminCommand::SetReduceOnly { market: Some(common::BTC), reduce_only: false });
    // A stress floor on BTC-USD holds its knock-out markets at that level too.
    h.operator_admin(AdminCommand::SetStressFloor { market: Some(common::BTC), level: 1 });
    price_all(&mut h, "100000");
    assert_eq!([BULL, BEAR].map(|market| h.engine.markets()[&market].stress.level), [1, 1]);
}

#[test]
fn a_refused_price_is_logged_once_for_the_underlying_and_none_may_name_a_knock_out_market() {
    use common::stress::quote;
    use engine_core::command::Command;
    let (mut h, _) = funded();
    let rejections = |events: &[Event]| events.iter().filter(|e| matches!(e, Event::PricesRejected { .. })).count();
    let events = h.cmd(Command::Prices { market: common::BTC, quotes: vec![quote("venue0", "0", h.ts)] });
    assert_eq!(rejections(&events), 1, "{events:?}");
    let events = h.cmd(Command::Prices { market: BULL, quotes: vec![quote("venue0", "100000", h.ts)] });
    assert_eq!(rejections(&events), 1, "{events:?}");
}

#[test]
fn a_knock_out_listed_before_its_version_takes_its_underlyings_roll_when_the_version_activates() {
    use common::knock_out::{FUT, FUT_BULL, ROLL_AFTER_MS, before_activation};
    use engine_core::command::{AdminCommand, Command};
    use engine_core::price::SourceQuote;
    let (mut h, _) = before_activation();
    let prices = |h: &common::Harness, contract: &str, mids: [&str; 2]| Command::Prices {
        market: FUT,
        quotes: mids
            .iter()
            .enumerate()
            .map(|(i, mid)| SourceQuote {
                contract: Some(contract.into()),
                ..common::quote(&format!("venue{i}"), mid, h.ts)
            })
            .collect(),
    };
    let quoted = prices(&h, "ESZ6", ["6000", "6001"]);
    h.cmd(quoted);
    h.advance_to(h.ts + ROLL_AFTER_MS);
    let quoted = prices(&h, "ESZ6", ["6000", "6001"]);
    h.cmd(quoted);
    let quoted = prices(&h, "ESH7", ["6040", "6041"]);
    let events = h.cmd(quoted);
    assert!(events.iter().any(|e| matches!(e, Event::MarketRolled { .. })), "{events:?}");
    let rolled = h.engine.markets()[&FUT].futures.clone();
    assert_ne!(h.engine.markets()[&FUT_BULL].futures, rolled, "the knock-out never saw the roll");
    h.admin(AdminCommand::ActivateProtocol { version: engine_core::protocol::ProtocolVersion::V103 });
    assert_eq!(h.engine.markets()[&FUT_BULL].futures, rolled);
    // And one price command now prices both with the one adjustment.
    let quoted = prices(&h, "ESH7", ["6050", "6051"]);
    h.cmd(quoted);
    let mid = |market| h.engine.markets()[&market].index(h.ts).map(|index| index.mid);
    assert_eq!(mid(FUT), mid(FUT_BULL));
}

#[test]
fn a_split_scheduled_on_a_share_and_its_knock_out_scales_the_knock_outs_level_and_keeps_its_guarantee() {
    use common::knock_out::SHARE_BULL;
    use engine_core::command::AdminCommand;
    use engine_core::corporate::{Adjustment, CorporateAction};
    let (mut h, a) = funded();
    h.price(common::AAPL, "80");
    open_with(&mut h, &a, SHARE_BULL, Side::Buy, "3", "80", guaranteed("70"));
    let split = |id: &str, market| CorporateAction {
        id: id.into(),
        market,
        previous_close: common::ny(2026, 10, 28, 16, 0),
        ex_open: common::ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    for (id, market) in [("share", common::AAPL), ("knock-out", SHARE_BULL)] {
        assert!(h.operate(AdminCommand::ScheduleCorporateAction(split(id, market))).contains(&Event::AdminApplied));
    }
    h.advance_to(common::ny(2026, 10, 29, 9, 30));
    h.price(common::AAPL, "106.666666667");
    // The level scales by 4/3, rounded down as a sell stop is, and stays guaranteed over the 2.25 left.
    assert_eq!(held(&h, &a, SHARE_BULL), Some(guaranteed("93.333333333")));
    assert_eq!(position(&h, &a, SHARE_BULL), f("2.25"));
    assert!(h.engine.guaranteed_notional_matches());
    assert_eq!(h.engine.knock_out_standing(a.account)[&SHARE_BULL].level, f("93.333333333"));
}
