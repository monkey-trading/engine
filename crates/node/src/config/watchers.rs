//! This module reads the deployment's `[[watchers]]` list. The list identifies each watcher by its HTTPS origin and
//! the pair of keys that signs its status. `engine watch` logs that pair's address and ML-DSA-65 key id when it starts.
//! The trading server reads each listed watcher's signed status (`crate::watchers`).

use std::collections::BTreeSet;

use alloy::primitives::Address;
use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use serde::Deserialize;

/// The most watchers a deployment may list, which is 64. The node reads each listed watcher three times an interval, so
/// the limit bounds those reads. A deployment runs a few watchers, so 64 leaves ample room.
pub const MAX_WATCHERS: usize = 64;

/// One listed watcher.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatcherSection {
    /// The watcher's HTTPS origin, such as `https://watcher-a.example`. Its status is at `<url>/v1/status`.
    pub url: String,
    /// The address of the watcher's status key.
    pub address: Address,
    /// The id of the watcher's ML-DSA-65 status key, which is the key's keccak-256 hash.
    pub pq_key_id: B256,
    /// Accepts any TLS certificate from this watcher, for a development watcher whose certificate is its own. A
    /// production build rejects it.
    #[serde(default)]
    pub danger_accept_invalid_certs: bool,
}

/// Checks the watchers' list.
/// Error cases:
/// - more than `MAX_WATCHERS` watchers, or two with one URL or one address
/// - a URL that is not an origin over HTTPS, with a path, query, fragment or user, or a zero address or key id
/// - `danger_accept_invalid_certs` in a production build
pub(crate) fn validate(watchers: &[WatcherSection], production: bool) -> anyhow::Result<()> {
    ensure!(watchers.len() <= MAX_WATCHERS, "[[watchers]] lists {} watchers, more than {MAX_WATCHERS}", watchers.len());
    let (mut urls, mut addresses) = (BTreeSet::new(), BTreeSet::new());
    for watcher in watchers {
        let url = reqwest::Url::parse(&watcher.url).with_context(|| format!("watchers.url {:?}", watcher.url))?;
        ensure!(
            url.scheme() == "https"
                && url.host().is_some()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "watchers.url {:?} is not an origin like https://host",
            watcher.url
        );
        ensure!(urls.insert(url.origin().ascii_serialization()), "[[watchers]] lists {} twice", watcher.url);
        ensure!(!watcher.address.is_zero(), "the watcher at {} has the zero address", watcher.url);
        ensure!(addresses.insert(watcher.address), "[[watchers]] lists the address {} twice", watcher.address);
        ensure!(watcher.pq_key_id != B256::ZERO, "the watcher at {} has a zero pq_key_id", watcher.url);
        ensure!(
            !(production && watcher.danger_accept_invalid_certs),
            "the watcher at {} sets danger_accept_invalid_certs, which a production build rejects",
            watcher.url
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watchers(text: &str) -> Vec<WatcherSection> {
        #[derive(Deserialize)]
        struct Listed {
            watchers: Vec<WatcherSection>,
        }
        toml::from_str::<Listed>(text).unwrap().watchers
    }

    const ONE: &str = r#"
[[watchers]]
url = "https://watcher-a.example"
address = "0x1111111111111111111111111111111111111111"
pq_key_id = "0x2222222222222222222222222222222222222222222222222222222222222222"
"#;

    #[test]
    fn a_listed_watcher_names_an_https_origin_and_its_pair() {
        let listed = watchers(ONE);
        validate(&listed, true).unwrap();
        assert!(!listed[0].danger_accept_invalid_certs);
    }

    #[test]
    fn the_list_rejects_what_no_reader_could_check() {
        let refused = |text: &str, production: bool, says: &str| {
            let error = format!("{:#}", validate(&watchers(text), production).unwrap_err());
            assert!(error.contains(says), "{error}");
        };
        refused(&ONE.replace("https://", "http://"), false, "not an origin");
        refused(&ONE.replace(".example\"", ".example/v1/status\""), false, "not an origin");
        refused(&ONE.replace(".example\"", ".example#status\""), false, "not an origin");
        refused(&ONE.replace(".example\"", ".example?x=1\""), false, "not an origin");
        refused(&ONE.replace("https://", "https://user@"), false, "not an origin");
        refused(&format!("{ONE}{}", ONE.replace("0x1111", "0x3333")), false, "twice");
        refused(&format!("{ONE}{}", ONE.replace("watcher-a", "watcher-b")), false, "address");
        refused(
            &ONE.replace("0x1111111111111111111111111111111111111111", &format!("{:#x}", Address::ZERO)),
            false,
            "zero address",
        );
        refused(&ONE.replace(&"2".repeat(64), &"0".repeat(64)), false, "zero pq_key_id");
        refused(&format!("{ONE}danger_accept_invalid_certs = true\n"), true, "production");
        validate(&watchers(&format!("{ONE}danger_accept_invalid_certs = true\n")), false).unwrap();
        let many: String = (0..=MAX_WATCHERS)
            .map(|i| ONE.replace("watcher-a", &format!("watcher-{i}")).replace("0x1111", &format!("0x{i:04x}")))
            .collect();
        refused(&many, false, "more than");
    }
}
