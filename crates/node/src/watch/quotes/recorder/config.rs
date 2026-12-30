//! What the recorder reads of the trading server's node config and of the watcher's own key files.

use std::collections::BTreeMap;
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

/// The watcher's own vendor keys: those named as the node's delivered secrets are, and every key by its name, which
/// stands in for an environment variable a connection names, so the watcher never reads a key from its environment.
/// Each is held as the delivered secrets hold theirs, hidden from `Debug` and `Display`.
#[derive(Default)]
pub(in crate::watch::quotes) struct Keys {
    pub delivered: Delivered,
    pub variables: BTreeMap<String, SecretValue>,
}

/// The keys `section.keys` names, each the trimmed contents of its file: a legal secret name's as a delivered bundle
/// holds it, and every one under its name, as an environment variable a connection names would hold it. No value is
/// logged or put in an error.
/// Error cases:
/// - a name is neither a legal secret name nor an environment variable's, or its file cannot be read or holds no legal
///   value
pub(super) fn keys(section: &QuotesSection) -> anyhow::Result<Keys> {
    let mut keys = Keys::default();
    for (name, path) in &section.keys {
        let secret = SecretName::try_from(name.clone()).ok();
        let variable = name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if secret.is_none() && !variable {
            bail!("quotes.keys.{name} is neither a legal secret name nor an environment variable's name");
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading the key file of quotes.keys.{name}"))?;
        let text = text.trim().to_owned();
        anyhow::ensure!(!text.is_empty(), "the key file of quotes.keys.{name} is empty");
        let value: SecretValue =
            serde_json::from_value(serde_json::Value::String(text)).context("a key reads as text")?;
        if let Some(secret) = secret {
            value.check(&secret)?;
            keys.delivered.values.insert(secret, value.clone());
        }
        keys.variables.insert(name.clone(), value);
    }
    Ok(keys)
}
