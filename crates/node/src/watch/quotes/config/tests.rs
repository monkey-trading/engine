//! These tests cover the `[quotes]` section. They check the section's checks at load, and that the challenger's account
//! stays apart from the other senders' accounts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::Address;

use crate::test_support::scratch_dir;
use crate::vote::{PublicSource, SourcesSection};
use crate::watch::WatchConfig;
use crate::watch::quotes::QuotesSection;
use crate::watch::quotes::config::{QuoteChallenger, account};

/// Writes a node config with two connections, and returns its path. The Kraken connection names no key. The Massive
/// connection names `massive_key`.
fn node_config(dir: &Path) -> PathBuf {
    let path = dir.join("node.toml");
    std::fs::write(
        &path,
        "[feeds]\nprovider = 'venues'\ninterval = '1s'\n[feeds.venues]\ntimeout = '5s'\nreconnect_min = '1s'\n\
         reconnect_max = '5s'\nstale_after = '3s'\nmin_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[feeds.venues.connections]]\nvenue = 'kraken'\nurl = 'wss://ws.kraken.com/v2'\n\
         symbols = [{ market = 1, symbol = 'BTC/USD' }]\n\
         [[feeds.venues.connections]]\nvenue = 'massive'\nurl = 'wss://socket.massive.com/forex'\n\
         api_key_secret = 'massive_key'\nsymbols = [{ market = 2, symbol = 'C:EURUSD' }]\n",
    )
    .unwrap();
    path
}

fn public(base_url: &str) -> Option<PublicSource> {
    Some(PublicSource { base_url: base_url.to_owned() })
}

/// Returns a section over `node_config` that passes its checks, reading Kraken's history.
fn section(node_config: PathBuf) -> QuotesSection {
    QuotesSection {
        price_vote: Address::repeat_byte(1),
        node_config,
        keys: Default::default(),
        sources: SourcesSection { kraken: public("https://api.kraken.com"), ..SourcesSection::default() },
        retention: Duration::from_secs(3_600),
        challenger: None,
    }
}

fn refusal(section: &QuotesSection) -> String {
    format!("{:#}", section.validate(false).expect_err("refused"))
}

#[test]
fn a_section_is_checked_at_load() {
    let dir = scratch_dir("quotes-config-validate");
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_config(&dir);
    section(node.clone()).validate(false).unwrap();

    let mut zero = section(node.clone());
    zero.price_vote = Address::ZERO;
    assert!(refusal(&zero).contains("zero address"));

    let mut short = section(node.clone());
    short.retention = Duration::from_secs(599);
    assert!(refusal(&short).contains("at least ten minutes"));

    let mut origin = section(node.clone());
    origin.sources.kraken = public("http://api.kraken.com");
    assert!(refusal(&origin).contains("quotes.sources.kraken.base_url"));
    origin.sources.kraken = public("https://api.kraken.com/v1");
    assert!(refusal(&origin).contains("an origin"));
    origin.sources.kraken = public("http://127.0.0.1:9");
    assert!(origin.validate(true).is_ok(), "loopback with allow_mock");

    let mut unnamed = section(node.clone());
    unnamed.keys.insert("massive_key".into(), PathBuf::new());
    assert!(refusal(&unnamed).contains("names no file"));

    assert!(refusal(&section(dir.join("none.toml"))).contains("quotes.node_config"));
}

#[test]
fn every_venue_the_watcher_records_has_the_history_section_the_second_check_reads() {
    let dir = scratch_dir("quotes-config-sources");
    std::fs::create_dir_all(&dir).unwrap();
    let mut keyless = section(node_config(&dir));
    keyless.sources = SourcesSection::default();
    let refused = refusal(&keyless);
    assert!(refused.contains("kraken connection") && refused.contains("[quotes.sources.kraken]"), "{refused}");

    // The Massive connection opens once its key is given. It then needs its own history section.
    let mut keyed = section(node_config(&dir));
    keyed.keys.insert("massive_key".into(), dir.join("massive.key"));
    let refused = refusal(&keyed);
    assert!(refused.contains("massive connection") && refused.contains("[quotes.sources.massive]"), "{refused}");
    keyed.sources.massive = Some(crate::vote::MassiveSource {
        base_url: "https://api.massive.com".into(),
        api_key_file: dir.join("massive.key"),
    });
    keyed.validate(false).unwrap();
}

#[test]
fn a_watcher_with_no_connection_to_open_is_refused() {
    let dir = scratch_dir("quotes-config-no-connection");
    std::fs::create_dir_all(&dir).unwrap();
    let only_keyed = std::fs::read_to_string(node_config(&dir)).unwrap().replace(
        "venue = 'kraken'\nurl = 'wss://ws.kraken.com/v2'",
        "venue = 'massive'\nurl = 'wss://socket.massive.com/stocks'\napi_key_secret = 'other_key'",
    );
    let node = dir.join("keyed.toml");
    std::fs::write(&node, only_keyed).unwrap();
    let refused = refusal(&section(node));
    assert!(refused.contains("none opens"), "{refused}");
}

/// Returns the dev watcher config with `sections` appended, written to a scratch directory named `name`.
fn with(name: &str, sections: &str) -> WatchConfig {
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_config(&dir);
    let sections = sections.replace("NODE", &node.display().to_string());
    let path = dir.join("watch.toml");
    std::fs::write(&path, std::fs::read_to_string(dev).unwrap() + &sections).unwrap();
    WatchConfig::load(&path, true).unwrap()
}

#[test]
fn the_challenger_refuses_an_account_another_sender_uses_and_never_reads_the_voters_key() {
    let dir = scratch_dir("quotes-config-accounts");
    std::fs::create_dir_all(&dir).unwrap();
    let key = |name: &str, byte: &str| {
        std::fs::write(dir.join(name), byte.repeat(32)).unwrap();
        dir.join(name).display().to_string()
    };
    let (ours, same, other) = (key("quotes.key", "42"), key("same.key", "42"), key("other.key", "43"));
    let config_with = |name: &str, prove: &str, challenger: &str, vote: &str, dispute: &str, responder: &str| {
        let sections = format!(
            r#"
[quotes]
price_vote = "0x00000000000000000000000000000000000000c1"
node_config = "NODE"
[quotes.sources.kraken]
base_url = "https://api.kraken.com"
[quotes.challenger]
key_file = "{ours}"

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

[vote]
contract = "0x00000000000000000000000000000000000000c0"
key_file = "{vote}"
node_config = "config/release/production.toml"
min_balance = "0.05"
outbox = {{ dir = "data/vote-alerts", max_pages = 64, max_bytes = 65536, max_age = "1h" }}
[vote.sources.coinbase]
base_url = "https://api.coinbase.com"
"#
        );
        with(name, &sections)
    };
    let refused = |cfg: WatchConfig| {
        let challenger: &QuoteChallenger = cfg.quotes.as_ref().unwrap().challenger.as_ref().unwrap();
        account(&cfg, challenger).err().map(|e| format!("{e:#}")).expect("the account refused")
    };
    let (third, fifth, sixth) = (key("third.key", "44"), key("fifth.key", "46"), key("sixth.key", "47"));
    let prove = refused(config_with("quotes-account-prove", &same, &other, &other, &third, &sixth));
    assert!(prove.contains("[quotes.challenger] names the account [prove] sends from"), "{prove}");
    let availability = refused(config_with("quotes-account-availability", &other, &same, &other, &third, &sixth));
    assert!(availability.contains("[availability.challenger] sends from"), "{availability}");
    let dispute = refused(config_with("quotes-account-dispute", &other, &third, &other, &same, &sixth));
    assert!(dispute.contains("[quotes.challenger] names the account [dispute] sends from"), "{dispute}");

    let responder = refused(config_with("quotes-account-responder", &other, &third, &other, &fifth, &same));
    assert!(
        responder.contains("[quotes.challenger] names the account [availability.responder] sends from"),
        "{responder}"
    );

    // The voter's own key is not the challenger's concern here. That holds even when the voter's key is the same
    // account, or cannot be read.
    let shared_with_voter = config_with("quotes-account-vote", &other, &third, &same, &fifth, &sixth);
    let challenger = shared_with_voter.quotes.as_ref().unwrap().challenger.as_ref().unwrap();
    assert!(account(&shared_with_voter, challenger).is_ok());
    let fourth = key("fourth.key", "45");
    let unreadable = config_with("quotes-account-vote-missing", &other, &fourth, "/no/such/vote.key", &fifth, &sixth);
    let challenger = unreadable.quotes.as_ref().unwrap().challenger.as_ref().unwrap();
    assert!(account(&unreadable, challenger).is_ok(), "the voter's key file is never read");

    // With all five senders configured, the start's check refuses the responder and the quote challenger at one
    // account, though their key files are two, and takes distinct accounts.
    let copy = key("copy.key", "42");
    let shared = config_with("quotes-apart-shared", &other, &third, &fifth, &fourth, &copy);
    let refusal = format!("{:#}", crate::watch::availability::apart(&shared).unwrap_err());
    assert!(refusal.contains("[quotes.challenger] names the account [availability.responder] sends from"), "{refusal}");
    let distinct = config_with("quotes-apart-distinct", &other, &third, &fifth, &fourth, &sixth);
    crate::watch::availability::apart(&distinct).unwrap();
}
