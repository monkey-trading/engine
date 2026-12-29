//! The `[genesis]` section: the protocol parameters, markets and ceilings sequenced into a log's first commands,
//! with the knock-out listings a config derives from its underlyings.

use anyhow::{Context, bail, ensure};
use engine_core::Fixed;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::market::{MarketSpec, Tier};
use engine_core::params::ProtocolParams;
use engine_core::staking::StakingConfig;
use serde::Deserialize;

use crate::config::CarrySection;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Genesis {
    /// House capital credited at genesis. Zero credits none; with EVM custody it must be zero,
    /// since house capital then enters only through vault deposits to the house.
    pub house_capital: Fixed,
    pub params: ProtocolParams,
    #[serde(default)]
    pub benchmarks: Vec<Benchmark>,
    pub markets: Vec<MarketSpec>,
    /// The underlyings whose bull and bear knock-out markets the loader lists after `markets`: `true` for every
    /// listed market that offers a guaranteed stop, or a list of their symbols (`derive_knock_outs`).
    #[serde(default)]
    pub knock_outs: KnockOutListings,
    /// The MONKEY staking config, sequenced before the house capital credit; absent starts the
    /// log without staking.
    #[serde(default)]
    pub staking: Option<StakingConfig>,
    /// The per-market close-spread ceilings adopted at genesis, sequenced after the markets; the
    /// engine refuses a registry that misses, duplicates, or misvalues an entry. Development and
    /// Anvil values are labelled test fixtures; production's come from #147's calibration.
    #[serde(default)]
    pub close_spread_ceilings: Vec<CloseSpreadCeiling>,
    /// The log whose final checkpoint this genesis carries MONKEY entitlements and awards from, right after
    /// staking is initialised, and whose stakes it mirrors again; absent carries nothing.
    #[serde(default)]
    pub carry: Option<CarrySection>,
    /// The senior notes' terms, sequenced after any carry and before the house capital credit; absent starts the
    /// log without notes, which a passed vote then starts. Only a vote changes them after genesis.
    #[serde(default)]
    pub notes: Option<engine_core::notes::NoteTerms>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Benchmark {
    pub name: String,
    pub annual_bps: i64,
}

/// Which underlyings get knock-out markets at genesis.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum KnockOutListings {
    /// `true` for every listed market that offers a guaranteed stop, `false` for none.
    All(bool),
    /// The symbols of the underlyings, each listed with a guaranteed stop.
    Symbols(Vec<String>),
}

impl Default for KnockOutListings {
    fn default() -> Self {
        KnockOutListings::All(false)
    }
}

/// The terms a knock-out market must share with its underlying, by name, each true where they differ.
pub(super) fn differing_terms(knock_out: &MarketSpec, underlying: &MarketSpec) -> Vec<&'static str> {
    [
        ("schedule", knock_out.schedule != underlying.schedule),
        ("price rules", knock_out.price_rules != underlying.price_rules),
        ("quote currency", knock_out.quote_currency != underlying.quote_currency),
        ("financing", knock_out.financing != underlying.financing),
        ("futures contracts", knock_out.contracts != underlying.contracts),
        ("spread bands", knock_out.spread_tiers != underlying.spread_tiers),
        ("minimum level distance", knock_out.min_level_distance_bps != underlying.min_level_distance_bps),
        ("guaranteed stop", knock_out.guaranteed_stop != underlying.guaranteed_stop),
        ("sources", knock_out.sources != underlying.sources),
    ]
    .into_iter()
    .filter_map(|(term, differs)| differs.then_some(term))
    .collect()
}

impl Genesis {
    /// Lists the bull and bear knock-out markets `knock_outs` names, and gives each the close-spread ceiling of its
    /// underlying. The ids are the next free ones, bull then bear, for each underlying in listing order; a market is
    /// its underlying's listing with the symbol `<underlying>-BULL` or `<underlying>-BEAR`, one 1 bp margin band, no
    /// weekend margin and its knock-out terms.
    /// Error cases:
    /// - a named underlying is not listed, offers no guaranteed stop, or is itself a knock-out
    /// - an underlying has no close-spread ceiling
    /// - the ids run past `u32::MAX`
    pub(super) fn derive_knock_outs(&mut self) -> anyhow::Result<()> {
        let underlyings: Vec<MarketSpec> = match &self.knock_outs {
            KnockOutListings::All(false) => return Ok(()),
            KnockOutListings::All(true) => self
                .markets
                .iter()
                .filter(|market| market.knock_out.is_none() && market.guaranteed_stop.is_some())
                .cloned()
                .collect(),
            KnockOutListings::Symbols(symbols) => symbols
                .iter()
                .map(|symbol| {
                    let market = self
                        .markets
                        .iter()
                        .find(|market| &market.symbol == symbol)
                        .with_context(|| format!("genesis.knock_outs names {symbol}, which is not listed"))?;
                    ensure!(
                        market.knock_out.is_none() && market.guaranteed_stop.is_some(),
                        "genesis.knock_outs names {symbol}, which is a knock-out or offers no guaranteed stop"
                    );
                    Ok(market.clone())
                })
                .collect::<anyhow::Result<_>>()?,
        };
        // Past every id a market or a close-spread ceiling already names, so a derived listing meets no ceiling of its own.
        let named =
            self.markets.iter().map(|market| market.id).chain(self.close_spread_ceilings.iter().map(|c| c.market));
        let mut next = named.max().map_or(Some(1), |id| id.checked_add(1));
        for underlying in underlyings {
            let ceiling = self
                .close_spread_ceilings
                .iter()
                .find(|ceiling| ceiling.market == underlying.id)
                .with_context(|| {
                    format!("genesis market {} has no close-spread ceiling to give its knock-outs", underlying.symbol)
                })?
                .max_close_spread_bps;
            for (direction, suffix) in [(KnockOutDirection::Bull, "BULL"), (KnockOutDirection::Bear, "BEAR")] {
                let id = next.context("genesis has no market ids left for its knock-outs")?;
                next = id.checked_add(1);
                self.markets.push(MarketSpec {
                    id,
                    symbol: format!("{}-{suffix}", underlying.symbol),
                    margin_tiers: vec![Tier { up_to: None, bps: 1 }],
                    weekend_margin_bps: 0,
                    knock_out: Some(KnockOutSpec { direction, underlying: underlying.id }),
                    ..underlying.clone()
                });
                self.close_spread_ceilings.push(CloseSpreadCeiling { market: id, max_close_spread_bps: ceiling });
            }
        }
        Ok(())
    }

    /// Checks every knock-out market, derived or written, against its underlying.
    /// Error cases:
    /// - a knock-out market's underlying is not listed
    /// - a knock-out market's schedule, price rules or another term the engine holds to the underlying's differs;
    ///   the error names both markets and the terms
    pub(super) fn check_knock_outs(&self) -> anyhow::Result<()> {
        for market in &self.markets {
            let Some(knock_out) = market.knock_out else { continue };
            let underlying = self.markets.iter().find(|candidate| candidate.id == knock_out.underlying);
            let Some(underlying) = underlying else {
                bail!(
                    "genesis knock-out market {} ({}) names underlying {}, which is not listed",
                    market.id,
                    market.symbol,
                    knock_out.underlying
                );
            };
            let differing = differing_terms(market, underlying);
            ensure!(
                differing.is_empty(),
                "genesis knock-out market {} ({}) differs from its underlying {} ({}) in {}",
                market.id,
                market.symbol,
                underlying.id,
                underlying.symbol,
                differing.join(", ")
            );
        }
        Ok(())
    }
}
