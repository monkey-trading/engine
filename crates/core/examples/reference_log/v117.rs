//! The session's `V117` part: a multi-leg order settles its account's bad debt once it is accepted. A vote activates
//! the version. A client holding bets on BTC's next daily strikes, with cash a tenth over what $200k of BTC long
//! against $200k of ETH short needs, opens that pair. Both rise within the hold curve's first ten seconds, which take a
//! gain whole, by enough that closing the short and then the long leaves the account with no position and negative
//! cash. An order of those two closes and a third leg in AAPL, shut at that hour, is refused, and the bets stay on
//! their strikes' books and holders; the two closes alone are accepted, and once both have filled the bets are sold
//! back and the rest of the debt is written off. The session ends holding a one-cancels-other pair, as the `V99`
//! part's does, and as the `V112` part's does.

use engine_core::Fixed;
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::fixed::Rounding;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};

use crate::common::batch::{legs, multi_order};
use crate::common::close_spread::{attest, fund};
use crate::common::events::fills;
use crate::common::oco::{accepted, limit, oco, stop};
use crate::common::{AAPL, BTC, Client, ETH, Harness};
use crate::v81::{applied, mark, qty, scheduled};
use crate::v109::settle;

/// This part's proposal id.
const PROPOSAL: u64 = 1_170;
/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xe5;

/// Sends `client`'s multi-leg order of `specs` on its next nonce.
fn send(h: &mut Harness, client: &Client, specs: &[(MarketId, Side, &str, &str)], reduce_only: bool) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(client.account);
    let cmd = multi_order(h, client, client.account, nonce, legs(specs), reduce_only, None);
    h.cmd(cmd)
}

/// Activates `V117` by vote, then the refused and the accepted closes above.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V117 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V117);
    settle(h);

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "100");
    let (btc, eth) = (mark(h, BTC), mark(h, ETH));
    let start = btc;
    h.price(ETH, &eth.to_string());
    crate::v109::hold_next_daily(h, &client, btc);
    let strikes: Vec<MarketId> = h.engine.accounts()[&client.account].binaries.keys().copied().collect();
    let (btc_qty, eth_qty) = (qty(btc), qty(eth));
    let pair = [(BTC, Side::Buy, btc_qty), (ETH, Side::Sell, eth_qty)];
    let required = h.engine.preview_multi_order(client.account, &pair, false).expect("credited").initial_margin;
    let short = required.mul_bps(11_000) - h.engine.accounts()[&client.account].balance;
    fund(h, &client, &(short.raw() / Fixed::from_int(1).raw() + 1).to_string());
    let (btc_qty, eth_qty, btc_quote, eth_quote) =
        (btc_qty.to_string(), eth_qty.to_string(), btc.to_string(), eth.to_string());
    let opening = [
        (BTC, Side::Buy, btc_qty.as_str(), btc_quote.as_str()),
        (ETH, Side::Sell, eth_qty.as_str(), eth_quote.as_str()),
    ];
    assert_eq!(fills(&send(h, &client, &opening, false)).len(), 2);

    // Three seconds on, both rise by twice the account's cash over the short's notional: its close loses twice the
    // cash, and the hold curve takes the long's gain whole.
    let cash = h.engine.accounts()[&client.account].balance;
    let rise = (cash + cash).div_rounded(qty(eth).mul(eth), Rounding::Up);
    let (btc, eth) = (btc + btc.mul(rise), eth + eth.mul(rise));
    h.advance(3_000);
    for (market, price) in [(BTC, btc), (ETH, eth)] {
        let events = h.price(market, &price.to_string());
        assert!(!events.iter().any(|event| matches!(event, Event::CloseOut { .. })), "{events:?}");
    }
    let books = |h: &Harness| -> Vec<(Fixed, Fixed, Fixed, Fixed)> {
        let book = |id: &MarketId| {
            let market = &h.engine.markets()[id];
            (market.client_qty, market.client_cost, market.binary_yes_paid, market.binary_no_paid)
        };
        strikes.iter().map(book).collect()
    };
    let (before, bets) = (books(h), h.engine.accounts()[&client.account].binaries.clone());
    // Quoted well past each close's price, so neither slips.
    let (eth_quote, btc_quote) = ((eth + eth.mul_bps(500)).to_string(), (btc - btc.mul_bps(500)).to_string());
    let closes = [
        (ETH, Side::Buy, eth_qty.as_str(), eth_quote.as_str()),
        (BTC, Side::Sell, btc_qty.as_str(), btc_quote.as_str()),
    ];

    // With a third leg in AAPL, which is shut, the order is refused, and the bets stay on their books and holders.
    let events = send(h, &client, &[closes[0], closes[1], (AAPL, Side::Buy, "1", "1")], true);
    assert!(matches!(events[..], [Event::MultiOrderRejected { leg: Some(2), .. }]), "{events:?}");
    assert_eq!(h.engine.accounts()[&client.account].binaries, bets);
    assert_eq!(books(h), before);
    assert!(strikes.iter().all(|id| h.engine.markets()[id].binary_holders.contains(&client.account)));

    // The two closes alone fill, then the bets are sold back and the rest of the debt written off.
    let events = send(h, &client, &closes, true);
    let sold = events.iter().filter(|event| matches!(event, Event::BinaryFilled(_))).count();
    assert!(matches!(events.first(), Some(Event::MultiOrderAccepted { .. })), "{events:?}");
    assert!(matches!(events.last(), Some(Event::BadDebt { .. })) && sold == strikes.len(), "{events:?}");
    let acct = &h.engine.accounts()[&client.account];
    assert!(acct.positions.is_empty() && acct.binaries.is_empty() && acct.balance.is_zero(), "{acct:?}");

    // The session ends holding contracts of the next binary ladders and in a rollback's window, as the `V112` part's
    // does, so the latest version's states hold every record the root binds (`tests/root_coverage.rs`): a minute on,
    // as the volatility level takes no set within `MIN_SET_INTERVAL_MS` of the last, and with BTC back where its
    // ladders were listed.
    h.advance(60_000);
    h.price(BTC, &start.to_string());
    // It holds a one-cancels-other pair away from the price, as the `V99` part's end does, whose link the root binds.
    fund(h, &client, "1000");
    let away = |bps: i64| (start + start.mul_bps(bps)).to_string();
    let pair = [stop(1, BTC, Side::Buy, "0.01", &away(500)), limit(2, BTC, Side::Buy, "0.01", &away(-500))];
    assert_eq!(accepted(&oco(h, &client, pair)).len(), 2);
    crate::v109::hold_next_daily(h, &crate::v112::client(h), start);
    crate::v112::resume(h);
    crate::v93::freeze(h);
}
