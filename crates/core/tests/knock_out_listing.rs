//! Knock-out listings after `V103`: a new knock-out market takes its underlying's futures state, one off its
//! underlying's terms is refused naming them as its version does, and the account read states the leverage a
//! knock-out reaches at the account's tier.

mod common;

use common::f;
use common::knock_out::{BULL, FUT, ROLL_AFTER_MS, funded, funded_at, knock_out_of};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::knock_out::KnockOutDirection;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;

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

/// A bear of BTC-USD under id 24, its ceiling adopted a notice ahead and the notice waited out.
fn adopt_bear(h: &mut common::Harness) -> engine_core::market::MarketSpec {
    let btc = h.engine.markets()[&common::BTC].spec.clone();
    let bear = knock_out_of(&btc, 24, "BTC-USD-BEAR2", KnockOutDirection::Bear);
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&common::BTC];
    h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
        market: 24,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(bear.clone()),
    });
    h.advance(NOTICE_MS + 1);
    h.price(common::BTC, "100000");
    bear
}

#[test]
fn a_knock_out_listed_while_its_underlying_is_stressed_starts_at_its_stress_and_keeps_no_floor_of_its_own() {
    let (mut h, _) = funded();
    let bear = adopt_bear(&mut h);
    // BTC's own operator floor, and a 4% move inside the window, which the stress table's 2% trigger reads.
    h.operator_admin(AdminCommand::SetStressFloor { market: Some(common::BTC), level: 1 });
    h.price(common::BTC, "96000");
    let btc = h.engine.markets()[&common::BTC].stress.clone();
    assert_eq!((btc.level, btc.auto, btc.floor), (1, 1, 1));
    h.operator_admin(AdminCommand::UpsertMarket(bear));
    let listed = &h.engine.markets()[&24].stress;
    // It takes the move's automatic level at once, its history with it, but the floor stays the underlying's own.
    assert_eq!((listed.level, listed.auto, listed.floor, listed.floor_set_at), (1, btc.auto, 0, None));
    assert_eq!(listed.move_window, btc.move_window);
}

#[test]
fn a_knock_out_listed_before_its_version_keeps_its_own_operator_floor_when_the_version_activates() {
    let (mut h, _) = common::knock_out::before_activation();
    h.operator_admin(AdminCommand::SetStressFloor { market: Some(BULL), level: 1 });
    let own = h.engine.markets()[&BULL].stress.clone();
    assert_eq!((own.floor, own.floor_set_at.is_some()), (1, true));
    h.admin(AdminCommand::ActivateProtocol { version: engine_core::protocol::ProtocolVersion::V103 });
    let kept = &h.engine.markets()[&BULL].stress;
    assert_eq!((kept.floor, kept.floor_set_at), (own.floor, own.floor_set_at));
    assert_eq!(h.engine.markets()[&common::BTC].stress.floor, 0, "the underlying's floor is not the knock-out's");
}

/// A knock-out listing off its underlying's terms is refused naming them: from `V122` its sources among them, and
/// before it in the words the logs of those versions carry, which a replay of them must give again.
#[test]
fn a_knock_out_listing_off_its_underlyings_terms_is_refused_in_its_versions_words() {
    for (version, terms) in [
        (ProtocolVersion::V121, "minimum level distance and guaranteed-stop terms"),
        (ProtocolVersion::LATEST, "minimum level distance, guaranteed-stop terms and sources"),
    ] {
        let (mut h, _) = funded_at(version);
        let fut = h.engine.markets()[&FUT].spec.clone();
        let mut bear = knock_out_of(&fut, 23, "US500-BEAR", KnockOutDirection::Bear);
        bear.price_rules.max_age_ms += 1;
        let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&FUT];
        h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
            market: 23,
            max_close_spread_bps: ceiling,
            effective_at: h.ts + NOTICE_MS,
            listing: Some(bear.clone()),
        });
        h.advance(NOTICE_MS + 1);
        let reason = format!(
            "a knock-out market takes its underlying's schedule, price rules, quote currency, financing, contracts, \
             spread bands, {terms}"
        );
        let events = h.operate(AdminCommand::UpsertMarket(bear));
        assert!(events.contains(&Event::AdminRejected { reason }), "{version:?}: {events:?}");
    }
}
