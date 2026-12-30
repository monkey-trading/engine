//! Knock-out harness: the `V103` access setup with BTC-USD and a bull and a bear knock-out market of it.

use engine_core::Fixed;
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::market::{MarketSpec, Tier};
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, MarketId};

use crate::common::close_spread::{attest, ceilings, fund, source_key};
use crate::common::guaranteed::{SPEC, TOTAL_CAP_BPS};
use crate::common::session_keys::HOUR_MS;
use crate::common::{BTC, CHAIN_ID, Client, Harness, VAULT, f, market, params};

/// BTC-USD's bull knock-out market.
pub const BULL: MarketId = 11;
/// BTC-USD's bear knock-out market.
pub const BEAR: MarketId = 12;
/// A futures market, priced from December then March, rolling onto March `ROLL_AFTER_MS` after the start.
pub const FUT: MarketId = 20;
/// The futures market's bull knock-out market.
pub const FUT_BULL: MarketId = 21;
/// A share on US equities hours, and its bull knock-out market.
pub const SHARE_BULL: MarketId = 22;
/// How long after the harness start the futures market rolls onto March.
pub const ROLL_AFTER_MS: engine_core::types::Millis = 3_600_000;

/// `underlying` as a knock-out market `id` of `direction`: its terms with one 1 bp margin band.
pub fn knock_out_of(underlying: &MarketSpec, id: MarketId, symbol: &str, direction: KnockOutDirection) -> MarketSpec {
    MarketSpec {
        id,
        symbol: symbol.into(),
        margin_tiers: vec![Tier { up_to: None, bps: 1 }],
        weekend_margin_bps: 0,
        knock_out: Some(KnockOutSpec { direction, underlying: underlying.id }),
        ..underlying.clone()
    }
}

/// The harness: client 1 holding 100000 USD, BTC priced at 100000, and BTC-USD-BULL and BTC-USD-BEAR priced with it.
pub fn funded() -> (Harness, Client) {
    funded_with(SPEC)
}

/// `funded` with BTC-USD and its knock-outs offering guaranteed stops at `spec`.
pub fn funded_with(spec: GuaranteedStopSpec) -> (Harness, Client) {
    listed(spec, true)
}

/// `funded` at `version`, for a test that sets up what a later version bounds, as option bounds are from `V104`.
pub fn funded_at(version: ProtocolVersion) -> (Harness, Client) {
    listed_in(SPEC, version, None)
}

/// `funded` under parameters that name an offset grid of BTC-USD and ETH-USD, as production's do, so the initial
/// requirement reads the portfolio path; the knock-out markets are in no group.
pub fn funded_with_grid() -> (Harness, Client) {
    listed_in(SPEC, ProtocolVersion::LATEST, Some([BTC, crate::common::ETH]))
}

/// `funded_with_grid` with one group of `members`, which a knock-out market may be among.
pub fn funded_with_group(members: [MarketId; 2]) -> (Harness, Client) {
    listed_in(SPEC, ProtocolVersion::LATEST, Some(members))
}

/// The harness with the knock-out markets listed and `V103` not yet activated.
pub fn before_activation() -> (Harness, Client) {
    listed(SPEC, false)
}

fn listed(spec: GuaranteedStopSpec, activate: bool) -> (Harness, Client) {
    listed_in(spec, if activate { ProtocolVersion::LATEST } else { ProtocolVersion::V98 }, None)
}

fn listed_in(spec: GuaranteedStopSpec, version: ProtocolVersion, grid: Option<[MarketId; 2]>) -> (Harness, Client) {
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    // A knock-out market takes its underlying's close-spread ceiling.
    let mut registry = ceilings();
    let btc_ceiling = registry.iter().find(|c| c.market == BTC).expect("BTC has a ceiling").max_close_spread_bps;
    registry.extend(
        [BULL, BEAR, FUT, FUT_BULL, SHARE_BULL]
            .map(|market| CloseSpreadCeiling { market, max_close_spread_bps: btc_ceiling }),
    );
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: registry }));
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    let mut parameters = params();
    parameters.guaranteed_stop_total_cap_bps = TOTAL_CAP_BPS;
    if let Some([first, second]) = grid {
        use crate::common::portfolio::{group, member};
        let members = vec![member(first, "1", 20), member(second, "1", 20)];
        parameters.portfolio_grid =
            engine_core::portfolio::PortfolioGrid { groups: vec![group("crypto", 5_000, members)] }.into();
    }
    h.operator_admin(AdminCommand::SetParams(parameters));
    let mut btc = market(BTC, "BTC-USD", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    btc.guaranteed_stop = Some(spec);
    h.operator_admin(AdminCommand::UpsertMarket(btc.clone()));
    for (id, symbol, direction) in
        [(BULL, "BTC-USD-BULL", KnockOutDirection::Bull), (BEAR, "BTC-USD-BEAR", KnockOutDirection::Bear)]
    {
        h.operator_admin(AdminCommand::UpsertMarket(knock_out_of(&btc, id, symbol, direction)));
    }
    // A futures underlying with a knock-out market, listed before the version that gives knock-outs meaning.
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V21 });
    let contract = |name: &str, from: engine_core::types::Millis| engine_core::futures::FuturesContract {
        contract: name.into(),
        from: chrono::DateTime::from_timestamp_millis(from).expect("in range"),
    };
    let contracts = vec![
        contract("ESZ6", crate::common::start() - 90 * 86_400_000),
        contract("ESH7", crate::common::start() + ROLL_AFTER_MS),
    ];
    let fut = MarketSpec {
        contracts,
        guaranteed_stop: Some(spec),
        ..market(FUT, "US500", AssetClass::Index, Schedule::AlwaysOpen, 500)
    };
    h.operator_admin(AdminCommand::UpsertMarket(fut.clone()));
    h.operator_admin(AdminCommand::UpsertMarket(knock_out_of(&fut, FUT_BULL, "US500-BULL", KnockOutDirection::Bull)));
    let share = MarketSpec {
        guaranteed_stop: Some(spec),
        ..market(crate::common::AAPL, "AAPL", AssetClass::Equity, crate::common::us_equities(), 2_000)
    };
    h.operator_admin(AdminCommand::UpsertMarket(share.clone()));
    h.operator_admin(AdminCommand::UpsertMarket(knock_out_of(
        &share,
        SHARE_BULL,
        "AAPL-BULL",
        KnockOutDirection::Bull,
    )));
    h.admin(AdminCommand::ActivateProtocol { version });
    let client = Client::new(1);
    attest(&mut h, &client);
    fund(&mut h, &client, "100000");
    price_all(&mut h, "100000");
    (h, client)
}

/// BTC-USD priced at `mid`, which prices both knock-outs with it in the same command.
pub fn price_all(h: &mut Harness, mid: &str) {
    h.price(BTC, mid);
}

/// The balance of `client`, in USD.
pub fn balance(h: &Harness, client: &Client) -> Fixed {
    h.engine.accounts()[&client.account].balance
}

/// `f` re-exported for the knock-out tests' literals.
pub fn usd(amount: &str) -> Fixed {
    f(amount)
}
