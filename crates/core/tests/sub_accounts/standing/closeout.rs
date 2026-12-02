//! From `V98`, a sub-account's portfolio close-out scores a group's later members at the tier its earlier fills
//! leave its owner, counting the volume of every account of the owner, as `portfolio_new_risk/closeout_tier.rs`
//! scores an account's own.

use engine_core::Fixed;
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};
use engine_core::volume_tier::{MIN_HOLD_MS, VolumeTier, launch_volume_tiers};

use crate::common::events::fills;
use crate::common::portfolio::{pairs, params_with};
use crate::common::sub_accounts::{factory, open, sub, transfer};
use crate::common::weekend::{GOLD, client, genesis_with_params, globex};
use crate::common::{AAPL, BTC, ETH, f};
use crate::standing::{V97, V98, fill};

#[test]
fn a_sub_accounts_close_out_scores_its_later_members_at_its_owners_tier() {
    // The sub-account holds `closeout_tier.rs`'s book: BTC long and ETH short, each $1M, and $200k of AAPL, on
    // $250k, $2.2M counted; the main account's $500k of gold brings the owner to $2.7M, short of tier 1 at $3M,
    // where the base profit fee is waived. BTC falls to 58,400 and its $584k close-out lifts the owner, not the
    // sub-account alone, to tier 1: there the pair restores the level and AAPL stays, while scored at the
    // sub-account's own tier 0, AAPL, gaining more per dollar, closes first.
    assert_eq!(close_out(V98), (vec![BTC, ETH], f("1000")));
    assert_eq!(close_out(V97), (vec![AAPL, BTC, ETH], Fixed::ZERO));
}

/// The close-out above at `version`: the markets it closes in order, and the AAPL left.
fn close_out(version: ProtocolVersion) -> (Vec<MarketId>, Fixed) {
    let tiers: Vec<VolumeTier> = (launch_volume_tiers().into_iter().take(2).enumerate())
        .map(|(n, tier)| VolumeTier {
            threshold: Fixed::from_int(3_000_000 * n as i64),
            day_divisor: 1,
            best_price_share_bps: 2_500 * (1 + 3 * n as i64),
            fee_discount_bps: 10_000 * n as i64,
            ..tier
        })
        .collect();
    let params = ProtocolParams { volume_tiers: tiers, ..params_with(pairs(5_000)) };
    let mut h = genesis_with_params(version, globex(vec![]), 750, 0, params);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    let owner = client(&mut h, 1, "1000000");
    assert!(matches!(open(&mut h, &owner, 0)[..], [Event::SubAccountOpened(_)]));
    let account = sub(&owner, 0);
    assert!(matches!(transfer(&mut h, &owner, owner.account, account, "250000")[..], [Event::FundsTransferred(_), _]));
    h.price(GOLD, "2000");
    fill(&mut h, &owner, owner.account, (GOLD, Side::Buy, "250"), "2000");
    for (market, side, qty, price) in
        [(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "250", "4000"), (AAPL, Side::Buy, "1000", "200")]
    {
        h.price(market, price);
        fill(&mut h, &owner, account, (market, side, qty), price);
    }
    h.advance(MIN_HOLD_MS + 1_000);
    for (market, price) in [(GOLD, "2000"), (BTC, "100000"), (ETH, "3200"), (AAPL, "200")] {
        assert!(fills(&h.price(market, price)).is_empty());
    }
    assert_eq!(h.engine.volume_tier(account), 0);
    let events = h.price(BTC, "58400");
    let closed = fills(&events).into_iter().filter(|fill| fill.liquidation).map(|fill| fill.market).collect();
    (closed, h.engine.accounts()[&account].position(AAPL).qty)
}
