//! The recovery caches' pins: each an enclave's pair, its address and its ML-DSA-65 key's id.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

/// A pin with a zero PQ key id, which is no key's and would match no cache, so that every start replays the whole log, is
/// refused; one naming its key id is taken.
#[test]
fn a_snapshot_pin_names_its_ml_dsa_key_id() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let section = |id: &str| {
        format!(
            "{dev}\n[snapshots]\ndir = 'data/dev/snapshots'\nretain = 2\ninterval = '5m'\nmax_bytes = 1024\n\
             trusted_signers = [{{ address = '0x4343434343434343434343434343434343434343', pq_key_id = '{id}' }}]\n"
        )
    };
    let named = toml::from_str::<NodeConfig>(&section(&format!("0x{}", "11".repeat(32)))).unwrap();
    named.validate().expect("a pin naming its key id");
    let zero = toml::from_str::<NodeConfig>(&section(&format!("0x{}", "00".repeat(32)))).unwrap();
    let err = zero.validate().unwrap_err();
    assert!(err.to_string().contains("zero pq_key_id"), "{err:#}");
}
