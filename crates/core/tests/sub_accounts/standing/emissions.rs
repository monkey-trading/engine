//! From `V98`, MONKEY emissions are the owner's: every account's losses weigh one allocation to the owner, a
//! sub-account's write-off is charged against the owner's earned weight, and the owner's weight is forfeited while
//! any of its accounts holds negative cash at the cutoff; the activation joins each sub-account's toxicity score,
//! open period result and emission ledger to its owner's, leaving its entitlement at its address.

use engine_core::Fixed;
use engine_core::command::AdminCommand;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Side};

use crate::common::emissions::{allocations, next_period};
use crate::common::toxicity::mark;
use crate::common::weekend::GOLD;
use crate::common::{BTC, Client, ETH, Harness};
use crate::standing::{V97, V98, family, fill, reprice};

/// The period budget, in base units.
const BUDGET: u128 = 1_000_000;

#[test]
fn every_accounts_losses_weigh_one_allocation_to_the_owner() {
    let (mut h, owner, subs) = emitting(V98);
    let lost = lose_in_each(&mut h, &owner, subs);
    let allocated = allocations(&next_period(&mut h));
    assert_eq!(allocated.len(), 1, "{allocated:?}");
    let (account, _, weight, amount) = allocated[0];
    assert_eq!((account, weight, amount), (owner.account, lost.iter().copied().sum(), BUDGET));
    assert_eq!(h.engine.entitlement(owner.account), TokenUnits(BUDGET));
    assert!(subs.iter().all(|account| h.engine.entitlement(*account) == TokenUnits(0)));
    // Before `V98` each account's own loss earns its own share.
    let (mut h, owner, subs) = emitting(V97);
    let lost = lose_in_each(&mut h, &owner, subs);
    let allocated = allocations(&next_period(&mut h));
    let shares: Vec<(AccountId, Fixed)> = allocated.iter().map(|(account, _, weight, _)| (*account, *weight)).collect();
    let mut each: Vec<(AccountId, Fixed)> = [owner.account, subs[0], subs[1]].into_iter().zip(lost).collect();
    each.sort();
    assert_eq!(shares, each);
}

#[test]
fn a_bust_sub_accounts_write_off_is_charged_against_the_owners_earned_weight() {
    // The main account earns weight; then the first sub-account's cash goes negative and, a period later, a gap
    // closes it out flat and the house writes its balance off. The owner's weight is forfeited for the period that
    // ends on the negative cash, and the write-off, which no loss of that later period absorbs, is the owner's debt.
    let (mut h, owner, subs) = emitting(V98);
    let earned = lose(&mut h, &owner, owner.account, (GOLD, "20"), ("2000", "1900"));
    assert_eq!(
        allocations(&next_period(&mut h)).iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(),
        [(owner.account, earned)]
    );
    let written_off = bust(&mut h, &owner, subs[0]);
    assert!(written_off.is_positive() && written_off < earned, "{written_off} {earned}");
    assert_eq!(h.engine.emission_debt(owner.account), written_off);
    assert_eq!(h.engine.emission_earned(owner.account), earned - written_off);
    assert_eq!((h.engine.emission_debt(subs[0]), h.engine.emission_earned(subs[0])), (Fixed::ZERO, Fixed::ZERO));
    // The owner's next loss pays the debt down before any of it earns.
    let next = lose(&mut h, &owner, owner.account, (GOLD, "20"), ("2000", "1900"));
    let allocated = allocations(&next_period(&mut h));
    assert_eq!(allocated.iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), [(owner.account, next - written_off)]);
    // Before `V98` the sub-account never earned, so nothing is charged and the owner keeps all it earned.
    let (mut h, owner, subs) = emitting(V97);
    let earned = lose(&mut h, &owner, owner.account, (GOLD, "20"), ("2000", "1900"));
    next_period(&mut h);
    bust(&mut h, &owner, subs[0]);
    assert_eq!((h.engine.emission_debt(owner.account), h.engine.emission_earned(owner.account)), (Fixed::ZERO, earned));
    assert_eq!(h.engine.emission_debt(subs[0]), Fixed::ZERO);
}

#[test]
fn the_activation_joins_each_sub_accounts_score_result_and_ledger_to_its_owner() {
    for main_scored in [true, false] {
        let (mut h, owner, subs) = emitting(V97);
        // Under `V97` the first sub-account earns a period's weight and an entitlement of its own.
        lose(&mut h, &owner, subs[0], (BTC, "0.1"), ("100000", "99000"));
        next_period(&mut h);
        let (entitled, earned) = (h.engine.entitlement(subs[0]), h.engine.emission_earned(subs[0]));
        assert!(entitled.0 > 0 && earned.is_positive());
        // In the next period both sub-accounts, and with `main_scored` the main account, lose on BTC, and their
        // fills score.
        let traders = if main_scored { vec![owner.account, subs[0], subs[1]] } else { subs.to_vec() };
        let lost: Fixed =
            traders.iter().map(|account| lose(&mut h, &owner, *account, (BTC, "0.1"), ("100000", "99500"))).sum();
        mark(&mut h, "100000");
        let fills = |h: &Harness, account: AccountId| h.engine.toxicity_standing(account).expect("V54 scores").fills;
        assert!(traders.iter().all(|account| fills(&h, *account).is_positive()));
        assert_eq!(fills(&h, owner.account).is_positive(), main_scored);
        let scored: Fixed = [owner.account, subs[0], subs[1]].iter().map(|account| fills(&h, *account)).sum();
        h.admin(AdminCommand::ActivateProtocol { version: V98 });
        // The owner holds the joined score, the joined open result and the sub-account's ledger.
        assert!([owner.account, subs[0], subs[1]].iter().all(|account| fills(&h, *account) == scored));
        let results = h.engine.period_results();
        assert!(!results.contains_key(&subs[0]) && !results.contains_key(&subs[1]));
        assert_eq!(-results[&owner.account].realised, lost);
        assert_eq!((h.engine.emission_earned(owner.account), h.engine.emission_earned(subs[0])), (earned, Fixed::ZERO));
        // The entitlement it earned before stays at its address, and the open period allocates to the owner alone.
        assert_eq!(h.engine.entitlement(subs[0]), entitled);
        let allocated = allocations(&next_period(&mut h));
        assert_eq!(allocated.iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), [(owner.account, lost)]);
    }
}

#[test]
fn the_activation_joins_a_sub_accounts_emission_debt_which_the_owners_next_loss_pays() {
    // Under `V97` the main account and the first sub-account each earn a period's weight; then the sub-account's
    // write-off, which no loss of its period absorbs, is charged against the weight it earned.
    let (mut h, owner, subs) = emitting(V97);
    let main = lose(&mut h, &owner, owner.account, (GOLD, "20"), ("2000", "1900"));
    let sub = lose(&mut h, &owner, subs[0], (BTC, "0.1"), ("100000", "99000"));
    next_period(&mut h);
    let written_off = bust(&mut h, &owner, subs[0]);
    let debt = h.engine.emission_debt(subs[0]);
    assert!(debt.is_positive() && debt == sub.min(written_off), "{debt} {sub} {written_off}");
    assert_eq!(h.engine.emission_earned(owner.account), main);
    h.admin(AdminCommand::ActivateProtocol { version: V98 });
    // The owner's ledger holds both accounts' earned weight and debt, and the sub-account's is gone.
    let ledger = |h: &Harness, account: AccountId| (h.engine.emission_debt(account), h.engine.emission_earned(account));
    assert_eq!(ledger(&h, owner.account), (debt, main + sub - debt));
    assert_eq!(ledger(&h, subs[0]), (Fixed::ZERO, Fixed::ZERO));
    // The owner's next loss pays the joined debt down before any of it earns.
    let next = lose(&mut h, &owner, owner.account, (GOLD, "20"), ("2000", "1900"));
    let allocated = allocations(&next_period(&mut h));
    assert_eq!(allocated.iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), [(owner.account, next - debt)]);
    assert_eq!(ledger(&h, owner.account), (Fixed::ZERO, main + sub - debt + next - debt));
}

// ── Helpers ──

/// `family(version)` with emissions started now at `BUDGET` base units a period.
fn emitting(version: ProtocolVersion) -> (Harness, Client, [AccountId; 2]) {
    let (mut h, owner, subs) = family(version);
    let schedule = EmissionSchedule { start_ms: h.ts, period_budget: TokenUnits(BUDGET) };
    h.operator_admin(AdminCommand::InitEmissions(schedule));
    (h, owner, subs)
}

/// The owner's account `account` buys `qty` of `market` at `from` and sells it at `to` on a fresh price; returns
/// what the sell lost.
fn lose(
    h: &mut Harness,
    owner: &Client,
    account: AccountId,
    (market, qty): (MarketId, &str),
    (from, to): (&str, &str),
) -> Fixed {
    h.price(market, from);
    fill(h, owner, account, (market, Side::Buy, qty), from);
    h.price(market, to);
    let sold = fill(h, owner, account, (market, Side::Sell, qty), to);
    assert!(sold.realised_pnl.is_negative(), "{sold:?}");
    reprice(h);
    -sold.realised_pnl
}

/// Losses in the main account on gold and in the sub-accounts on BTC and ETH, each returned.
fn lose_in_each(h: &mut Harness, owner: &Client, subs: [AccountId; 2]) -> [Fixed; 3] {
    [
        lose(h, owner, owner.account, (GOLD, "10"), ("2000", "1900")),
        lose(h, owner, subs[0], (BTC, "0.1"), ("100000", "99000")),
        lose(h, owner, subs[1], (ETH, "4"), ("2500", "2400")),
    ]
}

/// Leaves the owner's sub-account `account` with $3,000, then in one period buys 0.1 BTC, which a rise to $130,000
/// carries, and 4 ETH, whose fall to $1,500 it sells for more than its cash, so the period ends on its negative
/// cash; in the next, BTC gaps down to $105,000, where the long is still a gain, and closes it out flat, and the
/// house writes off what it owes. Returns the write-off, once the period it fell in has closed.
fn bust(h: &mut Harness, owner: &Client, account: AccountId) -> Fixed {
    let moved = crate::common::sub_accounts::transfer(h, owner, account, owner.account, "197000");
    assert!(matches!(moved[..], [Event::FundsTransferred(_), Event::FundsReceived(_)]), "{moved:?}");
    reprice(h);
    fill(h, owner, account, (BTC, Side::Buy, "0.1"), "100000");
    h.price(BTC, "130000");
    fill(h, owner, account, (ETH, Side::Buy, "4"), "2500");
    h.price(ETH, "1500");
    fill(h, owner, account, (ETH, Side::Sell, "4"), "1500");
    assert!(h.balance(account).is_negative(), "the sale leaves it owing");
    let ended = next_period(h);
    assert!(allocations(&ended).iter().all(|(allocated, ..)| *allocated != owner.account), "{ended:?}");
    let events = h.price(BTC, "105000");
    let closed = events.iter().find_map(|event| match event {
        Event::Fill(fill) if fill.account == account && fill.liquidation => Some(fill.realised_pnl),
        _ => None,
    });
    assert!(closed.is_some_and(|realised| realised.is_positive()), "a close-out at a gain: {events:?}");
    let written_off = events
        .iter()
        .find_map(|event| match event {
            Event::BadDebt { account: bust, amount } if *bust == account => Some(*amount),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a write-off: {events:?}"));
    next_period(h);
    written_off
}
