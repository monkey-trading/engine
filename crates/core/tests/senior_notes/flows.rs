//! Subscriptions within k times the junior equity, the coupon each epoch's end accrues before a close measures its
//! excess, the write-down once the junior equity is gone, and the house-loss window.

use engine_core::Fixed;
use engine_core::access::receipt_access_deposit;
use engine_core::auth::{MAX_EXPIRY_AHEAD_MS, RequestAuth};
use engine_core::command::{AdminCommand, Command, NotesRequest};
use engine_core::deposits::{DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::eip712::{self, B256, notes_redemption_hash, notes_subscription_hash};
use engine_core::event::{Event, Reject};
use engine_core::fixed::Rounding;
use engine_core::notes::{NoteTerms, NotesAccrued, NotesRedeemed, NotesSubscribed, YEAR_MS};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis, Side};

use crate::common::close_spread::{evidence, fund, trade};
use crate::common::notes::{
    DAY_MS, DONOR, apply, close_due, donate, governed, holder, pass, redeem, rejection, set_terms, subscribe, terms,
};
use crate::common::{BTC, Client, Harness, f, sub_accounts};
use crate::opened;

#[test]
fn a_subscription_moves_withdrawable_cash_into_notes_at_par_and_leaves_the_junior_equity_as_it_was() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0x61, "5000000");
    let (junior, nav, cash) = (h.engine.junior_nav(), h.engine.house_nav(), h.engine.house_cash());
    let events = subscribe(&mut h, &lp, "4000000");
    let subscribed = NotesSubscribed { account: lp.account, amount: f("4000000"), claim: f("4000000") };
    assert_eq!(events, [Event::NotesSubscribed(subscribed)]);
    assert_eq!(h.balance(lp.account), f("1000000"));
    assert_eq!((h.engine.house_cash(), h.engine.house_nav()), (cash + f("4000000"), nav + f("4000000")));
    assert_eq!(h.engine.junior_nav(), junior, "the notes' cash is owed to them");
    assert_eq!(h.engine.holding_value(lp.account), f("4000000"));
    h.assert_conserved(f("0"));
    // A second subscription adds to the same claim.
    subscribe(&mut h, &lp, "500000");
    assert_eq!(h.engine.notes().unwrap().holdings()[&lp.account].claim, f("4500000"));
}

#[test]
fn a_subscription_is_refused_while_closed_below_the_minimum_past_withdrawable_cash_or_uninitialised() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    let lp = holder(&mut h, 0x62, "1000");
    assert!(rejection(&subscribe(&mut h, &lp, "100")).contains("not initialised"));
    set_terms(&mut h, 1, terms(0));
    assert!(rejection(&subscribe(&mut h, &lp, "100")).contains("closed"));
    set_terms(&mut h, 2, terms(30_000));
    assert!(rejection(&subscribe(&mut h, &lp, "9.999")).contains("at least 10"));
    let events = subscribe(&mut h, &lp, "1000.000000001");
    assert!(matches!(events.last(), Some(Event::NotesRejected { reason: Reject::InsufficientFunds { .. }, .. })));
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    assert_eq!(h.balance(lp.account), f("1000"));
}

#[test]
fn capacity_is_k_times_the_junior_equity_from_the_floor_up_and_only_donations_below_it() {
    // A floor above the house's 100,000,000 USD: until a donation, nothing is admitted.
    let mut h = governed(ProtocolVersion::V95, "150000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0x63, "10000000");
    assert_eq!(h.engine.notes_capacity(), f("0"));
    assert!(rejection(&subscribe(&mut h, &lp, "10")).contains("capacity"));
    donate(&mut h, "1000000");
    assert_eq!(h.engine.notes_capacity(), f("3000000"), "three times the donation below the floor");
    assert!(rejection(&subscribe(&mut h, &lp, "3000000.000000001")).contains("capacity"));
    subscribe(&mut h, &lp, "3000000");
    assert!(rejection(&subscribe(&mut h, &lp, "10")).contains("capacity"));

    // From the floor up the whole junior equity counts.
    let mut h = governed(ProtocolVersion::V95, "100000000");
    set_terms(&mut h, 1, terms(30_000));
    assert_eq!(h.engine.notes_capacity(), f("300000000"));
}

#[test]
fn the_junior_equity_and_capacity_count_house_capital_only_once_it_is_final() {
    // Below the floor, where only donated capital counts.
    let mut h = governed(ProtocolVersion::V95, "150000000");
    set_terms(&mut h, 1, terms(30_000));
    let (junior, nav) = (h.engine.junior_nav(), h.engine.house_nav());
    let receipt = DepositReceipt {
        block: 9_000,
        block_hash: B256::repeat_byte(40),
        tx_hash: B256::repeat_byte(41),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: 0,
        beneficiary: DepositBeneficiary::House,
        amount: f("1000000"),
        event: None,
    };
    let deposit = receipt_access_deposit(&receipt, Some(DONOR));
    let ev = evidence(&h, eip712::deposit_screening_hash(&deposit), None, Some(DONOR));
    let events = h.cmd(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(DONOR), evidence: ev });
    assert!(events.iter().any(|e| matches!(e, Event::CustodyDepositChanged { .. })), "{events:?}");
    assert_eq!(h.engine.notes_capacity(), f("0"), "a house deposit a reorganisation could reverse opens nothing");
    assert_eq!((h.engine.house_nav(), h.engine.junior_nav()), (nav + f("1000000"), junior), "nor is it junior equity");
    let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).unwrap().updated_at_seq;
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt, observed_at_seq })));
    assert_eq!(h.engine.notes_capacity(), f("3000000"), "three times the donation once it is final");
    assert_eq!(h.engine.junior_nav(), junior + f("1000000"));
}

/// Writes the notes of `opened(seed, "30000000")` down to under their claims, credits a 1,000,000 USD house deposit
/// that awaits finality and returns the harness, the holder, the deposit's receipt and the value before it.
fn written_down_with_a_pending_house_deposit(seed: u8) -> (Harness, Client, DepositReceipt, Fixed) {
    let (mut h, lp) = opened(seed, "30000000");
    let trader = holder(&mut h, seed + 1, "10000000");
    h.price(BTC, "100000");
    let events = trade(&mut h, &trader, BTC, Side::Buy, "500", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    h.price(BTC, "320000");
    let (claim, nav) = (h.engine.notes().unwrap().claims, h.engine.house_nav());
    assert!(nav.is_positive() && nav < claim, "{nav} against {claim}");
    let before = h.engine.note_value();
    assert!(before < Fixed::ONE);
    let receipt = DepositReceipt {
        block: 9_000,
        block_hash: B256::repeat_byte(50),
        tx_hash: B256::repeat_byte(51),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: 0,
        beneficiary: DepositBeneficiary::House,
        amount: f("1000000"),
        event: None,
    };
    let deposit = receipt_access_deposit(&receipt, Some(DONOR));
    let ev = evidence(&h, eip712::deposit_screening_hash(&deposit), None, Some(DONOR));
    let events = h.cmd(Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(DONOR), evidence: ev });
    assert!(events.iter().any(|e| matches!(e, Event::CustodyDepositChanged { .. })), "{events:?}");
    assert_eq!(h.engine.house_nav(), nav + f("1000000"), "the deposit raises gross NAV");
    (h, lp, receipt, before)
}

/// The notes' value as the holder's account proof carries it: the market leaf's mark, which the exit pays at.
fn marked(h: &mut Harness, lp: &Client) -> Option<Fixed> {
    h.engine.state_root();
    h.engine.account_proof(lp.account).expect("the holder's proof").markets.last().expect("the notes' market").leaf.mark
}

#[test]
fn the_notes_value_reads_house_nav_at_final_over_the_claims_and_rises_only_once_a_pending_deposit_finalises() {
    let (mut h, lp, receipt, before) = written_down_with_a_pending_house_deposit(0x90);
    let claim = h.engine.notes().unwrap().claims;
    assert_eq!(h.engine.note_value(), before, "a deposit a reorganisation could reverse backs no note");
    assert_eq!(h.engine.holding_value(lp.account), claim.mul_div(before, Fixed::ONE, Rounding::Down));
    assert_eq!(h.engine.notes_value(), claim.mul_div(before, Fixed::ONE, Rounding::Down));
    assert_eq!(marked(&mut h, &lp), Some(before));
    let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).unwrap().updated_at_seq;
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt, observed_at_seq })));
    assert!(h.engine.house_nav() < claim);
    let after = Fixed::ONE.mul_div(h.engine.house_nav(), claim, Rounding::Down);
    assert!(after > before, "{after} against {before}");
    assert_eq!(h.engine.note_value(), after);
    assert_eq!(h.engine.holding_value(lp.account), claim.mul_div(after, Fixed::ONE, Rounding::Down));
    assert_eq!(marked(&mut h, &lp), Some(after));
}

#[test]
fn the_notes_value_is_unchanged_when_a_pending_house_deposit_is_reversed() {
    let (mut h, lp, receipt, before) = written_down_with_a_pending_house_deposit(0x92);
    assert_eq!((h.engine.note_value(), marked(&mut h, &lp)), (before, Some(before)), "unchanged while pending");
    let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).unwrap().updated_at_seq;
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Reverse { receipt, observed_at_seq })));
    assert_eq!(h.engine.note_value(), before);
    assert_eq!(marked(&mut h, &lp), Some(before));
}

#[test]
fn an_owner_subscribes_and_redeems_for_its_sub_account_screened_as_itself() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    h.admin(AdminCommand::SetSubAccountFactory(sub_accounts::factory()));
    let owner = holder(&mut h, 0x82, "2000");
    sub_accounts::open(&mut h, &owner, 0);
    let account = sub_accounts::sub(&owner, 0);
    sub_accounts::transfer(&mut h, &owner, owner.account, account, "1000");
    // Evidence naming the sub-account is not its owner's, which screens it.
    let events = for_sub_account(&mut h, &owner, account, "100", false, account);
    assert!(matches!(events.last(), Some(Event::NotesRejected { reason: Reject::Access { .. }, .. })), "{events:?}");
    let events = for_sub_account(&mut h, &owner, account, "500", false, owner.account);
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");
    assert_eq!(h.engine.notes().unwrap().holdings()[&account].claim, f("500"));
    let events = for_sub_account(&mut h, &owner, account, "500", true, owner.account);
    assert!(matches!(events.last(), Some(Event::NotesRedemptionQueued(_))), "{events:?}");
}

/// `owner`'s signed request for its sub-account `account`, a subscription of `amount` or with `redeem` a whole
/// redemption, on the sub-account's own nonce, with evidence naming `screened`.
fn for_sub_account(
    h: &mut Harness,
    owner: &Client,
    account: AccountId,
    amount: &str,
    redeem: bool,
    screened: AccountId,
) -> Vec<Event> {
    let mut request = NotesRequest { account, amount: f(amount), whole: redeem, auth: None };
    let (nonce, expires_at) = (h.engine.next_request_nonce(account), h.ts + 60_000);
    let hash = if redeem { notes_redemption_hash } else { notes_subscription_hash };
    let digest = hash(&owner.domain, &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&owner.key, &digest), pq: None });
    let evidence = evidence(h, digest, Some(screened), None);
    if redeem {
        h.cmd(Command::AccessRedeemNotes { request, evidence })
    } else {
        h.cmd(Command::AccessSubscribeNotes { request, evidence })
    }
}

#[test]
fn each_epoch_close_accrues_the_coupon_before_it_measures_the_excess_the_stakers_share() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    // The epochs the vote waited through close first, distributing the 10,000,000 USD above the floor.
    close_due(&mut h);
    let lp = holder(&mut h, 0x64, "10001000");
    subscribe(&mut h, &lp, "10000000");
    let (from, claim) = (h.ts, f("10000000"));
    // The house gains 1,000,000 USD above its floor, which the next close distributes less the coupon owed.
    donate(&mut h, "1000000");
    let events = close_due(&mut h);
    let at = events.iter().position(|e| matches!(e, Event::NotesAccrued(_))).expect("an accrual");
    let close = events.iter().position(|e| matches!(e, Event::DistributionEpochClosed { .. })).expect("a close");
    assert!(at < close, "the coupon accrues before the close measures its excess: {events:?}");
    let Event::NotesAccrued(accrual) = events[at] else { unreachable!() };
    assert_eq!(accrual.until, h.engine.staking().unwrap().config.epoch_end(accrual.epoch));
    // 5% a year, raised by the 20% boost, from the subscription to the epoch's end, rounded down.
    let accrued = coupon(claim, 12_000, accrual.until - from);
    assert_eq!(accrual, NotesAccrued { epoch: accrual.epoch, until: accrual.until, accrued, claims: claim + accrued });
    let Event::DistributionEpochClosed { excess, .. } = &events[close] else { unreachable!() };
    assert_eq!(excess.0 as i128, (f("1000000") - accrued).raw() / 1_000, "the excess is junior equity alone");
}

#[test]
fn each_holder_accrues_at_the_boost_of_its_own_volume_tier() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, NoteTerms { tier_boosts_bps: vec![0, 5_000], ..terms(30_000) });
    let plain = holder(&mut h, 0x65, "1001000");
    let trader = holder(&mut h, 0x68, "1401000");
    // The launch table's tier 1 counts at most 500,000 USD a day towards its 1,000,000: two days of opening BTC.
    for _ in 0..2 {
        h.price(BTC, "100000");
        let events = trade(&mut h, &trader, BTC, Side::Buy, "6", "100000");
        assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
        h.advance(DAY_MS);
    }
    h.price(BTC, "100000");
    close_due(&mut h);
    assert_eq!([plain.account, trader.account].map(|account| h.engine.volume_tier(account)), [0, 1]);
    for client in [&plain, &trader] {
        subscribe(&mut h, client, "1000000");
    }
    let from = h.ts;
    let events = close_due(&mut h);
    let until = events
        .iter()
        .find_map(|e| if let Event::NotesAccrued(accrual) = e { Some(accrual.until) } else { None })
        .expect("an accrual");
    let gained = |client: &Client| h.engine.notes().unwrap().holdings()[&client.account].claim - f("1000000");
    let expected = [10_000, 15_000].map(|scaled_bps| coupon(f("1000000"), scaled_bps, until - from));
    assert_eq!([gained(&plain), gained(&trader)], expected);
    assert!(expected[1] > expected[0] && expected[0].is_positive());
}

/// `claim` accrued from `from` to each staking epoch's end through `to` in turn, as the notes accrue a tier-0 holding
/// under `terms`: a 5% coupon raised by its 20% boost.
pub(crate) fn compounded(h: &Harness, mut claim: Fixed, mut from: Millis, to: Millis) -> Fixed {
    let config = h.engine.staking().expect("staking").config;
    let mut epoch = config.epochs_elapsed(from);
    while config.epoch_end(epoch) <= to {
        let end = config.epoch_end(epoch);
        claim += coupon(claim, 12_000, end - from);
        (from, epoch) = (end, epoch + 1);
    }
    claim
}

/// What `claim` accrues over `elapsed` at a 5% coupon raised to `scaled_bps` of itself, rounded down once.
pub(crate) fn coupon(claim: Fixed, scaled_bps: i64, elapsed: i64) -> Fixed {
    let rate = 500 * i128::from(scaled_bps) * i128::from(elapsed);
    claim.mul_div(Fixed::from_raw(rate), Fixed::from_raw(10_000 * 10_000 * i128::from(YEAR_MS)), Rounding::Down)
}

#[test]
fn notes_are_written_down_pro_rata_once_the_junior_equity_is_gone_and_recover_with_the_house() {
    let (mut h, lp) = opened(0x66, "30000000");
    let trader = holder(&mut h, 0x67, "10000000");
    h.price(BTC, "100000");
    let events = trade(&mut h, &trader, BTC, Side::Buy, "500", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let claim = h.engine.notes().unwrap().claims;
    // The trader's win takes the house below its notes' claims: the junior equity is gone and the notes are worth
    // what is left of house NAV.
    h.price(BTC, "320000");
    let nav = h.engine.house_nav();
    assert!(nav.is_positive() && nav < claim, "{nav} against {claim}");
    let value = Fixed::ONE.mul_div(nav, claim, Rounding::Down);
    assert_eq!(h.engine.note_value(), value);
    assert_eq!(h.engine.holding_value(lp.account), claim.mul_div(value, Fixed::ONE, Rounding::Down));
    assert!(h.engine.junior_nav() < f("1"), "the junior equity is gone: {}", h.engine.junior_nav());
    assert_eq!(h.engine.notes_capacity(), f("0"));
    // The house recovers, and so do the notes.
    h.price(BTC, "100000");
    assert_eq!(h.engine.note_value(), Fixed::ONE);
}

#[test]
fn a_subscription_names_its_amount_and_a_request_refused_before_the_notes_start_uses_its_nonce() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    let lp = holder(&mut h, 0x81, "1000");
    let open = AdminCommand::SetNoteTerms(terms(30_000));
    let events = pass(&mut h, 1, false, &open);
    assert!(matches!(events.last(), Some(Event::ProposalScheduled { .. })), "{events:?}");
    // A minute before the vote that starts the notes applies, signed to outlast it.
    h.advance(NOTICE_MS - 60_000);
    let mut request = NotesRequest { account: lp.account, amount: f("100"), whole: false, auth: None };
    let (nonce, expires_at) = (h.engine.next_request_nonce(lp.account), h.ts + MAX_EXPIRY_AHEAD_MS);
    let hash = notes_subscription_hash(&lp.domain, &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&lp.key, &hash), pq: None });
    let send = |h: &mut Harness| {
        let evidence = evidence(h, hash, Some(lp.account), None);
        h.cmd(Command::AccessSubscribeNotes { request: request.clone(), evidence })
    };
    assert!(rejection(&send(&mut h)).contains("not initialised"));
    h.advance(60_000);
    assert_eq!(apply(&mut h, 1, &open).last(), Some(&Event::AdminApplied));
    let events = send(&mut h);
    assert!(
        matches!(events.last(), Some(Event::NotesRejected { reason: Reject::InvalidNonce { .. }, .. })),
        "{events:?}"
    );
    let mut whole = NotesRequest { whole: true, ..request.clone() };
    let (nonce, expires_at) = (h.engine.next_request_nonce(lp.account), h.ts + 60_000);
    let hash = notes_subscription_hash(&lp.domain, &whole, nonce, expires_at);
    whole.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&lp.key, &hash), pq: None });
    let evidence = evidence(&h, hash, Some(lp.account), None);
    let events = h.cmd(Command::AccessSubscribeNotes { request: whole, evidence });
    assert!(rejection(&events).contains("names its amount"), "{events:?}");
}

#[test]
fn capacity_counts_the_coupon_the_subscribers_holding_has_accrued() {
    // Below the floor, capacity is three times the 1,000,000 USD donated, which a holding 10 USD short of it meets
    // once half a day of its coupon is counted.
    let mut h = governed(ProtocolVersion::V95, "150000000");
    set_terms(&mut h, 1, terms(30_000));
    donate(&mut h, "1000000");
    let lp = holder(&mut h, 0x72, "3000000");
    // From an epoch's start, so no epoch ends in the half day below.
    close_due(&mut h);
    subscribe(&mut h, &lp, "2999990");
    h.advance(DAY_MS / 2);
    assert!(rejection(&subscribe(&mut h, &lp, "10")).contains("capacity"));
    assert_eq!(h.engine.notes().unwrap().claims, f("2999990"), "a refused subscription accrues nothing");
}

#[test]
fn a_holding_compounds_at_every_epochs_end_while_the_staking_mirror_lags() {
    let (mut h, lp) = opened(0x7b, "1000000");
    fund(&mut h, &lp, "10");
    let held = h.engine.notes().unwrap().holdings()[&lp.account];
    // Three days on with no staking progress, a top-up finds every epoch's end accrued in turn first.
    h.advance(3 * DAY_MS);
    let events = subscribe(&mut h, &lp, "10");
    let accruals = events.iter().filter(|e| matches!(e, Event::NotesAccrued(_))).count();
    assert_eq!(accruals, 3, "{events:?}");
    let config = h.engine.staking().unwrap().config;
    let last_end = config.epoch_end(config.epochs_elapsed(h.ts)) - config.epoch_ms;
    let at_last_end = compounded(&h, held.claim, held.accrued_to, h.ts);
    let claim = at_last_end + coupon(at_last_end, 12_000, h.ts - last_end) + f("10");
    assert_eq!(h.engine.notes().unwrap().holdings()[&lp.account].claim, claim);
}

#[test]
fn the_house_loss_window_reads_subscriptions_and_redemptions_as_capital_moved() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    let lp = holder(&mut h, 0x6c, "1000000");
    h.price(BTC, "100000");
    let before = h.engine.house_loss().map(|reading| reading.loss);
    subscribe(&mut h, &lp, "1000000");
    assert_eq!(h.engine.house_loss().map(|reading| reading.loss), before, "a subscription is no trading gain");
    redeem(&mut h, &lp, "1000000");
    h.advance(28 * DAY_MS - 1);
    h.cmd(Command::Tick);
    let before = h.engine.house_loss().map(|reading| reading.loss);
    h.advance(1);
    assert!(redeemed(&h.cmd(Command::Tick)).is_some());
    assert_eq!(h.engine.house_loss().map(|reading| reading.loss), before, "a redemption is no trading loss");
}

/// The first redemption paid among `events`.
pub(crate) fn redeemed(events: &[Event]) -> Option<NotesRedeemed> {
    events.iter().find_map(|e| if let Event::NotesRedeemed(paid) = e { Some(*paid) } else { None })
}
