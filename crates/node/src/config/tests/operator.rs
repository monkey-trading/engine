//! The operator a config names: its ECDSA key's address and its ML-DSA-65 key's id, on the custody deployment.

use super::*;

use crate::test_support::DEV_CONFIG as DEV;

#[test]
fn the_operator_is_its_public_keys_address_under_the_custody_chain_and_vault() {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let operator = toml::from_str::<NodeConfig>(&dev).unwrap().operator().unwrap();
    // The address of the local test key 0x4242…42, and the id of the published ML-DSA-65 key test-keys.toml lists.
    let address: AccountId = "0x17c5185167401ed00cf5f5b2fc97d9bbfdb7d025".parse().unwrap();
    let pq_key_id = Some("0x4e2d1df479ca0edc997db6dfa83b292d3a313e392931dc9b24eb3638ce119f2f".parse().unwrap());
    assert_eq!(operator, Operator { address, chain_id: 31_337, vault: AccountId([0; 20]), pq_key_id });
    let uncompressed = dev.split("public_key = \"0x04").nth(1).unwrap().split('"').next().unwrap();
    let compressed = format!("0x03{}", &uncompressed[..64]);
    let text = dev.replace(&format!("0x04{uncompressed}"), &compressed);
    assert_eq!(toml::from_str::<NodeConfig>(&text).unwrap().operator().unwrap(), operator);

    let private_key = "0x4242424242424242424242424242424242424242424242424242424242424242";
    let off_curve = format!("0x04{}", "00".repeat(64));
    for bad in [private_key, off_curve.as_str(), "operator"] {
        let text = dev.replace(&format!("0x04{uncompressed}"), bad);
        let err = toml::from_str::<NodeConfig>(&text).unwrap().validate().unwrap_err();
        assert!(err.to_string().contains("operator.public_key"), "{bad}: {err:#}");
    }
    let named = dev.split("pq_public_key = \"").nth(1).unwrap().split('"').next().unwrap();
    for bad in [&named[4..], "not base64"] {
        let text = dev.replace(named, bad);
        let err = toml::from_str::<NodeConfig>(&text).unwrap().operator().unwrap_err();
        assert!(format!("{err:#}").contains("operator.pq_public_key"), "{bad}: {err:#}");
    }
}
