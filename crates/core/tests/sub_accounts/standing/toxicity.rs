//! From `V98`, the toxicity score is the owner's: a sub-account's markouts score its owner, whose add-on prices
//! every account of the owner, and a round trip is matched within one account; before `V98` each account is scored
//! alone.

use engine_core::Fixed;
use engine_core::protocol::ProtocolVersion;
use engine_core::toxicity::ToxicityStanding;
use engine_core::types::{AccountId, Side};

use crate::common::toxicity::{BAND_BPS, OFF_GRID_MS, mark};
use crate::common::{BTC, Client, Harness, f};
use crate::standing::{V97, V98, family, fill};

#[test]
fn a_sub_accounts_markouts_score_the_owner_and_its_add_on_prices_every_account() {
    // 25 buys in the first sub-account, each followed a horizon later by a rise of 2bp, score about 8.9: the
    // second tier, 5bp.
    let (mut h, owner, subs) = toxic(V98);
    let read = |h: &Harness, account: AccountId| h.engine.toxicity_standing(account).expect("V54 scores");
    let scored = read(&h, owner.account);
    assert_eq!((scored.tier, scored.add_on_bps, scored.fills), (2, 5, f("25")));
    assert_eq!((read(&h, subs[0]), read(&h, subs[1])), (scored.clone(), scored));
    // The main account's next buy and the second sub-account's pay the add-on, though neither traded before.
    let mid = h.engine.markets()[&BTC].mark.expect("priced").to_string();
    for account in [owner.account, subs[1]] {
        assert_eq!(fill(&mut h, &owner, account, (BTC, Side::Buy, "0.1"), &mid).spread_bps, BAND_BPS + 5);
    }
}

#[test]
fn before_v98_a_sub_accounts_markouts_score_it_alone() {
    let (mut h, owner, subs) = toxic(V97);
    let read = |h: &Harness, account: AccountId| h.engine.toxicity_standing(account).expect("V54 scores");
    assert_eq!(read(&h, subs[0]).tier, 2);
    assert_eq!(
        (read(&h, owner.account), read(&h, subs[1])),
        (ToxicityStanding::default(), ToxicityStanding::default())
    );
    let mid = h.engine.markets()[&BTC].mark.expect("priced").to_string();
    assert_eq!(fill(&mut h, &owner, owner.account, (BTC, Side::Buy, "0.1"), &mid).spread_bps, BAND_BPS);
}

#[test]
fn a_round_trip_is_matched_within_one_account_and_not_across_two() {
    // A buy and a sell at one index in the same account match and score nothing; in two accounts each scores.
    let (mut h, owner, subs) = family(V98);
    h.advance(OFF_GRID_MS);
    h.price(BTC, "100000");
    fill(&mut h, &owner, subs[0], (BTC, Side::Buy, "0.1"), "100000");
    fill(&mut h, &owner, subs[0], (BTC, Side::Sell, "0.1"), "100000");
    mark(&mut h, "100000");
    assert_eq!(h.engine.toxicity_standing(owner.account).expect("V54 scores").fills, Fixed::ZERO);
    fill(&mut h, &owner, subs[0], (BTC, Side::Buy, "0.1"), "100000");
    fill(&mut h, &owner, subs[1], (BTC, Side::Sell, "0.1"), "100000");
    mark(&mut h, "100000");
    assert_eq!(h.engine.toxicity_standing(owner.account).expect("V54 scores").fills, f("2"));
}

// ── Helpers ──

/// `family(version)` once the first sub-account has bought 0.1 BTC 25 times, each followed a horizon later by a
/// rise of 2bp, off the markout spread's sampling grid so its spread stays at the 1bp floor.
fn toxic(version: ProtocolVersion) -> (Harness, Client, [AccountId; 2]) {
    let (mut h, owner, subs) = family(version);
    h.advance(OFF_GRID_MS);
    h.price(BTC, "100000");
    let mut mid = f("100000");
    for _ in 0..25 {
        fill(&mut h, &owner, subs[0], (BTC, Side::Buy, "0.1"), &mid.to_string());
        mid += f("20");
        mark(&mut h, &mid.to_string());
    }
    (h, owner, subs)
}
