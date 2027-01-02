//! Tests the logged refusals of protocol version `V126` and later. A compact record of a rejected signed request gets
//! the reason that the engine finds from its own state. Requests logged in full spend the request buckets, and records
//! spend the refusal allowance.

mod common;
#[path = "request_limits/reissues.rs"]
mod reissues;

use std::cell::RefCell;

use alloy_primitives::{Address, B256};
use common::close_spread::{attest, fund, order_command, trade};
use common::events::{fills, rejection};
use common::micro::{entry_digest, replay_both_ways};
use common::session_keys::{HOUR_MS, buy, fresh_key, funded_at, register};
use common::sub_accounts::{factory, open, sub, trade as sub_trade, transfer};
use common::witness::prove_log;
use common::{BTC, Client, Harness, f};
use engine_core::access::{AccessEvidence, AccessReject, SourceFailure};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::{Event, Reject};
use engine_core::guest::{Binding, GuestInput, run};
use engine_core::protocol::ProtocolVersion;
use engine_core::request_limits::{
    REFUSALS, REFUSALS_PER_ACCOUNT, RefusedRequest, RequestKind, SETUP, UNCREDITED_REFUSALS,
};
use engine_core::types::Side;

#[test]
fn a_record_on_a_used_or_a_later_nonce_is_refused_for_its_nonce_and_uses_no_nonce() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000");
    let next = h.engine.next_request_nonce(client.account);
    let expected = Some(Reject::InvalidNonce { expected: next });
    assert_eq!(refuse(&mut h, &client, next - 1, RequestKind::Order), expected);
    assert_eq!(refuse(&mut h, &client, next + 1, RequestKind::Cancel), expected);
    // On the next nonce, with the bucket holding tokens, the engine finds no reason, and the nonce stays unused.
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), None);
    assert_eq!(h.engine.next_request_nonce(client.account), next);
    h.assert_fresh_root("after the records");
    assert_replays(&h);
}

#[test]
fn a_never_credited_account_s_record_is_refused_unless_it_sets_the_account_up() {
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let stranger = Client::new(9);
    assert_eq!(refuse(&mut h, &stranger, 0, RequestKind::Order), Some(Reject::NotCredited));
    assert_eq!(refuse(&mut h, &stranger, 0, RequestKind::Withdrawal), Some(Reject::NotCredited));
    let key_request = record(&h, &stranger, 0, RequestKind::RegisterSessionKey);
    assert_eq!(refused(&mut h, key_request), Some(Reject::NotDeclared));
    assert_eq!(refuse(&mut h, &stranger, 0, RequestKind::Declaration), None);
    attest(&mut h, &stranger);
    let key_request = record(&h, &stranger, 1, RequestKind::RegisterSessionKey);
    assert_eq!(refused(&mut h, key_request), None, "a declared account may manage its session keys");
    assert_replays(&h);
}

#[test]
fn never_credited_accounts_share_a_setup_budget_that_their_declarations_spend() {
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    for seed in strangers(SETUP.burst) {
        attest(&mut h, &Client::new(seed));
    }
    let late = Client::new(250);
    let declaration = record(&h, &late, 0, RequestKind::Declaration);
    assert_eq!(refused(&mut h, declaration), Some(Reject::SetupBudget));
    // A declaration in full is still applied, and spends nothing more.
    attest(&mut h, &late);
    h.advance(1_000);
    let key_request = record(&h, &late, 1, RequestKind::RegisterSessionKey);
    assert_eq!(refused(&mut h, key_request), None, "the budget refills a token each second");
    h.assert_fresh_root("after the setup budget");
    assert_replays(&h);
}

#[test]
fn full_requests_spend_the_account_s_bucket_and_a_record_past_it_is_refused_until_it_refills() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let (tier, per_second, rate) = h.engine.request_rate(client.account);
    for _ in 0..rate.burst {
        let events = trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000");
        assert!(filled(&events), "a full request is never refused for its bucket: {events:?}");
    }
    let per_second = u32::try_from(per_second).expect("a rate fits");
    let next = h.engine.next_request_nonce(client.account);
    let limited = Some(Reject::RateLimited { tier, per_second });
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), limited);
    let events = trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000");
    assert!(filled(&events), "a full request past the bucket is still applied: {events:?}");
    let next = h.engine.next_request_nonce(client.account);
    h.advance(1_000);
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), None, "the bucket refills");
    h.assert_fresh_root("after the bucket");
    assert_replays(&h);
}

#[test]
fn a_full_request_on_another_nonce_spends_no_token() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let (_, _, rate) = h.engine.request_rate(client.account);
    let later = h.engine.next_request_nonce(client.account) + 5;
    for _ in 0..rate.burst {
        let events = h.cmd(client.cancel(later, 1));
        assert!(matches!(rejection(&events), Reject::InvalidNonce { .. }), "{events:?}");
    }
    let next = h.engine.next_request_nonce(client.account);
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), None);
}

#[test]
fn a_session_key_s_requests_spend_the_bucket_its_account_s_session_keys_share() {
    let (mut h, client, key) = funded_at(ProtocolVersion::LATEST);
    let cmd = register(&h, &client, &key, h.ts + HOUR_MS);
    h.cmd(cmd);
    let (tier, per_second, rate) = h.engine.request_rate(client.account);
    for nonce in 0..rate.burst {
        let small = engine_core::command::OrderRequest { qty: f("0.01"), ..buy(client.account) };
        let events = common::session_keys::trade(&mut h, &key, nonce, small);
        assert!(filled(&events), "{events:?}");
    }
    let per_second = u32::try_from(per_second).expect("a rate fits");
    let by_key = RefusedRequest { signer: key.account, ..record(&h, &client, rate.burst, RequestKind::Order) };
    assert_eq!(refused(&mut h, by_key), Some(Reject::RateLimited { tier, per_second }));
    let next = h.engine.next_request_nonce(client.account);
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), None, "its own bucket is apart");
    assert_replays(&h);
}

#[test]
fn a_pruned_session_key_s_request_spends_the_session_bucket_as_it_uses_its_nonce() {
    let (mut h, client, key) = funded_at(ProtocolVersion::LATEST);
    let cmd = register(&h, &client, &key, h.ts + HOUR_MS);
    h.cmd(cmd);
    let nonce = h.engine.next_request_nonce(client.account);
    h.cmd(client.revoke_session_key(nonce, key.account));
    // A later registration prunes the revoked key, whose nonce entry stays.
    let live = fresh_key(1);
    let cmd = register(&h, &client, &live, h.ts + HOUR_MS);
    h.cmd(cmd);
    assert_eq!(h.engine.session_key(client.account, key.account), None, "the registration pruned the revoked key");
    let (tier, per_second, rate) = h.engine.request_rate(client.account);
    let small = || engine_core::command::OrderRequest { qty: f("0.01"), ..buy(client.account) };
    for nonce in 0..rate.burst - 1 {
        let events = common::session_keys::trade(&mut h, &live, nonce, small());
        assert!(filled(&events), "{events:?}");
    }
    // The pruned key's order uses its nonce, and spends the last token of the session keys' bucket.
    let events = common::session_keys::trade(&mut h, &key, 0, small());
    assert_eq!(rejection(&events), &Reject::InvalidSignature);
    assert_eq!(h.engine.next_request_nonce(key.account), 1);
    let per_second = u32::try_from(per_second).expect("a rate fits");
    let by_live = RefusedRequest { signer: live.account, ..record(&h, &client, rate.burst - 1, RequestKind::Order) };
    assert_eq!(refused(&mut h, by_live), Some(Reject::RateLimited { tier, per_second }));
    assert_replays(&h);
}

#[test]
fn an_owner_s_requests_for_a_sub_account_spend_the_sub_account_s_own_bucket() {
    let (mut h, owner, _) = funded_at(ProtocolVersion::LATEST);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    open(&mut h, &owner, 0);
    let sub_account = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, sub_account, "5000");
    let (tier, per_second, rate) = h.engine.request_rate(sub_account);
    for _ in 0..rate.burst {
        let events = sub_trade(&mut h, &owner, sub_account, Side::Buy, "0.01", "100000");
        assert!(filled(&events), "{events:?}");
    }
    // The sub-account's bucket is empty, and the owner's own bucket still contains tokens.
    let per_second = u32::try_from(per_second).expect("a rate fits");
    let nonce = h.engine.next_request_nonce(sub_account);
    let for_sub = RefusedRequest { account: sub_account, ..record(&h, &owner, nonce, RequestKind::Order) };
    assert_eq!(refused(&mut h, for_sub), Some(Reject::RateLimited { tier, per_second }));
    let next = h.engine.next_request_nonce(owner.account);
    assert_eq!(refuse(&mut h, &owner, next, RequestKind::Order), None, "the owner's own bucket is apart");
    assert_replays(&h);
}

#[test]
fn each_record_spends_the_account_s_share_of_the_refusal_allowance() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let later = h.engine.next_request_nonce(client.account) + 1;
    for _ in 0..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(wait(&h, &client), 0);
        refuse(&mut h, &client, later, RequestKind::Order);
    }
    assert_eq!(wait(&h, &client), 1_000, "the account's share is spent");
    h.advance(1_000);
    assert_eq!(wait(&h, &client), 0, "the share refills");
}

#[test]
fn never_credited_accounts_spend_an_allowance_apart_from_credited_accounts() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    for seed in strangers(UNCREDITED_REFUSALS.burst) {
        refuse(&mut h, &Client::new(seed), 0, RequestKind::Order);
    }
    assert_eq!(wait(&h, &Client::new(250)), 1_000);
    assert_eq!(wait(&h, &client), 0, "a credited account is not crowded out");
}

#[test]
fn every_account_s_records_spend_the_global_allowance() {
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let accounts = REFUSALS.burst / REFUSALS_PER_ACCOUNT.burst;
    let clients: Vec<Client> = strangers(accounts).map(Client::new).collect();
    for client in &clients {
        attest(&mut h, client);
        fund(&mut h, client, "100");
    }
    for client in &clients {
        let later = h.engine.next_request_nonce(client.account) + 1;
        for _ in 0..REFUSALS_PER_ACCOUNT.burst {
            refuse(&mut h, client, later, RequestKind::Order);
        }
    }
    assert_eq!(wait(&h, &Client::new(250)), 100, "every account waits for the global allowance");
    h.assert_fresh_root("after the allowance");
}

#[test]
fn before_v126_a_record_finds_no_reason_and_spends_nothing() {
    let (mut h, client, _) = funded_at(ProtocolVersion::V125);
    trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000");
    let later = h.engine.next_request_nonce(client.account) + 1;
    assert_eq!(refuse(&mut h, &client, later, RequestKind::Order), None);
    let state = serde_json::to_value(&h.engine).expect("the engine encodes");
    assert!(state.get("request_buckets").is_none() && state.get("request_budgets").is_none(), "nothing is spent");
}

#[test]
fn a_request_that_found_no_screening_slot_is_refused_in_full_and_uses_its_nonce() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let next = h.engine.next_request_nonce(client.account);
    let Command::AccessOrder { request, .. } =
        order_command(&h.engine, h.ts, &client, (BTC, Side::Buy, "0.01", "100000"), false)
    else {
        unreachable!("an access order")
    };
    let evidence = AccessEvidence::Failed { reason: SourceFailure::Capacity };
    let events = h.cmd(Command::AccessOrder { request, evidence });
    assert_eq!(rejection(&events), &Reject::Access { reason: AccessReject::ScreeningCapacity });
    assert_eq!(h.engine.next_request_nonce(client.account), next + 1);
    assert_replays(&h);
}

#[test]
fn a_refusal_the_engine_does_not_make_proves_another_entry_than_a_false_log_holds() {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let next = h.engine.next_request_nonce(client.account);
    // On the account's next nonce, with its bucket holding tokens, the engine finds no reason to reject the request.
    assert_eq!(refuse(&mut h, &client, next, RequestKind::Order), None);
    let record = h.log.last().expect("the record is logged").clone();
    let logged =
        |reason| Event::RequestRefused { account: client.account, signer: client.account, nonce: next, reason };
    let honest = entry_digest(&record, &[logged(None)], None, true);
    let forged = entry_digest(&record, &[logged(Some(Reject::InvalidNonce { expected: next }))], None, true);
    // The guest proves each unit of the record from its witness, and the unit that halts it the honest entry, so a
    // log naming the refusal with a reason the engine does not give fails the replay dispute at that step.
    let mut halted = Vec::new();
    prove_log(&h.log, |unit| {
        if unit.input.sequenced().seq != record.seq {
            return;
        }
        let binding = Binding {
            chain_id: 42_161,
            vault: Address::repeat_byte(0x0a),
            game: Address::repeat_byte(0x0b),
            release: B256::repeat_byte(0x0c),
            step: unit.continuation.units(),
        };
        let input = GuestInput::new(binding, unit.witness, unit.input);
        let statement = run(&input.encode()).expect("the guest proves the unit");
        halted.extend(statement.halt);
    });
    assert_eq!(halted, [B256::from(honest)]);
    assert_ne!(honest, forged);
}

// ── Helpers ──

/// Returns `client`'s compact record of a request of `kind` on `nonce`, signed by its own key.
fn record(h: &Harness, client: &Client, nonce: u64, kind: RequestKind) -> RefusedRequest {
    RefusedRequest {
        account: client.account,
        signer: client.account,
        nonce,
        expires_at: h.ts + 60_000,
        kind,
        digest: B256::repeat_byte(7),
    }
}

/// Sequences `client`'s record of a request of `kind` on `nonce` and returns the reason the engine logs for it.
fn refuse(h: &mut Harness, client: &Client, nonce: u64, kind: RequestKind) -> Option<Reject> {
    let request = record(h, client, nonce, kind);
    refused(h, request)
}

/// Sequences `request` and returns the reason the engine logs for it. `assert_replays` checks a replay against it.
fn refused(h: &mut Harness, request: RefusedRequest) -> Option<Reject> {
    let events = h.cmd(Command::RefusedRequest(request.clone()));
    LOGGED.with(|logged| logged.borrow_mut().extend(refusals(&events)));
    match events.as_slice() {
        [Event::RequestRefused { account, signer, nonce, reason }]
            if (*account, *signer, *nonce) == (request.account, request.signer, request.nonce) =>
        {
            reason.clone()
        }
        other => panic!("a compact record logs its refusal alone: {other:?}"),
    }
}

thread_local! {
    /// The reasons the test's records logged, in log order.
    static LOGGED: RefCell<Vec<Option<Reject>>> = const { RefCell::new(Vec::new()) };
}

/// Replays `h`'s log whole and unit by unit. Both replays must log the same events, and each record's refusal with the
/// reason that it logged first.
fn assert_replays(h: &Harness) {
    let replayed: Vec<_> = replay_both_ways(&h.log).iter().flat_map(|stepped| refusals(&stepped.events)).collect();
    LOGGED.with(|logged| assert_eq!(replayed, *logged.borrow()));
}

/// Returns the reason of each refusal that `events` log.
fn refusals(events: &[Event]) -> Vec<Option<Reject>> {
    let reason = |event: &Event| match event {
        Event::RequestRefused { reason, .. } => Some(reason.clone()),
        _ => None,
    };
    events.iter().filter_map(reason).collect()
}

/// Returns the milliseconds from now until a compact record of `client`'s request fits the refusal allowance.
fn wait(h: &Harness, client: &Client) -> u64 {
    h.engine.refusal_wait_ms(client.account, h.ts)
}

/// Returns whether `events` contain a fill.
fn filled(events: &[Event]) -> bool {
    !fills(events).is_empty()
}

/// Returns `count` client seeds of accounts that `funded_at` neither credits nor declares.
fn strangers(count: u64) -> impl Iterator<Item = u8> {
    (0..u8::try_from(count).expect("a count fits")).map(|index| 100 + index)
}
