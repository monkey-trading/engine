//! Two genuine families of the most expensive kind a witness can name: an owner and its most sub-accounts, each
//! account holding a position in every market, long in the even markets and BTC and short in the odd, so each offset
//! group holds both sides, with levels on as many as the volume tier's resting-order limit
//! allows beside as many resting orders as fill it, and a bet on every binary strike the house takes one on.

use engine_core::account::Account;
use engine_core::command::{OrderKind, OrderRequest};
use engine_core::event::Event;
use engine_core::sub_accounts::MAX_SUB_ACCOUNTS;
use engine_core::types::{AccountId, Side};
use engine_core::volume_tier::{AccountVolume, DayVolume, WINDOW_DAYS, day_of};
use engine_core::witness::Listed;

use crate::common::close_spread::{attest, fund};
use crate::common::sub_accounts::{factory, open, order_as, place_as, rest_for, transfer};
use crate::common::{BTC, Client, Harness, f};
use crate::state::{MID, State};
use crate::write::scaled;

/// An owner and its sub-accounts.
pub struct Family {
    pub owner: Client,
    pub subs: Vec<AccountId>,
}

impl Family {
    /// What a list names to name the whole family: its owner, from which the witness closes over the sub-accounts.
    pub fn list(&self) -> Vec<Listed> {
        vec![Listed::Account(self.owner.account)]
    }
}

/// Adds two families to `state`.
pub fn add(state: &mut State) -> [Family; 2] {
    state.h.admin(engine_core::command::AdminCommand::SetSubAccountFactory(factory()));
    [0x31, 0x32].map(|seed| family(state, Client::new(seed)))
}

/// Gives `owner` the volume of the top tier on each day of the window, as the launch book gives its accounts: written
/// into the encoding, since trading a quarter of a billion dollars would take days of sequenced time. Its sub-accounts
/// trade at its tier.
fn top_tier(h: &mut Harness, owner: AccountId) {
    let tiers = h.engine.params().expect("parameters").volume_tiers.clone();
    let top = tiers.last().expect("the launch volume tiers");
    let (cap, today) = (top.threshold.div_int(top.day_divisor), day_of(h.ts));
    let days = (today - WINDOW_DAYS as i64 + 1..=today).map(|day| DayVolume { day, volume: cap }).collect();
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    let key = serde_json::to_value(owner).expect("an address encodes").as_str().expect("a string").to_owned();
    state["volumes"][key] = serde_json::to_value(AccountVolume { days, ..AccountVolume::default() }).expect("a book");
    h.engine = serde_json::from_value(state).expect("the engine decodes");
    h.engine.rebuild_resting();
    h.engine.restore_indexes();
    assert_eq!(h.engine.volume_tier(owner), tiers.len() - 1, "the owner trades at the top tier");
}

/// `owner`'s family: it declares, funds itself and its sub-accounts, and fills each account.
fn family(state: &mut State, owner: Client) -> Family {
    let h = &mut state.h;
    attest(h, &owner);
    top_tier(h, owner.account);
    fund(h, &owner, "9000000");
    let subs: Vec<AccountId> = (0..scaled(usize::from(MAX_SUB_ACCOUNTS)) as u8)
        .map(|index| {
            let events = open(h, &owner, index);
            assert!(events.iter().any(|e| matches!(e, Event::SubAccountOpened(_))), "sub-account {index}: {events:?}");
            let sub = crate::common::sub_accounts::sub(&owner, index);
            let events = transfer(h, &owner, owner.account, sub, "400000");
            assert!(events.iter().any(|e| matches!(e, Event::FundsTransferred(_))), "funding {index}: {events:?}");
            sub
        })
        .collect();
    let (mut positions, mut orders, mut bets) = (0, 0, 0);
    for account in std::iter::once(owner.account).chain(subs.iter().copied()) {
        let levels = (state.max_orders / 2).min(state.open.len());
        for (n, market) in state.open.iter().enumerate() {
            let long = n % 2 == 0 || *market == BTC;
            let (take_profit, stop_loss) = if long { ("200", "50") } else { ("50", "200") };
            let request = OrderRequest {
                account,
                client_id: 7,
                market: *market,
                side: if long { Side::Buy } else { Side::Sell },
                qty: f("1"),
                kind: OrderKind::Market { quoted: f(MID), max_slippage_bps: None },
                reduce_only: false,
                auth: None,
                take_profit: (n < levels).then(|| f(take_profit)),
                stop_loss: (n < levels).then(|| f(stop_loss)),
                trail_bps: None,
                guaranteed_stop: false,
            };
            let mut events = place_as(h, &owner, request.clone(), owner.account);
            if !events.iter().any(|e| matches!(e, Event::Fill(_))) {
                // A market that takes no levels still gives the account its position.
                let bare = OrderRequest { take_profit: None, stop_loss: None, ..request };
                events = place_as(h, &owner, bare, owner.account);
            }
            assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{account} in {market}: {events:?}");
            positions += 1;
        }
        // Resting orders, round the markets, until the account's slots are taken.
        let mut resting = 0;
        for market in state.open.iter().cycle().take(state.max_orders) {
            let events = rest_for(h, &owner, account, (*market, Side::Buy, "1"), "50");
            if !events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })) {
                println!("GUEST family a resting order stopped at {resting}: {events:?}");
                break;
            }
            resting += 1;
        }
        orders += resting;
        for strike in &state.strikes {
            let Ok(quote) = h.engine.binary_quote(*strike) else { continue };
            let events = order_as(h, &owner, account, *strike, Side::Buy, "1", &quote.ask.to_string(), owner.account);
            bets += events.iter().filter(|e| matches!(e, Event::BinaryFilled(_))).count();
        }
        let held: &Account = &h.engine.accounts()[&account];
        println!(
            "GUEST family account positions={} orders={} levels={} bets={}",
            held.positions.len(),
            held.orders.len(),
            held.levels.len(),
            held.binaries.len()
        );
    }
    assert!(orders > 0, "no account rested an order");
    assert!(state.strikes.is_empty() || bets > 0, "no account took a bet");
    println!("GUEST family of {} accounts: positions={positions} resting_orders={orders} bets={bets}", subs.len() + 1);
    Family { owner, subs }
}
