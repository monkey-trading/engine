//! The session's `V98` part: the owner's standing. A vote activates the version, which joins the toxicity scores,
//! open period results and emission ledgers of the `V94` part's two sub-accounts to their owner's, and leaves each
//! one's entitlement at its address. The owner's main account and its second sub-account each lose on a BTC round
//! trip: every account of the owner reads one volume standing and one toxicity score, and the period's close
//! allocates to the owner alone. The session ends holding a trail on a long and a resting order naming one, whose
//! record price the root binds, and freezes again, as a carry's source must.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::Event;
use engine_core::levels::{PositionLevels, Trail};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};

use crate::common::events::only_fill;
use crate::common::levels::order_with;
use crate::common::sub_accounts::{sub, trade};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v93::freeze;

/// The seed of the `V94` part's owner.
const OWNER_SEED: u8 = 0x94;
/// This part's proposal id.
const PROPOSAL: u64 = 930;

/// Activates `V98` by vote; then the owner's standing described above.
pub(crate) fn session(h: &mut Harness) {
    let owner = Client { expires_at: h.ts + 60_000, ..Client::new(OWNER_SEED) };
    let (closed_out, kept) = (sub(&owner, 0), sub(&owner, 1));
    let family = [owner.account, closed_out, kept];
    let earned: Fixed = family.iter().map(|account| h.engine.emission_earned(*account)).sum();
    let entitled = [closed_out, kept].map(|account| h.engine.entitlement(account));

    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V98 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V98);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    // The owner holds its sub-accounts' scores and ledgers; the entitlement stays where it was earned.
    let toxicity = |h: &Harness, account: AccountId| h.engine.toxicity_standing(account).expect("V54 scores");
    assert!(family.iter().all(|account| toxicity(h, *account) == toxicity(h, owner.account)));
    assert_eq!(h.engine.emission_earned(owner.account), earned);
    assert_eq!((h.engine.emission_earned(closed_out), h.engine.emission_earned(kept)), (Fixed::ZERO, Fixed::ZERO));
    assert_eq!([closed_out, kept].map(|account| h.engine.entitlement(account)), entitled);

    // The main account and the kept sub-account each buy 0.1 BTC and sell it a percent lower.
    let btc = mark(h, BTC);
    let lower = btc - btc.mul_bps(100);
    h.price(BTC, &btc.to_string());
    for account in [owner.account, kept] {
        only_fill(&trade(h, &owner, account, Side::Buy, "0.1", &btc.to_string()));
    }
    h.price(BTC, &lower.to_string());
    for account in [owner.account, kept] {
        only_fill(&trade(h, &owner, account, Side::Sell, "0.1", &lower.to_string()));
    }
    let standing = h.engine.volume_standing(owner.account).expect("V59 counts volume");
    assert!(family.iter().all(|account| h.engine.volume_standing(*account).as_ref() == Some(&standing)));
    // The period's close allocates the losses of both to the owner, and nothing to a sub-account.
    let emissions = h.engine.emissions().expect("the session emits");
    h.advance_to(emissions.schedule.period_end(emissions.period));
    let events = h.cmd(Command::Tick);
    let allocated: Vec<AccountId> = events
        .iter()
        .filter_map(|event| match event {
            Event::EmissionAllocated { account, .. } => Some(*account),
            _ => None,
        })
        .collect();
    assert!(allocated.contains(&owner.account), "{events:?}");
    assert!(!allocated.contains(&closed_out) && !allocated.contains(&kept), "{events:?}");
    // The `V97` part's gap filled the `V96` part's trails; the session ends holding a trail on a long and a
    // resting order naming one again, which the root binds.
    let now = mark(h, BTC);
    h.price(BTC, &now.to_string());
    let trail = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(150)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    let quoted = OrderKind::Market { quoted: now, max_slippage_bps: None };
    let events = order_with(h, &owner, BTC, Side::Buy, "0.1", quoted, false, trail);
    assert!(h.engine.trailing_stop(owner.account, BTC).is_some(), "{events:?}");
    let limit = OrderKind::Limit { price: now - now.mul_bps(300) };
    let events = order_with(h, &owner, BTC, Side::Buy, "0.1", limit, false, trail);
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
    freeze(h);
}
