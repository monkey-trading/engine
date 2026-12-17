//! A `[standby]` names the operator's ML-DSA key.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

#[test]
fn a_standby_names_the_operators_ml_dsa_key() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let standby = |lines: &str| -> anyhow::Result<StandbySection> {
        let section = format!(
            "\n[standby]\noperator = 'https://api.operator.example'\n\
             enclave = '0x0000000000000000000000000000000000000001'\n{lines}"
        );
        let cfg: NodeConfig = toml::from_str(&format!("{dev}{section}"))?;
        cfg.validate()?;
        Ok(cfg.standby.expect("the section parsed"))
    };
    let id = format!("pq_key_id = '0x{}'\n", "01".repeat(32));
    assert_eq!(standby(&id).unwrap().pq_key_id.0, [1; 32]);
    let unnamed = format!("{:#}", standby("").unwrap_err());
    assert!(unnamed.contains("missing field `pq_key_id`"), "{unnamed}");
}
