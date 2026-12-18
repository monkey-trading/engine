//! The keys the provider backfill reads with: the ones its feed connections authenticate with, once delivered.

use super::*;

use crate::config::{FeedsSection, SecretValue, VenueConnection};

/// The production template's shape: Massive on three feeds under one key, Alpaca under a key pair.
fn feeds() -> FeedsSection {
    let connection = |text: &str| toml::from_str::<VenueConnection>(text).unwrap();
    let mut feeds = config("backfill-keys").feeds;
    let massive = |path: &str, market: u32, symbol: &str| {
        connection(&format!(
            "venue = 'massive'\nurl = 'wss://socket.massive.com/{path}'\napi_key_secret = 'massive_api_key'\n\
             symbols = [{{ market = {market}, symbol = '{symbol}' }}]"
        ))
    };
    feeds.venues.as_mut().unwrap().connections = vec![
        massive("forex", 10, "EUR-USD"),
        massive("futures", 20, "ESZ6"),
        connection(
            "venue = 'alpaca'\nurl = 'wss://stream.data.alpaca.markets/v2/sip'\n\
             key_pair = { key_id_secret = 'alpaca_key_id', secret_key_secret = 'alpaca_secret_key' }\n\
             symbols = [{ market = 40, symbol = 'AAPL' }]",
        ),
    ];
    feeds
}

fn delivered(held: &[(&str, &str)]) -> Delivered {
    let mut delivered = Delivered::default();
    for (name, value) in held {
        delivered.values.insert(SecretName::try_from((*name).to_owned()).unwrap(), SecretValue::test(value));
    }
    delivered
}

#[tokio::test]
async fn the_backfill_reads_with_the_delivered_keys_its_connections_name() {
    let keys = delivered(&[
        ("massive_api_key", "FAKE-massive"),
        ("alpaca_key_id", "FAKE-id"),
        ("alpaca_secret_key", "FAKE-secret"),
    ])
    .backfill_keys(&feeds());
    assert_eq!(keys.massive.as_ref().map(ApiKey::expose), Some("FAKE-massive"));
    let (id, secret) = keys.alpaca.as_ref().expect("both Alpaca secrets are held");
    assert_eq!((id.expose(), secret.expose()), ("FAKE-id", "FAKE-secret"));
    assert!(!format!("{keys:?}").contains("FAKE"), "{keys:?}");
}

#[tokio::test]
async fn a_vendor_without_all_its_secrets_has_no_backfill_key() {
    let feeds = feeds();
    let keys = delivered(&[("massive_api_key", "FAKE-massive"), ("alpaca_key_id", "FAKE-id")]).backfill_keys(&feeds);
    assert!(keys.massive.is_some(), "Massive's key is held");
    assert!(keys.alpaca.is_none(), "an Alpaca key ID alone is no pair");
    let keys = delivered(&[("alpaca_key_id", "FAKE-id"), ("alpaca_secret_key", "FAKE-secret")]).backfill_keys(&feeds);
    assert!(keys.massive.is_none(), "Massive's key is not delivered");
    assert!(keys.alpaca.is_some());
    assert!(Delivered::default().backfill_keys(&feeds).massive.is_none());
}
