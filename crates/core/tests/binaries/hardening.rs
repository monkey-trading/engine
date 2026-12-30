//! What the review of binaries found: bets and bad debt, the caps against a hedge unwound, a daily and a weekly
//! expiring together, a model frozen at listing, reduce-only on an underlying, notices for a binary, and an id taken.

use super::settlement::{expiry_of, straddling};
use super::trading::{balance, buy, f, filled, market_ready, refusal, sell};
use super::*;
use chrono::{TimeZone, Utc};
use common::close_spread::{attest, fund, trade};
use common::levels::order_with;
use engine_core::binary::{BINARY_ID_BASE, BinaryExpiry, BinaryUnderlying};
use engine_core::command::OrderKind;
use engine_core::event::Reject;
use engine_core::levels::PositionLevels;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::types::Side;

pub(super) fn rejected(events: &[Event], reason: &str) {
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(reason))),
        "wanted a refusal naming {reason:?}: {events:?}"
    );
}

/// A client with a BTC long and cash spent on contracts that a gap in BTC turns into debt, the long closed out at the
/// price: returns the events of the gap.
fn debtor(h: &mut Harness, market: MarketId, contracts: &str) -> (Client, Vec<Event>) {
    let client = Client { expires_at: h.ts + 3_600_000, ..Client::new(0x41) };
    attest(h, &client);
    fund(h, &client, "100000");
    // A long of 5 BTC holds 50,000 of margin, which leaves 50,000 for contracts.
    trade(h, &client, BTC, Side::Buy, "5", "100000");
    assert!(buy_events(h, &client, market, contracts), "the contracts were bought");
    let events = h.price(BTC, "60000");
    (client, events)
}

fn buy_events(h: &mut Harness, client: &Client, market: MarketId, qty: &str) -> bool {
    let ask = h.engine.binary_quote(market).expect("quoted").ask;
    trade(h, client, market, Side::Buy, qty, &ask.to_string()).iter().any(|e| matches!(e, Event::BinaryFilled(_)))
}

#[test]
fn a_close_out_sells_an_accounts_bets_back_before_it_writes_a_debt_off() {
    let (mut h, _, market) = market_ready();
    // Yes contracts at a strike below the index are worth about their whole price when BTC holds, and a gap down in
    // BTC closes the long out at a loss past the account's cash.
    let (below, _) = straddling(&h);
    let (client, events) = debtor(&mut h, below, "60000");
    let sold = events.iter().position(|e| matches!(e, Event::BinaryFilled(f) if f.account == client.account));
    let debt = events.iter().position(|e| matches!(e, Event::BadDebt { account, .. } if *account == client.account));
    assert!(sold.is_some(), "the bets were sold back: {events:?}");
    if let Some(debt) = debt {
        assert!(sold.unwrap() < debt, "sold back before the write-off: {events:?}");
    }
    let acct = &h.engine.accounts()[&client.account];
    assert!(acct.binaries.is_empty() && acct.positions.is_empty() && !acct.balance.is_negative());
    let _ = market;
}

#[test]
fn a_bet_inside_its_cut_off_waits_for_settlement_whose_payout_pays_the_debt_first() {
    let (mut h, _, _) = market_ready();
    let (_, above) = straddling(&h);
    // No contracts above the index are all but certain to pay, and they cannot be sold once the cut-off has begun.
    let expiry = expiry_of(&h, above);
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(0x44) };
    attest(&mut h, &client);
    fund(&mut h, &client, "100000");
    trade(&mut h, &client, BTC, Side::Buy, "5", "100000");
    let bid = h.engine.binary_quote(above).unwrap().bid;
    let events = trade(&mut h, &client, above, Side::Sell, "55000", &bid.to_string());
    assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    h.advance_to(expiry - 40 * 60_000);
    let events = h.price(BTC, "60000");
    assert!(
        !events.iter().any(|e| matches!(e, Event::BinaryFilled(_))),
        "nothing sells inside the cut-off: {events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, Event::BadDebt { .. })), "no write-off while a bet is held: {events:?}");
    let acct = &h.engine.accounts()[&client.account];
    assert!(acct.balance.is_negative() && !acct.binaries.is_empty());
    let debt = acct.balance;
    // The window settles at 60000, below the strike, so the no side pays 1 each and the debt is paid out of it.
    let (_, rows) = super::settlement::through_the_window(&mut h, expiry, "60000");
    let paid: Fixed = rows.iter().filter(|row| row.account == client.account).map(|row| row.payout).sum();
    assert_eq!(paid, f("55000"));
    let after = balance(&h, &client);
    assert_eq!(
        after,
        (debt + paid).max(Fixed::ZERO),
        "the payout paid the debt first and any debt left was written off"
    );
    h.assert_conserved(Fixed::ZERO);
}

#[test]
fn a_hedge_built_and_unwound_cannot_leave_the_house_past_a_cap() {
    // A strike may lose 5,000 on either side: ten tenths of a bp of a $100m house is $10,000, here a tenth less.
    let mut config = params();
    for underlying in &mut config.underlyings {
        for expiry in &mut underlying.expiries {
            expiry.max_strike_payout_tenth_bps = 5;
        }
    }
    let (mut h, client) = launched(config);
    set_level(&mut h, LEVEL);
    let (below, _) = straddling(&h);
    let hedger = Client { expires_at: h.ts + 3_600_000, ..Client::new(0x43) };
    attest(&mut h, &hedger);
    fund(&mut h, &hedger, "100000");
    assert!(buy_events(&mut h, &client, below, "9000"));
    // The no side is hedged by the yes side, but each side is held to its own premiums: 14000 no is refused although
    // the pooled premiums would cover it.
    let bid = h.engine.binary_quote(below).unwrap().bid;
    let refused = trade(&mut h, &hedger, below, Side::Sell, "14000", &bid.to_string());
    assert!(refusal(&refused).contains("capital"), "{refused:?}");
    let hedge = trade(&mut h, &hedger, below, Side::Sell, "7000", &bid.to_string());
    assert!(hedge.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{hedge:?}");
    // Unwinding the hedge is never refused, and leaves the other side inside its cap.
    let events = sell(&mut h, &client, below, "9000");
    assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
    let book = h.engine.markets()[&below].clone();
    let no = -book.client_cost;
    assert!(no - book.binary_no_paid <= f("5000"), "{} against 5000", no - book.binary_no_paid);
}

#[test]
fn a_daily_and_a_weekly_expiring_together_have_caps_and_windows_of_their_own() {
    // Thursday 2026-10-29 07:30 UTC, past the daily's cut-off: both the next daily and the next weekly expire Friday at 08:00.
    let mut config = params();
    for underlying in &mut config.underlyings {
        for expiry in &mut underlying.expiries {
            if expiry.kind == ExpiryKind::Daily {
                expiry.max_expiry_payout_tenth_bps = 3;
            }
        }
    }
    let (mut h, client) = launched(config);
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 29, 7, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let friday = Utc.with_ymd_and_hms(2026, 10, 30, 8, 0, 0).unwrap().timestamp_millis();
    let at = |kind| {
        let ids = ladder(&h, kind);
        ids.into_iter().filter(|id| expiry_of(&h, *id) == friday).collect::<Vec<_>>()
    };
    let (dailies, weeklies) = (at(ExpiryKind::Daily), at(ExpiryKind::Weekly));
    assert!(!dailies.is_empty() && !weeklies.is_empty(), "both kinds expire Friday 08:00");
    let spot = h.engine.markets()[&BTC].mark.unwrap();
    let below = |ids: &[MarketId]| {
        *ids.iter()
            .rev()
            .find(|id| h.engine.markets()[*id].spec.binary.as_ref().unwrap().strike < spot)
            .expect("a strike below the index")
    };
    let (daily, weekly) = (below(&dailies), below(&weeklies));
    // A large weekly bet leaves a daily's own cap untouched: the daily still takes what its own cap allows.
    assert!(buy_events(&mut h, &client, weekly, "20000"));
    assert!(buy_events(&mut h, &client, daily, "10000"));
    let events = buy(&mut h, &client, daily, "30000");
    assert!(refusal(&events).contains("expiry"), "the daily's own cap still binds: {events:?}");
    // Both settle on the same tick, each its own.
    let (events, _) = super::settlement::through_the_window(&mut h, friday, "100000");
    let settled = |id: MarketId| events.iter().any(|e| matches!(e, Event::BinarySettled(s) if s.market == id));
    assert!(settled(daily) && settled(weekly));
}

#[test]
fn a_series_listed_before_a_change_of_the_parameters_keeps_the_model_it_was_listed_with() {
    let (mut h, _) = launched(params());
    let day =
        |d: u32, hour: u32, minute: u32| Utc.with_ymd_and_hms(2026, 10, d, hour, minute, 0).unwrap().timestamp_millis();
    // Wednesday: the notice naming a tick of 20 bps is given, to take effect the Wednesday after.
    h.advance_to(day(28, 9, 0));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let wide = BinaryParams { price_tick_bps: 20, ..params() };
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(wide.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    // Friday after the cut-off the weekly of the Friday after lists, which spans the notice's time.
    h.advance_to(day(30, 7, 20));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let weekly = *ladder(&h, ExpiryKind::Weekly)
        .iter()
        .find(|id| expiry_of(&h, **id) > day(31, 0, 0))
        .expect("the next weekly lists");
    h.advance_to(at);
    h.price(BTC, "100000");
    h.operator_admin(AdminCommand::SetParams(ProtocolParams {
        binaries: Some(wide).into(),
        ..h.engine.params().unwrap().clone()
    }));
    set_level(&mut h, LEVEL);
    h.price(BTC, "100001");
    let tick = f("0.001");
    // It still quotes in ticks of 10 bps, some strike's ask an odd one, while what lists now quotes in 20.
    let asks = |ids: &[MarketId]| {
        ids.iter()
            .filter_map(|id| h.engine.binary_quote(*id).ok())
            .map(|q| q.ask.raw() / tick.raw())
            .collect::<Vec<_>>()
    };
    let odd_old = ladder(&h, ExpiryKind::Weekly)
        .into_iter()
        .filter(|id| expiry_of(&h, *id) == expiry_of(&h, weekly))
        .collect::<Vec<_>>();
    assert!(asks(&odd_old).iter().any(|k| k % 2 == 1), "the weekly keeps its tick of 10 bps: {:?}", asks(&odd_old));
    let fresh: Vec<MarketId> = ladder(&h, ExpiryKind::Daily).into_iter().filter(|id| *id > weekly).collect();
    assert!(
        !fresh.is_empty() && asks(&fresh).iter().all(|k| k % 2 == 0),
        "a daily listed since quotes in 20: {:?}",
        asks(&fresh)
    );
}

#[test]
fn reduce_only_on_an_underlying_stops_new_bets_on_its_binaries_but_not_their_sale() {
    let (mut h, client, market) = market_ready();
    buy(&mut h, &client, market, "10");
    h.operator_admin(AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true });
    assert!(refusal(&buy(&mut h, &client, market, "1")).contains("reduction"));
    assert!(sell(&mut h, &client, market, "10").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
}

#[test]
fn a_notice_for_a_binary_is_refused_and_so_is_an_order_that_is_not_a_market_order() {
    let (mut h, client, market) = market_ready();
    let notice =
        h.operate(AdminCommand::AnnounceListing { market, notice: ListingNotice::markup(10, h.ts + NOTICE_MS) });
    rejected(&notice, "lists binaries itself");
    let markup = h.operate(AdminCommand::AnnounceMarkup { market, markup_bps: 10, effective_at: h.ts + NOTICE_MS });
    rejected(&markup, "lists binaries itself");
    let ask = h.engine.binary_quote(market).unwrap().ask;
    for kind in [OrderKind::Limit { price: ask }, OrderKind::Stop { price: ask }] {
        let events = order_with(&mut h, &client, market, Side::Buy, "1", kind, false, PositionLevels::default());
        assert!(
            matches!(events.last(), Some(Event::OrderRejected { reason: Reject::BinaryUnavailable { .. }, .. })),
            "{events:?}"
        );
    }
    assert!(refusal(&buy(&mut h, &client, market, "0")).contains("whole contracts"));
}

#[test]
fn an_id_a_market_held_before_the_version_is_left_to_it() {
    let (mut h, _, _) = common::session_keys::funded_at(ProtocolVersion::V104);
    let old = MarketSpec { id: BINARY_ID_BASE, symbol: "OLD-BASE".into(), ..h.engine.markets()[&BTC].spec.clone() };
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
        market: BINARY_ID_BASE,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(old.clone()),
    });
    h.advance(NOTICE_MS + 1);
    let events = h.operate(AdminCommand::UpsertMarket(old));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(params())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(params()).into(), ..h.engine.params().unwrap().clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    assert_eq!(h.engine.markets()[&BINARY_ID_BASE].spec.symbol, "OLD-BASE", "the market listed there stays");
    assert!(ladder(&h, ExpiryKind::Daily).iter().all(|id| *id > BINARY_ID_BASE));
}

#[test]
fn an_underlying_added_after_launch_is_held_to_twice_the_ceiling_it_was_added_with() {
    let btc_only = BinaryParams { underlyings: vec![params().underlyings[0].clone()], ..params() };
    let (mut h, _) = launched(btc_only);
    let with_eth = |ceiling: i64| {
        let mut both = params();
        for expiry in &mut both.underlyings[1].expiries {
            expiry.max_strike_payout_usdc = Fixed::from_int(ceiling);
        }
        both
    };
    let announce = |h: &mut Harness, binaries: BinaryParams| {
        let at = h.ts + NOTICE_MS;
        let events = h.operate(AdminCommand::AnnounceParams(ParamsNotice {
            binaries: Some(Box::new(binaries.clone())),
            effective_at: at,
            ..ParamsNotice::default()
        }));
        if events.contains(&Event::AdminApplied) {
            h.advance_to(at);
            let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
            h.operator_admin(AdminCommand::SetParams(named));
        }
        events
    };
    assert!(announce(&mut h, with_eth(100)).contains(&Event::AdminApplied));
    rejected(&announce(&mut h, with_eth(201)), "twice its launch value");
    assert!(announce(&mut h, with_eth(200)).contains(&Event::AdminApplied));
    let _ = (filled, BinaryExpiry::validate, BinaryUnderlying::validate);
}

/// A notice moving the volatility bounds past the level in force, taken up a week later.
fn move_bounds(floor: Option<i64>, ceiling: Option<i64>) -> Harness {
    let mut config = params();
    for underlying in &mut config.underlyings {
        underlying.atm_vol_floor_bps = floor.unwrap_or(underlying.atm_vol_floor_bps);
        underlying.atm_vol_ceiling_bps = ceiling.unwrap_or(underlying.atm_vol_ceiling_bps);
    }
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(config.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    h.price(BTC, "100000");
    h.operator_admin(AdminCommand::SetParams(ProtocolParams {
        binaries: Some(config).into(),
        ..h.engine.params().unwrap().clone()
    }));
    h
}

#[test]
fn a_level_in_force_outside_bounds_that_moved_is_read_at_the_nearest_bound_and_can_be_set_again() {
    // The floor rises past the level: the level counts as the floor, and a set within a step of it applies.
    let mut h = move_bounds(Some(5_000), None);
    assert_eq!(h.engine.binary_vol_range(BTC), Some((5_000, 5_075)));
    assert!(set_level(&mut h, 5_050).contains(&Event::AdminApplied));
    // The ceiling falls under the level likewise.
    let mut h = move_bounds(None, Some(4_400));
    assert_eq!(h.engine.binary_vol_range(BTC), Some((4_325, 4_400)));
    assert!(set_level(&mut h, 4_400).contains(&Event::AdminApplied));
    rejected(&set_level(&mut h, 4_500), "outside the underlying's bounds");
}

#[test]
fn every_strikes_mark_is_the_mid_a_quote_of_it_alone_gives_across_expiries_and_kinds() {
    let (mut h, _) = launched(params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 29, 7, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    for spot in ["100000", "100750", "99200"] {
        h.advance(1_000);
        h.price(BTC, spot);
        let ids: Vec<MarketId> = [ExpiryKind::Daily, ExpiryKind::Weekly].iter().flat_map(|k| ladder(&h, *k)).collect();
        assert!(ids.len() > 20);
        for id in ids {
            let mark = h.engine.markets()[&id].mark.expect("a listed strike is marked");
            assert_eq!(Some(mark), h.engine.binary_quote(id).ok().map(|q| q.mid), "strike {id} at {spot}");
        }
    }
}

#[test]
fn a_daily_and_a_weekly_expiring_together_settle_on_windows_of_their_own() {
    // The weekly averages the last 20 minutes and the daily the last 30, so the same index settles them apart.
    let mut config = params();
    for underlying in &mut config.underlyings {
        for expiry in &mut underlying.expiries {
            if expiry.kind == ExpiryKind::Weekly {
                expiry.settlement_window_ms = 1_200_000;
            }
        }
    }
    let (mut h, client) = launched(config);
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 29, 7, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let friday = Utc.with_ymd_and_hms(2026, 10, 30, 8, 0, 0).unwrap().timestamp_millis();
    // 95000 for the first ten minutes of the daily's window and 105000 after: its average is about 101667, the
    // weekly's 105000.
    let pick = |h: &Harness, kind| {
        ladder(h, kind)
            .into_iter()
            .filter(|id| expiry_of(h, *id) == friday)
            .find(|id| {
                let strike = h.engine.markets()[id].spec.binary.as_ref().unwrap().strike;
                strike > f("101700") && strike < f("104900")
            })
            .expect("a strike between the two averages")
    };
    let (daily, weekly) = (pick(&h, ExpiryKind::Daily), pick(&h, ExpiryKind::Weekly));
    assert!(buy_events(&mut h, &client, daily, "10") && buy_events(&mut h, &client, weekly, "10"));
    h.advance_to(friday - 31 * 60_000);
    h.price(BTC, "95000");
    let mut events = Vec::new();
    while h.ts < friday {
        h.advance_to((h.ts + 1_000).min(friday));
        let price = if h.ts < friday - 20 * 60_000 { "95000" } else { "105000" };
        events.extend(h.price(BTC, price));
    }
    events.extend(h.cmd(engine_core::command::Command::Tick));
    let outcome = |id: MarketId| {
        events.iter().find_map(|e| match e {
            Event::BinarySettled(s) if s.market == id => Some((s.yes, s.void)),
            _ => None,
        })
    };
    assert_eq!(outcome(daily), Some((false, false)), "the daily's 30 minutes average under its strike");
    assert_eq!(outcome(weekly), Some((true, false)), "the weekly's 20 minutes average at 105000, over its strike");
}

#[test]
fn the_holders_of_a_market_are_rebuilt_from_the_accounts_holdings_and_settle_the_same() {
    let (mut h, client, market) = market_ready();
    let (below, above) = straddling(&h);
    buy(&mut h, &client, below, "10");
    sell(&mut h, &client, above, "5");
    let live = |engine: &engine_core::Engine, id: MarketId| engine.markets()[&id].binary_holders.clone();
    let encoded = serde_json::to_value(&h.engine).unwrap();
    // An encoding whose holder sets are wrong, as an untrusted snapshot's may be: one dropped, one spurious.
    let mut tampered = encoded.clone();
    tampered["markets"][below.to_string()]["binary_holders"] = serde_json::json!([]);
    tampered["markets"][market.to_string()]["binary_holders"] = serde_json::json!([client.account]);
    let mut rebuilt: engine_core::Engine = serde_json::from_value(tampered.clone()).unwrap();
    let untouched: engine_core::Engine = serde_json::from_value(encoded).unwrap();
    let unrebuilt: engine_core::Engine = serde_json::from_value(tampered).unwrap();
    assert_ne!(live(&unrebuilt, below), live(&untouched, below), "the tampering took");
    rebuilt.rebuild_resting();
    for id in [below, above, market] {
        assert_eq!(live(&rebuilt, id), live(&untouched, id), "market {id}");
    }
    // The rebuilt engine settles as the untouched one does.
    let (expiry, start, logged) = (expiry_of(&h, below), h.ts, h.log.len());
    let rows = |events: &[Event]| -> Vec<_> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::BinarySettled(s) => Some((s.market, s.holders, s.paid, s.payouts_root)),
                _ => None,
            })
            .collect()
    };
    h.engine = untouched;
    let (first, _) = super::settlement::through_the_window(&mut h, expiry, "100000");
    h.ts = start;
    h.log.truncate(logged);
    h.engine = rebuilt;
    let (second, _) = super::settlement::through_the_window(&mut h, expiry, "100000");
    assert_eq!(rows(&first), rows(&second));
    assert!(rows(&first).iter().any(|(_, holders, ..)| *holders > 0));
}

#[test]
fn price_rules_that_would_leave_a_market_with_listed_binaries_unpriced_are_refused() {
    let (mut h, _) = launched(params());
    let day =
        |d: u32, hour: u32, minute: u32| Utc.with_ymd_and_hms(2026, 10, d, hour, minute, 0).unwrap().timestamp_millis();
    h.advance_to(day(28, 9, 0));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let btc = h.engine.markets()[&BTC].spec.clone();
    let tighter = engine_core::market::PriceRules { min_sources: 3, ..btc.price_rules };
    let at = h.ts + NOTICE_MS;
    let notice = ListingNotice {
        spread_tiers: None,
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: Some(tighter),
        min_level_distance_bps: None,
        contracts: None,
        guaranteed_stop: None,
        effective_at: at,
        sources: None,
    };
    assert!(h.operate(AdminCommand::AnnounceListing { market: BTC, notice }).contains(&Event::AdminApplied));
    // The weekly listed after Friday's cut-off outlives the notice's time.
    h.advance_to(day(30, 7, 20));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    h.advance_to(at);
    h.price(BTC, "100000");
    assert!(
        ladder(&h, ExpiryKind::Weekly).iter().any(|id| expiry_of(&h, *id) > at),
        "a weekly is listed at the notice's time"
    );
    let events = h.operate(AdminCommand::UpsertMarket(MarketSpec { price_rules: tighter, ..btc }));
    rejected(&events, "lists binaries");
}
