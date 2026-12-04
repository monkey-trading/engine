//! The production genesis's knock-out markets: a bull and a bear of every launch market that offers a guaranteed
//! stop, derived by the loader on the next free ids and held to their underlyings term by term.

use std::fs;

use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::market::{MarketSpec, Tier};

use crate::{PRODUCTION_GENESIS, SYMBOLS, on_dev_node};

#[test]
fn every_launch_market_gets_a_bull_and_a_bear_market_that_match_it_term_by_term() {
    let genesis = on_dev_node("knock-outs", &fs::read_to_string(PRODUCTION_GENESIS).unwrap()).genesis;
    let launch = SYMBOLS.len();
    assert_eq!(genesis.markets.len(), 3 * launch, "a bull and a bear for each launch market");
    let first = genesis.markets[..launch].iter().map(|m| m.id).max().unwrap() + 1;
    for (n, market) in genesis.markets[launch..].iter().enumerate() {
        let underlying = &genesis.markets[n / 2];
        let (direction, suffix) =
            if n % 2 == 0 { (KnockOutDirection::Bull, "BULL") } else { (KnockOutDirection::Bear, "BEAR") };
        assert_eq!(market.id, first + n as u32);
        assert_eq!(market.symbol, format!("{}-{suffix}", underlying.symbol));
        assert_eq!(market.knock_out, Some(KnockOutSpec { direction, underlying: underlying.id }));
        assert_eq!(market.margin_tiers, [Tier { up_to: None, bps: 1 }]);
        // The one-bp band and the knock-out terms apart, the listing is the underlying's.
        let like_underlying = MarketSpec {
            id: underlying.id,
            symbol: underlying.symbol.clone(),
            margin_tiers: underlying.margin_tiers.clone(),
            weekend_margin_bps: underlying.weekend_margin_bps,
            knock_out: None,
            ..market.clone()
        };
        assert_eq!(&like_underlying, underlying, "{} is not {} term by term", market.symbol, underlying.symbol);
        let ceiling = |id| genesis.close_spread_ceilings.iter().find(|c| c.market == id).expect("a ceiling");
        assert_eq!(ceiling(market.id).max_close_spread_bps, ceiling(underlying.id).max_close_spread_bps);
    }
    assert_eq!(genesis.close_spread_ceilings.len(), genesis.markets.len());
}
