//! From `V98`, a sub-account's standing is its owner's, through `Engine::apply`: the volume every account of an
//! owner counts reaches one tier, which each of them trades at with its best-price bound, margin floor, fee and
//! financing discounts, request rate and resting-order limit, each account still resting its own orders; before
//! `V98` each account trades at its own tier. The toxicity score is in `standing/toxicity.rs` and emissions are in
//! `standing/emissions.rs`.

use engine_core::command::{AdminCommand, Command};
use engine_core::event::{Event, Fill, Reject};
use engine_core::holding_fee::DEFAULT_PROFIT_FEE_CURVE;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Side};
use engine_core::volume_tier::{
    ACTIVATION_EMISSIONS_BOOSTS_BPS, ACTIVATION_FEE_DISCOUNTS_BPS, ACTIVATION_FINANCING_DISCOUNTS_BPS, MIN_HOLD_MS,
    VolumeTier,
};
use engine_core::{Engine, Fixed};

use crate::common::events::only_fill;
use crate::common::sub_accounts::{factory, open, order_as, rest_for, sub, transfer};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{GOLD, client, genesis_with_params, globex};
use crate::common::{BTC, Client, ETH, Harness, f};

pub(crate) const V97: ProtocolVersion = ProtocolVersion::V97;
pub(crate) const V98: ProtocolVersion = ProtocolVersion::V98;
const MINUTE_MS: i64 = 60_000;

#[test]
fn every_accounts_volume_counts_toward_the_owners_one_tier() {
    // $150k of gold from each account: alone each would reach tier 1, together they reach tier 2.
    let own = gold_standings(V97);
    let (mut h, owner, subs) = family(V98);
    let accounts = [owner.account, subs[0], subs[1]];
    // Until the sells have been held a minute, every account reads all three as pending.
    let sold: Fixed = accounts
        .iter()
        .map(|account| {
            let sell = fill(&mut h, &owner, *account, (GOLD, Side::Sell, "75"), "2000");
            sell.qty.mul(sell.price)
        })
        .sum();
    for account in accounts {
        let standing = h.engine.volume_standing(account).expect("V59 counts volume");
        assert_eq!((standing.tier, standing.matured, standing.pending), (0, Fixed::ZERO, sold));
    }
    h.advance(MIN_HOLD_MS);
    reprice(&mut h);
    let counted: Fixed = own.iter().map(|(_, matured)| *matured).sum();
    assert_eq!(counted, sold);
    assert!(own.iter().all(|(tier, _)| *tier == 1), "{own:?}");
    for account in accounts {
        let standing = h.engine.volume_standing(account).expect("V59 counts volume");
        assert_eq!((h.engine.volume_tier(account), standing.tier, standing.matured), (2, 2, counted));
        assert_eq!(standing.best_price_bounds[&BTC], f("1000000"));
    }
    // The owner's sub-accounts read the same from the derived index as by derivation, on a decoded copy that has
    // no index yet.
    let copy: Engine = serde_json::from_value(serde_json::to_value(&h.engine).unwrap()).unwrap();
    assert!(h.engine.indexes_match_restore());
    assert_eq!(copy.sub_accounts_of(owner.account), [(0, subs[0]), (1, subs[1])]);
    assert_eq!(copy.volume_standing(subs[0]), h.engine.volume_standing(subs[0]));
    // Each account keeps its own book of what it opened.
    assert!(
        accounts.iter().all(|account| h.engine.account_volume(*account).is_some_and(|book| !book.opening.is_empty()))
    );
    // A sub-account's $600k BTC buy pays the first band's 1bp on all of it, inside tier 2's $1M bound.
    assert_eq!(fill(&mut h, &owner, subs[1], (BTC, Side::Buy, "6"), "100000").price, f("100010"));
}

#[test]
fn before_v98_each_account_trades_at_its_own_tier_and_limit() {
    let (mut h, owner, subs) = family(V97);
    count_gold(&mut h, &owner, &[owner.account, subs[0], subs[1]], "75");
    for account in [owner.account, subs[0], subs[1]] {
        let standing = h.engine.volume_standing(account).expect("V59 counts volume");
        assert_eq!((standing.tier, standing.best_price_bounds[&BTC]), (1, f("500000")));
    }
    // The same buy pays 1bp on tier 1's $500k and 2bp on the $100k past it: $70 over 6 units, rounded up.
    assert_eq!(fill(&mut h, &owner, subs[1], (BTC, Side::Buy, "6"), "100000").price, f("100011.666666667"));
    // A sub-account that never traded rests at tier 0's two orders, though its owner is at tier 1.
    let (mut h, owner, subs) = family(V97);
    count_gold(&mut h, &owner, &[owner.account], "75");
    assert_eq!(rests(&mut h, &owner, subs[0], 3), Reject::TierOrderLimit { tier: 0, max: 2 });
}

#[test]
fn a_sub_account_that_never_traded_takes_its_owners_benefits_and_margin_floor() {
    // $488k of gold from the main account alone reaches tier 2.
    let (mut h, owner, subs) = family(V98);
    count_gold(&mut h, &owner, &[owner.account], "244");
    let stranger = client(&mut h, 9, "200000");
    assert_eq!((h.engine.volume_tier(subs[0]), h.engine.volume_tier(stranger.account)), (2, 0));
    // Tier 2 sets no margin floor, so BTC's 10% lets the sub-account take 10x, where tier 0's 20% floor gives 5x.
    let leverage =
        |h: &Harness, account: AccountId| h.engine.margin_standing(account).expect("funded").max_leverage[&BTC];
    assert_eq!((leverage(&h, subs[0]), leverage(&h, stranger.account)), (f("10"), f("5")));
    // Its requests are admitted at tier 2's rate.
    assert_eq!(h.engine.request_limit(subs[0]).map(|limit| (limit.tier, limit.per_second)), Some((2, 3)));
    // A winning close past the curve pays the base less tier 2's tenth, 9%, where the stranger pays 10%.
    let win = |h: &mut Harness, account: AccountId, signer: &Client| {
        h.price(BTC, "100000");
        fill(h, signer, account, (BTC, Side::Buy, "0.1"), "100000");
        h.advance(45 * MINUTE_MS);
        h.price(BTC, "101000");
        fill(h, signer, account, (BTC, Side::Sell, "0.1"), "101000").profit_fee_bps
    };
    assert_eq!(win(&mut h, subs[0], &owner), Some(900));
    assert_eq!(win(&mut h, stranger.account, &stranger), Some(1_000));
    // Over the rollover, its markup is cut by tier 2's tenth, as the main account's is, and the stranger's is not.
    h.price(BTC, "100000");
    fill(&mut h, &owner, subs[0], (BTC, Side::Buy, "0.1"), "100000");
    fill(&mut h, &owner, owner.account, (BTC, Side::Buy, "0.1"), "100000");
    fill(&mut h, &stranger, stranger.account, (BTC, Side::Buy, "0.1"), "100000");
    h.advance_to(h.engine.next_rollover().expect("scheduled"));
    h.cmd(Command::Tick);
    let rows = h.engine.take_derived().financing;
    let charged = |account: AccountId| {
        rows.iter().find(|row| row.account == account && row.market == BTC).map(|row| row.amount).expect("financed")
    };
    let (cut, main, full) = (charged(subs[0]), charged(owner.account), charged(stranger.account));
    assert!(cut == main && cut < full, "{cut} {main} {full}");
}

#[test]
fn each_account_rests_its_own_orders_up_to_the_owners_tiers_limit() {
    // Tier 2 allows four resting orders an account.
    let (mut h, owner, subs) = family(V98);
    count_gold(&mut h, &owner, &[owner.account], "244");
    for account in [owner.account, subs[0], subs[1]] {
        assert_eq!(rests(&mut h, &owner, account, 5), Reject::TierOrderLimit { tier: 2, max: 4 });
    }
}

// ── Helpers ──

/// The tier table these tests count into: $100k counted in a day reaches tier 1, $400k tier 2 and $600k tier 3,
/// with the activation's benefits by position, margin floors of 20% at tiers 0 and 1 and none above, resting-order
/// limits of 2, 3, 4 and 5, and request rates of 1, 2, 3 and 4 a second.
pub(crate) fn tiers() -> Vec<VolumeTier> {
    [(0, 2_500, 2_000), (100_000, 5_000, 2_000), (400_000, 10_000, 0), (600_000, 25_000, 0)]
        .into_iter()
        .enumerate()
        .map(|(at, (usd, best_price_share_bps, margin_floor_bps))| VolumeTier {
            threshold: Fixed::from_int(usd),
            day_divisor: 1,
            best_price_share_bps,
            margin_floor_bps,
            max_resting_orders: at + 2,
            requests_per_second: at as u32 + 1,
            fee_discount_bps: ACTIVATION_FEE_DISCOUNTS_BPS[at],
            financing_discount_bps: ACTIVATION_FINANCING_DISCOUNTS_BPS[at],
            emissions_boost_bps: ACTIVATION_EMISSIONS_BOOSTS_BPS[at],
            margin_discount_bps: 0,
        })
        .collect()
}

/// A log at `version` with `tiers()`, the sub-account factory recorded, BTC at $100,000, ETH at $2,500 and gold at
/// $2,000, and the owner, client 1, holding $600,000 in its main account, with its sub-accounts 0 and 1 open and
/// $200,000 moved into each.
pub(crate) fn family(version: ProtocolVersion) -> (Harness, Client, [AccountId; 2]) {
    let params =
        ProtocolParams { volume_tiers: tiers(), profit_fee_curve: DEFAULT_PROFIT_FEE_CURVE.to_vec(), ..v54_params() };
    let mut h = genesis_with_params(version, globex(vec![]), 0, 0, params);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    reprice(&mut h);
    let owner = client(&mut h, 1, "1000000");
    let subs = [0, 1].map(|index| {
        assert!(matches!(open(&mut h, &owner, index)[..], [Event::SubAccountOpened(_)]));
        sub(&owner, index)
    });
    for account in subs {
        let moved = transfer(&mut h, &owner, owner.account, account, "200000");
        assert!(matches!(moved[..], [Event::FundsTransferred(_), Event::FundsReceived(_)]), "{moved:?}");
    }
    (h, owner, subs)
}

/// `signer`'s market order for `account` of `qty` in `market` on `side`, quoted at `quoted`, which must fill.
pub(crate) fn fill(
    h: &mut Harness,
    signer: &Client,
    account: AccountId,
    (market, side, qty): (MarketId, Side, &str),
    quoted: &str,
) -> Fill {
    only_fill(&order_as(h, signer, account, market, side, qty, quoted, signer.account)).clone()
}

/// Sells `qty` gold at $2,000 from each of `accounts`, then lets the sells mature and prices every market again.
pub(crate) fn count_gold(h: &mut Harness, owner: &Client, accounts: &[AccountId], qty: &str) {
    for account in accounts {
        fill(h, owner, *account, (GOLD, Side::Sell, qty), "2000");
    }
    h.advance(MIN_HOLD_MS);
    reprice(h);
}

/// Gold at $2,000, ETH at $2,500 and BTC at $100,000.
pub(crate) fn reprice(h: &mut Harness) {
    for (market, mid) in [(GOLD, "2000"), (ETH, "2500"), (BTC, "100000")] {
        h.price(market, mid);
    }
}

/// Each account's tier and counted volume once `family(version)`'s three accounts have each sold $150k of gold.
fn gold_standings(version: ProtocolVersion) -> [(usize, Fixed); 3] {
    let (mut h, owner, subs) = family(version);
    let accounts = [owner.account, subs[0], subs[1]];
    count_gold(&mut h, &owner, &accounts, "75");
    accounts.map(|account| {
        let standing = h.engine.volume_standing(account).expect("V59 counts volume");
        (standing.tier, standing.matured)
    })
}

/// Rests `orders` BTC bids for the owner's account `account`, each accepted but the last, whose refusal it returns.
fn rests(h: &mut Harness, owner: &Client, account: AccountId, orders: usize) -> Reject {
    for placed in 1..orders {
        let events = rest_for(h, owner, account, (BTC, Side::Buy, "0.01"), "90000");
        assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{placed}: {events:?}");
    }
    match &rest_for(h, owner, account, (BTC, Side::Buy, "0.01"), "90000")[..] {
        [Event::OrderRejected { reason, .. }] => reason.clone(),
        other => panic!("one refusal: {other:?}"),
    }
}
