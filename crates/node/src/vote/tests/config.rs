//! `[vote]` in the watcher's config: loaded and checked with the rest of it, unknown keys refused, the voter's account
//! refused when the watcher sends from it, and the release's node config read for its venues alone.

use std::path::{Path, PathBuf};

use crate::test_support::scratch_dir;
use crate::vote::config::{account, load_venues};
use crate::vote::tests::node_config;
use crate::watch::WatchConfig;

/// A `[vote]` section reading Coinbase at `coinbase`, with `extra` lines.
fn vote(coinbase: &str, extra: &str) -> String {
    format!(
        r#"
[vote]
contract = "0x00000000000000000000000000000000000000c0"
key_file = "data/vote.key"
node_config = "config/release/production.toml"
min_balance = "0.05"
outbox = {{ dir = "data/vote-alerts", max_pages = 64, max_bytes = 65536, max_age = "1h" }}
{extra}
[vote.sources.coinbase]
base_url = "{coinbase}"
"#
    )
}

/// The dev watcher config with `section` appended, written to a scratch file named `name`.
fn with(name: &str, section: &str) -> PathBuf {
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("watch.toml");
    std::fs::write(&path, std::fs::read_to_string(dev).unwrap() + section).unwrap();
    path
}

/// Why the dev config, which needs `--allow-mock`, is refused with `section`.
fn refusal(name: &str, section: &str) -> String {
    format!("{:#}", WatchConfig::load(&with(name, section), true).unwrap_err())
}

#[test]
fn the_vote_section_loads_with_the_watchers_config_and_is_checked_with_it() {
    let loaded = WatchConfig::load(&with("vote-config-ok", &vote("https://api.coinbase.com", "")), true).unwrap();
    let section = loaded.vote.expect("the section");
    assert_eq!(section.poll_interval, std::time::Duration::from_secs(30), "the default interval");
    assert!(WatchConfig::load(&with("vote-config-none", ""), true).unwrap().vote.is_none(), "optional");
    let unknown = refusal("vote-config-unknown", &vote("https://api.coinbase.com", "no_such_key = 1"));
    assert!(unknown.contains("no_such_key"), "{unknown}");
    let venue = vote("https://api.coinbase.com", "") + "[vote.sources.bitstamp]\nbase_url = \"https://x.test\"\n";
    assert!(refusal("vote-config-venue", &venue).contains("bitstamp"), "a venue the voter cannot read");
    let http = refusal("vote-config-http", &vote("http://api.coinbase.com", ""));
    assert!(http.contains("must be https"), "{http}");
    assert!(WatchConfig::load(&with("vote-config-mock", &vote("http://127.0.0.1:9", "")), true).is_ok(), "loopback");
    let path = refusal("vote-config-path", &vote("https://api.coinbase.com/v3", ""));
    assert!(path.contains("an origin"), "{path}");
    let shared = vote("https://api.coinbase.com", "").replace("data/vote-alerts", "data/watch-alerts");
    assert!(refusal("vote-config-outbox", &shared).contains("own their outbox"));
}

#[test]
fn the_voter_refuses_an_account_the_watcher_sends_from() {
    let dir = scratch_dir("vote-config-accounts");
    std::fs::create_dir_all(&dir).unwrap();
    // Two files hold the voter's key, so a refusal compares the accounts, not the paths.
    let key = |name: &str, byte: &str| {
        std::fs::write(dir.join(name), byte.repeat(32)).unwrap();
        dir.join(name).display().to_string()
    };
    let (ours, same, other) = (key("vote.key", "42"), key("same.key", "42"), key("other.key", "43"));
    let node = node_config(&dir).display().to_string();
    let config = |name: &str, prove: &str, (challenger, responder): (&str, &str), dispute: &str, quotes: &str| {
        let accounts = format!(
            r#"
[prove]
fault_proof = "0x00000000000000000000000000000000000000f0"
key_file = "{prove}"
recipient = "0x00000000000000000000000000000000000000f1"
min_balance = "0.05"

[availability]
contract = "0x00000000000000000000000000000000000000f2"

[availability.challenger]
key_file = "{challenger}"

[availability.responder]
key_file = "{responder}"

[dispute]
contract = "0x00000000000000000000000000000000000000f3"
key_file = "{dispute}"

[quotes]
price_vote = "0x00000000000000000000000000000000000000c1"
node_config = "{node}"
[quotes.sources.coinbase]
base_url = "https://api.coinbase.com"
[quotes.sources.kraken]
base_url = "https://api.kraken.com"
[quotes.challenger]
key_file = "{quotes}"
"#
        );
        let sections = vote("https://api.coinbase.com", "").replace("data/vote.key", &ours) + &accounts;
        WatchConfig::load(&with(name, &sections), true).unwrap()
    };
    let refused = |cfg: WatchConfig| {
        account(&cfg, cfg.vote.as_ref().unwrap()).err().map(|e| format!("{e:#}")).expect("the account refused")
    };
    let (third, fourth, fifth) = (key("third.key", "44"), key("fourth.key", "45"), key("fifth.key", "46"));
    let sixth = key("sixth.key", "47");
    let prove = refused(config("vote-config-prove", &same, (&other, &fifth), &third, &fourth));
    assert!(prove.contains("[vote] names the account [prove] sends from"), "{prove}");
    let challenger = refused(config("vote-config-challenger", &other, (&same, &fifth), &third, &fourth));
    assert!(challenger.contains("[vote] names the account [availability.challenger] sends from"), "{challenger}");
    let responder = refused(config("vote-config-responder", &other, (&third, &same), &fourth, &fifth));
    assert!(responder.contains("[vote] names the account [availability.responder] sends from"), "{responder}");
    let dispute = refused(config("vote-config-dispute", &other, (&third, &fifth), &same, &fourth));
    assert!(dispute.contains("[vote] names the account [dispute] sends from"), "{dispute}");
    let quotes = refused(config("vote-config-quotes", &other, (&third, &fifth), &fourth, &same));
    assert!(quotes.contains("[vote] names the account [quotes.challenger] sends from"), "{quotes}");
    let apart = config("vote-config-apart", &other, (&third, &fifth), &fourth, &sixth);
    assert!(account(&apart, apart.vote.as_ref().unwrap()).is_ok(), "an account of its own");
}

#[test]
fn the_release_node_config_is_read_for_its_venues_alone() {
    let dir = scratch_dir("vote-config-venues");
    let venues = load_venues(&node_config(&dir)).unwrap();
    assert_eq!(venues.connections.len(), 4);
    std::fs::write(dir.join("bare.toml"), "[node]\nlog_dir = \"x\"\n").unwrap();
    let bare = format!("{:#}", load_venues(&dir.join("bare.toml")).unwrap_err());
    assert!(bare.contains("feeds"), "{bare}");
}
