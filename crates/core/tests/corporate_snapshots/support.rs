//! The corporate snapshot tests' log: the weekend harness's genesis at a version, AAPL on US hours, and holders of it
//! each declared, funded and trading, with the week's boundaries a dividend and a split take.

use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis, Side};
use engine_core::{Engine, Fixed};
use k256::ecdsa::SigningKey;

use crate::common::close_spread::{attest, fund, trade};
use crate::common::micro::{Stepped, step_through};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{genesis_with, globex};
use crate::common::{AAPL, CHAIN_ID, Client, Harness, VAULT, f, ny};

/// AAPL's price throughout.
pub const PRICE: &str = "200";
pub const DAY_MS: Millis = 86_400_000;

/// A fresh log at `version`, at the weekend harness's start, Tuesday 20 October 2026, 10:00 in New York, with AAPL
/// priced.
pub fn genesis(version: ProtocolVersion) -> Harness {
    let mut h = genesis_with(version, globex(vec![]), 0, 0, v54_params());
    h.price(AAPL, PRICE);
    h
}

/// Friday 23 October 2026's close in New York, a weekend gap's start.
pub fn friday_close() -> Millis {
    ny(2026, 10, 23, 16, 0)
}

/// The open after `friday_close`, Monday 26 October 2026.
pub fn ex_open() -> Millis {
    ny(2026, 10, 26, 9, 30)
}

/// The next Friday's close, 30 October 2026, at least seven days after the log's start, as a split needs.
pub fn next_friday_close() -> Millis {
    ny(2026, 10, 30, 16, 0)
}

/// The open after `next_friday_close`, Monday 2 November 2026, on standard time.
pub fn next_ex_open() -> Millis {
    ny(2026, 11, 2, 9, 30)
}

/// A key and account of their own for each `n`, past the 256 a byte seed gives.
pub fn numbered(n: u32) -> Client {
    let mut seed = [0x5a; 32];
    seed[28..].copy_from_slice(&n.to_be_bytes());
    let key = SigningKey::from_slice(&seed).expect("a valid scalar");
    let account = eip712::address(key.verifying_key());
    Client { key, account, domain: eip712::domain(CHAIN_ID, VAULT), expires_at: 0 }
}

/// Declares and funds `client`.
pub fn onboard(h: &mut Harness, client: &Client) {
    attest(h, client);
    fund(h, client, "10000");
}

/// `n` holders of AAPL, each onboarded and holding one to three shares, long and short in turn: each client with its
/// signed quantity, in the order they traded.
pub fn holders(h: &mut Harness, n: u32) -> Vec<(Client, Fixed)> {
    h.price(AAPL, PRICE);
    (0..n)
        .map(|i| {
            let client = numbered(i);
            onboard(h, &client);
            let side = if i % 2 == 0 { Side::Buy } else { Side::Sell };
            let qty = Fixed::from_int(1 + i64::from(i % 3));
            let events = trade(h, &client, AAPL, side, &qty.to_string(), PRICE);
            assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
            let signed = if side == Side::Buy { qty } else { -qty };
            (client, signed)
        })
        .collect()
}

/// A dividend of one dollar a share, a quarter withheld from longs, on AAPL from `close` to `open`.
pub fn dividend(id: &str, close: Millis, open: Millis) -> CorporateAction {
    let adjustment = Adjustment::Dividend { gross_per_unit: Fixed::ONE, withholding_rate: f("0.25") };
    CorporateAction { id: id.into(), market: AAPL, previous_close: close, ex_open: open, adjustment }
}

/// A split of AAPL into `new_units` for each `old_units`, from `close` to `open`.
pub fn split(id: &str, new_units: u32, old_units: u32, close: Millis, open: Millis) -> CorporateAction {
    let adjustment = Adjustment::Split { new_units, old_units };
    CorporateAction { id: id.into(), market: AAPL, previous_close: close, ex_open: open, adjustment }
}

/// The operator schedules `action`, which must apply.
pub fn schedule(h: &mut Harness, action: CorporateAction) {
    let events = h.operate(AdminCommand::ScheduleCorporateAction(action));
    assert!(events.iter().any(|e| matches!(e, Event::CorporateActionScheduled { .. })), "{events:?}");
}

/// A `Tick` at `at`.
pub fn tick(h: &mut Harness, at: Millis) -> Vec<Event> {
    h.advance_to(at);
    h.cmd(Command::Tick)
}

/// A `Tick` at `close`, which must capture `holders` holders.
pub fn capture_at(h: &mut Harness, close: Millis, holders: usize) {
    let events = tick(h, close);
    let captured =
        |e: &Event| matches!(e, Event::CorporateEntitlementsCaptured { accounts, .. } if *accounts == holders);
    assert!(events.iter().any(captured), "{events:?}");
}

/// Checks the root holds no leaf of a holding of `accounts` in action `id`.
pub fn assert_no_holdings(h: &mut Harness, id: &str, accounts: impl IntoIterator<Item = AccountId>) {
    h.engine.state_root();
    for account in accounts {
        assert!(h.engine.corporate_holding_siblings(id, account).is_none(), "{id}: {account}");
    }
}

/// `engine` decoded from its encoding, with no tree.
pub fn decoded(engine: &Engine) -> Engine {
    serde_json::from_str(&serde_json::to_string(engine).expect("the engine encodes")).expect("and decodes")
}

/// Checks the root kept up command by command is the root of a tree built afresh from the state.
pub fn assert_fresh(h: &mut Harness) {
    let kept = h.engine.state_root();
    assert_eq!(decoded(&h.engine).state_root(), kept);
}

/// Applies `command` live and, from the same state, unit by unit, each unit resumed from an engine with its transient
/// fields rebuilt, and checks both give the same events and root, a tree built afresh from the state giving it too.
/// Returns what the units did.
pub fn both_ways(h: &mut Harness, command: Command) -> (Vec<Event>, Stepped) {
    // The live engine keeps its tree from a root before the command, so its next root is kept up, not rebuilt.
    h.engine.state_root();
    let mut stepped = decoded(&h.engine);
    let events = h.cmd(command);
    let sequenced: Sequenced = h.log.last().expect("applied").clone();
    let units = step_through(&mut stepped, &sequenced, None, false, true);
    assert_eq!(units.events, events);
    assert_eq!(stepped.state_root(), h.engine.state_root());
    assert_fresh(h);
    (events, units)
}
