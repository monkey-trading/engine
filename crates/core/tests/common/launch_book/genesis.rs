//! `config/production-genesis.toml` as the node sequences it, on a harness at the latest protocol
//! version, with the market hours and futures contracts a price at launch reads.

use engine_core::Fixed;
use engine_core::auth::ClientAuth;
use engine_core::benchmark::{BenchmarkBatch, BenchmarkRate};
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::Event;
use engine_core::market::{ListedSource, MarketSpec};
use engine_core::notes::NoteTerms;
use engine_core::params::ProtocolParams;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::staking::StakingConfig;
use engine_core::types::{MarketId, Millis};
use serde::Deserialize;

use crate::common::launch_book::mix::{Mix, Origin};
use crate::common::{CHAIN_ID, Harness, VAULT, operator};

const PRODUCTION_GENESIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/production-genesis.toml");
const DEPLOYMENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/runbooks/production-deployment.toml");

/// Mon 16 Nov 2026, 15:00 UTC: the US shares, CME's futures, Cboe FX and Osaka's night session all
/// trade, and four daily rollovers (22:00 UTC) fall before the weekend's gap.
pub const BOOK_TIME: Millis = 1_794_841_200_000;

/// Weekend margins for the cases that exercise `V60`'s weekend close-out, which the production genesis
/// gives no market: US Tech 100 1%, Japan 225 and silver 1.5%, and WTI 7.5%, the rates
/// `research/launch-caps` measured.
pub const WEEKEND_MARGINS: [(MarketId, i64); 4] = [(21, 100), (25, 150), (31, 150), (32, 750)];

/// The `[genesis]` section of a node config, as far as the engine reads it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    genesis: Genesis,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Genesis {
    house_capital: Fixed,
    params: ProtocolParams,
    markets: Vec<MarketSpec>,
    close_spread_ceilings: Vec<CloseSpreadCeiling>,
    #[serde(default)]
    notes: Option<NoteTerms>,
    /// The node's loader derives the knock-out markets from it; the launch book trades the listed ones.
    #[serde(default)]
    #[allow(dead_code)]
    knock_outs: Option<serde::de::IgnoredAny>,
}

/// The launch deployment's one-time inputs the node's two initialisations carry
/// (`ops/runbooks/production-deployment.toml`).
#[derive(Deserialize)]
struct Deployment {
    start: chrono::DateTime<chrono::Utc>,
    minter: Minter,
    staking: Staking,
    init_staking: InitStaking,
}

#[derive(Deserialize)]
struct Minter {
    period_budget: String,
}

#[derive(Deserialize)]
struct Staking {
    epoch: i64,
    cooldown: i64,
}

#[derive(Deserialize)]
struct InitStaking {
    liquidity_floor: Fixed,
}

fn load() -> File {
    let text = std::fs::read_to_string(PRODUCTION_GENESIS).expect("config/production-genesis.toml");
    toml::from_str(&text).expect("the production genesis parses as the engine's types")
}

/// An engine at `ProtocolVersion::LATEST` with the production genesis sequenced as the node does:
/// signed requests and the harness operator recorded, then the version activated, then the genesis's
/// parameters, markets and close-spread ceilings, from `V95` its closed notes, and its zero house
/// capital, then the operator's two initialisations at the launch deployment's values, whose time
/// origin is still ahead. The clock is at `BOOK_TIME`.
pub fn production_harness() -> Harness {
    production_harness_at(ProtocolVersion::LATEST, None, BOOK_TIME, false, &[])
}

/// `production_harness` at `version`, with emissions' period 0 and staking's epoch 0 at `origin` (its
/// start after the book's clock and its epoch length) in place of the deployment's, the clock at `at`,
/// each market in `weekend_margins` listed with its weekend margin, and with `always_open` every market
/// listed as trading around the clock, with no weekend margin.
pub fn production_harness_at(
    version: ProtocolVersion,
    origin: Option<Origin>,
    at: Millis,
    always_open: bool,
    weekend_margins: &[(MarketId, i64)],
) -> Harness {
    production_harness_naming(version, origin, at, always_open, weekend_margins, &[])
}

/// `production_harness_at` with each of `extra`'s markets naming one more source, of the name `extra` gives with its
/// first source's product, for a run that ages one of three sources out.
pub fn production_harness_naming(
    version: ProtocolVersion,
    origin: Option<Origin>,
    at: Millis,
    always_open: bool,
    weekend_margins: &[(MarketId, i64)],
    extra: &[(MarketId, &str)],
) -> Harness {
    production_harness_with(version, origin, at, always_open, weekend_margins, extra, |params| {
        params.binaries = None.into()
    })
}

/// The harness `mix` names: the genesis's binary options parameters kept when `binaries` is set, and left out
/// otherwise, as the book trades with no volatility level to set, which a node would page for, `binary_vol_stale`;
/// its pre-open windows kept when `pre_open` is set; and a `rollover` in place of the genesis's rollover time.
pub fn production_harness_for(mix: &Mix) -> Harness {
    let Mix { version, origin, at, always_open, binaries, pre_open, .. } = *mix;
    let rollover = mix.rollover.clone();
    production_harness_with(version, origin, at, always_open, &mix.weekend_margins, &[], |params| {
        if !binaries {
            params.binaries = None.into();
        }
        if !pre_open {
            params.pre_open = None;
        }
        if let Some(rollover) = rollover {
            params.rollover = rollover;
        }
    })
}

/// `production_harness_naming` with the genesis's parameters as `adjust` leaves them. Before `V122` the listings name
/// no sources.
fn production_harness_with(
    version: ProtocolVersion,
    origin: Option<Origin>,
    at: Millis,
    always_open: bool,
    weekend_margins: &[(MarketId, i64)],
    extra: &[(MarketId, &str)],
    adjust: impl FnOnce(&mut ProtocolParams),
) -> Harness {
    let mut genesis = load().genesis;
    adjust(&mut genesis.params);
    // A tier's margin discount needs `V106`.
    if version < ProtocolVersion::V106 {
        genesis.params.volume_tiers.iter_mut().for_each(|tier| tier.margin_discount_bps = 0);
    }
    let mut h = Harness::empty();
    h.ts = at;
    h.admin(AdminCommand::SetClientAuth(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT }));
    h.admin(AdminCommand::SetOperator(operator()));
    h.admin(AdminCommand::ActivateProtocol { version });
    h.admin(AdminCommand::SetParams(genesis.params));
    for mut market in genesis.markets {
        // The maximum distance, stress multiples and premium slope of a guaranteed stop need `V102`.
        if version < ProtocolVersion::V102
            && let Some(spec) = market.guaranteed_stop.as_mut()
        {
            (spec.max_distance_bps, spec.stress_multiples, spec.premium_slope_milli) = (None, None, None);
        }
        if let Some((_, bps)) = weekend_margins.iter().find(|(id, _)| *id == market.id) {
            market.weekend_margin_bps = *bps;
        }
        if version < ProtocolVersion::V122 {
            market.sources.clear();
        }
        for (_, name) in extra.iter().filter(|(id, _)| *id == market.id) {
            let source = ListedSource { name: (*name).into(), ..market.sources[0].clone() };
            market.sources.push(source);
        }
        // A market open around the clock has no weekend gap to hold a margin over.
        let market = match always_open {
            true => MarketSpec { schedule: Schedule::AlwaysOpen, weekend_margin_bps: 0, ..market },
            false => market,
        };
        h.admin(AdminCommand::UpsertMarket(market));
    }
    h.admin(AdminCommand::SetCloseSpreadCeilings { ceilings: genesis.close_spread_ceilings });
    // From `V95` the node starts the notes before anything is credited.
    if let Some(terms) = genesis.notes.filter(|_| version >= ProtocolVersion::V95) {
        h.admin(AdminCommand::InitNotes(terms));
    }
    let events = h.cmd(Command::HouseCapital { amount: genesis.house_capital, chain_ref: "genesis".into() });
    let text = std::fs::read_to_string(DEPLOYMENT).expect("ops/runbooks/production-deployment.toml");
    let deployment: Deployment = toml::from_str(&text).expect("the deployment's inputs parse");
    let start_ms = origin.map_or(deployment.start.timestamp_millis(), |origin| at + origin.start_after);
    let period_budget = deployment.minter.period_budget.parse().expect("a budget in base units");
    h.operator_admin(AdminCommand::InitEmissions(EmissionSchedule {
        start_ms,
        period_budget: TokenUnits(period_budget),
    }));
    h.operator_admin(AdminCommand::InitStaking(StakingConfig {
        liquidity_floor: deployment.init_staking.liquidity_floor,
        epoch_ms: origin.map_or(deployment.staking.epoch * 1_000, |origin| origin.epoch_ms),
        start_ms,
        cooldown_ms: deployment.staking.cooldown * 1_000,
    }));
    assert!(!events.is_empty() || genesis.house_capital.is_zero());
    h
}

/// The batch of a 4.3% rate, effective today, for each benchmark the listings name, so a rollover
/// charges financing.
pub fn benchmark_batch(h: &Harness) -> AdminCommand {
    benchmark_batch_on(&h.engine, h.ts)
}

/// `benchmark_batch` for `engine`'s listings, effective on the day of `ts`.
pub fn benchmark_batch_on(engine: &engine_core::Engine, ts: Millis) -> AdminCommand {
    let today = engine.benchmark_date(ts);
    let names: std::collections::BTreeSet<String> =
        engine.markets().values().map(|m| m.spec.financing.benchmark.clone()).collect();
    let rates = names
        .iter()
        .map(|benchmark| BenchmarkRate {
            benchmark: benchmark.clone(),
            effective_date: today,
            annual_rate: "0.043".parse().unwrap(),
        })
        .collect();
    AdminCommand::SetBenchmarkRates(BenchmarkBatch { as_of: today, checked: names, rates })
}

/// Publishes `benchmark_batch`.
pub fn publish_benchmarks(h: &mut Harness) {
    let events = h.operate(benchmark_batch(h));
    assert!(events.contains(&Event::AdminApplied), "benchmark publication: {events:?}");
}

/// The command quoting `market` from each source its listing names at `mid`, stamped `ts` and naming the front
/// contract of a market priced from futures.
pub fn price_command(h: &Harness, market: MarketId, mid: &str, ts: Millis) -> Command {
    price_command_on(&h.engine, market, mid, ts)
}

/// `price_command` for `market` as `engine` lists it.
pub fn price_command_on(engine: &engine_core::Engine, market: MarketId, mid: &str, ts: Millis) -> Command {
    let contract = engine.markets()[&market].spec.contracts.iter().rfind(|c| c.from.timestamp_millis() <= ts);
    let contract = contract.map(|c| c.contract.clone());
    let quotes = sources_of(engine, market)
        .into_iter()
        .map(|source| SourceQuote { source, mid: mid.parse().unwrap(), ts, contract: contract.clone() })
        .collect();
    Command::Prices { market, quotes }
}

/// The sources `market`'s listing in `engine` names, or two venues for a listing that names none.
fn sources_of(engine: &engine_core::Engine, market: MarketId) -> Vec<String> {
    let listed = &engine.markets()[&market].spec.sources;
    match listed.as_slice() {
        [] => (0..2).map(|venue| format!("venue{venue}")).collect(),
        listed => listed.iter().map(|source| source.name.clone()).collect(),
    }
}

/// Quotes `market` at `mid` now, and the next contract of a market priced from futures at the same mid,
/// so the book holds the gap a roll is taken on, as a market whose venues quote both contracts does.
pub fn price_market(h: &mut Harness, market: MarketId, mid: &str) -> Vec<Event> {
    let cmd = price_command(h, market, mid, h.ts);
    let events = h.cmd(cmd);
    let next = h.engine.markets()[&market].next_contract().map(|next| next.contract.clone());
    if let Some(next) = next {
        let quotes = sources_of(&h.engine, market)
            .into_iter()
            .map(|source| SourceQuote { source, mid: mid.parse().unwrap(), ts: h.ts, contract: Some(next.clone()) })
            .collect();
        h.cmd(Command::Prices { market, quotes });
    }
    events
}
