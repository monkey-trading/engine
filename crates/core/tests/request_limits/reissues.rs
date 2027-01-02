//! Tests the logged payout reissue requests of protocol version `V128` and later. The engine decides each request from
//! its approvals, the latest authorization's expiry that the command carries and the account's own request bucket. A
//! compact record spends the refusal allowance, and a full request spends the own bucket.

use std::cell::RefCell;

use alloy_primitives::{Address, B256};
use engine_core::access::{AccessEvidence, AccessReject, SourceFailure};
use engine_core::command::{Command, Sequenced};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::guest::{Binding, GuestInput, run};
use engine_core::protocol::ProtocolVersion;
use engine_core::request_limits::{LOGGED_REISSUES, REFUSALS_PER_ACCOUNT, ReissueRequest};

use crate::common::close_spread::{evidence, source};
use crate::common::micro::{entry_digest, replay_both_ways};
use crate::common::session_keys::funded_at;
use crate::common::weekend::withdraw;
use crate::common::witness::prove_log;
use crate::common::{CHAIN_ID, Client, Harness, VAULT};

/// An authorization's expiry, in Unix seconds, past every harness timestamp these tests reach.
const FAR: u64 = 4_000_000_000;

#[test]
fn a_record_is_refused_for_the_first_reason_its_approval_and_latest_authorization_give() {
    let (mut h, client, nonce) = approved();
    let now = seconds(&h);
    let cases = [
        // No approval under the nonce comes first, whatever the rest of the request says.
        (request(&client, nonce + 1, 0), None, Some(Reject::UnknownPayout)),
        (request(&client, nonce + 1, FAR), Some(FAR), Some(Reject::UnknownPayout)),
        // An approval never signed is replaced only by naming zero.
        (request(&client, nonce, 1), None, Some(Reject::ReissueStale { current: 0 })),
        (request(&client, nonce, FAR - 1), Some(FAR), Some(Reject::ReissueStale { current: FAR })),
        (request(&client, nonce, 0), Some(FAR), Some(Reject::ReissueStale { current: FAR })),
        // The latest authorization is usable through the second before its expiry.
        (request(&client, nonce, now + 1), Some(now + 1), Some(Reject::AuthorizationUsable { expires_at: now + 1 })),
        (request(&client, nonce, now), Some(now), None),
        (request(&client, nonce, 0), None, None),
    ];
    for (request, latest, reason) in cases {
        assert_eq!(refuse(&mut h, request, latest), reason, "{request:?} latest {latest:?}");
    }
    h.assert_fresh_root("after the records");
    assert_replays(&h);
}

#[test]
fn full_requests_spend_the_own_bucket_and_a_record_past_it_is_rate_limited_until_it_refills() {
    let (mut h, client, nonce) = approved();
    let unsigned = request(&client, nonce, 0);
    let (tier, per_second, rate) = h.engine.request_rate(client.account);
    for _ in 0..rate.burst {
        let cleared = evidence(&h, digest(&unsigned), Some(client.account), None);
        assert_eq!(reissue(&mut h, unsigned, None, cleared), None, "each request is queued");
    }
    let per_second = u32::try_from(per_second).expect("a rate fits");
    assert_eq!(refuse(&mut h, unsigned, None), Some(Reject::RateLimited { tier, per_second }));
    // The engine never rejects a full request for an empty bucket.
    let cleared = evidence(&h, digest(&unsigned), Some(client.account), None);
    assert_eq!(reissue(&mut h, unsigned, None, cleared), None);
    h.advance(1_000);
    assert_eq!(refuse(&mut h, unsigned, None), None, "the bucket refills");
    assert_replays(&h);
}

#[test]
fn a_full_request_is_refused_for_a_standing_reason_before_its_screening_and_then_for_its_screening() {
    let (mut h, client, nonce) = approved();
    let failed = || AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let stale = request(&client, nonce, 1);
    assert_eq!(reissue(&mut h, stale, None, failed()), Some(Reject::ReissueStale { current: 0 }));
    let usable = request(&client, nonce, FAR);
    assert_eq!(reissue(&mut h, usable, Some(FAR), failed()), Some(Reject::AuthorizationUsable { expires_at: FAR }));
    let unsigned = request(&client, nonce, 0);
    let reason = Reject::Access { reason: AccessReject::SourceUnavailable };
    assert_eq!(reissue(&mut h, unsigned, None, failed()), Some(reason));
    // Evidence for another account does not screen this one's request.
    let other = evidence(&h, digest(&unsigned), Some(Client::new(7).account), None);
    assert_eq!(reissue(&mut h, unsigned, None, other), Some(Reject::Access { reason: AccessReject::EvidenceMismatch }));
    h.assert_fresh_root("after the requests");
    assert_replays(&h);
}

#[test]
fn each_record_spends_the_account_s_share_of_the_refusal_allowance() {
    let (mut h, client, _) = approved();
    let unknown = request(&client, u64::MAX, 0);
    for _ in 0..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(h.engine.refusal_wait_ms(client.account, h.ts), 0);
        assert_eq!(refuse(&mut h, unknown, None), Some(Reject::UnknownPayout));
    }
    assert_eq!(h.engine.refusal_wait_ms(client.account, h.ts), 1_000, "the share refills a record a second");
    assert_replays(&h);
}

#[test]
fn before_v128_a_reissue_finds_no_reason_and_spends_nothing() {
    let (mut h, client, nonce) = approved_at(ProtocolVersion::V127);
    let spent = |h: &Harness| {
        let state = serde_json::to_value(&h.engine).expect("the engine encodes");
        (state.get("request_buckets").cloned(), state.get("request_budgets").cloned())
    };
    let before = spent(&h);
    let unknown = request(&client, nonce + 1, 0);
    assert_eq!(refuse(&mut h, unknown, None), None);
    let unsigned = request(&client, nonce, 0);
    let cleared = evidence(&h, digest(&unsigned), Some(client.account), None);
    let events = h.cmd(Command::AccessReissue { request: unsigned, latest_expires_at: None, evidence: cleared });
    OUTCOMES.with(|logged| logged.borrow_mut().extend(outcomes(&events)));
    assert_eq!(events, [Event::ReissueRefused { account: client.account, nonce, reason: None }]);
    assert_eq!(spent(&h), before, "neither command spends a bucket or the refusal allowance");
    assert_replays(&h);
}

#[test]
fn a_reissue_refusal_the_engine_does_not_make_proves_another_entry_than_a_false_log_holds() {
    let (mut h, client, nonce) = approved();
    // The approval was never signed, and the request replaces nothing, so the engine finds no reason to reject it.
    let unsigned = request(&client, nonce, 0);
    assert_eq!(refuse(&mut h, unsigned, None), None);
    let record = h.log.last().expect("the record is logged").clone();
    let logged = |reason| Event::ReissueRefused { account: client.account, nonce, reason };
    // `prove_log` hashes a command on an odd seq in chunks, as a v2 seal's does.
    let chunked = |seq: u64| seq % 2 == 1;
    let honest = entry_digest(&record, &[logged(None)], None, chunked(record.seq));
    let usable = Reject::AuthorizationUsable { expires_at: FAR };
    let forged = entry_digest(&record, &[logged(Some(usable))], None, chunked(record.seq));
    assert_ne!(honest, forged);
    assert_eq!(halted_at(&h.log, record.seq), [B256::from(honest)]);
    // A full request that the engine queues proves the queued entry, so a log naming a refusal of it fails too.
    let cleared = evidence(&h, digest(&unsigned), Some(client.account), None);
    assert_eq!(reissue(&mut h, unsigned, None, cleared), None);
    let queued = h.log.last().expect("the request is logged").clone();
    let queued_event = Event::ReissueQueued { account: client.account, nonce };
    let honest = entry_digest(&queued, &[queued_event], None, chunked(queued.seq));
    let forged = entry_digest(&queued, &[logged(Some(Reject::ReissueStale { current: 0 }))], None, chunked(queued.seq));
    assert_ne!(honest, forged);
    assert_eq!(halted_at(&h.log, queued.seq), [B256::from(honest)]);
}

#[test]
fn the_engine_screens_a_full_request_under_the_digest_of_its_logged_fields() {
    let (mut h, client, nonce) = approved();
    let unsigned = request(&client, nonce, 0);
    assert_eq!(h.engine.reissue_digest(&unsigned), Some(digest(&unsigned)), "the digest the client signs");
    // Evidence that names another request's digest, here one replacing another expiry, does not screen this one.
    let other = request(&client, nonce, 1);
    let named = |h: &Harness, named: B256| {
        let AccessEvidence::Screened(mut screening) = evidence(h, named, Some(client.account), None) else {
            unreachable!("the evidence is screened")
        };
        screening.request_hash = Some(named);
        let domain = h.engine.access_domain().expect("the log records its domain");
        screening.signature = eip712::sign(&source(), &eip712::screening_hash(&domain, &screening));
        AccessEvidence::Screened(screening)
    };
    let mismatch = Some(Reject::Access { reason: AccessReject::EvidenceMismatch });
    let evidence = named(&h, digest(&other));
    assert_eq!(reissue(&mut h, unsigned, None, evidence), mismatch);
    let evidence = named(&h, digest(&unsigned));
    assert_eq!(reissue(&mut h, unsigned, None, evidence), None, "its own digest screens it");
    assert_replays(&h);
}

// ── Helpers ──

/// Returns a harness at the latest version with a client that has one approved withdrawal, and that approval's payout
/// nonce.
fn approved() -> (Harness, Client, u64) {
    approved_at(ProtocolVersion::LATEST)
}

/// `approved`, with the harness at `version`.
fn approved_at(version: ProtocolVersion) -> (Harness, Client, u64) {
    assert!(ProtocolVersion::LATEST >= LOGGED_REISSUES);
    let (mut h, client, _) = funded_at(version);
    let events = withdraw(&mut h, &client, "100");
    let nonce = events.iter().find_map(|event| match event {
        Event::WithdrawalApproved { account, nonce, .. } if *account == client.account => Some(*nonce),
        _ => None,
    });
    (h, client, nonce.expect("the withdrawal is approved"))
}

/// Returns `client`'s reissue request of its approval under `nonce`, replacing the authorization that expires at
/// `replaces`.
fn request(client: &Client, nonce: u64, replaces: u64) -> ReissueRequest {
    ReissueRequest { account: client.account, nonce, replaces_expires_at: replaces }
}

/// Returns the digest that the client signs for `request`, under the harness's domain.
fn digest(request: &ReissueRequest) -> B256 {
    let domain = eip712::domain(CHAIN_ID, VAULT);
    eip712::reissue_hash(&domain, request.account, request.nonce, request.replaces_expires_at)
}

/// Returns the whole seconds before the harness's timestamp.
fn seconds(h: &Harness) -> u64 {
    u64::try_from(h.ts / 1_000).expect("a timestamp after 1970")
}

/// Sequences a compact record of `request`, whose latest authorization expires at `latest`, and returns the reason the
/// engine logs.
fn refuse(h: &mut Harness, request: ReissueRequest, latest: Option<u64>) -> Option<Reject> {
    let events = h.cmd(Command::RefusedReissue { request, latest_expires_at: latest });
    OUTCOMES.with(|logged| logged.borrow_mut().extend(outcomes(&events)));
    match events.as_slice() {
        [Event::ReissueRefused { account, nonce, reason }]
            if (*account, *nonce) == (request.account, request.nonce) =>
        {
            reason.clone()
        }
        other => panic!("a compact record logs its refusal alone: {other:?}"),
    }
}

/// Sequences `request` in full with `evidence`, and returns the reason the engine rejects it for, or `None` when it
/// queues it.
fn reissue(h: &mut Harness, request: ReissueRequest, latest: Option<u64>, evidence: AccessEvidence) -> Option<Reject> {
    let events = h.cmd(Command::AccessReissue { request, latest_expires_at: latest, evidence });
    OUTCOMES.with(|logged| logged.borrow_mut().extend(outcomes(&events)));
    match events.as_slice() {
        [Event::ReissueQueued { account, nonce }] if (*account, *nonce) == (request.account, request.nonce) => None,
        [Event::ReissueRefused { account, nonce, reason: Some(reason) }]
            if (*account, *nonce) == (request.account, request.nonce) =>
        {
            Some(reason.clone())
        }
        other => panic!("a full request logs its outcome alone: {other:?}"),
    }
}

thread_local! {
    /// The outcome each reissue command of the test logged, in log order.
    static OUTCOMES: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

/// Returns the reissue outcomes that `events` log.
fn outcomes(events: &[Event]) -> Vec<Event> {
    let reissued = |event: &&Event| matches!(event, Event::ReissueQueued { .. } | Event::ReissueRefused { .. });
    events.iter().filter(reissued).cloned().collect()
}

/// Replays `h`'s log whole and unit by unit. Both replays must log the same events, and each reissue command's outcome
/// as it was logged first.
fn assert_replays(h: &Harness) {
    let replayed: Vec<Event> = replay_both_ways(&h.log).iter().flat_map(|stepped| outcomes(&stepped.events)).collect();
    OUTCOMES.with(|logged| assert_eq!(replayed, *logged.borrow()));
}

/// Returns the entry digest that each unit of the command at `seq` in `log` halts with, as the replay dispute's guest
/// proves it from the unit's witness.
fn halted_at(log: &[Sequenced], seq: u64) -> Vec<B256> {
    let mut halted = Vec::new();
    prove_log(log, |unit| {
        if unit.input.sequenced().seq != seq {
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
    halted
}
