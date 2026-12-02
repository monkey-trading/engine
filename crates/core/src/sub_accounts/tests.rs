use serde::Deserialize;

use super::*;

/// `crates/core/tests/fixtures/sub_accounts.json`, which `contracts/test/SubAccountVectors.t.sol` checks too.
#[derive(Deserialize)]
struct Vectors {
    clones: Vec<Clone>,
    addresses: Vec<Address>,
}

#[derive(Deserialize)]
struct Clone {
    implementation: String,
    init_code_hash: B256,
}

#[derive(Deserialize)]
struct Address {
    factory: String,
    init_code_hash: B256,
    owner: String,
    index: u64,
    address: String,
}

/// Every derivation vector the factory's tests check, computed with independent tooling, is the address the
/// engine derives, and every clone's init-code hash is the one the engine computes for its implementation.
#[test]
fn the_engine_derives_every_shared_vector() {
    let vectors: Vectors =
        serde_json::from_str(include_str!("../../tests/fixtures/sub_accounts.json")).expect("the vectors parse");
    let account = |text: &str| text.parse::<AccountId>().expect("an address");
    assert!(vectors.clones.len() >= 3 && vectors.addresses.len() >= 8, "the fixture holds the vectors");
    for clone in &vectors.clones {
        assert_eq!(
            clone_init_code_hash(account(&clone.implementation)),
            clone.init_code_hash,
            "{}",
            clone.implementation
        );
    }
    for vector in &vectors.addresses {
        let derived =
            sub_account_address(account(&vector.factory), vector.init_code_hash, account(&vector.owner), vector.index);
        assert_eq!(derived, account(&vector.address), "{} index {}", vector.owner, vector.index);
    }
    let small =
        vectors.addresses.iter().find(|vector| vector.index < u64::from(MAX_SUB_ACCOUNTS)).expect("a small index");
    let factory = SubAccountFactory { factory: account(&small.factory), init_code_hash: small.init_code_hash };
    let index = u8::try_from(small.index).expect("a small index");
    assert_eq!(factory.address(account(&small.owner), index), account(&small.address));
}
