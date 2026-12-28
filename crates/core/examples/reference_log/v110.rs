//! The session's `V110` part: a slash of stake. While the vote that activates the version waits out its notice, a
//! slash the staking contract emitted is refused and left uncredited; once the version applies, the same slash
//! lowers the staker's mirrored stake and the total, and a second under its reference is refused. The session then
//! holds contracts of the next binary ladders again, as the `V109` part ends, and freezes again as a carry's source
//! must, so `v93::carried` mirrors the slash again with the stakes.

use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::TokenUnits;
use engine_core::event::{Event, Reject};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakeSlash;

use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, scheduled};
use crate::v109::settle;

/// This part's proposal id.
const PROPOSAL: u64 = 1_100;

/// Activates `V110` by vote, refusing a slash before it and mirroring it after.
pub(crate) fn session(h: &mut Harness) {
    let (&account, &staked) = h.engine.staked_balances().iter().next().expect("the session staked");
    let total = |h: &Harness| h.engine.staking().and_then(|staking| staking.staked_total).expect("V90 keeps a total");
    let before = total(h);
    let block = h.engine.staking().and_then(|staking| staking.mirrored_through).unwrap_or(0) + 1;
    let amount = TokenUnits(staked.0 / 4);
    let slash = Command::Slash(StakeSlash {
        account,
        amount,
        block,
        chain_ref: "0xv110:slash".into(),
        slasher: None,
        recipient: None,
        unstaking: None,
        bond: None,
        input: None,
    });

    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V110 };
    settle(h);
    scheduled(h, PROPOSAL, &activation);
    settle(h);
    let events = h.cmd(slash.clone());
    assert!(matches!(&events[..], [Event::StakingRejected { reason: Reject::SlashUnsupported, .. }]), "{events:?}");
    assert!(!h.engine.is_staking_credited("0xv110:slash"));
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V110);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    assert_eq!(h.cmd(slash.clone()), [Event::Slashed { account, amount }]);
    assert_eq!(h.engine.staked(account), TokenUnits(staked.0 - amount.0));
    assert_eq!(total(h), TokenUnits(before.0 - amount.0));
    let events = h.cmd(slash);
    assert!(matches!(&events[..], [Event::StakingRejected { reason: Reject::DuplicateReference, .. }]), "{events:?}");

    // The `V109` part's daily settled in the vote's notice: the session ends holding contracts of the next ladders
    // again, so the latest version's states hold every record the root binds (`tests/root_coverage.rs`).
    let start = crate::v81::mark(h, BTC);
    h.price(BTC, &start.to_string());
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(crate::v109::CLIENT_SEED) };
    crate::v109::hold_next_daily(h, &client, start);
    crate::v93::freeze(h);
}
