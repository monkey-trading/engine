use super::*;

/// A factory from the shared derivation vectors, whose implementation is its nonce-1 address, pinned to the
/// code the contracts in this tree compile to.
fn configured() -> SubAccountsSection {
    SubAccountsSection {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().unwrap(),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().unwrap(),
        factory_code_hash: B256::repeat_byte(0xfa),
        implementation_code_hash: B256::repeat_byte(0x1c),
    }
}

/// The reading the configured factory gives.
fn honest() -> FactoryReading {
    let implementation = "0xa16E02E87b7454126E5E10d957A927A7F5B5d2be".parse().unwrap();
    FactoryReading {
        implementation,
        probe: configured().recorded().address(PROBE.0, PROBE.1),
        factory_code_hash: configured().factory_code_hash,
        implementation_code_hash: configured().implementation_code_hash,
    }
}

#[test]
fn the_factory_read_is_the_configured_one() {
    assert_eq!(honest().refusal(&configured()), None);
}

#[test]
fn a_factory_with_another_implementation_or_derivation_is_refused() {
    let other = FactoryReading { implementation: AccountId([1; 20]), ..honest() };
    assert!(other.refusal(&configured()).is_some_and(|reason| reason.contains("init code")));
    let packed = FactoryReading { probe: AccountId([2; 20]), ..honest() };
    assert!(packed.refusal(&configured()).is_some_and(|reason| reason.contains("derives")));
    let misconfigured = SubAccountsSection { init_code_hash: B256::repeat_byte(3), ..configured() };
    assert!(honest().refusal(&misconfigured).is_some());
}

#[test]
fn a_factory_or_implementation_running_other_code_is_refused_naming_both_hashes_and_its_address() {
    let factory = FactoryReading { factory_code_hash: B256::repeat_byte(4), ..honest() };
    let reason = factory.refusal(&configured()).expect("other factory code");
    let named =
        [configured().factory.to_string(), B256::repeat_byte(4).to_string(), B256::repeat_byte(0xfa).to_string()];
    assert!(named.iter().all(|part| reason.contains(part.as_str())), "{reason}");

    let implementation = FactoryReading { implementation_code_hash: B256::repeat_byte(5), ..honest() };
    let reason = implementation.refusal(&configured()).expect("other implementation code");
    let named =
        [honest().implementation.to_string(), B256::repeat_byte(5).to_string(), B256::repeat_byte(0x1c).to_string()];
    assert!(named.iter().all(|part| reason.contains(part.as_str())), "{reason}");

    // A config pinning other code is refused against the factory it names, its derivation agreeing.
    let pinned = SubAccountsSection { implementation_code_hash: B256::repeat_byte(6), ..configured() };
    assert!(honest().refusal(&pinned).is_some_and(|reason| reason.contains("implementation")));
}
