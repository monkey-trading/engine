//! The `[feeds]` section's vendor connections and their checks, and a production build's refusal of a
//! genesis market fewer venues quote than its `min_sources`.

use super::*;

use chrono::DateTime;
use engine_core::futures::FuturesContract;
use engine_core::market::ListedSource;

use super::key_pair_tests::{ENV_PAIR, with_alpaca_pair};
use crate::test_support::DEV_CONFIG as DEV;

/// The vendor connections that quote the dev genesis' FX, index, commodity and share markets, as a production
/// `[feeds.venues]` lists them: EUR-USD from two vendors, the rest from Massive alone, US 500 on two contracts.
const VENDORS: &str = r#"
[[feeds.venues.connections]]
venue = "massive"
url = "wss://socket.massive.com/forex"
api_key_env = "MASSIVE_API_KEY"
symbols = [{ market = 10, symbol = "EUR-USD" }]

[[feeds.venues.connections]]
venue = "massive"
url = "wss://socket.massive.com/futures"
api_key_env = "MASSIVE_API_KEY"
symbols = [
  { market = 20, symbol = "ESZ6", contract = "ESZ6" },
  { market = 20, symbol = "ESH7", contract = "ESH7" },
  { market = 30, symbol = "GCZ6", contract = "GCZ6" },
]

[[feeds.venues.connections]]
venue = "massive"
url = "wss://socket.massive.com/stocks"
api_key_env = "MASSIVE_API_KEY"
symbols = [{ market = 40, symbol = "AAPL" }]

[[feeds.venues.connections]]
venue = "tradermade"
url = "wss://stream.tradermade.com/feedAdv"
api_key_env = "TRADERMADE_API_KEY"
symbols = [{ market = 10, symbol = "EURUSD" }]
"#;

#[test]
fn vendor_connections_with_their_keys_and_contracts_load() {
    let cfg = with_vendors();
    cfg.validate().unwrap();
    let connections = &cfg.feeds.venues.as_ref().unwrap().connections;
    let vendors: Vec<Venue> = connections.iter().map(|c| c.venue).filter(|v| v.needs_key()).collect();
    use Venue::{Massive, Tradermade};
    assert_eq!(vendors, [Massive, Massive, Massive, Tradermade]);
    // Each key comes from the variable its connection names, and never reaches a log.
    let env = |var: &str| (var == "TRADERMADE_API_KEY").then(|| "tradermade-secret".to_owned());
    let key = connections[5].api_key(env).unwrap().expect("a vendor key");
    assert_eq!(key.expose(), "tradermade-secret");
    assert_eq!(format!("{key:?}"), "ApiKey(<redacted>)");
    assert!(connections[0].api_key(env).unwrap().is_none());
    let unset = format!("{:#}", connections[2].api_key(env).unwrap_err());
    assert!(unset.contains("massive api_key_env") && unset.contains("MASSIVE_API_KEY is not set"), "{unset}");
    let empty = format!("{:#}", connections[2].api_key(|_| Some(String::new())).unwrap_err());
    assert!(empty.contains("is not set"), "{empty}");
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_takes_the_vendor_feeds_and_refuses_the_mock_feed() {
    let mut cfg = with_vendors();
    cfg.validate().unwrap();
    (cfg.tee.provider, cfg.custody.provider) = (TeeProvider::ConfigfsTsm, CustodyProvider::Evm);
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.refuse_mocks(true).unwrap();
    cfg.feeds.provider = FeedProvider::Mock;
    let err = cfg.refuse_mocks(true).unwrap_err().to_string();
    assert!(err.contains("feeds.provider set to"), "{err}");
}

#[test]
fn vendor_settings_that_would_fail_or_could_be_forged_are_refused() {
    type Edit = fn(&mut Vec<VenueConnection>);
    let cases: [(&str, Edit); 7] = [
        ("massive api_key_env must be set", |c| c[2].api_key_env = None),
        ("coinbase api_key_env must be set", |c| c[0].api_key_env = c[2].api_key_env.clone()),
        ("massive url must be one of its", |c| c[2].url = "wss://socket.massive.com/crypto".into()),
        ("tradermade url must be on tradermade.com", |c| c[5].url = "wss://stream.example.com/feedAdv".into()),
        ("massive lists market 20 contract ESZ6 twice", |c| {
            let again = VenueSymbol { symbol: "ES:Z6".into(), ..c[3].symbols[0].clone() };
            c[3].symbols.push(again)
        }),
        ("massive lists symbol ESZ6 twice", |c| c[3].symbols[1].symbol = "ESZ6".into()),
        ("massive lists url wss://socket.massive.com/stocks twice", |c| c[3].url = c[4].url.clone()),
    ];
    for (expected, edit) in cases {
        let mut cfg = with_vendors();
        edit(&mut cfg.feeds.venues.as_mut().unwrap().connections);
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains(expected), "expected {expected:?}, got {err}");
    }
}

#[test]
fn an_endpoint_without_tls_is_refused_for_every_venue() {
    let count = with_vendors().feeds.venues.unwrap().connections.len();
    for (at, scheme) in (0..count).flat_map(|at| ["ws", "tcp", "https"].map(|scheme| (at, scheme))) {
        let mut cfg = with_vendors();
        let conn = &mut cfg.feeds.venues.as_mut().unwrap().connections[at];
        conn.url = conn.url.replacen("wss", scheme, 1);
        let name = conn.venue.name();
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains(&format!("{name} url must be wss://")), "{scheme} for {name}: {err}");
    }
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_refuses_a_genesis_market_its_venues_cannot_price() {
    let mut cfg = with_vendors();
    cfg.feeds.provider = FeedProvider::Venues;
    // US 500 prices from futures here, through three contracts that Massive quotes two of.
    let from = DateTime::from_timestamp_millis(0).expect("in range");
    let us500 = cfg.genesis.markets.iter_mut().find(|market| market.id == 20).expect("US 500");
    us500.contracts =
        ["ESZ6", "ESH7", "ESM7"].map(|contract| FuturesContract { contract: contract.into(), from }).to_vec();
    // A dev build prices what it can.
    cfg.refuse_unmet_min_sources(false).unwrap();

    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    // Crypto from Coinbase and Kraken, and EUR-USD from Massive and TraderMade, meet min_sources 2.
    for met in ["market 1 ", "market 2 ", "market 10 "] {
        assert!(!err.contains(met), "{met}: {err}");
    }
    for unmet in [
        "market 20 (US500) contract ESZ6 has 1 (massive) of 2",
        "market 20 (US500) contract ESH7 has 1 (massive) of 2",
        // Listed, and quoted by none.
        "market 20 (US500) contract ESM7 has no venue of 2",
        "market 23 (DE40) has no venue of 2",
        // Its symbol names a contract, GCZ6, that a market not priced from futures never takes.
        "market 30 (XAU-USD) has no venue of 2",
        "market 40 (AAPL) has 1 (massive) of 2",
    ] {
        assert!(err.contains(unmet), "{unmet}: {err}");
    }

    // A second venue on the contracts it quotes meets them, and leaves the unquoted one short.
    let tradermade = &mut cfg.feeds.venues.as_mut().unwrap().connections[5];
    for contract in ["ESZ6", "ESH7"] {
        tradermade.symbols.push(VenueSymbol { market: 20, symbol: contract.into(), contract: Some(contract.into()) });
    }
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    assert!(!err.contains("contract ESZ6") && !err.contains("contract ESH7"), "{err}");
    assert!(err.contains("market 20 (US500) contract ESM7 has no venue of 2"), "{err}");

    // With every market's min_sources met, nothing is refused; the mock feed's sources are no venues.
    cfg.genesis.markets.retain(|market| [1, 2, 10].contains(&market.id));
    cfg.refuse_unmet_min_sources(true).unwrap();
    cfg.feeds.provider = FeedProvider::Mock;
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    assert!(err.contains("market 1 (BTC-USD) has no venue of 2"), "{err}");
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_counts_two_feeds_of_one_venue_as_one_source() {
    let mut cfg = with_vendors();
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.genesis.markets.retain(|market| market.id == 1);
    let venues = cfg.feeds.venues.as_mut().unwrap();
    let coinbase = venues.connections.iter().find(|conn| conn.venue == Venue::Coinbase).unwrap().clone();
    let exchange = VenueConnection {
        venue: Venue::CoinbaseExchange,
        url: "wss://ws-feed.exchange.coinbase.com".into(),
        ..coinbase
    };
    venues.connections.retain(|conn| conn.venue != Venue::Kraken);
    venues.connections.push(exchange);
    // The same instrument from Coinbase's two hosts is a redundant source, not a misconfiguration.
    venues.validate().unwrap();
    let err = cfg.refuse_unmet_min_sources(true).unwrap_err().to_string();
    assert!(err.contains("market 1 (BTC-USD) has 1 (coinbase) of 2"), "{err}");

    // The Exchange feed is on Exchange's host, not Advanced Trade's.
    let venues = cfg.feeds.venues.as_mut().unwrap();
    venues.connections.last_mut().unwrap().url = "wss://advanced-trade-ws.coinbase.com".into();
    let err = venues.validate().unwrap_err().to_string();
    assert!(err.contains("coinbase url must be on exchange.coinbase.com"), "{err}");
}

#[test]
fn a_quote_spacing_that_outlasts_the_venue_timeout_is_refused() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    let venues = cfg.feeds.venues.as_mut().unwrap();
    venues.min_quote_spacing = venues.timeout;
    let err = format!("{:#}", cfg.validate().unwrap_err());
    assert!(err.contains("feeds.venues.min_quote_spacing must be shorter than feeds.venues.timeout"), "{err}");
}

#[test]
fn a_venue_quote_pace_over_the_flood_bound_is_refused() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.feeds.venues.as_mut().unwrap().min_quote_spacing = Duration::from_millis(5);
    let err = format!("{:#}", cfg.validate().unwrap_err());
    assert!(err.contains("feeds.venues.min_quote_spacing must be at least 10ms"), "{err}");
}

#[test]
fn a_ping_interval_that_is_zero_or_outlasts_the_delay_bound_is_refused() {
    let edits: [fn(&mut crate::config::VenuesSection); 3] = [
        |venues| venues.ping_interval = Duration::ZERO,
        |venues| venues.ping_interval = venues.max_delay,
        |venues| venues.max_delay = venues.ping_interval / 2,
    ];
    for edit in edits {
        let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
        edit(cfg.feeds.venues.as_mut().unwrap());
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains("ping_interval must be non-zero and shorter than max_delay"), "{err}");
    }
}

#[test]
fn venue_feeds_need_their_section() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.feeds.venues = None;
    let err = format!("{:#}", cfg.validate().unwrap_err());
    assert!(err.contains("needs [feeds.venues]"), "{err}");
}

#[test]
fn venue_timing_paces_from_the_quote_spacing_not_the_mock_interval() {
    let mut cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    let timing = crate::feeds::venue::Timing::for_venues(cfg.feeds.venues.as_ref().unwrap());
    assert_eq!(timing.interval, Duration::from_millis(10));
    assert_ne!(timing.interval, cfg.feeds.interval, "the mock tick and the venue pace differ");
    // The mock tick has no venue-timeout bound: the spacing alone governs venue timing.
    cfg.feeds.interval = cfg.feeds.venues.as_ref().unwrap().timeout;
    cfg.validate().expect("a mock tick past the venue timeout stays valid");
}

#[test]
fn a_cme_connection_names_its_oauth_secrets_and_each_contract_by_product_and_period() {
    let cfg = with_cme();
    cfg.validate().unwrap();
    let named = cfg.named_secrets().unwrap();
    let url = "wss://markets.api.cmegroup.com/marketdatastream/v1";
    let listed: Vec<(String, String)> =
        named.iter().map(|field| (field.field.clone(), field.name.to_string())).collect();
    let expected = [("client_id_secret", "cme_api_id"), ("client_secret_secret", "cme_api_secret")]
        .map(|(key, name)| (format!("feeds.venues.connections[{url}].oauth.{key}"), name.to_owned()));
    assert_eq!(listed, expected);
    // Without its secrets the connection stays off; the node runs.
    assert!(named.iter().all(|field| field.usage == crate::config::SecretUse::VendorKey));
}

#[test]
fn cme_settings_that_would_fail_or_could_be_forged_are_refused() {
    type Edit = fn(&mut Vec<VenueConnection>);
    let cases: [(&str, Edit); 10] = [
        ("cme oauth must be set exactly for cme", |c| c[2].oauth = None),
        ("coinbase oauth must be set exactly for cme", |c| c[0].oauth = c[2].oauth.clone()),
        ("cme api_key_env must be set exactly for a vendor", |c| c[2].api_key_env = Some("CME_KEY".into())),
        ("cme oauth.token_url must be https://", |c| {
            c[2].oauth.as_mut().unwrap().token_url = "http://auth.cmegroup.com/as/token.oauth2".into()
        }),
        ("cme oauth.token_url must be on cmegroup.com", |c| {
            c[2].oauth.as_mut().unwrap().token_url = "https://auth.example.com/as/token.oauth2".into()
        }),
        ("cme url must be on cmegroup.com", |c| c[2].url = "wss://markets.api.example.com/marketdatastream/v1".into()),
        ("cme symbol ESZ6: not <product>:<YYYYMM>", |c| c[2].symbols[0].symbol = "ESZ6".into()),
        ("cme symbol ES:202603: names ESH6, not contract ESZ6", |c| c[2].symbols[0].symbol = "ES:202603".into()),
        ("cme symbol ES:202612: a CME symbol names the contract it quotes", |c| c[2].symbols[0].contract = None),
        ("cme lists symbol ES:202612 twice", |c| c[2].symbols[1] = c[2].symbols[0].clone()),
    ];
    for (expected, edit) in cases {
        let mut cfg = with_cme();
        edit(&mut cfg.feeds.venues.as_mut().unwrap().connections);
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains(expected), "expected {expected:?}, got {err}");
    }
}

// Runs in the production lane too, which filters on `production_build`: no build reads CME's
// credentials from a value in the file or the environment, only from a delivered bundle.
#[test]
fn a_production_build_reads_cme_credentials_only_as_delivered_secrets() {
    let cfg = with_cme();
    cfg.refuse_environment_secrets_at_load(true).unwrap();
    let base = "token_url = 'https://auth.cmegroup.com/as/token.oauth2'";
    for (field, value) in [("client_id_env", "'CME_API_ID'"), ("client_id", "'cme-api-id'"), ("client_secret", "'pw'")]
    {
        let oauth = format!("{base}\nclient_id_secret = 'a'\nclient_secret_secret = 'b'\n{field} = {value}");
        let err = toml::from_str::<OAuthSection>(&oauth).unwrap_err().to_string();
        assert!(err.contains(&format!("unknown field `{field}`")), "{field}: {err}");
    }
}

#[test]
fn only_the_feeds_of_consolidated_quotes_may_show_a_locked_book() {
    let connection = |venue, url: &str| VenueConnection::public(venue, url.to_owned(), vec![]);
    use Venue::*;
    let consolidated = [
        (Alpaca, "wss://stream.data.alpaca.markets/v2/sip"),
        (Massive, "wss://socket.massive.com/stocks"),
        (Massive, "wss://socket.massive.com/stocks?x=1"),
    ];
    let single_venue = [
        (Massive, "wss://socket.massive.com/forex"),
        (Massive, "wss://socket.massive.com/futures"),
        (Massive, "wss://socket.massive.com/forex?feed=/stocks"),
        (Massive, "wss://stocks.massive.com/forex"),
        (Massive, "wss://socket.massive.com/stocks/"),
        (Alpaca, "wss://stream.data.alpaca.markets/v2/iex"),
        (Tradermade, "wss://stream.tradermade.com/feedAdv"),
        (Coinbase, "wss://advanced-trade-ws.coinbase.com"),
        (CoinbaseExchange, "wss://ws-feed.exchange.coinbase.com"),
        (Kraken, "wss://ws.kraken.com/v2"),
        (Bitstamp, "wss://ws.bitstamp.net"),
        (Cme, "wss://api.cmegroup.com/ws"),
    ];
    for (venue, url) in consolidated {
        assert!(connection(venue, url).consolidated(), "{url}");
    }
    for (venue, url) in single_venue {
        assert!(!connection(venue, url).consolidated(), "{url}");
    }
}

#[test]
fn an_alpaca_connection_names_its_key_pair_secrets_and_reads_the_consolidated_feed() {
    let cfg = with_alpaca();
    cfg.validate().unwrap();
    let named = cfg.named_secrets().unwrap();
    let listed: Vec<(String, String)> =
        named.iter().map(|field| (field.field.clone(), field.name.to_string())).collect();
    let expected =
        [("key_id_secret", "alpaca_key_id"), ("secret_key_secret", "alpaca_secret_key")].map(|(key, name)| {
            (
                format!("feeds.venues.connections[wss://stream.data.alpaca.markets/v2/sip].key_pair.{key}"),
                name.to_owned(),
            )
        });
    assert_eq!(listed, expected);
    // Without its secrets the connection stays off; the node runs.
    assert!(named.iter().all(|field| field.usage == crate::config::SecretUse::VendorKey));
}

#[test]
fn alpaca_settings_that_would_fail_or_could_be_forged_are_refused() {
    type Edit = fn(&mut Vec<VenueConnection>);
    let cases: [(&str, Edit); 10] = [
        ("alpaca key_pair must be set exactly for alpaca", |c| c[2].key_pair = None),
        ("coinbase key_pair must be set exactly for alpaca", |c| c[0].key_pair = c[2].key_pair.clone()),
        ("alpaca api_key_env must be set exactly for a vendor", |c| c[2].api_key_env = Some("ALPACA_KEY".into())),
        ("alpaca api_key_env must be set exactly for a vendor", |c| {
            c[2].api_key_secret = c[2].key_pair.as_ref().and_then(|pair| pair.key_id_secret.clone())
        }),
        // A single exchange's feed, a delayed one, an ATS's, and Alpaca's own overnight prices are
        // not the consolidated quote.
        ("alpaca url must be its consolidated /v2/sip feed", |c| {
            c[2].url = "wss://stream.data.alpaca.markets/v2/iex".into()
        }),
        ("alpaca url must be its consolidated /v2/sip feed", |c| {
            c[2].url = "wss://stream.data.alpaca.markets/v2/delayed_sip".into()
        }),
        ("alpaca url must be its consolidated /v2/sip feed", |c| {
            c[2].url = "wss://stream.data.alpaca.markets/v1beta1/boats".into()
        }),
        ("alpaca url must be on alpaca.markets", |c| c[2].url = "wss://stream.data.example.com/v2/sip".into()),
        ("alpaca url must be wss://", |c| c[2].url = "ws://stream.data.alpaca.markets/v2/sip".into()),
        ("alpaca lists symbol AAPL twice", |c| {
            let again = c[2].symbols[0].clone();
            c[2].symbols.push(again)
        }),
    ];
    for (expected, edit) in cases {
        let mut cfg = with_alpaca();
        edit(&mut cfg.feeds.venues.as_mut().unwrap().connections);
        let err = format!("{:#}", cfg.validate().unwrap_err());
        assert!(err.contains(expected), "expected {expected:?}, got {err}");
    }
}

// Runs in the production lane too, which filters on `production_build`: a production build reads
// Alpaca's key ID and secret key only from a delivered bundle, and no build takes them as values.
#[test]
fn a_production_build_reads_alpaca_credentials_only_as_delivered_secrets() {
    with_alpaca().refuse_environment_secrets_at_load(true).unwrap();
    let cfg = with_alpaca_pair(ENV_PAIR);
    cfg.refuse_environment_secrets_at_load(false).unwrap();
    let err = cfg.refuse_environment_secrets_at_load(true).unwrap_err().to_string();
    assert!(err.contains("alpaca key_pair.key_id_env") && err.contains("alpaca key_pair.secret_key_env"), "{err}");
    assert!(!err.contains("ALPACA_KEY_ID"), "the variable's name is not the point: {err}");
    let base = "key_id_secret = 'a'\nsecret_key_secret = 'b'";
    for (field, value) in [("key_id", "'AK123'"), ("secret_key", "'secret'")] {
        let err = toml::from_str::<KeyPairSection>(&format!("{base}\n{field} = {value}")).unwrap_err().to_string();
        assert!(err.contains(&format!("unknown field `{field}`")), "{field}: {err}");
    }
}

// ── Helpers ──

pub(super) fn conn_with_secrets() -> KeyPairSection {
    toml::from_str("key_id_secret = 'a'\nsecret_key_secret = 'b'").unwrap()
}

/// The committed dev config taking delivered secrets, with an Alpaca connection after its crypto
/// venues that quotes Apple and Microsoft.
pub(super) fn with_alpaca() -> NodeConfig {
    with_connection(
        r#"
[[feeds.venues.connections]]
venue = "alpaca"
url = "wss://stream.data.alpaca.markets/v2/sip"
key_pair = { key_id_secret = "alpaca_key_id", secret_key_secret = "alpaca_secret_key" }
symbols = [{ market = 40, symbol = "AAPL" }, { market = 41, symbol = "MSFT" }]
"#,
    )
}

/// The committed dev config taking delivered secrets, with a CME connection after its crypto venues
/// that quotes two of US 500's contracts.
fn with_cme() -> NodeConfig {
    let mut cfg = with_connection(
        r#"
[[feeds.venues.connections]]
venue = "cme"
url = "wss://markets.api.cmegroup.com/marketdatastream/v1"
oauth = { token_url = "https://auth.cmegroup.com/as/token.oauth2", client_id_secret = "cme_api_id", client_secret_secret = "cme_api_secret" }
symbols = [{ market = 20, symbol = "ES:202612", contract = "ESZ6" }, { market = 20, symbol = "ES:202703", contract = "ESH7" }]
"#,
    );
    us500_futures(&mut cfg, &[("cme", ["ES:202612", "ES:202703"]), ("massive", ["ESZ6", "ESH7"])]);
    cfg
}

/// The committed dev config taking delivered secrets, with `connection` after its crypto venues.
fn with_connection(connection: &str) -> NodeConfig {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let (head, tail) = dev.split_once("\n[time]\n").expect("dev.toml has a [time] section");
    let mut cfg: NodeConfig = toml::from_str(&format!("{head}\n{connection}\n[time]\n{tail}")).unwrap();
    cfg.tee.use_published_mock_key = false;
    cfg.tee.sealing = Some(toml::from_str("dir = 'keys'\n[secrets]\nlisten = '127.0.0.1:9472'").unwrap());
    cfg
}

/// The committed dev config with `VENDORS` after its crypto venues: Coinbase and Kraken
/// at indices 0 and 1, then Massive's three feeds and TraderMade; US 500 priced from December and March E-minis,
/// which its sources quote under their codes.
pub(super) fn with_vendors() -> NodeConfig {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let (head, tail) = dev.split_once("\n[time]\n").expect("dev.toml has a [time] section");
    let mut cfg: NodeConfig = toml::from_str(&format!("{head}\n{VENDORS}\n[time]\n{tail}")).unwrap();
    us500_futures(&mut cfg, &[("massive", ["ESZ6", "ESH7"]), ("tradermade", ["ESZ6", "ESH7"])]);
    cfg
}

/// Lists US 500 on December and March E-minis, from `sources`, each with its symbols for the two.
fn us500_futures(cfg: &mut NodeConfig, sources: &[(&str, [&str; 2])]) {
    let at = |day: i64| DateTime::from_timestamp_millis(day * 86_400_000).expect("in range");
    let us500 = cfg.genesis.markets.iter_mut().find(|market| market.id == 20).expect("US 500");
    let codes = [("ESZ6", 0), ("ESH7", 90)];
    us500.contracts = codes.map(|(code, day)| FuturesContract { contract: code.into(), from: at(day) }).to_vec();
    let source = |(name, symbols): &(&str, [&str; 2])| ListedSource {
        name: (*name).into(),
        product: "ES".into(),
        contracts: codes.iter().zip(symbols).map(|((code, _), symbol)| ((*code).into(), (*symbol).into())).collect(),
    };
    us500.sources = sources.iter().map(source).collect();
}

#[test]
fn a_connection_that_carries_a_key_warms_only_when_its_config_says_so() {
    let cfg = NodeConfig::load(Path::new(DEV)).unwrap();
    let mut conn = cfg.feeds.venues.unwrap().connections.remove(0);
    conn.api_key_env = None;
    conn.api_key_secret = None;
    conn.oauth = None;
    conn.key_pair = None;
    assert!(!conn.keyed() && conn.warms(), "a keyless connection warms by default");
    conn.warm = Some(false);
    assert!(!conn.warms(), "warm = false keeps a keyless connection to its turn");
    conn.warm = None;
    conn.api_key_env = Some("KEY".into());
    assert!(conn.keyed() && !conn.warms(), "an API key from the environment");
    conn.api_key_env = None;
    conn.api_key_secret = Some(SecretName::try_from("key".to_owned()).unwrap());
    assert!(conn.keyed() && !conn.warms(), "a delivered API key");
    conn.api_key_secret = None;
    conn.oauth = Some(
        toml::from_str("token_url = 'https://a.example/t'\nclient_id_secret = 'a'\nclient_secret_secret = 'b'")
            .unwrap(),
    );
    assert!(conn.keyed() && !conn.warms(), "an OAuth login");
    conn.oauth = None;
    conn.key_pair = Some(conn_with_secrets());
    assert!(conn.keyed() && !conn.warms(), "a key pair");
    conn.warm = Some(true);
    assert!(conn.warms(), "warm = true warms a keyed connection");
}
