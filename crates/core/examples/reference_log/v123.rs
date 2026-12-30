//! Writes the session's `V123` part, which logs refusals. A vote activates the version. The engine rejects the client's
//! records on a used nonce and on a later one for their nonce. It rejects a never-credited stranger's order record, and
//! its session-key record until it declares. The declaration spends the setup budget. The client's cancels of an order
//! it does not have spend its request bucket. A record past the bucket is rejected as rate limited, and a record once
//! the bucket refills gets no reason. The session then ends in the same way as the `V122` part.

use engine_core::command::{AdminCommand, Command};
use engine_core::eip712::B256;
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::request_limits::{RefusedRequest, RequestKind};

use crate::common::close_spread::attest;
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// This part's proposal id: the activation.
const PROPOSAL: u64 = 1_230;
/// The seed of the stranger, an account this part never credits.
const STRANGER_SEED: u8 = 0xf3;
/// An order id that no account has.
const NO_ORDER: u64 = 999_999_999;

/// Activates `V123` by vote, logs a refusal of each kind the engine finds from its state, then ends as the `V122`
/// part does.
pub(crate) fn session(h: &mut Harness) {
    // The `V122` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V123 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V123);

    let trader = client(h);
    let next = h.engine.next_request_nonce(trader.account);
    let used = Some(Reject::InvalidNonce { expected: next });
    assert_eq!(refuse(h, &trader, next - 1, RequestKind::Order), used);
    assert_eq!(refuse(h, &trader, next + 1, RequestKind::Withdrawal), used);

    let stranger = Client { expires_at: h.ts + 60_000, ..Client::new(STRANGER_SEED) };
    assert_eq!(refuse(h, &stranger, 0, RequestKind::Order), Some(Reject::NotCredited));
    assert_eq!(refuse(h, &stranger, 0, RequestKind::RegisterSessionKey), Some(Reject::NotDeclared));
    attest(h, &stranger);

    let (tier, per_second, rate) = h.engine.request_rate(trader.account);
    for _ in 0..rate.burst {
        let nonce = h.engine.next_request_nonce(trader.account);
        let events = h.cmd(client(h).cancel(nonce, NO_ORDER));
        assert_eq!(h.engine.next_request_nonce(trader.account), nonce + 1, "{events:?}");
    }
    let next = h.engine.next_request_nonce(trader.account);
    let per_second = u32::try_from(per_second).expect("a rate fits");
    assert_eq!(refuse(h, &trader, next, RequestKind::Order), Some(Reject::RateLimited { tier, per_second }));
    h.advance(1_000);
    assert_eq!(refuse(h, &trader, next, RequestKind::Order), None, "the bucket refills");

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Sequences `client`'s compact record of a request of `kind` on `nonce` and returns the reason the engine logs.
fn refuse(h: &mut Harness, client: &Client, nonce: u64, kind: RequestKind) -> Option<Reject> {
    let request = RefusedRequest {
        account: client.account,
        signer: client.account,
        nonce,
        expires_at: h.ts + 60_000,
        kind,
        digest: B256::repeat_byte(STRANGER_SEED),
    };
    let events = h.cmd(Command::RefusedRequest(request.clone()));
    match events.as_slice() {
        [Event::RequestRefused { account, signer, nonce, reason }]
            if (*account, *signer, *nonce) == (request.account, request.signer, request.nonce) =>
        {
            reason.clone()
        }
        other => panic!("a compact record logs its refusal alone: {other:?}"),
    }
}
