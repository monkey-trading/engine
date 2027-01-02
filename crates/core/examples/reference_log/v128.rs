//! Writes the session's part for `request_limits::LOGGED_REISSUES`, which logs payout reissue requests. A vote
//! activates the version.
//!
//! The part takes the approval of the `V119` part's depositor, which the node's reference log leaves unsigned. It logs
//! compact records of reissue requests that the engine rejects: one naming a payout nonce with no approval, and one
//! replacing an authorization although the approval was never signed. A third record carries the expiry of an
//! authorization issued at its own timestamp, which has not expired. The records of the node's reference log carry
//! the same values, although that log holds no signed authorization. `engine replay` does not check those values
//! there, since it refuses the reference logs' placeholder signatures.
//!
//! The depositor's cancels of an order it does not have then spend its own request bucket. A record past the bucket is
//! rejected as rate limited, and a record once the bucket refills gets no reason. A full request with failed screening
//! is rejected for its screening, and a full request with clear screening is queued. The session then ends in the same
//! way as the part before.

use engine_core::access::{AccessEvidence, AccessReject, SourceFailure};
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::request_limits::{LOGGED_REISSUES, ReissueRequest};
use engine_core::types::{AccountId, Millis};

use crate::common::close_spread::evidence;
use crate::common::{BTC, CHAIN_ID, Client, Harness, VAULT};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// The proposal id of this part's activation.
const PROPOSAL: u64 = 1_280;
/// The seed of the `V119` part's depositor, whose approval this part names.
const DEPOSITOR_SEED: u8 = 0xc4;
/// An order id that no account has.
const NO_ORDER: u64 = 999_999_999;
/// The lifetime of a withdrawal authorization, in seconds. It is one day.
const LIFETIME_SECONDS: u64 = 86_400;

/// Activates `LOGGED_REISSUES` by vote, logs a reissue request with each outcome that the module's documentation
/// lists, then ends as the part before does.
pub(crate) fn session(h: &mut Harness) {
    // The part before ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: LOGGED_REISSUES };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), LOGGED_REISSUES);

    let depositor = Client { expires_at: h.ts + 60_000, ..Client::new(DEPOSITOR_SEED) };
    let approval = h.engine.withdrawal_approvals().find(|approval| approval.account == depositor.account);
    let nonce = approval.expect("the `V119` part's approval").nonce;

    let unknown = request(depositor.account, nonce + 1, 0);
    assert_eq!(refuse(h, unknown, None), Some(Reject::UnknownPayout));
    let stale = request(depositor.account, nonce, 1);
    assert_eq!(refuse(h, stale, None), Some(Reject::ReissueStale { current: 0 }));
    // An authorization issued at this record's timestamp, usable for a day.
    let usable = seconds(h.ts) + LIFETIME_SECONDS;
    let current = request(depositor.account, nonce, usable);
    assert_eq!(refuse(h, current, Some(usable)), Some(Reject::AuthorizationUsable { expires_at: usable }));

    let (tier, per_second, rate) = h.engine.request_rate(depositor.account);
    for _ in 0..rate.burst {
        let next = h.engine.next_request_nonce(depositor.account);
        let canceller = Client { expires_at: h.ts + 60_000, ..Client::new(DEPOSITOR_SEED) };
        let events = h.cmd(canceller.cancel(next, NO_ORDER));
        assert_eq!(h.engine.next_request_nonce(depositor.account), next + 1, "{events:?}");
    }
    let unsigned = request(depositor.account, nonce, 0);
    let per_second = u32::try_from(per_second).expect("a rate fits");
    assert_eq!(refuse(h, unsigned, None), Some(Reject::RateLimited { tier, per_second }));
    h.advance(1_000);
    assert_eq!(refuse(h, unsigned, None), None, "the bucket refills");

    let failed = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let reason = Reject::Access { reason: AccessReject::SourceUnavailable };
    assert_eq!(reissue(h, unsigned, None, failed), Some(reason));
    let cleared = evidence(h, digest(&unsigned), Some(depositor.account), None);
    assert_eq!(reissue(h, unsigned, None, cleared), None, "the request is queued");

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Sequences the client's compact record of a reissue of a payout nonce that the vault log holds no approval for
/// (`v125::vault`). The engine rejects the record with `Reject::UnknownPayout`, in the same way as on any other log.
pub(crate) fn vault_reissue(h: &mut Harness, client: &Client) {
    let unknown = request(client.account, 0, 0);
    assert_eq!(refuse(h, unknown, None), Some(Reject::UnknownPayout));
}

/// Returns `account`'s reissue request of its approval under `nonce`, replacing the authorization that expires at
/// `replaces`.
fn request(account: AccountId, nonce: u64, replaces: u64) -> ReissueRequest {
    ReissueRequest { account, nonce, replaces_expires_at: replaces }
}

/// Returns the digest that the account signs for `request`, under the session's domain.
fn digest(request: &ReissueRequest) -> eip712::B256 {
    let domain = eip712::domain(CHAIN_ID, VAULT);
    eip712::reissue_hash(&domain, request.account, request.nonce, request.replaces_expires_at)
}

/// Returns the whole seconds before the sequencer's timestamp `ts`.
fn seconds(ts: Millis) -> u64 {
    u64::try_from(ts / 1_000).expect("a timestamp after 1970")
}

/// Sequences a compact record of `request`, whose latest authorization expires at `latest`, and returns the reason the
/// engine logs.
fn refuse(h: &mut Harness, request: ReissueRequest, latest: Option<u64>) -> Option<Reject> {
    let events = h.cmd(Command::RefusedReissue { request, latest_expires_at: latest });
    refusal(&events, &request).expect("a compact record logs its refusal alone")
}

/// Sequences `request` in full with `evidence`, and returns the reason the engine rejects it for, or `None` when it
/// queues it.
fn reissue(h: &mut Harness, request: ReissueRequest, latest: Option<u64>, evidence: AccessEvidence) -> Option<Reject> {
    let events = h.cmd(Command::AccessReissue { request, latest_expires_at: latest, evidence });
    if let [Event::ReissueQueued { account, nonce }] = events.as_slice()
        && (*account, *nonce) == (request.account, request.nonce)
    {
        return None;
    }
    let reason = refusal(&events, &request).expect("a full request logs its outcome alone");
    Some(reason.expect("the engine gives a full request's refusal a reason"))
}

/// Returns the reason of the one refusal of `request` that `events` log, or `None` when they log anything else.
fn refusal(events: &[Event], request: &ReissueRequest) -> Option<Option<Reject>> {
    match events {
        [Event::ReissueRefused { account, nonce, reason }]
            if (*account, *nonce) == (request.account, request.nonce) =>
        {
            Some(reason.clone())
        }
        _ => None,
    }
}
