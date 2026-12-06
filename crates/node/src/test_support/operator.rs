//! The dev operator's keys, as the tests sign and deliver with them.

use std::path::Path;

use engine_core::auth::Operator;
use engine_core::types::AccountId;

use crate::admin::{HexKey, KeyEnv, Passphrase};
use crate::test_support::{DEV_CONFIG, dev_config};

/// The published passphrase of `config/dev-operator-pq.json`, which `config/test-keys.toml` gives.
const DEV_PQ_PASSPHRASE: &str = "published dev passphrase";

/// The dev operator's keys as `engine admin` reads them: the published key 0x4242…42, and the published
/// ML-DSA-65 key in `config/dev-operator-pq.json` under its published passphrase, which `config/dev.toml` names.
pub fn dev_operator_env() -> KeyEnv {
    KeyEnv {
        key_file: None,
        key: Some(HexKey(format!("0x{}", "42".repeat(32)))),
        pq_key_file: Some(Path::new(DEV_CONFIG).with_file_name("dev-operator-pq.json")),
        pq_passphrase: Some(Passphrase::new(DEV_PQ_PASSPHRASE.into())),
        pq_passphrase_file: None,
    }
}

/// The operator at `address` on the dev config's deployment, signing with ECDSA alone.
pub fn classical_operator(address: AccountId) -> Operator {
    Operator { address, pq_key_id: None, ..dev_config().operator().expect("the dev config names an operator") }
}
