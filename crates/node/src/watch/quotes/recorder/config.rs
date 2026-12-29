//! What the recorder reads of the trading server's node config and of the watcher's own key files.

use std::path::Path;

use anyhow::{Context, bail};
use engine_core::market::MarketSpec;
use serde::Deserialize;

use crate::config::{SecretName, SecretValue, VenuesSection};
use crate::node::secrets::Delivered;
use crate::watch::quotes::QuotesSection;

/// The `[genesis]` section of a node config, only its markets read.
#[derive(Deserialize)]
struct GenesisMarkets {
    #[serde(default)]
    markets: Vec<MarketSpec>,
}

/// A node config's `[genesis]` section, if it has one.
#[derive(Deserialize)]
struct NodeGenesis {
    genesis: Option<GenesisMarkets>,
}

/// The venue connections and genesis markets of the node config at `path`: its `[feeds.venues]`, checked as the node
/// checks it, and the markets its `[genesis]` lists, none when it has no `[genesis]`. The rest of the file is not read.
/// Error cases:
/// - the file cannot be read, or its `[feeds.venues]` or `[genesis]` markets do not parse or fail the node's check
pub(in crate::watch::quotes) fn read_node_config(path: &Path) -> anyhow::Result<(VenuesSection, Vec<MarketSpec>)> {
    let venues = crate::vote::load_venues(path)?;
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let genesis: NodeGenesis =
        toml::from_str(&text).with_context(|| format!("parsing {}'s genesis", path.display()))?;
    Ok((venues, genesis.genesis.map(|genesis| genesis.markets).unwrap_or_default()))
}

/// The secrets `section.keys` names, each the trimmed contents of its file, as a delivered bundle holds them. No value
/// is logged or put in an error.
/// Error cases:
/// - a name is not a legal secret name, or its file cannot be read or holds no legal value
pub(super) fn delivered(section: &QuotesSection) -> anyhow::Result<Delivered> {
    let mut delivered = Delivered::default();
    for (name, path) in &section.keys {
        let Ok(secret) = SecretName::try_from(name.clone()) else {
            bail!("quotes.keys.{name} is not a legal secret name");
        };
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading the key file of quotes.keys.{name}"))?;
        let value: SecretValue =
            serde_json::from_value(serde_json::Value::String(text.trim().to_owned())).context("a key reads as text")?;
        value.check(&secret)?;
        delivered.values.insert(secret, value);
    }
    Ok(delivered)
}
