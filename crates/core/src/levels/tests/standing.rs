//! From `V98`, a sub-account's level keys follow its owner's standing: a fill or markout of any account of the owner
//! reads the inputs of every account of the owner again and schedules each one's next read from all of their books
//! and the owner's score, so a lot another account counts, which moves the tier pricing the sub-account's close, and
//! the owner's score decaying past its tier, each re-key its levels.

use super::*;
use crate::auth::RequestAuth;
use crate::command::PositionLevelsRequest;
use crate::common::close_spread::evidence;
use crate::common::sub_accounts::{factory, open, order_as, sub, transfer};
use crate::eip712;
use crate::volume_tier::MIN_HOLD_MS;

#[test]
fn a_lot_the_main_account_counts_re_keys_a_sub_accounts_stop_loss_when_it_moves_the_owners_tier() {
    let (mut h, owner, account) = family();
    let owner = &owner;
    // The sub-account holds 3 BTC with a stop loss, whose close of about $270k crosses tier 0's first band at
    // $250k and stays inside tier 1's at $500k. The main account buys $600k on each of two days, which with the
    // sub-account's $300k reach tier 1 once the second day's lot matures; alone the sub-account stays at tier 0.
    buy(&mut h, owner, account, "3", "100000");
    let events = set_for(&mut h, owner, account, levels(None, Some("90000")));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelsSet { .. })), "{events:?}");
    buy(&mut h, owner, owner.account, "6", "100000");
    h.advance(DAY_MS);
    h.price(BTC, "100000");
    buy(&mut h, owner, owner.account, "6", "100000");
    h.engine.assert_level_keys_current();
    let before = stop_key(&h, account);
    assert_eq!(h.engine.best_price_share(account), Some(2_500));
    h.advance(MIN_HOLD_MS);
    h.price(BTC, "100000");
    assert_eq!(h.engine.best_price_share(account), Some(5_000));
    h.engine.assert_level_keys_current();
    // The cheaper close reaches the stop at a lower mid.
    let after = stop_key(&h, account);
    assert!(after.mid < before.mid, "{after:?} {before:?}");
}

#[test]
fn the_owners_score_decaying_past_its_tier_re_keys_a_sub_accounts_stop_loss() {
    let (mut h, owner, account) = family();
    let owner = &owner;
    // The main account's 25 buys, each followed a horizon later by a 4bp rise off the markout spread's sampling
    // grid, give the owner's score a tier, whose add-on prices the sub-account's close.
    h.advance(2_500);
    let mut mid = Fixed::from_int(100_000);
    h.price(BTC, &mid.to_string());
    for _ in 0..25 {
        buy(&mut h, owner, owner.account, "0.1", &mid.to_string());
        mid += Fixed::from_int(40);
        h.advance(crate::toxicity::HORIZON_MS);
        h.price(BTC, &mid.to_string());
    }
    assert!(h.engine.toxicity_add_on_bps(account) > 0);
    buy(&mut h, owner, account, "1", &mid.to_string());
    let stop = mid.mul_bps(9_000).to_string();
    let events = set_for(&mut h, owner, account, levels(None, Some(&stop)));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelsSet { .. })), "{events:?}");
    let before = stop_key(&h, account);
    // An hour at a time, with nothing of the family trading, the score decays below the fills a tier needs.
    let mut hours = 0;
    while h.engine.toxicity_add_on_bps(account) > 0 {
        hours += 1;
        assert!(hours <= 96, "the add-on lasted four days");
        h.advance(HOUR_MS);
        h.price(BTC, &mid.to_string());
        h.engine.assert_level_keys_current();
    }
    // The close without the add-on reaches the stop at a lower mid.
    let after = stop_key(&h, account);
    assert!(after.mid < before.mid, "{after:?} {before:?}");
}

/// `setup_at(V98)` with the factory recorded and client 10's sub-account 0 open, holding $1,000,000.
fn family() -> (Harness, Client, crate::types::AccountId) {
    let (mut h, mut clients) = setup_at(ProtocolVersion::V98);
    let owner = clients.swap_remove(0);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    assert!(matches!(open(&mut h, &owner, 0)[..], [Event::SubAccountOpened(_)]));
    let account = sub(&owner, 0);
    assert!(matches!(transfer(&mut h, &owner, owner.account, account, "1000000")[..], [Event::FundsTransferred(_), _]));
    (h, owner, account)
}

/// The key of `account`'s stop loss in BTC, the only level it holds.
fn stop_key(h: &Harness, account: crate::types::AccountId) -> crate::levels::LevelKey {
    let keys = h.engine.hot_indexes.as_ref().expect("built").levels.markets[&BTC].keys[&account];
    keys.into_iter().flatten().next().expect("a stop loss key")
}

/// `owner`'s market buy of `qty` BTC for its account `account`, quoted at `quoted`, which must fill.
fn buy(h: &mut Harness, owner: &Client, account: crate::types::AccountId, qty: &str, quoted: &str) {
    let events = order_as(h, owner, account, BTC, Side::Buy, qty, quoted, owner.account);
    assert!(events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.account == account)), "{events:?}");
}

/// `owner`'s signed, screened request setting `levels` on its account `account`'s BTC position.
fn set_for(
    h: &mut Harness,
    owner: &Client,
    account: crate::types::AccountId,
    levels: crate::levels::PositionLevels,
) -> Vec<Event> {
    let mut request = PositionLevelsRequest {
        account,
        market: BTC,
        take_profit: levels.take_profit,
        stop_loss: levels.stop_loss,
        trail_bps: None,
        guaranteed_stop: false,
        auth: None,
    };
    let (nonce, expires_at) = (h.engine.next_request_nonce(account), h.ts + 60_000);
    let hash = eip712::position_levels_hash(&owner.domain, &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&owner.key, &hash), pq: None });
    let ev = evidence(h, hash, Some(owner.account), None);
    h.cmd(Command::AccessSetPositionLevels { request, evidence: ev })
}
