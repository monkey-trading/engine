//! The session's `V113` part: the listing cap. A vote activates the version and a vote lists a BTC put, an option
//! series, which counts towards the cap as every listed market that is not a binary strike does; the session lists
//! far fewer markets than the cap, so the listing applies; the cap's refusal needs more listings than a session makes,
//! and `tests/market_cap.rs` holds it. The session ends as the `V112` part's does, holding contracts of the next
//! binary ladders and in the window of a rollback, so the latest version's states hold every record the root binds
//! (`tests/root_coverage.rs`).

use chrono::{TimeZone, Utc};
use engine_core::command::AdminCommand;
use engine_core::market::{MAX_LISTED_MARKETS, MarketSpec};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::options::{OptionKind, OptionSpec};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;

use crate::common::{BTC, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{client, resume};

/// This part's proposal ids: the activation and the listing.
const PROPOSAL: u64 = 1_130;
/// The put's market id.
const PUT: MarketId = 113;
const DAY_MS: i64 = 86_400_000;

/// Activates `V113` and lists a put by vote.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let expiry = Utc.timestamp_millis_opt(h.ts + 40 * DAY_MS).unwrap();
    let put = MarketSpec {
        id: PUT,
        symbol: "BTC-40D-PUT".into(),
        option: Some(OptionSpec { underlying: BTC, kind: OptionKind::Put, strike: start, expiry }),
        // A series offers no guaranteed stops, which BTC's listing names from `V97`.
        guaranteed_stop: None,
        ..h.engine.markets()[&BTC].spec.clone()
    };
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V113 };
    let listing = AdminCommand::UpsertMarket(put);
    scheduled(h, PROPOSAL, &activation);
    scheduled(h, PROPOSAL + 1, &listing);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    applied(h, PROPOSAL + 1, listing);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V113);
    let listed = h.engine.markets().values().filter(|market| market.spec.binary.is_none()).count();
    assert!(listed < MAX_LISTED_MARKETS && h.engine.markets()[&PUT].spec.option.is_some());
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}
