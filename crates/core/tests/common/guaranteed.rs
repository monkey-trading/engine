//! Guaranteed-stop harness: the `V97` access setup with BTC-USD and AAPL offering guaranteed stops.

use engine_core::Fixed;
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::command::{AdminCommand, Command};
use engine_core::fixed::Rounding;
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::AssetClass;

use crate::common::close_spread::{attest, ceilings, fund, source_key};
use crate::common::session_keys::HOUR_MS;
use crate::common::{AAPL, BTC, CHAIN_ID, Client, ETH, Harness, VAULT, f, market, params, us_equities};

/// The spec BTC-USD and AAPL offer: a 2 bp premium, a 100 bp minimum distance, a 5% gap budget and a cap of 5%
/// of the market's house cap, which is 50% of NAV.
pub const SPEC: GuaranteedStopSpec =
    GuaranteedStopSpec { premium_tenth_bps: 20, min_distance_bps: 100, gap_budget_bps: 500, cap_bps: 500 };

/// The total cap: 10% of the house's total cap, below the 20% headroom the harness's stress level 1 leaves.
pub const TOTAL_CAP_BPS: i64 = 1_000;

/// The `V97` harness under access rules, as `levels::funded` is for `V79`: client 1 declared and holding
/// 100000 USD, client 7 not yet onboarded, BTC priced at 100000 and ETH at 4000; BTC and AAPL offer
/// guaranteed stops, ETH does not.
pub fn funded() -> (Harness, Client, Client) {
    funded_with(SPEC, TOTAL_CAP_BPS)
}

/// `funded` with BTC and AAPL offering guaranteed stops at `spec` and the total cap at `total_cap_bps`.
pub fn funded_with(spec: GuaranteedStopSpec, total_cap_bps: i64) -> (Harness, Client, Client) {
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: ceilings() }));
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    let mut parameters = params();
    parameters.guaranteed_stop_total_cap_bps = total_cap_bps;
    h.operator_admin(AdminCommand::SetParams(parameters));
    let mut btc = market(BTC, "BTC-USD", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    btc.guaranteed_stop = Some(spec);
    h.operator_admin(AdminCommand::UpsertMarket(btc));
    let mut aapl = market(AAPL, "AAPL", AssetClass::Equity, us_equities(), 2_000);
    aapl.guaranteed_stop = Some(spec);
    h.operator_admin(AdminCommand::UpsertMarket(aapl));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V97 });
    let client = Client::new(1);
    attest(&mut h, &client);
    fund(&mut h, &client, "100000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    (h, client, Client::new(7))
}

/// The premium of a guaranteed stop at `level` on `qty` units at `SPEC`'s rate, in USD.
pub fn premium(qty: &str, level: &str) -> Fixed {
    f(qty).mul_rounded(f(level), Rounding::Up).mul_tenth_bps_rounded(SPEC.premium_tenth_bps, Rounding::Up)
}
