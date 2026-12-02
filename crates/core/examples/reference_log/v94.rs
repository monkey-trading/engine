//! The session's `V94` part: sub-accounts. A vote activates the version; a vote for the sub-account factory and
//! the key in office's own record of it are refused, and the node records it, as only the node does. A client opens two sub-accounts and moves cash from
//! its main account into each; a third index out of order, a withdrawal from a sub-account, a transfer to
//! another wallet's account and one past what the source could withdraw are refused. Both sub-accounts buy BTC,
//! the first near the most leverage it may take; BTC falls by more than the first holds and closes it out, while
//! the second keeps its position and the main account its cash. The session then freezes again, as a carry's
//! source must.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::{Event, Reject};
use engine_core::fixed::Rounding;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::sub_accounts::{SubAccountRejected, TransferRejected};
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::events::only_fill;
use crate::common::sub_accounts::{factory, open, sub, trade, transfer, withdraw_as};
use crate::common::{BTC, Client, Harness};
use crate::v56::pass;
use crate::v76::office_seed;
use crate::v81::{applied, mark, scheduled};

/// The seed of the owner's key.
const CLIENT_SEED: u8 = 0x94;
/// The first of this part's proposal ids.
const PROPOSAL: u64 = 320;

/// Activates `V94` by vote, then the node records the factory; then the sub-accounts described above.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V94 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V94);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    // Only the node records the factory, whether or not votes govern: no vote carries it.
    let record = AdminCommand::SetSubAccountFactory(factory());
    let events = pass(h, PROPOSAL + 1, false, Some(record.clone()));
    assert!(matches!(events.last(), Some(Event::ProposalRefused { .. })), "{events:?}");
    let signed = h.operate_as(office_seed(h), record.clone());
    assert!(matches!(signed.last(), Some(Event::AdminRejected { .. })), "{signed:?}");
    h.admin(record);
    assert_eq!(h.engine.sub_account_factory(), Some(factory()));

    let btc = mark(h, BTC);
    h.price(BTC, &btc.to_string());
    let owner = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &owner);
    fund(h, &owner, "200000");
    for index in 0..2 {
        assert!(matches!(open(h, &owner, index)[..], [Event::SubAccountOpened(_)]));
    }
    let skipped = open(h, &owner, 3);
    let refused = Reject::SubAccountIndex { expected: 2 };
    assert!(
        matches!(&skipped[..], [Event::SubAccountRejected(SubAccountRejected { reason, .. })] if *reason == refused)
    );
    let (risky, safe) = (sub(&owner, 0), sub(&owner, 1));
    transfer(h, &owner, owner.account, risky, "20000");
    transfer(h, &owner, owner.account, safe, "100000");
    let refusal = |events: &[Event]| match events {
        [Event::TransferRejected(TransferRejected { reason, .. })] => reason.clone(),
        other => panic!("one transfer refusal: {other:?}"),
    };
    let stranger = Client::new(CLIENT_SEED + 1).account;
    assert_eq!(refusal(&transfer(h, &owner, safe, stranger, "10")), Reject::TransferTarget);
    let events = withdraw_as(h, &owner, safe, "10", owner.account);
    assert!(matches!(&events[..], [Event::WithdrawalRejected { reason: Reject::SubAccountRefused, .. }]), "{events:?}");

    // The first buys at four fifths of the most leverage BTC allows it, the second a tenth of that size.
    let leverage = h.engine.margin_standing(risky).expect("funded").max_leverage[&BTC];
    let risky_qty = thousandths(Fixed::from_int(16_000).mul(leverage).div_rounded(btc, Rounding::Down));
    let safe_qty = thousandths(risky_qty.div_int(10));
    for (account, qty) in [(risky, risky_qty), (safe, safe_qty)] {
        let events = trade(h, &owner, account, Side::Buy, &qty.to_string(), &btc.to_string());
        assert_eq!(only_fill(&events).account, account);
    }
    let available = h.engine.withdrawable(risky);
    let over = (available + Fixed::ONE).to_string();
    assert_eq!(refusal(&transfer(h, &owner, risky, owner.account, &over)), Reject::InsufficientFunds { available });
    let main = h.balance(owner.account);
    // A fall that costs the first more than its cash.
    let fallen = btc - Fixed::from_int(25_000).div_rounded(risky_qty, Rounding::Up);
    let events = h.price(BTC, &fallen.to_string());
    let closed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::CloseOut { account, .. } => Some(*account),
            _ => None,
        })
        .collect();
    assert_eq!(closed, [risky], "{events:?}");
    assert!(!h.engine.accounts()[&safe].position(BTC).qty.is_zero(), "the second sub-account keeps its position");
    assert_eq!(h.balance(owner.account), main, "the main account keeps its cash");
    crate::v93::freeze(h);
}

/// `qty` to the nearest thousandth below.
fn thousandths(qty: Fixed) -> Fixed {
    qty - Fixed::from_raw(qty.raw() % 1_000_000)
}
