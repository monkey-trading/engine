//! The session's `V101` part: multi-leg orders. Before the version a multi-leg order is refused and spends no
//! nonce. A vote activates it; a client holding $15k opens $200k of BTC long against $200k of ETH short in one
//! order, which margin leg by leg refuses (each leg alone needs more than the account holds) and the group's
//! credit admits on what both legs leave. An order whose ETH leg slips, and one that names a leg twice, are
//! refused whole, the first leaving the account as it was. The pair closes in one reduce-only order sized past
//! each position, which closes what is held.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::{Event, Reject};
use engine_core::fixed::Rounding;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::batch::{legs, multi_order};
use crate::common::close_spread::{attest, fund, trade};
use crate::common::events::fills;
use crate::common::{BTC, Client, ETH, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v93::freeze;

/// This part's proposal id.
const PROPOSAL: u64 = 710;
/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xa1;

/// `notional` dollars of `price`, to the nearest thousandth below, as the string an order carries.
fn quantity(notional: i64, price: Fixed) -> String {
    let units = Fixed::from_int(notional).div_rounded(price, Rounding::Down);
    (units - Fixed::from_raw(units.raw() % 1_000_000)).to_string()
}

/// Sends `client`'s multi-leg order of `specs` on its next nonce.
fn send(h: &mut Harness, client: &Client, specs: &[(u32, Side, &str, &str)], reduce_only: bool) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(client.account);
    let cmd = multi_order(h, client, client.account, nonce, legs(specs), reduce_only, None);
    h.cmd(cmd)
}

/// Refuses an order before the version, activates `V101` by vote, then the pair above.
pub(crate) fn session(h: &mut Harness) {
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "15000");
    let (btc, eth) = (mark(h, BTC), mark(h, ETH));
    h.price(BTC, &btc.to_string());
    h.price(ETH, &eth.to_string());
    let (btc_qty, eth_qty) = (quantity(200_000, btc), quantity(200_000, eth));
    let (btc_quote, eth_quote) = (btc.to_string(), eth.to_string());
    let pair = [
        (BTC, Side::Buy, btc_qty.as_str(), btc_quote.as_str()),
        (ETH, Side::Sell, eth_qty.as_str(), eth_quote.as_str()),
    ];

    let nonce = h.engine.next_request_nonce(client.account);
    let events = send(h, &client, &pair, false);
    assert!(
        matches!(events[..], [Event::MultiOrderRejected { leg: None, reason: Reject::BatchUnsupported, .. }]),
        "{events:?}"
    );
    assert_eq!(h.engine.next_request_nonce(client.account), nonce, "refused before the version, no nonce is spent");

    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V101 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V101);
    // An activation leaves the rollovers its notice spanned to the next commands, a bounded number at a time.
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
    let (btc, eth) = (mark(h, BTC), mark(h, ETH));
    h.price(BTC, &btc.to_string());
    h.price(ETH, &eth.to_string());
    let (btc_quote, eth_quote) = (btc.to_string(), eth.to_string());
    let pair = [
        (BTC, Side::Buy, btc_qty.as_str(), btc_quote.as_str()),
        (ETH, Side::Sell, eth_qty.as_str(), eth_quote.as_str()),
    ];

    // Each leg alone is refused for margin; both together open, on one nonce, in one group.
    let alone = trade(h, &client, BTC, Side::Buy, &btc_qty, &btc_quote);
    assert!(matches!(alone[..], [Event::OrderRejected { reason: Reject::InsufficientMargin { .. }, .. }]), "{alone:?}");
    let (nonce, seq) = (h.engine.next_request_nonce(client.account), h.log.len() as u64);
    let events = send(h, &client, &pair, false);
    let accepted = matches!(&events[..], [Event::MultiOrderAccepted { group, legs, .. }, Event::Fill(_), Event::Fill(_)]
        if *group == seq && legs.iter().map(|(index, _)| *index).eq([0, 1]));
    assert!(accepted, "{events:?}");
    assert_eq!(h.engine.next_request_nonce(client.account), nonce + 1);

    // An ETH leg quoted far above a sell's price slips, and the BTC leg before it is undone.
    let before = h.engine.accounts()[&client.account].clone();
    let (btc_small, eth_small) = (quantity(1_000, btc), quantity(1_000, eth));
    let slipping =
        [(BTC, Side::Buy, btc_small.as_str(), btc_quote.as_str()), (ETH, Side::Sell, eth_small.as_str(), "999999")];
    let events = send(h, &client, &slipping, false);
    assert!(
        matches!(&events[..], [Event::MultiOrderRejected { leg: Some(1), reason: Reject::Slippage { .. }, .. }]),
        "{events:?}"
    );
    assert_eq!(h.engine.accounts()[&client.account], before);
    // A market named twice refuses the whole order.
    let twice = [pair[0], (BTC, Side::Sell, btc_small.as_str(), btc_quote.as_str())];
    let events = send(h, &client, &twice, false);
    assert!(matches!(&events[..], [Event::MultiOrderRejected { leg: None, reason: Reject::InvalidOrder { .. }, .. }]));

    // A reduce-only close sized past each position closes what is held.
    let (btc_big, eth_big) = (quantity(2_000_000, btc), quantity(2_000_000, eth));
    let closing = [
        (BTC, Side::Sell, btc_big.as_str(), btc_quote.as_str()),
        (ETH, Side::Buy, eth_big.as_str(), eth_quote.as_str()),
    ];
    let events = send(h, &client, &closing, true);
    assert_eq!(fills(&events).len(), 2, "{events:?}");
    assert!(h.engine.accounts()[&client.account].positions.is_empty());
    freeze(h);
}
