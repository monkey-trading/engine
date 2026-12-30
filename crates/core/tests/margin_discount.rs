//! `V106`'s margin discount per volume tier, through `Engine::apply`: an account's initial requirement charges
//! each margin band at its rate less its tier's discount, rounded up to the bp, so a higher tier opens at more
//! than the market's own leverage; new risk, withdrawals, the account read and the weekend margin read the
//! discounted bands, while a close-out reads the market's. The table's bounds are in `tier_margin_discount_bounds.rs`
//! and the portfolio grid's in `portfolio_new_risk/tiers.rs`.

mod common;

use common::close_spread::fund;
use common::close_spread::trade;
use common::events::{fills, only_fill, rejection};
use common::weekend::{GOLD, OIL, chicago, client, genesis_with_tiers, globex, withdraw};
use common::{BTC, Client, Harness, f};
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::engine::MarginStanding;
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::volume_tier::{DAY_MS, MIN_HOLD_MS, TierMargin, VolumeTier, launch_volume_tiers};
use engine_core::weekend::WEEKEND_LEAD_MS;

const V103: ProtocolVersion = ProtocolVersion::V103;
const V106: ProtocolVersion = ProtocolVersion::V106;
/// Each tier's margin discount, in bps: 0, 10%, 20% and 30%.
const DISCOUNTS: [i64; 4] = [0, 1_000, 2_000, 3_000];

#[test]
fn a_tiers_discount_is_taken_off_each_band_and_rounded_up_to_the_bp() {
    // EUR-USD's 0.5% band: 45, 40 and 35 bps, about 222x, 250x and 286x.
    let rate = |bps, discount_bps| TierMargin { floor_bps: 0, discount_bps, weekend_bps: 0 }.rate(bps);
    assert_eq!(DISCOUNTS.map(|d| rate(50, d)), [50, 45, 40, 35]);
    // A band the discount cannot take a whole number of bps off rounds up, never below the discount's share.
    assert_eq!(DISCOUNTS.map(|d| rate(25, d)), [25, 23, 20, 18]);
    assert_eq!(rate(1, 3_000), 1);
    // The floor is the least a discounted band charges, and a weekend rate is one the discount does not lower: a
    // discounted band below it charges it, and one above it keeps its discount.
    assert_eq!(TierMargin { floor_bps: 100, discount_bps: 3_000, weekend_bps: 0 }.rate(100), 100);
    let weekend = TierMargin { floor_bps: 0, discount_bps: 1_000, weekend_bps: 150 };
    assert_eq!((weekend.rate(100), weekend.rate(200)), (150, 180));
}

#[test]
fn each_tier_opens_at_its_discounted_bands_and_the_close_out_level_is_the_markets() {
    let (mut h, a) = genesis(V106);
    // A $198k gold short is tier 0's: gold's 1% bands, $1,980, and a close-out level of 1% at 50%.
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    let read = standing(&h, &a);
    assert_eq!(
        (read.initial_margin, read.max_leverage[&GOLD], read.maintenance_margin),
        (f("1980"), f("100"), f("990"))
    );
    // Each step counts the position held so far, which reaches the next tier; the requirement is that tier's
    // share of gold's 1% of the position and the leverage the same share higher, while the close-out level
    // is the market's whatever the tier. A fill adds to the short before the next tier is reached.
    let steps = [
        // (tier reached, then sells, position's notional before and after, initial requirements, leverage)
        (1, "101", ("1782", "3600"), "111.111111111", ("990", "2000")),
        (2, "100", ("3200", "4800"), "125", ("2000", "3000")),
    ];
    for (tier, qty, (reached, after), leverage, (maintenance, maintenance_after)) in steps {
        mature(&mut h);
        assert_eq!(h.engine.volume_tier(a.account), tier);
        let read = standing(&h, &a);
        let expected = if tier == 1 { "1782" } else { reached };
        assert_eq!((read.initial_margin, read.max_leverage[&GOLD]), (f(expected), f(leverage)), "tier {tier}");
        assert_eq!(read.maintenance_margin, f(maintenance), "tier {tier}");
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, qty, "2000"));
        let read = standing(&h, &a);
        assert_eq!((read.initial_margin, read.maintenance_margin), (f(after), f(maintenance_after)), "tier {tier}");
    }
    mature(&mut h);
    assert_eq!(h.engine.volume_tier(a.account), 3);
    let read = standing(&h, &a);
    assert_eq!((read.initial_margin, read.max_leverage[&GOLD]), (f("4200"), f("142.857142857")));
    assert_eq!(read.maintenance_margin, f("3000"));
}

#[test]
fn a_close_out_reads_the_markets_bands_whatever_the_discount() {
    let (mut h, a) = genesis(V106);
    for qty in ["99", "101", "100"] {
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, qty, "2000"));
        mature(&mut h);
    }
    assert_eq!(h.engine.volume_tier(a.account), 3);
    // Gold rises a dollar at a time. The short is closed out where its equity first falls below half of the
    // market's 1% band, not of tier 3's 0.7%, which it would have kept for several dollars more.
    for price in 2_001..2_100 {
        let mid = f(&price.to_string());
        let acct = &h.engine.accounts()[&a.account];
        let (equity, margin) = h.engine.equity_and_margin(acct, Some((GOLD, mid, None)));
        h.advance(1_000);
        let events = h.price(GOLD, &price.to_string());
        let closed = fills(&events);
        assert_eq!(!closed.is_empty(), equity < margin.mul_bps(5_000), "gold at {price}: {equity} against {margin}");
        if !closed.is_empty() {
            assert!(closed.iter().all(|fill| fill.liquidation));
            assert!(equity > margin.mul_bps(7_000).mul_bps(5_000), "{equity} against {margin}");
            return;
        }
    }
    panic!("the short was never closed out");
}

#[test]
fn an_order_and_a_withdrawal_are_held_to_the_discounted_requirement() {
    let (mut h, a) = genesis(V106);
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    mature(&mut h);
    assert_eq!(h.engine.volume_tier(a.account), 1);
    // At tier 1's 0.9% a further $1M short makes $1.198M and needs $10,782 of about $9,960; at tier 0's 1% it
    // would need $11,980.
    let events = trade(&mut h, &a, GOLD, Side::Sell, "500", "2000");
    assert!(matches!(rejection(&events), Reject::InsufficientMargin { required, .. } if *required == f("10782")));
    // Equity above the discounted requirement is withdrawable, no more.
    let read = standing(&h, &a);
    assert_eq!(read.initial_margin, f("1782"));
    let free = h.equity_and_margin(a.account).0 - read.initial_margin;
    assert_eq!(read.withdrawable, free);
    let whole = free.raw() / Fixed::ONE.raw();
    let events = withdraw(&mut h, &a, &(whole + 1).to_string());
    assert!(matches!(events.last(), Some(Event::WithdrawalRejected { .. })), "{events:?}");
    assert!(withdraw(&mut h, &a, &whole.to_string()).iter().any(|e| matches!(e, Event::WithdrawalQueued { .. })));
    // The quote declines an order the same way.
    assert!(h.engine.quote(a.account, GOLD, Side::Sell, f("500")).unwrap().declined.is_some());
}

#[test]
fn a_weekend_margin_is_not_lowered_by_the_discount_and_a_wallet_at_it_survives_the_gaps_start() {
    // Gold's weekend margin is 1.5%, over its 1% bands.
    let mut h = genesis_with_tiers(V106, globex(vec![]), 0, 150, tiers());
    let (a, b) = (client(&mut h, 1, "10000"), client(&mut h, 2, "10000"));
    let close = chicago(2026, 10, 23, 16, 0);
    h.advance_to(close - WEEKEND_LEAD_MS - 2 * MIN_HOLD_MS);
    h.price(GOLD, "2000");
    // `b` reaches tier 1 on a $198k short and holds it into the lead; `a` opens the same short as tier 0.
    only_fill(&trade(&mut h, &b, GOLD, Side::Sell, "99", "2000"));
    mature(&mut h);
    assert_eq!(h.engine.volume_tier(b.account), 1);
    h.advance_to(close - WEEKEND_LEAD_MS);
    h.price(GOLD, "2000");
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    // Both need gold's weekend 1.5% of $198k, the discounted 0.9% band being below it.
    assert_eq!(standing(&h, &a).initial_margin, f("2970"));
    assert_eq!(standing(&h, &b).initial_margin, f("2970"));
    // `b` withdraws down to that requirement, which is what the gap's start reads too, so with gold unchanged the
    // gap's start closes neither out.
    let whole = standing(&h, &b).withdrawable.raw() / Fixed::ONE.raw();
    assert!(withdraw(&mut h, &b, &whole.to_string()).iter().any(|e| matches!(e, Event::WithdrawalQueued { .. })));
    let needs = h.engine.weekend_requirements(b.account)[&GOLD].required;
    assert!(h.equity_and_margin(b.account).0 >= needs, "{needs}");
    h.advance_to(close);
    assert!(fills(&h.cmd(Command::Tick)).is_empty());
}

#[test]
fn a_table_of_the_version_before_reads_the_markets_bands_at_every_tier() {
    // A V103 log cannot name a discount (`tier_margin_discount_bounds.rs`), so its tiers read the bands alone.
    let (mut h, a) = genesis(V103);
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    mature(&mut h);
    assert_eq!(h.engine.volume_tier(a.account), 1);
    assert_eq!(standing(&h, &a).initial_margin, f("1980"));
    assert_eq!(standing(&h, &a).max_leverage[&GOLD], f("100"));
}

#[test]
fn a_preview_and_the_order_it_previews_read_the_discounted_requirement_and_an_order_that_only_it_admits_fills() {
    let (mut h, a) = genesis(V106);
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    mature(&mut h);
    assert_eq!(h.engine.volume_tier(a.account), 1);
    // A further $840k makes $1.038M: tier 1's 0.9% is $9,342 of its $9,960, gold's own 1% $10,380 more than it holds.
    let preview = h.engine.preview_order(a.account, GOLD, Side::Sell, f("420"), false).expect("credited");
    assert_eq!(preview.refused, None);
    assert_eq!((preview.initial_margin, preview.maintenance_margin), (f("9342"), f("5190")));
    assert!(preview.equity < f("10380"), "{}", preview.equity);
    assert!(h.engine.quote(a.account, GOLD, Side::Sell, f("420")).unwrap().declined.is_none());
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "420", "2000"));
    let read = standing(&h, &a);
    assert_eq!((read.initial_margin, read.maintenance_margin), (preview.initial_margin, preview.maintenance_margin));
    assert_eq!(h.equity_and_margin(a.account).0, preview.equity);
}

#[test]
fn a_multi_leg_order_and_its_preview_read_the_discounted_requirement() {
    use common::batch::{legs, multi_order};
    let (mut h, a) = genesis(V106);
    h.price(OIL, "70");
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "99", "2000"));
    mature(&mut h);
    h.price(OIL, "70");
    assert_eq!(h.engine.volume_tier(a.account), 1);
    // Gold $600k more and oil $245k make $1.043M: tier 1's 0.9% is $9,387, the market's 1% $10,430.
    let legs_of = [(GOLD, Side::Sell, f("300")), (OIL, Side::Buy, f("3500"))];
    let preview = h.engine.preview_multi_order(a.account, &legs_of, false).expect("credited");
    assert_eq!(preview.refused, None, "{preview:?}");
    assert_eq!(preview.initial_margin, f("9387"));
    let nonce = h.engine.next_request_nonce(a.account);
    let order = multi_order(
        &h,
        &a,
        a.account,
        nonce,
        legs(&[(GOLD, Side::Sell, "300", "2000"), (OIL, Side::Buy, "3500", "70")]),
        false,
        None,
    );
    let events = h.cmd(order);
    assert!(events.iter().any(|e| matches!(e, Event::MultiOrderAccepted { .. })), "{events:?}");
    assert_eq!(standing(&h, &a).initial_margin, preview.initial_margin);
}

#[test]
fn a_close_out_level_raised_over_a_discount_caps_it_where_it_is_read_and_lowering_it_restores_it() {
    let (mut h, a) = genesis(V106);
    for qty in ["99", "101", "100"] {
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, qty, "2000"));
        mature(&mut h);
    }
    assert_eq!(h.engine.volume_tier(a.account), 3);
    assert_eq!(
        (standing(&h, &a).initial_margin, standing(&h, &a).max_leverage[&GOLD]),
        (f("4200"), f("142.857142857"))
    );
    // The level moves to 75% (a notice, then the parameters at its time), which leaves a band 25% to be discounted:
    // tier 3's 30% is capped at 25%, so an account opening at its leverage is never below the close-out level.
    let level = |h: &mut Harness, closeout_level_bps: i64| {
        let due = h.ts + NOTICE_MS;
        let notice = ParamsNotice {
            profit_fee_bps: None,
            closeout_level_bps: Some(closeout_level_bps),
            stress: None,
            score_tiers: None,
            profit_fee_curve: None,
            volume_tiers: None,
            rollover: None,
            corporate_bounds: None,
            portfolio_grid: None,
            options: None,
            binaries: None,
            pre_open: None,
            effective_at: due,
        };
        assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
        h.advance_to(due);
        let params = ProtocolParams { closeout_level_bps, ..h.engine.params().unwrap().clone() };
        assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
        h.price(GOLD, "2000");
    };
    level(&mut h, 7_500);
    let read = standing(&h, &a);
    assert_eq!(
        (read.initial_margin, read.max_leverage[&GOLD], read.maintenance_margin),
        (f("4500"), f("133.333333333"), f("4500"))
    );
    assert!(read.initial_margin >= read.maintenance_margin);
    // The account read gives the discount in force, the table's 30% capped at 25%, and restores it.
    let discount = |h: &Harness| h.engine.volume_standing(a.account).expect("tiers").margin_discount_bps;
    assert_eq!(discount(&h), Some(2_500));
    level(&mut h, 5_000);
    assert_eq!((standing(&h, &a).initial_margin, discount(&h)), (f("4200"), Some(3_000)));
}

#[test]
fn a_mixed_account_withdrawn_to_its_lead_window_requirement_is_not_closed_out_at_the_gaps_start() {
    // Gold's weekend margin is 1.5% over its 1% bands; BTC has none and 10% bands.
    let mut h = genesis_with_tiers(V106, globex(vec![]), 0, 150, tiers());
    let a = client(&mut h, 1, "10000");
    let close = chicago(2026, 10, 23, 16, 0);
    h.advance_to(close - WEEKEND_LEAD_MS - 4 * MIN_HOLD_MS);
    h.price(GOLD, "2000");
    h.price(BTC, "100000");
    for qty in ["99", "101", "100"] {
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, qty, "2000"));
        mature(&mut h);
    }
    assert_eq!(h.engine.volume_tier(a.account), 3);
    // Into the lead window with a $100k BTC long beside the $600k gold short, at tier 3's 7% on BTC and gold's
    // weekend 1.5%: $7,000 and $9,000.
    h.advance_to(close - WEEKEND_LEAD_MS);
    h.price(GOLD, "2000");
    h.price(BTC, "100000");
    fund(&mut h, &a, "20000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    let read = standing(&h, &a);
    assert_eq!(read.initial_margin, f("16000"));
    // The gap's start reads the same: BTC at the account's 7%, gold at its weekend 1.5%.
    assert_eq!(h.engine.weekend_requirements(a.account)[&GOLD].required, read.initial_margin);
    let whole = read.withdrawable.raw() / Fixed::ONE.raw();
    assert!(withdraw(&mut h, &a, &whole.to_string()).iter().any(|e| matches!(e, Event::WithdrawalQueued { .. })));
    h.advance_to(close);
    assert!(fills(&h.cmd(Command::Tick)).is_empty());
}

#[test]
fn a_gap_a_late_command_catches_up_reads_the_discount_of_the_tier_at_the_gap() {
    let mut h = genesis_with_tiers(V106, globex(vec![]), 0, 150, tiers());
    let a = client(&mut h, 1, "10000");
    let close = chicago(2026, 10, 23, 16, 0);
    h.advance_to(close - WEEKEND_LEAD_MS - 4 * MIN_HOLD_MS);
    h.price(GOLD, "2000");
    h.price(BTC, "100000");
    for qty in ["99", "101", "100"] {
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, qty, "2000"));
        mature(&mut h);
    }
    h.advance_to(close - WEEKEND_LEAD_MS);
    h.price(GOLD, "2000");
    h.price(BTC, "100000");
    fund(&mut h, &a, "20000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    assert_eq!(h.engine.volume_tier(a.account), 3);
    let whole = standing(&h, &a).withdrawable.raw() / Fixed::ONE.raw();
    assert!(withdraw(&mut h, &a, &whole.to_string()).iter().any(|e| matches!(e, Event::WithdrawalQueued { .. })));
    // The node is down past the gap and the volume's thirty days: the first command after it walks the gap at its
    // own time, when the account trades at tier 0 again, but the gap reads the tier it had then, so nothing is
    // closed out at the 16,000 the lead window admitted.
    h.advance_to(close + 31 * DAY_MS);
    let events = h.cmd(Command::Tick);
    assert_eq!(h.engine.volume_tier(a.account), 0);
    assert!(fills(&events).iter().all(|fill| !fill.liquidation), "{events:?}");
}

// ── Helpers ──

/// A table whose tiers a few fills reach, each in a day: $100k counted reaches tier 1, $300k tier 2 and $550k
/// tier 3, with no floor, and from `V106` the discounts `DISCOUNTS` names.
fn tiers() -> Vec<VolumeTier> {
    let thresholds = [0, 100_000, 300_000, 550_000];
    launch_volume_tiers()
        .into_iter()
        .zip(thresholds.into_iter().zip(DISCOUNTS))
        .map(|(tier, (threshold, margin_discount_bps))| VolumeTier {
            threshold: Fixed::from_int(threshold),
            day_divisor: 1,
            margin_discount_bps,
            ..tier
        })
        .collect()
}

fn genesis(version: ProtocolVersion) -> (Harness, Client) {
    let table = if version >= V106 {
        tiers()
    } else {
        tiers().into_iter().map(|tier| VolumeTier { margin_discount_bps: 0, ..tier }).collect()
    };
    let mut h = genesis_with_tiers(version, globex(vec![]), 0, 0, table);
    let a = client(&mut h, 1, "10000");
    h.price(GOLD, "2000");
    (h, a)
}

/// Lets the opening notional count, with gold at $2,000.
fn mature(h: &mut Harness) {
    h.advance(MIN_HOLD_MS);
    h.price(GOLD, "2000");
}

fn standing(h: &Harness, client: &Client) -> MarginStanding {
    h.engine.margin_standing(client.account).expect("credited")
}

#[test]
fn a_bet_costs_the_same_at_every_tier_and_adds_nothing_to_the_requirement() {
    use engine_core::binary::{BinaryParams, VolChange};
    let (mut h, a) = genesis(ProtocolVersion::LATEST);
    let b = common::weekend::client(&mut h, 2, "10000");
    // The binary parameters, by notice as after launch, and BTC's level; BTC trades at 100000 as the harness has it.
    let binaries: BinaryParams = common::binaries::params();
    let due = h.ts + NOTICE_MS;
    let notice =
        ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: due, ..ParamsNotice::default() };
    assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
    h.advance_to(due);
    let params = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
    assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    // Tier 3 for b alone: $600k of gold counted, and held long enough.
    h.price(GOLD, "2000");
    only_fill(&trade(&mut h, &b, GOLD, Side::Sell, "300", "2000"));
    mature(&mut h);
    assert_eq!((h.engine.volume_tier(a.account), h.engine.volume_tier(b.account)), (0, 3));
    h.price(BTC, "100000");
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4500 }));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    let market = h
        .engine
        .markets()
        .values()
        .filter_map(|m| m.spec.binary.as_ref().map(|binary| (binary.expiry_ms, m.spec.id)))
        .min()
        .expect("a ladder lists")
        .1;
    let (before_a, before_b) = (standing(&h, &a).initial_margin, standing(&h, &b).initial_margin);
    let ask = h.engine.binary_quote(market).unwrap().ask;
    let cash = |h: &Harness, c: &Client| h.engine.accounts()[&c.account].balance;
    let (cash_a, cash_b) = (cash(&h, &a), cash(&h, &b));
    for c in [&a, &b] {
        let events = trade(&mut h, c, market, Side::Buy, "10", &ask.to_string());
        assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(fill) if fill.price == ask)), "{events:?}");
    }
    let cost = ask.mul(f("10"));
    assert_eq!(
        (cash(&h, &a), cash(&h, &b)),
        (cash_a - cost, cash_b - cost),
        "a tier's discount leaves a bet's price alone"
    );
    assert_eq!((standing(&h, &a).initial_margin, standing(&h, &b).initial_margin), (before_a, before_b));
}
