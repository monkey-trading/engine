//! This module reads what the recorder needs from the trading server's node config and from the watcher's own key
//! files.
//!
//! The recorder opens the same venue connections as the trading server. It therefore reads the node config's
//! `[feeds.venues]`, and checks it in the same way as the node does. It also reads the markets that the config's
//! `[genesis]` lists. It reads nothing else of the file.
//!
//! A connection names each of its keys either as a delivered secret or as an environment variable. The watcher has no
//! delivered secrets, and it never reads a key from its own environment. Instead, `[quotes.keys]` gives a key file for
//! each name. The recorder holds each key in the same way as the delivered secrets hold theirs, hidden from `Debug` and
//! `Display`. No key value is logged or put in an error.
//!
//! This module does not open the connections. The recorder (`recorder`) opens them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, bail};
use engine_core::market::MarketSpec;
use serde::Deserialize;

use crate::config::{SecretName, SecretValue, VenuesSection};
use crate::node::secrets::Delivered;
use crate::watch::quotes::QuotesSection;

/// The `[genesis]` section of a node config, of which only the markets are read.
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

/// Returns the venue connections and genesis markets of the node config at `path`. The connections are its
/// `[feeds.venues]`, checked in the same way as the node checks them. The markets are those that its `[genesis]` lists,
/// and none when it has no `[genesis]`. The rest of the file is not read.
/// Error cases:
/// - The file cannot be read.
/// - Its `[feeds.venues]` or `[genesis]` markets do not parse, or fail the node's check.
pub(in crate::watch::quotes) fn read_node_config(path: &Path) -> anyhow::Result<(VenuesSection, Vec<MarketSpec>)> {
    let venues = crate::vote::load_venues(path)?;
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let genesis: NodeGenesis =
        toml::from_str(&text).with_context(|| format!("parsing {}'s genesis", path.display()))?;
    Ok((venues, genesis.genesis.map(|genesis| genesis.markets).unwrap_or_default()))
}

/// The watcher's own vendor keys. `delivered` holds each key whose name is a legal secret name, in the same way as the
/// node's delivered secrets. `variables` holds every key by its name, which stands in for an environment variable that
/// a connection names. The watcher therefore never reads a key from its environment. Each key is held in the same way
/// as the delivered secrets hold theirs, hidden from `Debug` and `Display`.
#[derive(Default)]
pub(in crate::watch::quotes) struct Keys {
    pub delivered: Delivered,
    pub variables: BTreeMap<String, SecretValue>,
}

/// Returns the keys that `section.keys` names, each the trimmed contents of its file. A key whose name is a legal
/// secret name is held in the same way as a delivered bundle holds it. Every key is also held under its name, in the
/// same way as an environment variable that a connection names would hold it. No value is logged or put in an error.
/// Error cases:
/// - A name is neither a legal secret name nor an environment variable's name.
/// - A key file cannot be read, is empty, or holds no legal value.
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
