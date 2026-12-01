//! Transfers between an owner's accounts: both directions and between sub-accounts, at least 1 USDC and at
//! most what the source could withdraw, never to another owner's account.

use engine_core::Fixed;
use engine_core::event::{Event, Reject};
use engine_core::sub_accounts::{FundsReceived, FundsTransferred, MIN_TRANSFER};
use engine_core::types::Side;

use crate::common::f;
use crate::common::sub_accounts::{sub, trade, transfer, transfer_as};
use crate::{opened, transfer_refusal};

#[test]
fn cash_moves_between_an_owners_accounts_in_every_direction() {
    let (mut h, owner, _) = opened();
    let (first, second) = (sub(&owner, 0), sub(&owner, 1));
    let start = h.balance(owner.account);
    for (from, to, amount) in [(owner.account, first, "700"), (first, second, "200"), (second, owner.account, "50")] {
        let events = transfer(&mut h, &owner, from, to, amount);
        let amount = f(amount);
        assert_eq!(
            events,
            [
                Event::FundsTransferred(FundsTransferred { account: from, to, amount }),
                Event::FundsReceived(FundsReceived { account: to, from, amount }),
            ]
        );
    }
    assert_eq!((h.balance(first), h.balance(second)), (f("500"), f("150")));
    assert_eq!(h.balance(owner.account), start - f("650"));
    h.assert_conserved(Fixed::ZERO);
}

#[test]
fn a_transfer_to_the_source_or_to_another_owner_is_refused() {
    let (mut h, owner, other) = opened();
    let first = sub(&owner, 0);
    for to in [owner.account, other.account, sub(&other, 0)] {
        let nonce = h.engine.next_request_nonce(owner.account);
        assert_eq!(
            transfer_refusal(&transfer(&mut h, &owner, owner.account, to, "10")),
            Reject::TransferTarget,
            "{to}"
        );
        assert_eq!(h.engine.next_request_nonce(owner.account), nonce + 1, "a refusal spends the nonce");
    }
    transfer(&mut h, &owner, owner.account, first, "10");
    assert_eq!(transfer_refusal(&transfer(&mut h, &owner, first, first, "10")), Reject::TransferTarget);
    // Another wallet cannot move an owner's cash, nor the owner another's.
    let events = transfer_as(&mut h, &other, (owner.account, first), "10", other.account);
    assert_eq!(transfer_refusal(&events), Reject::InvalidSignature);
}

#[test]
fn a_transfer_moves_at_least_one_usdc_and_at_most_what_the_source_could_withdraw() {
    let (mut h, owner, _) = opened();
    let first = sub(&owner, 0);
    let below = MIN_TRANSFER - Fixed::from_raw(1);
    let refused = transfer(&mut h, &owner, owner.account, first, &below.to_string());
    assert_eq!(transfer_refusal(&refused), Reject::BelowMinimumTransfer { minimum: MIN_TRANSFER });
    for invalid in ["0", "-5", "1000000001"] {
        assert_eq!(transfer_refusal(&transfer(&mut h, &owner, owner.account, first, invalid)), Reject::InvalidAmount);
    }
    transfer(&mut h, &owner, owner.account, first, "1");
    // With a position open the source keeps its initial requirement: the transfer stops at `withdrawable`.
    transfer(&mut h, &owner, owner.account, first, "2999");
    trade(&mut h, &owner, first, Side::Buy, "0.1", "100000");
    let available = h.engine.withdrawable(first);
    assert!(available.is_positive() && available < h.balance(first), "{available}");
    let over = (available + Fixed::from_raw(1)).to_string();
    assert_eq!(
        transfer_refusal(&transfer(&mut h, &owner, first, owner.account, &over)),
        Reject::InsufficientFunds { available }
    );
    let events = transfer(&mut h, &owner, first, owner.account, &available.to_string());
    assert!(matches!(events[..], [Event::FundsTransferred(_), Event::FundsReceived(_)]), "{events:?}");
    assert_eq!(h.engine.withdrawable(first), Fixed::ZERO);
    // An account never funded has nothing to move.
    let second = sub(&owner, 1);
    assert_eq!(
        transfer_refusal(&transfer(&mut h, &owner, second, first, "1")),
        Reject::InsufficientFunds { available: Fixed::ZERO }
    );
}
