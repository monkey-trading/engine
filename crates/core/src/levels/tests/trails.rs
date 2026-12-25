//! The trailing-stop index against pricing every stop, as `levels/tests.rs` does levels: the same random
//! sessions with the index and without it emit the same events and roots, and the index is what a
//! rebuild from state gives after every step.

use super::*;
use crate::event::Events;
use crate::levels::{LevelKind, PositionLevels, Trail, TrailPeaks};

#[test]
fn the_index_fires_exactly_the_trailing_stops_pricing_them_all_fires() {
    let (mut fired, mut set) = (0, 0);
    for seed in 0..SESSIONS {
        let (cached, _) = session(seed, false);
        let (uncached, _) = session(seed, true);
        for (step, (cached, uncached)) in cached.iter().zip(&uncached).enumerate() {
            assert_eq!(cached, uncached, "session {seed}, step {step}");
        }
        // The sessions set no fixed stop loss, so each stop loss that fires is a trail's.
        let stops = |events: &(Vec<Event>, [u8; 32])| {
            let fires = |e: &&Event| matches!(e, Event::PositionLevelTriggered { level: LevelKind::StopLoss, .. });
            events.0.iter().filter(fires).count()
        };
        let sets = |events: &(Vec<Event>, [u8; 32])| {
            events.0.iter().filter(|e| matches!(e, Event::PositionLevelsSet { trail_bps: Some(_), .. })).count()
        };
        fired += cached.iter().map(stops).sum::<usize>();
        set += cached.iter().map(sets).sum::<usize>();
    }
    assert!(set > 100 && fired > 50, "the sessions set {set} trails and fired {fired}");
}

/// A few of the sessions replay whole and unit by unit to the same events, roots and entry digests.
#[test]
fn the_trailing_sessions_replay_unit_by_unit() {
    for seed in 0..4 {
        let (_, log) = session(seed, false);
        crate::common::micro::replay_both_ways(&log);
    }
}

/// The events and root of every step of session `seed`, pricing every level on each price when
/// `uncached`, and checking both indexes after each step when not, with the session's log.
fn session(seed: u64, uncached: bool) -> (Trace, Vec<Sequenced>) {
    let mut draws = Draws(seed);
    let (mut h, clients) = setup_at(ProtocolVersion::V96);
    crate::levels::trigger::UNCACHED_LEVELS.set(uncached);
    let mut mids = [(BTC, f("100000")), (EURUSD, f("1.1")), (USDJPY, f("150")), (DE40, f("20000"))];
    let mut trace = Vec::new();
    for client in &clients {
        let market = [BTC, USDJPY, DE40][draws.below(3) as usize];
        let side = if draws.below(2) == 0 { Side::Buy } else { Side::Sell };
        let qty = match market {
            BTC => ["0.01", "0.5", "3", "40"][draws.below(4) as usize],
            USDJPY => ["1000", "200000", "4000000"][draws.below(3) as usize],
            _ => ["1", "20", "300"][draws.below(3) as usize],
        };
        let mid = mids.iter().find(|(id, _)| *id == market).expect("priced").1;
        trace.push((trade(&mut h, client, market, side, qty, &mid.to_string()), h.engine.state_root()));
        trace.push((set_trail(&mut h, client, market, &mut draws), h.engine.state_root()));
    }
    for _ in 0..STEPS {
        let events = match draws.below(100) {
            0..30 => {
                let jump = if draws.below(10) == 0 { 300 } else { 40 };
                reprice(&mut h, &mut mids, 0, jump, &mut draws)
            }
            30..55 => near_a_trail(&mut h, &mut mids, &mut draws),
            55..65 => reprice(&mut h, &mut mids, 1, 30, &mut draws),
            65..75 => reprice(&mut h, &mut mids, 2, 40, &mut draws),
            75..83 => reprice(&mut h, &mut mids, 3, 60, &mut draws),
            83..89 => h.operate(AdminCommand::SetStressFloor { market: Some(BTC), level: draws.below(2) as usize }),
            89..93 => {
                h.advance(HOUR_MS);
                h.cmd(Command::Tick)
            }
            _ => {
                let client = &clients[draws.below(clients.len() as u64) as usize];
                let held = h.engine.accounts()[&client.account].positions.keys().next().copied();
                match held {
                    Some(market) => set_trail(&mut h, client, market, &mut draws),
                    None => Vec::new(),
                }
            }
        };
        if !uncached {
            h.engine.assert_level_keys_current();
            h.engine.assert_trails_indexed();
        }
        trace.push((events, h.engine.state_root()));
    }
    (trace, h.log)
}

/// Prices BTC where a trailing stop is about to fire: up to 10bp past its stop on its position's side.
fn near_a_trail(h: &mut Harness, mids: &mut [(MarketId, Fixed)], draws: &mut Draws) -> Vec<Event> {
    let held: Vec<(bool, Fixed)> = h
        .engine
        .accounts()
        .keys()
        .filter_map(|account| {
            let long = h.engine.accounts()[account].positions.get(&BTC)?.qty.is_positive();
            Some((long, h.engine.trailing_stop(*account, BTC)?))
        })
        .collect();
    if held.is_empty() {
        return reprice(h, mids, 0, 40, draws);
    }
    let (long, stop) = held[draws.below(held.len() as u64) as usize];
    let tenths = draws.below(101) as i64 * if long { 1 } else { -1 };
    let mid = stop + stop.mul_tenth_bps_rounded(tenths, crate::fixed::Rounding::Down);
    mids[0].1 = mid;
    h.price(BTC, &mid.to_string())
}

/// Sets `client`'s trailing stop in `market` a little wider than it must be, with a take profit at times.
fn set_trail(h: &mut Harness, client: &Client, market: MarketId, draws: &mut Draws) -> Vec<Event> {
    let Some(position) = h.engine.accounts()[&client.account].positions.get(&market).copied() else {
        return Vec::new();
    };
    let distance = h.engine.markets()[&market].spec.min_level_distance_bps.expect("listed under V79");
    // Wide enough that its first stop clears the closing price by the distance, as the spread is under 20bp.
    let bps = distance * 2 + 5 + draws.below(60) as i64;
    let take_profit = (draws.below(3) == 0).then(|| {
        let side = if position.qty.is_positive() { Side::Sell } else { Side::Buy };
        let reference = h.engine.quote(client.account, market, side, position.qty.abs()).ok()?.price;
        let tenths = (distance * 10 + 5 + draws.below(80) as i64) * if position.qty.is_positive() { 1 } else { -1 };
        Some(reference + reference.mul_tenth_bps_rounded(tenths, crate::fixed::Rounding::Up))
    });
    let named = PositionLevels {
        take_profit: take_profit.flatten(),
        stop_loss: None,
        trail: (draws.below(5) != 0).then(|| Trail::named(bps)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    set(h, client, market, named)
}

#[test]
fn a_side_with_no_place_for_another_entry_takes_a_trail_only_at_a_new_extreme() {
    let (mut h, clients) = setup_at(ProtocolVersion::V96);
    let client = &clients[0];
    trade(&mut h, client, BTC, Side::Buy, "1", "100000");
    let entries = crate::levels::MAX_PEAKS_PER_SIDE as u32;
    let full_at = |h: &mut Harness, top: Fixed| {
        let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
        state["markets"]["1"]["trail_peaks"] = serde_json::to_value(TrailPeaks::spread_longs(entries, 1, top)).unwrap();
        h.engine = serde_json::from_value(state).expect("the patched state decodes");
        h.engine.restore_indexes();
    };
    let named = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(100)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    // Every entry above the index: a stop attaching at it would need an entry of its own.
    full_at(&mut h, f("200000"));
    let events = set(&mut h, client, BTC, named);
    let full = crate::event::Reject::TooManyTrails { max: entries };
    assert!(events.iter().any(|e| matches!(e, Event::OrderRejected { reason, .. } if *reason == full)), "{events:?}");
    // Every entry below it: the stop's mid takes their place.
    full_at(&mut h, f("50000"));
    let events = set(&mut h, client, BTC, named);
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.side(true).len(), 1);
}

#[test]
fn a_rebuilt_index_holds_every_trail_where_the_live_one_does() {
    let (mut h, clients) = setup_at(ProtocolVersion::V96);
    let mut draws = Draws(3);
    for client in &clients {
        trade(&mut h, client, BTC, Side::Buy, "1", "100000");
        set_trail(&mut h, client, BTC, &mut draws);
    }
    for mid in ["100300", "100900", "100500", "101200"] {
        calm_price(&mut h, f(mid));
    }
    h.engine.assert_trails_indexed();
}

#[test]
fn a_split_scales_the_record_prices_and_so_each_trailing_stop_and_keeps_the_index_in_step() {
    let (mut h, long, short) = crate::common::session_keys::funded_at(ProtocolVersion::V96);
    attest(&mut h, &short);
    fund(&mut h, &short, "100000");
    h.price(AAPL, "80");
    let named = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(500)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    crate::common::levels::open_with(&mut h, &long, AAPL, Side::Buy, "3", "80", named);
    crate::common::levels::open_with(&mut h, &short, AAPL, Side::Sell, "3", "80", named);
    h.engine.assert_trails_indexed();
    let (long_before, short_before) = (stop_of(&h, &long), stop_of(&h, &short));
    let split = CorporateAction {
        id: "trails".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    h.price(AAPL, "106.666666667");
    h.engine.assert_trails_indexed();
    // Each stop is the stop 80 at 5% gives, scaled by 4/3 to the units after the split, a long's rounded
    // down and a short's up, so neither fires sooner.
    let (long_after, short_after) = (stop_of(&h, &long), stop_of(&h, &short));
    assert!(long_after < long_before.mul(f("1.333333334")) && long_after > long_before.mul(f("1.33333")));
    assert!(short_after > short_before.mul(f("1.33333333")) && short_after < short_before.mul(f("1.333334")));
    assert_eq!(h.engine.markets()[&AAPL].trail_peaks.held(), 2);
    // The long's stop, scaled to about 101.33, fires on the first price whose close reaches it.
    let events = h.price(AAPL, "101.3");
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelTriggered { .. })), "{events:?}");
    h.engine.assert_trails_indexed();
    assert_eq!(h.engine.markets()[&AAPL].trail_peaks.held(), 1);
}

#[test]
fn a_split_that_scales_a_record_price_out_of_range_takes_the_trails_it_covered_with_it() {
    let (mut h, long, _) = crate::common::session_keys::funded_at(ProtocolVersion::V96);
    let named = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(500)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    // At a price a ninth of the input bound's third, scaling by 4/3 leaves a record price past the bound.
    h.price(AAPL, "900000000");
    crate::common::levels::open_with(&mut h, &long, AAPL, Side::Buy, "0.00000002", "900000000", named);
    assert_eq!(h.engine.markets()[&AAPL].trail_peaks.held(), 1);
    let split = CorporateAction {
        id: "lost".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    let events = h.cmd(Command::Tick);
    let gone = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { reason, trail_bps, .. } => Some((*reason, *trail_bps)),
        _ => None,
    });
    assert_eq!(gone, Some((crate::levels::LevelsRemoved::Split, Some(500))), "{events:?}");
    let market = &h.engine.markets()[&AAPL];
    assert!(market.trail_peaks.is_empty(), "the entry went with its stop, and nothing was released twice");
    assert!(!h.engine.accounts()[&long.account].levels.contains_key(&AAPL));
    assert!(!h.engine.accounts()[&long.account].positions.is_empty(), "the position stays");
    h.engine.assert_trails_indexed();
}

/// Runs a three-for-four split of AAPL, which scales every price by 4/3, and returns the events of the
/// price that applies it.
fn split_aapl(h: &mut Harness, id: &str, mid: &str) -> Vec<Event> {
    let split = CorporateAction {
        id: id.into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    h.price(AAPL, mid)
}

/// What `events` removed from levels: the trail's bps and why.
fn removal(events: &[Event]) -> Option<(Option<i64>, crate::levels::LevelsRemoved)> {
    events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { trail_bps, reason, .. } => Some((*trail_bps, *reason)),
        _ => None,
    })
}

#[test]
fn a_split_that_leaves_a_record_price_valid_but_its_stop_not_drops_the_trail_and_keeps_the_entry_others_share() {
    let (mut h, wide, narrow) = crate::common::session_keys::funded_at(ProtocolVersion::V96);
    attest(&mut h, &narrow);
    fund(&mut h, &narrow, "100000");
    // At 600000000 a short's 5,000 bps stop, 900000000, is valid; scaled by 4/3 its record price, 800000000,
    // is still valid and its stop, 1200000000, is past the input bound.
    h.price(AAPL, "600000000");
    let named = |bps| PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(bps)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    crate::common::levels::open_with(&mut h, &wide, AAPL, Side::Sell, "0.00000004", "600000000", named(5_000));
    crate::common::levels::open_with(&mut h, &narrow, AAPL, Side::Sell, "0.00000004", "600000000", named(1_000));
    assert_eq!(h.engine.markets()[&AAPL].trail_peaks.held(), 2);
    let events = split_aapl(&mut h, "unpriceable", "800000000");
    assert_eq!(removal(&events), Some((Some(5_000), crate::levels::LevelsRemoved::Split)), "{events:?}");
    let accounts = h.engine.accounts();
    assert!(!accounts[&wide.account].levels.contains_key(&AAPL), "the trail is dropped");
    assert!(!accounts[&wide.account].positions.is_empty(), "the position stays");
    assert!(accounts[&narrow.account].levels[&AAPL].trail.is_some(), "the narrower trail is kept");
    // The dropped trail is released, and the record price the other still follows stays.
    let peaks = &h.engine.markets()[&AAPL].trail_peaks;
    assert_eq!((peaks.held(), peaks.side(false).len()), (1, 1));
    assert_eq!(peaks.side(false).values().map(|entry| entry.price).collect::<Vec<_>>(), [f("800000000")]);
    h.engine.assert_trails_indexed();
}

#[test]
fn a_split_that_rounds_a_trailing_position_to_nothing_drops_the_trail_and_releases_it() {
    let (mut h, long, other) = crate::common::session_keys::funded_at(ProtocolVersion::V96);
    attest(&mut h, &other);
    fund(&mut h, &other, "100000");
    h.price(AAPL, "80");
    let named = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(500)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    crate::common::levels::open_with(&mut h, &long, AAPL, Side::Buy, "1", "80", named);
    crate::common::levels::open_with(&mut h, &other, AAPL, Side::Buy, "1", "80", named);
    // One raw unit is left, which the split's three for four rounds to nothing.
    crate::common::events::only_fill(&crate::common::close_spread::reduce(
        &mut h,
        &long,
        AAPL,
        Side::Sell,
        "0.999999999",
        "80",
    ));
    assert!(h.engine.accounts()[&long.account].levels[&AAPL].trail.is_some(), "a partial close keeps the trail");
    assert_eq!(h.engine.markets()[&AAPL].trail_peaks.held(), 2);
    let events = split_aapl(&mut h, "rounded", "106.666666667");
    assert_eq!(removal(&events), Some((Some(500), crate::levels::LevelsRemoved::Split)), "{events:?}");
    let accounts = h.engine.accounts();
    assert!(accounts[&long.account].positions.is_empty() && !accounts[&long.account].levels.contains_key(&AAPL));
    assert!(accounts[&other.account].levels[&AAPL].trail.is_some(), "the other holder's trail is kept");
    // The released trail leaves the record price the other's trail follows, which it shared.
    let peaks = &h.engine.markets()[&AAPL].trail_peaks;
    assert_eq!((peaks.held(), peaks.side(true).len()), (1, 1));
    h.engine.assert_trails_indexed();
}

#[test]
fn a_resting_orders_trail_that_cannot_attach_leaves_the_trail_the_position_held() {
    let (mut h, clients) = setup_at(ProtocolVersion::V96);
    let client = &clients[0];
    trade(&mut h, client, BTC, Side::Buy, "1", "100000");
    let named = |bps| PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(bps)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    assert!(set(&mut h, client, BTC, named(100)).iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })));
    let held = h.engine.accounts()[&client.account].levels[&BTC];
    let limit = crate::command::OrderKind::Limit { price: f("99000") };
    let order = crate::common::levels::order_with(&mut h, client, BTC, Side::Buy, "1", limit, false, named(200));
    assert!(order.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{order:?}");
    // The side's record prices fill up above the index, the oldest still the held trail's entry.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    let full = TrailPeaks::spread_longs(crate::levels::MAX_PEAKS_PER_SIDE as u32, 1, f("99500"));
    state["markets"]["1"]["trail_peaks"] = serde_json::to_value(full).unwrap();
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    h.advance(61_000);
    let events = h.price(BTC, "98980");
    let dropped = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { trail_bps, reason, .. } => Some((*trail_bps, *reason)),
        _ => None,
    });
    assert_eq!(dropped, Some((Some(200), crate::levels::LevelsRemoved::TooManyTrails)), "{events:?}");
    assert_eq!(h.engine.accounts()[&client.account].levels[&BTC], held, "the held trail stays as it was");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), crate::levels::MAX_PEAKS_PER_SIDE as u32);
}

/// `client`'s trailing stop in AAPL.
fn stop_of(h: &Harness, client: &Client) -> Fixed {
    h.engine.trailing_stop(client.account, AAPL).expect("a trailing stop")
}

/// What a price's trailing-stop path costs at 100k trailing stops in one market, timed alone as
/// `Engine::trigger_levels` is on each sample's price, after the price command. Ten stops trail each of the
/// most entries a side may hold, the worst shape: a price visits only the groups it reaches (`out_of_reach`), a price above the
/// best passes every entry at once and merges the groups (`mass_high`), and a lowered ceiling keys every
/// group again (`ceiling_change`), and a rebuild from state is timed too. Each is printed, and the steady case is held to the level path's 200 us.
#[test]
#[ignore = "100k-stop benchmark: run in an isolated CPU window"]
fn the_trail_path_of_a_price_at_100k_trailing_stops() {
    crate::common::rerun::rerun_once("the_trail_path_of_a_price_at_100k_trailing_stops", measured);
}

fn measured() {
    const ENTRIES: u32 = crate::levels::MAX_PEAKS_PER_SIDE as u32;
    const PER_ENTRY: u32 = 10;
    const STOPS: u32 = ENTRIES * PER_ENTRY;
    const SAMPLES: usize = 50;
    let (mut h, clients) = setup_at(ProtocolVersion::V96);
    let client = &clients[0];
    trade(&mut h, client, BTC, Side::Buy, "0.0001", "100000");
    let named = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(100)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    assert!(set(&mut h, client, BTC, named).iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })));
    let top = f("100000");
    let mut state = serde_json::to_value(&h.engine).expect("fixture encoding");
    let key_of = |id: crate::types::AccountId| serde_json::to_value(id).unwrap().as_str().unwrap().to_owned();
    let template = state["accounts"][key_of(client.account)].clone();
    for index in 0..STOPS {
        let mut address = [0xee; 20];
        address[12..].copy_from_slice(&(u64::from(index) + 1).to_be_bytes());
        let mut copy = template.clone();
        copy["levels"]["1"]["trail"]["since"] = serde_json::json!(index / PER_ENTRY + 1);
        state["accounts"][key_of(crate::types::AccountId(address))] = copy;
    }
    state["markets"]["1"]["trail_peaks"] =
        serde_json::to_value(TrailPeaks::spread_longs(ENTRIES, PER_ENTRY, top)).unwrap();
    h.engine = serde_json::from_value(state).expect("benchmark fixture");
    h.engine.restore_indexes();
    let held = |h: &Harness| h.engine.markets()[&BTC].trail_peaks.held();
    assert_eq!(held(&h), STOPS);
    let time = |h: &mut Harness, mid: Fixed| {
        h.advance(1);
        h.price(BTC, &mid.to_string());
        let mut events = Events::default();
        let began = std::time::Instant::now();
        h.engine.trigger_levels(BTC, &mut events);
        (began.elapsed().as_micros(), events)
    };
    // Every stop is 1% under its entry, far out of the ceiling's reach of the index.
    let mut times: Vec<u128> = (0..SAMPLES).map(|n| time(&mut h, top - Fixed::from_int(n as i64 % 2 + 1)).0).collect();
    times.sort_unstable();
    let (p50, p99) = (times[SAMPLES / 2 - 1], times[SAMPLES * 99 / 100 - 1]);
    println!("LATENCY trail_path_out_of_reach stops={STOPS} samples={SAMPLES} p50_us={p50} p99_us={p99}");
    crate::common::rerun::hold("trail_path_out_of_reach", p99, 200);
    // A lowered ceiling keys every group again.
    let ceiling = h.engine.close_spread_ceiling(BTC).expect("BTC has a ceiling");
    h.engine.close_spread_ceilings.as_mut().expect("a registry").insert(BTC, ceiling - 1);
    let began = std::time::Instant::now();
    h.engine.sync_market_trails(BTC);
    println!("LATENCY trail_path_ceiling_change stops={STOPS} us={}", began.elapsed().as_micros());
    // What a market leaf's commitment costs with every entry in it, as a root takes it.
    let began = std::time::Instant::now();
    let leaf = crate::merkle::MarketLeaf::of(&h.engine.markets()[&BTC], h.engine.protocol_version()).value_hash();
    let leaf_us = began.elapsed().as_micros();
    println!("LATENCY trail_market_leaf stops={STOPS} us={leaf_us} leaf={leaf}");
    // A root takes the market's leaf once per checkpoint, in the sequencer's pieces of about a millisecond,
    // which the paced checkpoint's 25 ms wait covers several times over.
    crate::common::rerun::hold("trail_market_leaf", leaf_us, 5_000);
    // A price a unit above the top entry passes all of them: the groups merge into one, inside the price
    // command that brings the index there.
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.side(true).len(), ENTRIES as usize);
    h.advance(1);
    let began = std::time::Instant::now();
    let events = h.price(BTC, &(top + Fixed::from_int(1)).to_string());
    let micros = began.elapsed().as_micros();
    assert!(!events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.side(true).len(), 1);
    println!("LATENCY trail_path_mass_high_price_command stops={STOPS} us={micros}");
    // Every stop's own stop is 1% under the best, and the closing price of a mid 10bp above it, inside the ceiling's reach
    // of it can reach none: every stop is a candidate, and each is priced again on each price.
    let best = top + Fixed::from_int(1);
    let stop = crate::levels::stop_at(true, best, 100);
    let in_band = stop + stop.mul_bps(10);
    let mut in_band_times: Vec<u128> = (0..3).map(|n| time(&mut h, in_band + Fixed::from_raw(n)).0).collect();
    in_band_times.sort_unstable();
    println!("LATENCY trail_path_in_band stops={STOPS} median_us={}", in_band_times[1]);
    let began = std::time::Instant::now();
    h.engine.hot_indexes = None;
    h.engine.ensure_hot_indexes();
    println!("LATENCY trail_path_rebuild stops={STOPS} us={}", began.elapsed().as_micros());
}
