//! Knock-out listings after `V103`: a new knock-out market takes its underlying's futures state, and the account
//! read states the leverage a knock-out reaches at the account's tier.

mod common;

use common::f;
use common::knock_out::{BULL, FUT, ROLL_AFTER_MS, funded, knock_out_of};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::knock_out::KnockOutDirection;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::price::SourceQuote;

#[test]
fn a_knock_out_listed_after_a_roll_starts_from_its_underlyings_futures_state() {
    let (mut h, _) = funded();
    // Its ceiling is adopted a notice ahead, as any ceiling is.
    let fut = h.engine.markets()[&FUT].spec.clone();
    let bear = knock_out_of(&fut, 23, "US500-BEAR", KnockOutDirection::Bear);
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&FUT];
    h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
        market: 23,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(bear.clone()),
    });
    h.advance(NOTICE_MS + 1);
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
    // A bear listed now takes the roll's adjustment.
    // The quotes have aged out, so only the copied mark can carry a roll from it.
    h.advance(600_000);
    h.operator_admin(AdminCommand::UpsertMarket(bear));
    assert_eq!(h.engine.markets()[&23].futures, h.engine.markets()[&FUT].futures);
    assert_eq!(h.engine.markets()[&23].mark, h.engine.markets()[&FUT].mark, "a roll from the mark needs it");
    let quoted = prices(&h, "ESH7", ["6050", "6051"]);
    h.cmd(quoted);
    let mid = |market| h.engine.markets()[&market].index(h.ts).map(|index| index.mid);
    assert_eq!(mid(FUT), mid(23));
}

#[test]
fn the_account_read_states_a_knock_outs_leverage_at_the_accounts_tier() {
    let (h, a) = funded();
    let reach = h.engine.margin_standing(a.account).expect("credited").max_leverage[&BULL];
    // Tier 0: a level 5% away, the premium's 2 bp and the 1 bp band: about 19.9x, not the band's 10,000x.
    assert!(reach > f("19") && reach < f("20"), "{reach}");
}
