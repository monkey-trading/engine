//! At launch's crypto values (100:1 on BTC, ETH and a third crypto market, close-out at 50%, a 10% profit fee, the
//! launch volume tiers) a leg can leave an account with no position and negative cash: after a large move of a hedged
//! pair, or inside the hold curve's first seconds, which take a gain whole. From `V117` the order that does so and is
//! then refused leaves the account's bets, the binary markets and the house as a command that spent only its nonce
//! would.

use super::binaries::{V117, below_the_index, book, buy_yes, name_binaries};
use super::rollback::refused_command;
use super::*;
use common::batch::close_all;
use common::close_spread::{attest, fund, reduce, source_key};
use common::{CHAIN_ID, VAULT};
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, CloseEntry, Command, Sequenced};
use engine_core::holding_fee::CurvePoint;
use engine_core::market::{MarketSpec, Tier};
use engine_core::params::ProtocolParams;
use engine_core::types::MarketId;
use engine_core::volume_tier::launch_volume_tiers;

const HOUR_MS: i64 = 3_600_000;
/// A third crypto market, the short of the hedged pair.
const SOL: MarketId = 40;
/// The client's seed.
const SEED: u8 = 1;
/// `config/production-genesis.toml`'s hold curve: the whole gain to 10 s, falling to 10% at 15 minutes.
const LAUNCH_CURVE: [(i64, i64); 11] = [
    (10_000, 10_000),
    (15_683, 9_100),
    (24_596, 8_200),
    (38_573, 7_300),
    (60_492, 6_400),
    (94_869, 5_500),
    (148_781, 4_600),
    (233_330, 3_700),
    (365_927, 2_800),
    (573_877, 1_900),
    (900_000, 1_000),
];

/// A log that activates `V117` before its genesis, as a node does, at launch's crypto values and, with `curve`,
/// launch's hold curve, binaries named by notice and BTC's ladders listed: the client attested and holding 2,200, its
/// 100 yes contracts below BTC's index bought, and 25 ETH long against 1,000 SOL short opened at 4,000 and 100.
fn hedged(curve: bool) -> (Harness, Client, MarketId) {
    let mut h = Harness::empty();
    h.admin(AdminCommand::SetClientAuth(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT }));
    h.admin(AdminCommand::SetOperator(common::operator()));
    h.admin(AdminCommand::ActivateProtocol { version: V117 });
    let curve = LAUNCH_CURVE.iter().filter(|_| curve).map(|&(hold_ms, fee_bps)| CurvePoint { hold_ms, fee_bps });
    let genesis = ProtocolParams {
        volume_tiers: launch_volume_tiers(),
        profit_fee_curve: curve.collect(),
        ..common::toxicity::v54_params()
    };
    assert!(genesis.volume_tiers.iter().all(|tier| tier.margin_floor_bps == 0), "launch's tiers have no floor");
    h.admin(AdminCommand::SetParams(genesis));
    h.admin(AdminCommand::SetBenchmarkRate { benchmark: "SOFR".into(), annual_bps: 430 });
    let mut ceilings = Vec::new();
    for (id, symbol, ceiling) in [(BTC, "BTC-USD", 20), (ETH, "ETH-USD", 30), (SOL, "SOL-USD", 20)] {
        let spec = MarketSpec {
            margin_tiers: vec![Tier { up_to: None, bps: 100 }],
            min_level_distance_bps: Some(ceiling),
            markout_floor_bps: Some(f("1")),
            ..common::toxicity::crypto(id, symbol)
        };
        h.admin(AdminCommand::UpsertMarket(spec));
        ceilings.push(CloseSpreadCeiling { market: id, max_close_spread_bps: ceiling });
    }
    h.cmd(Command::HouseCapital { amount: h.house_capital, chain_ref: "genesis".into() });
    h.admin(AdminCommand::SetCloseSpreadCeilings { ceilings });
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    let client = Client::new(SEED);
    attest(&mut h, &client);
    fund(&mut h, &client, "2200");
    name_binaries(&mut h);
    let market = below_the_index(&h);
    buy_yes(&mut h, &client, market, "100");
    h.price(ETH, "4000");
    h.price(SOL, "100");
    assert_eq!(fills(&trade(&mut h, &client, ETH, Side::Buy, "25", "4000")).len(), 1);
    assert_eq!(fills(&trade(&mut h, &client, SOL, Side::Sell, "1000", "100")).len(), 1);
    (h, client, market)
}

/// Prices each of `prices` in turn, none closing the account out.
fn move_to(h: &mut Harness, prices: &[(MarketId, &str)]) {
    for &(market, price) in prices {
        let events = h.price(market, price);
        assert!(!events.iter().any(|event| matches!(event, Event::CloseOut { .. })), "{events:?}");
    }
}

/// Checks on a copy that closing the positions `specs` names leaves the account in debt, selling its bets back, then
/// sends the client's order of `specs` and a BTC buy quoted far below its index, which no slippage bound admits, and
/// checks the refusal leaves the engine as a command that spent only its nonce would, the strike's book included.
fn refused_after(h: &mut Harness, client: &Client, market: MarketId, specs: &[(MarketId, Side, &str, &str)]) {
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(SEED) };
    let entries = specs.iter().map(|&(market, _, _, quoted)| CloseEntry { market, quoted: f(quoted) }).collect();
    let closing = close_all(h, &signer, client.account, nonce(h, client.account), entries, None);
    let at = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: closing };
    let closed = replayed(h).apply(&at).expect("in sequence");
    assert!(closed.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "the closes leave a debt: {closed:?}");
    let mut all = specs.to_vec();
    all.push((BTC, Side::Buy, "1", "50000"));
    let cmd = multi_order(h, client, client.account, nonce(h, client.account), legs(&all), false, None);
    let before = book(&h.engine, market);
    let ((leg, reason), _) = refused_command(h, (&signer, client.account), cmd);
    assert!(leg == Some(specs.len() as u32) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
    assert_eq!(book(&h.engine, market), before);
    assert_eq!(h.engine.accounts()[&client.account].binaries[&market].qty, f("100"));
}

/// Both legs of the pair rise 30%: the account's equity holds above its close-out level. The short closed on its own
/// leaves cash below zero and an ETH gain whose fee is more than the equity, so the order's close of ETH leaves the
/// account flat in debt.
#[test]
fn a_refused_order_after_a_large_move_of_a_hedged_pair_leaves_the_bets_as_they_were() {
    let (mut h, client, market) = hedged(false);
    move_to(&mut h, &[(ETH, "5200"), (SOL, "130")]);
    assert_eq!(fills(&reduce(&mut h, &client, SOL, Side::Buy, "1000", "130.3")).len(), 1);
    let acct = &h.engine.accounts()[&client.account];
    assert!(acct.balance.is_negative() && acct.positions.contains_key(&ETH), "{acct:?}");
    refused_after(&mut h, &client, market, &[(ETH, Side::Sell, "25", "5180")]);
}

/// The pair moves 2.5% within 10 s of opening, where the hold curve takes the whole gain: closing the losing short
/// and then the winning long leaves the account flat in debt.
#[test]
fn a_refused_order_inside_the_hold_curves_first_seconds_leaves_the_bets_as_they_were() {
    let (mut h, client, market) = hedged(true);
    h.advance(3_000);
    move_to(&mut h, &[(ETH, "4100"), (SOL, "102.5"), (BTC, "100000")]);
    refused_after(&mut h, &client, market, &[(SOL, Side::Buy, "1000", "102.7"), (ETH, Side::Sell, "25", "4092")]);
}
