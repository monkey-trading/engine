//! What the scenario builds around the watcher: the venue connections the node and the watcher open, the watcher's
//! config and the copy its base check follows.

use std::path::Path;
use std::sync::Arc;

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use tokio::task::JoinHandle;

use super::super::super::chain::Chain;
use super::super::super::node::Node;
use crate::clock::Clock;
use crate::config::VenuesSection;
use crate::feeds::status::FeedStatus;
use crate::feeds::venue::{self, Credentials, Held, Timing};
use crate::log::{CheckpointDomain, ReplayWorkers};
use crate::standby::Follower;
use crate::tee::EnclaveKey;
use crate::test_support::{DEV_CONFIG, SEGMENT_COMMANDS};
use crate::watch::WatchConfig;

/// The watcher's polls: often, so a check follows the log closely.
const POLL_MS: u64 = 100;

/// Kraken's connection at `url`, quoting BTC-USD and ETH-USD, at the pace the scenario's node and watcher read it: a
/// quote a symbol every half second once a burst is spent, and a book stale after six.
pub(super) fn venues(url: &str) -> VenuesSection {
    toml::from_str(&format!(
        "timeout = '5s'\nreconnect_min = '100ms'\nreconnect_max = '1s'\nstale_after = '6s'\n\
         min_quote_spacing = '500ms'\nping_interval = '1s'\nmax_delay = '4s'\n\
         [[connections]]\nvenue = 'kraken'\nurl = {url:?}\n\
         symbols = [{{ market = 1, symbol = 'BTC/USD' }}, {{ market = 2, symbol = 'ETH/USD' }}]"
    ))
    .expect("the scenario's venues parse")
}

/// Opens the node's own connection to its stand-in at `url`, as the node's feeds do: through the real venue feed, its
/// quotes sent to the node's sequencer, read on the node's clock.
pub(super) fn feed_node(node: &Node, url: &str) -> JoinHandle<anyhow::Result<()>> {
    let venues = venues(url);
    let conn = venues.connections[0].clone();
    let timing = Timing::for_venues(&venues);
    let tls = venue::tls_config().expect("the venues' TLS configuration");
    let clock: Arc<dyn Clock> = node.clock.clone();
    let quotes = (node.state.tx.clone(), Held::never(), clock);
    tokio::spawn(venue::run_reporting(conn, Credentials::Public, timing, tls, quotes, (FeedStatus::default(), 0), None))
}

/// The watcher's config: `config/watch.toml` for `chain`'s vault and its proxies, with its data in `data`, `LogHeads`
/// at `log_heads`, following no operator under `key`'s ML-DSA key, and checking quotes against `price_vote` from the
/// node config the repository publishes, Kraken's published trades at `history`, challenging from `challenger`.
pub(super) fn watch_config(
    chain: &Chain,
    data: &Path,
    (log_heads, key): (Address, &EnclaveKey),
    (price_vote, history, challenger): (Address, &str, &SigningKey),
) -> WatchConfig {
    std::fs::create_dir_all(data).expect("the watcher's directory");
    let key_file = data.join("challenger.key");
    std::fs::write(&key_file, format!("0x{}", hex::encode(challenger.to_bytes()))).expect("the challenger's key file");
    let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let mut text = std::fs::read_to_string(template).expect("the watcher's template");
    let replacements = [
        ("data/watch-alerts".to_owned(), data.join("alerts").display().to_string()),
        ("data/watch".to_owned(), data.display().to_string()),
        ("poll_interval = \"1s\"".to_owned(), format!("poll_interval = \"{POLL_MS}ms\"")),
        ("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9".to_owned(), format!("{log_heads:#x}")),
        ("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512".to_owned(), format!("{:#x}", chain.vault)),
        ("http://127.0.0.1:8545".to_owned(), chain.proxies[0].clone()),
        ("http://127.0.0.1:8546".to_owned(), chain.proxies[1].clone()),
        ("http://127.0.0.1:8547".to_owned(), chain.proxies[2].clone()),
        ("https://127.0.0.1:8080".to_owned(), "https://127.0.0.1:9".to_owned()),
        (format!("0x{}", "0".repeat(64)), format!("{}", B256::from(key.pq_public_key().key_id()))),
    ];
    for (from, to) in replacements {
        assert!(text.contains(&from), "the template has no {from}");
        text = text.replace(&from, &to);
    }
    text.push_str(&format!(
        "\n[quotes]\nprice_vote = \"{price_vote:#x}\"\nnode_config = \"{DEV_CONFIG}\"\nretention = \"15m\"\n\
         [quotes.sources.kraken]\nbase_url = \"{history}\"\n\
         [quotes.sources.coinbase]\nbase_url = \"{history}\"\n\
         [quotes.challenger]\nkey_file = \"{}\"\n",
        key_file.display()
    ));
    let path = data.join("watch.toml");
    std::fs::write(&path, text).expect("the watcher's config file");
    WatchConfig::load(&path, true).expect("the watcher's config loads")
}

/// The copy of the log in `dir`, empty or a copy of the stopped node's, opened for `chain`'s vault and signed by `key`:
/// what the watcher's base check follows, apart from the node's own log its quote check reads.
pub(super) fn open_copy(chain: &Chain, dir: &Path, key: &EnclaveKey) -> Follower {
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let signers = std::iter::once(AccountId(key.address())).collect();
    let records = (None, None, None, None, Vec::new(), None);
    tokio::task::block_in_place(|| {
        Follower::open_pinned(
            dir,
            SEGMENT_COMMANDS,
            ReplayWorkers::available(),
            domain,
            AccountId(key.address()),
            signers,
            records,
            (None, &[]),
            None,
            |_| Ok(()),
        )
    })
    .expect("the copy opens")
}
