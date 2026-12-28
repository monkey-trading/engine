//! The session's `V114` part: bounded leaves and inputs. Three changes wait out their notice beside the vote that
//! activates the version, so the activation moves them, and the sets the schedule keeps, into leaves of their own one
//! a unit. A vote carrying a listing past a cap is refused, as are a price naming a source past its cap, a staking
//! mirror's reference past its cap and a vote carrying a benchmark's name past its cap, each naming the cap. The waiting changes then
//! apply in order, the last left waiting, so the latest version's states hold one in its leaf, and the session ends as
//! the `V112` part's does.

use engine_core::bounds::{MAX_BENCHMARK_NAME_BYTES, MAX_REFERENCE_BYTES, MAX_SOURCE_NAME_BYTES, MAX_SYMBOL_BYTES};
use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::common::{BTC, Harness, quote};
use crate::v56::pass;
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;

/// This part's proposal ids: the three changes that wait, the activation, and the listing and the rate past a cap.
const PROPOSAL: u64 = 1_140;

/// Activates `V114` by vote with changes waiting, then refuses an input past each kind of cap.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let baseline = AdminCommand::SetParams(h.engine.baseline_params().expect("the parameters are set"));
    for proposal in PROPOSAL..PROPOSAL + 3 {
        scheduled(h, proposal, &baseline);
    }
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V114 };
    scheduled(h, PROPOSAL + 3, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL + 3, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V114);
    settle(h);

    // A vote carrying a listing past a cap is refused at once, naming the cap.
    let btc = h.engine.markets()[&BTC].spec.clone();
    let listing = AdminCommand::UpsertMarket(MarketSpec { symbol: "S".repeat(MAX_SYMBOL_BYTES + 1), ..btc });
    let reason = format!("the symbol is over {MAX_SYMBOL_BYTES} bytes");
    assert_eq!(
        pass(h, PROPOSAL + 4, false, Some(listing)),
        [Event::ProposalRefused { proposal: PROPOSAL + 4, reason }]
    );

    // A price naming a source past its cap stores none of its quotes.
    let mid = mark(h, BTC).to_string();
    let quotes = vec![quote(&"S".repeat(MAX_SOURCE_NAME_BYTES + 1), &mid, h.ts)];
    let events = h.cmd(Command::Prices { market: BTC, quotes });
    let reason = format!("a quote source's name is over {MAX_SOURCE_NAME_BYTES} bytes");
    assert!(events.contains(&Event::PricesRejected { market: BTC, reason }), "{events:?}");

    // A staking mirror's reference past its cap is refused before the command acts.
    let block = h.log.len() as u64;
    let chain_ref = "0".repeat(MAX_REFERENCE_BYTES + 1);
    let events =
        h.cmd(Command::Stake { account: AccountId([0x13; 20]), amount: TokenUnits(1), block, chain_ref, input: None });
    let reason = format!("a chain mirror's reference is over {MAX_REFERENCE_BYTES} bytes");
    assert_eq!(events, [Event::InputRefused { reason }]);

    // A vote carrying a benchmark's name past its cap is refused the same way.
    let benchmark = "B".repeat(MAX_BENCHMARK_NAME_BYTES + 1);
    let rate = AdminCommand::SetBenchmarkRate { benchmark, annual_bps: 100 };
    let reason = format!("a benchmark's name is over {MAX_BENCHMARK_NAME_BYTES} bytes");
    assert_eq!(pass(h, PROPOSAL + 5, false, Some(rate)), [Event::ProposalRefused { proposal: PROPOSAL + 5, reason }]);

    // Two of the waiting changes apply in order; the last stays in its leaf.
    applied(h, PROPOSAL, baseline.clone());
    applied(h, PROPOSAL + 1, baseline);
    let waiting: Vec<u64> = h.engine.governance().pending.iter().map(|change| change.proposal).collect();
    assert_eq!(waiting, [PROPOSAL + 2]);

    // The session ends holding contracts of the next binary ladders and in a rollback's window, as the `V112` part's
    // does, so the latest version's states hold every record the root binds (`tests/root_coverage.rs`).
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &crate::v112::client(h), start);
    crate::v112::resume(h);
    crate::v93::freeze(h);
}
