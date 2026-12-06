//! A `[standby]` names the operator's ML-DSA key, or, for the alpha deployment alone, follows by ECDSA
//! alone, and never both.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

#[test]
fn a_standby_names_the_operators_ml_dsa_key_or_the_alpha_and_not_both() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let standby = |lines: &str| {
        let section = format!(
            "\n[standby]\noperator = 'https://api.operator.example'\n\
             enclave = '0x0000000000000000000000000000000000000001'\n{lines}"
        );
        let cfg: NodeConfig = toml::from_str(&format!("{dev}{section}")).unwrap();
        cfg.validate().map(|()| cfg.standby.unwrap())
    };
    let id = format!("pq_key_id = '0x{}'\n", "01".repeat(32));
    let named = standby(&id).unwrap();
    assert_eq!((named.pq_key_id.map(|id| id.0), named.alpha_classical), (Some([1; 32]), false));
    assert!(standby("alpha_classical = true\n").unwrap().pq_key_id.is_none());
    for refused in ["", "alpha_classical = false\n", &format!("{id}alpha_classical = true\n")] {
        let err = standby(refused).unwrap_err();
        assert!(format!("{err:#}").contains("[standby] names the operator's ML-DSA key"), "{refused}: {err:#}");
    }
}
