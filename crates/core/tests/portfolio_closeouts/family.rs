//! From `V105` a portfolio close-out scores a group's later member at the stress level its fill pays once the earlier
//! members are closed. A market and its knock-out markets read one utilisation, so closing one moves what the next
//! reads. Each case runs under the close-out oracle, which checks every fill pays the level its step scored it at.

use super::*;
use common::knock_out::{BEAR, funded_with_group};
use common::levels::{guaranteed, levels, open_with};

/// A bear knock-out of BTC-USD in a group with it, the clients' net quantity in the two nil, and a utilisation
/// trigger that closing BTC-USD alone crosses.
fn grouped(version: ProtocolVersion) -> (Harness, Client) {
    let (mut h, a) = funded_with_group([BTC, BEAR]);
    if version < ProtocolVersion::LATEST {
        panic!("the harness runs under the latest version only");
    }
    // Level 1 from a utilisation of 60 bps of BTC-USD's cap: 2 BTC is 40 bps of it and 4 BTC 80.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["params"]["stress_levels"][1]["trigger"] = serde_json::json!({ "utilisation_bps": 60 });
    state["params"]["stress_cooldown_ms"] = serde_json::json!(0);
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    checked(&mut h);
    (h, a)
}

#[test]
fn a_later_member_is_scored_at_the_level_the_exposure_its_group_leaves_sets() {
    let (mut h, a) = grouped(ProtocolVersion::LATEST);
    h.price(BTC, "100000");
    // The account holds 6 BTC long and 2 of the bear, whose short offsets part of it; another account holds 4 of the
    // bear, so the family's net quantity is nil, at level 0. Closing BTC-USD first leaves 6 BTC short in the family, 120
    // bps, so the bear's fill pays level 1, which the step scores it at only if it counts the close before it.
    let c = Client::new(2);
    common::close_spread::attest(&mut h, &c);
    common::close_spread::fund(&mut h, &c, "100000");
    only_fill(&open_with(&mut h, &a, BTC, Side::Buy, "6", "100000", levels(None, None)));
    only_fill(&open_with(&mut h, &a, BEAR, Side::Buy, "2", "100000", guaranteed("110000")));
    only_fill(&open_with(&mut h, &c, BEAR, Side::Buy, "4", "100000", guaranteed("110000")));
    h.price(BTC, "100000");
    let level = |h: &Harness, market| h.engine.markets()[&market].stress.level;
    assert_eq!([BTC, BEAR].map(|market| level(&h, market)), [0, 0]);
    // The BTC-USD price falls until the account is below its close-out level, which closes the group whole.
    // Once the move window has passed, so the fall itself raises no stress.
    h.advance(60_001);
    let events = h.price(BTC, "75000");
    let closed: Vec<MarketId> = liquidations(&events).into_iter().filter(|m| [BTC, BEAR].contains(m)).collect();
    assert_eq!(closed, vec![BTC, BEAR], "{events:?}");
}
