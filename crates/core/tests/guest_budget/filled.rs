//! This module fills each part of the remaining state that has a leaf of its own to a multiple of its caps.
//!
//! Protocol version `V123` gives the largest parts of the remaining state leaves of their own. The worst fixed part of
//! a step must therefore measure a state that holds each of those parts at its caps. The parts are the binary terms,
//! the offset grids, the notice, the waiting ceiling listing, the restrictions and their baselines, the option
//! surfaces, the settlement windows, the volatility levels and the benchmark rates.
//!
//! No sequence of commands fills them all at once. Only votes set restrictions, each rollover prunes the benchmark
//! rates, and the listing cap holds the option series to the listed markets. The fill therefore writes the parts into
//! the engine's encoding. The multiple sets how many entries the parts hold: underlyings, groups, restrictions,
//! surfaces, windows, levels set within the hour, benchmarks and dated rates. Each entry's own lists and names stay at
//! their caps. A multiple beyond the caps shows how the fixed part grows with them. `GUEST_BUDGET_SCALE` shrinks the
//! fill as it shrinks the rest of the state.

use engine_core::Engine;
use engine_core::bounds::{
    MAX_BENCHMARK_NAME_BYTES, MAX_BENCHMARK_NAMES, MAX_BINARY_EXPIRIES, MAX_GRID_GROUPS, MAX_GROUP_MEMBERS,
    MAX_GROUP_NAME_BYTES, MAX_HOUR_FACTORS, MAX_MARGIN_BANDS, MAX_STRIKE_STEPS, MAX_TAIL_BANDS, MAX_TAIL_FLOORS,
    MAX_VOL_RATIOS,
};
use engine_core::governance::MAX_RESTRICTIONS;
use engine_core::options::MAX_SERIES_LIMIT;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;
use serde_json::{Map, Value, json};

/// The id the synthetic markets of a fill past the listed ones start at.
const SYNTHETIC: MarketId = 50_000;
/// The most settlement windows that one underlying's ladders hold, 2,000, as many as the binary markets listed at once.
const MAX_WINDOWS: usize = engine_core::binary::MAX_LISTED;
/// The most levels that a volatility level's history holds, 722, as the bounds table counts them. The history holds the
/// levels set in the last hour, five seconds apart at the least, and the level that applied at its start.
const VOL_HISTORY: usize = (3_600_000 / engine_core::binary::MIN_SET_INTERVAL_MS) as usize + 2;

/// Returns a copy of `engine` under `version`, with every part that has a leaf of its own filled to `per_cent` of its
/// caps. The copy's derived indexes are rebuilt.
pub fn filled(engine: &Engine, per_cent: usize, version: ProtocolVersion) -> Engine {
    let of = |cap: usize| crate::write::scaled((cap * per_cent / 100).max(1));
    let mut state = serde_json::to_value(engine).expect("the engine encodes");
    state["protocol_version"] = json!(version);
    let markets: Vec<MarketId> =
        engine.markets().values().filter(|m| m.spec.binary.is_none()).map(|m| m.spec.id).collect();
    let ids = |count: usize| -> Vec<MarketId> { markets.iter().copied().chain(SYNTHETIC..).take(count).collect() };
    let now = engine.now();

    let underlyings = ids(of(engine_core::binary::MAX_UNDERLYINGS));
    let binaries = binary_terms(&state["params"]["binaries"], &underlyings);
    let grid = grid(of(MAX_GRID_GROUPS), &ids(MAX_GROUP_MEMBERS));
    state["params"]["binaries"] = binaries.clone();
    state["params"]["portfolio_grid"] = grid.clone();
    state["operator_bounds"]["notice"] =
        json!({ "binaries": binaries, "portfolio_grid": grid.clone(), "effective_at": now });
    state["operator_bounds"]["launch_grid"] = grid;
    let spec = state["markets"][markets[0].to_string()]["spec"].clone();
    state["pending_ceiling"] =
        json!({ "market": SYNTHETIC - 1, "max_close_spread_bps": 100, "effective_at": now, "listing": spec });
    let bands: Vec<Value> = (0..MAX_MARGIN_BANDS).map(|n| json!({ "up_to": n.to_string(), "bps": 100 + n })).collect();
    let restricted = ids(of(MAX_RESTRICTIONS));
    let restrictions: Map<String, Value> = (restricted.iter().enumerate())
        .map(|(n, market)| {
            let limit = json!({ "kind": "market", "market": market, "margin_tiers": bands });
            let restriction = json!({ "limit": limit, "command_hash": format!("0x{:064x}", n), "expires_at": now });
            (n.to_string(), restriction)
        })
        .collect();
    state["governance"]["restrictions"] = Value::Object(restrictions);
    let baselines: Map<String, Value> = (restricted.iter().map(|market| {
        (market.to_string(), json!({ "margin_tiers": bands, "house_cap_bps": 1_000, "house_cap_floor": "0" }))
    }))
    .collect();
    state["governance"]["market_baselines"] = Value::Object(baselines);

    // Each listed market may be an underlying, and `GUEST_BUDGET_SCALE` has already scaled the markets.
    let holders = ids((markets.len() * per_cent / 100).max(1));
    let surface = json!({ "level": "0.6", "skew": "0", "curvature": "0", "set_at_ms": now });
    state["options"] =
        spread(&holders, of(MAX_SERIES_LIMIT as usize), |n| ((now + 1 + n as i64).to_string(), surface.clone()));
    let window = json!({ "sum": "0", "covered_ms": 0, "missing_ms": 0, "upto_ms": now, "window_ms": 1_800_000 });
    state["binaries"]["windows"] = spread(&underlyings, of(MAX_WINDOWS), |n| {
        ((now + 1 + n as i64).to_string(), json!({ "daily": window, "weekly": window }))
    });
    let history: Vec<Value> = (0..of(VOL_HISTORY)).map(|n| json!([now - n as i64, 4_500])).collect();
    let level = json!({ "level_bps": 4_500, "set_at_ms": now, "history": history });
    state["binaries"]["levels"] = underlyings.iter().map(|market| (market.to_string(), level.clone())).collect();
    let names: Vec<String> =
        (0..of(MAX_BENCHMARK_NAMES)).map(|n| format!("{n:B>width$}", width = MAX_BENCHMARK_NAME_BYTES)).collect();
    let dates = |n: usize| {
        let date = chrono::NaiveDate::from_ymd_opt(2000, 1, 1).expect("a date") + chrono::Duration::days(n as i64);
        (date.to_string(), json!("0.043"))
    };
    state["benchmark_history"] = spread(&names, of(engine_core::benchmark::MAX_BENCHMARK_RATES), dates);
    let mut engine: Engine = serde_json::from_value(state).expect("the filled engine decodes");
    engine.rebuild_resting();
    engine.restore_indexes();
    engine
}

/// Returns the filled `engine` with one restriction due to lapse while every other one still applies. At a lapse,
/// `restrict` merges each restriction's table of margin bands with its baseline's (`stricter_tiers`). A merge needs
/// each table's last band to be unbounded. Each restriction and each baseline therefore gets a table of
/// `MAX_MARGIN_BANDS` bands whose last band is unbounded. A vote that restricts only margin bands leaves a market's
/// house cap and floor at the baseline's values. Each restricted market therefore gets the restriction's margin bands
/// and the baseline's house cap and floor. The first restriction's baseline becomes its market's own values, and every
/// other restriction lapses a day after the engine's time. At the next `Tick`, the first restriction alone lapses and
/// writes its market's values back. Every other restricted market keeps its values, so the `Tick` only compares them
/// with their restrictions.
pub fn lapsing_one(engine: &Engine) -> Engine {
    let mut state = serde_json::to_value(engine).expect("the engine encodes");
    let later = engine.now() + 24 * 60 * 60 * 1000;
    let bands: Vec<Value> = (0..MAX_MARGIN_BANDS)
        .map(|n| {
            let up_to = if n + 1 < MAX_MARGIN_BANDS { json!(((n + 1) * 1_000).to_string()) } else { Value::Null };
            json!({ "up_to": up_to, "bps": 100 + n })
        })
        .collect();
    let restrictions = state["governance"]["restrictions"].as_object().expect("the fill holds restrictions").clone();
    for (proposal, restriction) in &restrictions {
        let market = restriction["limit"]["market"].to_string();
        state["governance"]["restrictions"][proposal]["limit"]["margin_tiers"] = json!(bands);
        state["governance"]["market_baselines"][&market]["margin_tiers"] = json!(bands);
        // A restriction may name a synthetic market, which is not listed.
        let Some(spec) = state["markets"].get_mut(&market).map(|market| &mut market["spec"]) else { continue };
        let own = json!({
            "margin_tiers": spec["margin_tiers"],
            "house_cap_bps": spec["house_cap_bps"],
            "house_cap_floor": spec.get("house_cap_floor").cloned().unwrap_or_else(|| json!("0")),
        });
        // The fill's baselines set a house cap of 1,000 bps and no floor.
        spec["margin_tiers"] = json!(bands);
        spec["house_cap_bps"] = json!(1_000);
        spec["house_cap_floor"] = json!("0");
        if proposal == "0" {
            state["governance"]["market_baselines"][&market] = own;
        } else {
            state["governance"]["restrictions"][proposal]["expires_at"] = json!(later);
        }
    }
    let mut engine: Engine = serde_json::from_value(state).expect("the engine decodes");
    engine.rebuild_resting();
    engine.restore_indexes();
    engine
}

/// Returns the binary terms of `terms` for each underlying of `underlyings`, with every list at its cap.
fn binary_terms(terms: &Value, underlyings: &[MarketId]) -> Value {
    let template = terms["underlyings"][0].clone();
    let cycled = |list: &Value, cap: usize| -> Value {
        let items = list.as_array().expect("a list");
        Value::Array(items.iter().cycle().take(cap).cloned().collect())
    };
    let named: Vec<Value> = underlyings
        .iter()
        .map(|market| {
            let mut terms = template.clone();
            terms["market"] = json!(market);
            terms["expiries"] = cycled(&terms["expiries"], MAX_BINARY_EXPIRIES);
            for expiry in terms["expiries"].as_array_mut().expect("expiries") {
                expiry["strike_steps_tenths"] = json!((1..=MAX_STRIKE_STEPS).collect::<Vec<_>>());
            }
            let bands: Vec<Value> = (0..MAX_TAIL_BANDS).map(|n| json!([n, 1])).collect();
            let floor = json!({ "life_ms": 1, "up_bps": bands, "down_bps": bands });
            terms["tail_floors"] = Value::Array(vec![floor; MAX_TAIL_FLOORS]);
            terms["vol_ratio_by_life_bps"] = json!((1..=MAX_VOL_RATIOS).map(|n| [n, 10_000]).collect::<Vec<_>>());
            terms["hour_factor_bps"] = json!(vec![10_000; MAX_HOUR_FACTORS]);
            terms
        })
        .collect();
    let mut terms = terms.clone();
    terms["underlyings"] = Value::Array(named);
    terms
}

/// Returns an offset grid of `groups` groups. Each group holds every market of `members` at a loading of one, and its
/// name is at its cap.
fn grid(groups: usize, members: &[MarketId]) -> Value {
    let member = |market: &MarketId| json!({ "market": market, "loading": "1", "residual_shock_bps": 20, "max_residual_shock_bps": 80 });
    let groups: Vec<Value> = (0..groups)
        .map(|n| {
            let name = format!("{n:G>width$}", width = MAX_GROUP_NAME_BYTES);
            json!({ "name": name, "floor_share_bps": 5_000, "max_floor_share_bps": 10_000,
                    "members": members.iter().map(member).collect::<Vec<_>>() })
        })
        .collect();
    json!({ "groups": groups })
}

/// Returns a map from each of `keys` to an inner map. The `entries` that `entry` makes are spread over the keys in turn.
fn spread<K: ToString>(keys: &[K], entries: usize, entry: impl Fn(usize) -> (String, Value)) -> Value {
    let mut outer: Map<String, Value> = keys.iter().map(|key| (key.to_string(), Value::Object(Map::new()))).collect();
    for n in 0..entries {
        let key = keys[n % keys.len()].to_string();
        let (inner_key, value) = entry(n);
        outer[&key].as_object_mut().expect("an inner map").insert(inner_key, value);
    }
    Value::Object(outer)
}
