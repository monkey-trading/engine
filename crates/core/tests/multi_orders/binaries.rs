//! From `V117` a multi-leg order settles its account's bad debt once it is accepted: a leg that leaves the account with
//! no position and negative cash sells no bet back before the next leg. A refused order then leaves each binary
//! market's book and holders, and the strike's settlement, as a command that spent only its nonce would; before
//! `V117` the refusal took the account's bets off their market's book and holders while the account kept them. A leg
//! reaches the account's debt only where its equity lies between its close-out level and what closing costs, so the
//! close-out level is 1 bp of the requirement here, as in `write_off`; `launch_values` reaches it at launch's values.

use super::rollback::refused_command;
use super::*;
use common::batch::{close_all, closes};
use common::binaries::params;
use common::close_spread::{attest, ceilings, fund, source_key};
use common::{CHAIN_ID, VAULT};
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::binary::{ExpiryKind, VolChange};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::fixed::Rounding;
use engine_core::machine::{CommandInput, Continuation, Phase};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::types::MarketId;
use engine_core::{Engine, Fixed};

pub(super) const V116: ProtocolVersion = ProtocolVersion::V116;
pub(super) const V117: ProtocolVersion = ProtocolVersion::V117;
const HOUR_MS: i64 = 3_600_000;
/// The volatility level BTC's ladders list at.
const LEVEL: i64 = 4_500;
/// The client's seed.
const SEED: u8 = 1;

/// A `version` log with the close-out level at 1 bp, binaries named by notice and BTC's ladders listed: the client
/// attested and holding `deposit`.
pub(super) fn listed(version: ProtocolVersion, deposit: &str) -> (Harness, Client) {
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: ceilings() }));
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    let params = h.engine.params().expect("genesis sets parameters").clone();
    h.operator_admin(AdminCommand::SetParams(ProtocolParams { closeout_level_bps: 1, ..params }));
    h.admin(AdminCommand::ActivateProtocol { version });
    let client = Client::new(SEED);
    attest(&mut h, &client);
    fund(&mut h, &client, deposit);
    name_binaries(&mut h);
    (h, client)
}

/// Names binaries by a seven-day notice, as after launch, and lists BTC's ladders.
pub(super) fn name_binaries(h: &mut Harness) {
    h.price(BTC, "100000");
    let at = h.ts + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(params())), effective_at: at, ..ParamsNotice::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named =
        ProtocolParams { binaries: Some(params()).into(), ..h.engine.params().expect("parameters are set").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let listed = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: LEVEL }));
    assert_eq!(listed.first(), Some(&Event::AdminApplied), "{listed:?}");
}

/// The first daily expiry's strike just below BTC's index, whose yes side wins at an unchanged index.
pub(super) fn below_the_index(h: &Harness) -> MarketId {
    let spot = h.engine.markets()[&BTC].mark.expect("BTC is marked");
    let dailies: Vec<(i64, Fixed, MarketId)> = (h.engine.markets().values())
        .filter_map(|market| {
            let binary = market.spec.binary.as_ref().filter(|binary| binary.kind == ExpiryKind::Daily)?;
            Some((binary.expiry_ms, binary.strike, market.spec.id))
        })
        .collect();
    let first = dailies.iter().map(|(expiry, _, _)| *expiry).min().expect("a daily ladder is listed");
    let below = dailies.iter().filter(|(expiry, strike, _)| *expiry == first && *strike < spot);
    below.max_by_key(|(_, strike, _)| *strike).expect("a strike below the index").2
}

/// A strike's book: its yes contracts, its no contracts, and each side's premiums.
pub(super) fn book(engine: &Engine, market: MarketId) -> (Fixed, Fixed, Fixed, Fixed) {
    let held = &engine.markets()[&market];
    let no = -held.client_cost;
    (held.client_qty + no, no, held.binary_yes_paid, held.binary_no_paid)
}

/// `client` buys `qty` yes contracts of `market` at the ask.
pub(super) fn buy_yes(h: &mut Harness, client: &Client, market: MarketId, qty: &str) {
    let ask = h.engine.binary_quote(market).expect("the strike quotes").ask;
    let events = trade(h, client, market, Side::Buy, qty, &ask.to_string());
    assert!(events.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{events:?}");
}

/// Opens 25 ETH long at 4,000, then marks ETH where the account's cash and the long come to `equity`: above its
/// close-out level, below what closing the long costs. Returns that ETH price.
pub(super) fn equity_near_zero(h: &mut Harness, client: &Client, equity: &str) -> String {
    h.price(ETH, "4000");
    assert_eq!(fills(&trade(h, client, ETH, Side::Buy, "25", "4000")).len(), 1);
    let acct = &h.engine.accounts()[&client.account];
    let drop = (acct.balance - f(equity)).div_rounded(f("25"), Rounding::Down);
    let price = (acct.positions[&ETH].entry - drop).to_string();
    let events = h.price(ETH, &price);
    assert!(!events.iter().any(|e| matches!(e, Event::CloseOut { .. } | Event::BadDebt { .. })), "{events:?}");
    assert!(h.engine.accounts()[&client.account].positions.contains_key(&ETH), "the long is held");
    price
}

/// A signer of the client's requests from now, which the control of `refused_command` signs with.
pub(super) fn signer(h: &Harness) -> Client {
    Client { expires_at: h.ts + 60_000, ..Client::new(SEED) }
}

/// The client's order whose first leg closes the ETH long, quoted at `eth`, and whose second buys BTC quoted far below
/// its index, past any slippage bound.
fn refused_order(h: &Harness, client: &Client, eth: &str) -> Command {
    let n = h.engine.next_request_nonce(client.account);
    let specs = legs(&[(ETH, Side::Sell, "25", eth), (BTC, Side::Buy, "1", "50000")]);
    multi_order(h, client, client.account, n, specs, false, None)
}

/// The log at `version` with the client holding 100 yes contracts below the index and the ETH long at a few dollars
/// of equity, which closing alone takes below zero, selling the contracts back: the strike and ETH's price.
fn near_bust(version: ProtocolVersion) -> (Harness, Client, MarketId, String) {
    let (mut h, client) = listed(version, "10200");
    let market = below_the_index(&h);
    buy_yes(&mut h, &client, market, "100");
    let eth = equity_near_zero(&mut h, &client, "3");
    let mut probe = replayed(&h);
    let closing = close_all(&h, &signer(&h), client.account, nonce(&h, client.account), closes(&[ETH], &eth), None);
    let closed = probe.apply(&Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: closing }).expect("in sequence");
    assert!(closed.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "a close sells back: {closed:?}");
    (h, client, market, eth)
}

/// `engine` as a start from a snapshot of it takes it: decoded from its encoding, its holders and indexes rebuilt.
fn rebuilt(engine: &Engine) -> Engine {
    let mut rebuilt: Engine = serde_json::from_str(&serde_json::to_string(engine).expect("encodes")).expect("decodes");
    rebuilt.rebuild_resting();
    rebuilt.restore_indexes();
    rebuilt
}

/// Prices BTC unchanged every second through `market`'s settlement window, then ticks at its expiry: the tick's events
/// and the commands from the first price on.
fn settle(h: &mut Harness, market: MarketId) -> (Vec<Event>, Vec<Sequenced>) {
    let from = h.log.len();
    let expiry = h.engine.markets()[&market].spec.binary.as_ref().expect("a binary").expiry_ms;
    h.advance_to(expiry - 31 * 60_000);
    h.price(BTC, "100000");
    while h.ts < expiry {
        h.advance_to((h.ts + 1_000).min(expiry));
        h.price(BTC, "100000");
    }
    let live = h.cmd(Command::Tick);
    (live, h.log[from..].to_vec())
}

/// Applies `commands` to `engine`: the last one's events.
fn apply_all(engine: &mut Engine, commands: &[Sequenced]) -> Vec<Event> {
    let mut events = Vec::new();
    for sequenced in commands {
        events = engine.apply(sequenced).expect("in sequence");
    }
    events
}

/// The holders `market`'s settlement among `events` pays.
fn paid(events: &[Event], market: MarketId) -> u64 {
    let settled = events.iter().find_map(|event| match event {
        Event::BinarySettled(settled) if settled.market == market => Some(settled.holders),
        _ => None,
    });
    settled.expect("the strike settles")
}

/// The kinds of `events` a settlement of the order's debt shows, in order.
fn kinds(events: &[Event]) -> Vec<&'static str> {
    let kind = |event: &Event| match event {
        Event::MultiOrderAccepted { .. } => "accepted",
        Event::Fill(_) => "fill",
        Event::BinaryFilled(_) => "sold back",
        Event::BadDebt { .. } => "written off",
        _ => "other",
    };
    events.iter().map(kind).collect()
}

#[test]
fn from_v117_a_refused_order_leaves_the_bets_on_their_book_and_holders() {
    let (mut h, client, market, eth) = near_bust(V117);
    let before = book(&h.engine, market);
    let (cmd, signer) = (refused_order(&h, &client, &eth), signer(&h));
    let ((leg, reason), _) = refused_command(&mut h, (&signer, client.account), cmd);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
    assert_eq!(book(&h.engine, market), before, "the strike's book holds the account's 100 contracts");
    assert!(h.engine.markets()[&market].binary_holders.contains(&client.account));
}

#[test]
fn from_v117_the_strike_pays_the_account_after_a_refusal_whether_or_not_its_holders_are_rebuilt() {
    let (mut h, client, market, eth) = near_bust(V117);
    assert!(matches!(rejected(&h.cmd(refused_order(&h, &client, &eth))), (Some(1), Reject::Slippage { .. })));
    let mut copy = rebuilt(&h.engine);
    let (live, commands) = settle(&mut h, market);
    let copied = apply_all(&mut copy, &commands);
    assert_eq!(paid(&live, market), 1, "the live engine pays the account");
    assert_eq!(live, copied, "a rebuilt engine settles as the live one does");
    assert_eq!(copy.state_root(), h.engine.state_root());
    assert!(!h.engine.accounts()[&client.account].binaries.contains_key(&market), "the bet is paid and gone");
    assert!(h.engine.binary_holders_match_holdings() && h.engine.strike_books_match_holdings());
}

/// Replay holds: a log from before `V117` still takes the account's bets off their book, holders and holder count at
/// the refusal, and its settlement still skips the account, while an engine that rebuilt its holders halts there.
#[test]
fn before_v117_a_refused_order_takes_the_bets_off_their_book_and_holders_as_it_did() {
    let (mut h, client, market, eth) = near_bust(V116);
    let (account, before) = (h.engine.accounts()[&client.account].clone(), book(&h.engine, market));
    assert!(matches!(rejected(&h.cmd(refused_order(&h, &client, &eth))), (Some(1), Reject::Slippage { .. })));
    assert_eq!(h.engine.accounts()[&client.account], account, "the account keeps its contracts");
    assert_eq!(book(&h.engine, market).0, before.0 - f("100"), "the book lost them");
    assert!(!h.engine.markets()[&market].binary_holders.contains(&client.account), "the holders lost the account");
    assert!(!h.engine.binary_holders_match_holdings(), "the holders no longer match the holdings");
    assert!(!h.engine.strike_books_match_holdings(), "nor the book");
    let mut copy = rebuilt(&h.engine);
    let (live, commands) = settle(&mut h, market);
    assert_eq!(paid(&live, market), 0, "the live engine pays nobody");
    assert_eq!(replayed(&h).state_root(), h.engine.state_root(), "a whole replay agrees with the live engine");
    // A rebuilt engine lists the account again and pays it at the settlement, taking it out of the leaf's count of
    // holders, which the refusal already took it out of, and halts.
    let halted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| apply_all(&mut copy, &commands)));
    let payload = halted.expect_err("a rebuilt engine settles the strike");
    let message = payload.downcast_ref::<String>().map(String::as_str).unwrap_or_default();
    assert!(message.starts_with("a market's holders are counted"), "{message}");
}

#[test]
fn a_repeated_refusal_raises_the_house_nav_only_before_v117() {
    for (version, rises) in [(V116, true), (V117, false)] {
        let (mut h, client, market, eth) = near_bust(version);
        let (nav, cash, mark) = (h.engine.house_nav(), h.engine.house_cash(), h.engine.markets()[&market].mark);
        for _ in 0..10 {
            assert!(matches!(rejected(&h.cmd(refused_order(&h, &client, &eth))), (Some(1), Reject::Slippage { .. })));
        }
        let raised = if rises { f("1000").mul(mark.expect("the strike is marked")) } else { Fixed::ZERO };
        assert_eq!(h.engine.house_nav() - nav, raised, "{version:?}");
        assert_eq!(h.engine.house_cash(), cash, "{version:?}: no cash moved");
    }
}

/// The log at `version` with the client holding 10 yes contracts, 0.01 BTC and the ETH long $20 from what closing it
/// costs, and its reduce-only order closing both, which leaves the account in debt: the strike and the order.
pub(super) fn settling(version: ProtocolVersion) -> (Harness, Client, MarketId, Command) {
    let (mut h, client) = listed(version, "10200");
    let market = below_the_index(&h);
    buy_yes(&mut h, &client, market, "10");
    assert_eq!(fills(&trade(&mut h, &client, BTC, Side::Buy, "0.01", "100000")).len(), 1);
    let eth = equity_near_zero(&mut h, &client, "20");
    let specs = legs(&[(BTC, Side::Sell, "0.01", "100000"), (ETH, Side::Sell, "25", &eth)]);
    let cmd = multi_order(&h, &client, client.account, nonce(&h, client.account), specs, true, None);
    (h, client, market, cmd)
}

/// The order sells the account's bets back and writes off what they leave once both legs have filled, from `V117` after
/// its margin check: the same events, in the same order, and the same state as before it.
#[test]
fn an_order_whose_last_leg_leaves_the_account_in_debt_settles_it_after_its_fills_as_before_v117() {
    let settled = |version| {
        let (mut h, client, market, cmd) = settling(version);
        let events = h.cmd(cmd);
        let acct = h.engine.accounts()[&client.account].clone();
        (events, acct, book(&h.engine, market), h.engine.house_cash())
    };
    let (events, acct, book, cash) = settled(V117);
    assert_eq!(kinds(&events), ["accepted", "fill", "fill", "sold back", "written off"], "{events:?}");
    assert!(acct.positions.is_empty() && acct.binaries.is_empty() && acct.balance.is_zero(), "{acct:?}");
    assert_eq!(settled(V116), (events, acct, book, cash));
}

/// The micro-step path: the refused order run unit by unit gives the live path's events and root, so its legs leave
/// the bets on their book and holders there too.
#[test]
fn from_v117_a_refused_order_run_unit_by_unit_leaves_the_bets_on_their_book_and_holders() {
    let (mut h, client, market, eth) = near_bust(V117);
    let before = book(&h.engine, market);
    let cmd = refused_order(&h, &client, &eth);
    let (events, _) = common::micro::apply_both_ways(&mut h.engine, h.ts, cmd, true);
    assert!(matches!(rejected(&events), (Some(1), Reject::Slippage { .. })), "{events:?}");
    assert_eq!(book(&h.engine, market), before);
    assert!(h.engine.binary_holders_match_holdings() && h.engine.strike_books_match_holdings());
}

/// The state root after each unit of `cmd`'s dispatch, run unit by unit at `h`'s time on a copy of its engine.
fn dispatch_roots(h: &Harness, cmd: Command) -> Vec<[u8; 32]> {
    let mut engine = common::micro::copy(&h.engine);
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let mut roots = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::Dispatch && !report.drain {
            roots.push(engine.state_root());
        }
    }
    roots
}

/// The micro-step path keeps a refused order's legs in the continuation's overlay, off the state: from `V117` no unit
/// of the refused order moves the root; before it the unit that booked the leg in debt sold the bets back in the
/// state, outside the overlay.
#[test]
fn a_refused_orders_units_move_the_state_only_before_v117() {
    for (version, moved) in [(V116, true), (V117, false)] {
        let (h, client, _, eth) = near_bust(version);
        let roots = dispatch_roots(&h, refused_order(&h, &client, &eth));
        assert!(roots.len() >= 2, "{version:?}: {} units", roots.len());
        assert_eq!(roots.windows(2).any(|pair| pair[0] != pair[1]), moved, "{version:?}");
    }
}

/// The micro-step path: the accepted order run unit by unit sells the bets back and writes the debt off once its
/// overlay is applied, to the live path's events and root.
#[test]
fn from_v117_an_order_run_unit_by_unit_settles_its_debt_once_its_legs_are_applied() {
    let (mut h, client, market, cmd) = settling(V117);
    let (events, _) = common::micro::apply_both_ways(&mut h.engine, h.ts, cmd, true);
    assert_eq!(kinds(&events), ["accepted", "fill", "fill", "sold back", "written off"], "{events:?}");
    let acct = &h.engine.accounts()[&client.account];
    assert!(acct.positions.is_empty() && acct.binaries.is_empty() && acct.balance.is_zero(), "{acct:?}");
    assert!(!h.engine.markets()[&market].binary_holders.contains(&client.account));
}

/// From `V117` a leg that leaves the account in debt sells no bet back, so a later leg that needs what the sale would
/// pay finds the account short of margin and the order is refused whole; before it the sale paid for the later leg.
#[test]
fn from_v117_a_later_leg_cannot_spend_what_selling_the_bets_back_would_pay() {
    let bust_then_buy = |version| {
        let (mut h, client) = listed(version, "11000");
        let market = below_the_index(&h);
        buy_yes(&mut h, &client, market, "1000");
        let eth = equity_near_zero(&mut h, &client, "3");
        let specs = legs(&[(ETH, Side::Sell, "25", &eth), (BTC, Side::Buy, "0.01", "100000")]);
        let cmd = multi_order(&h, &client, client.account, nonce(&h, client.account), specs, false, None);
        (h, client, cmd)
    };
    let (mut h, _, cmd) = bust_then_buy(V116);
    let events = h.cmd(cmd);
    assert_eq!(kinds(&events), ["accepted", "fill", "sold back", "fill"], "{events:?}");

    let (mut h, client, cmd) = bust_then_buy(V117);
    let signer = signer(&h);
    let ((leg, reason), _) = refused_command(&mut h, (&signer, client.account), cmd);
    assert!(leg.is_none() && matches!(reason, Reject::InsufficientMargin { .. }), "{reason:?}");
}
