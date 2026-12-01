use super::*;

/// A factory from the shared derivation vectors, whose implementation is its nonce-1 address.
fn configured() -> SubAccountFactory {
    SubAccountFactory {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().unwrap(),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().unwrap(),
    }
}

/// The reading the configured factory gives.
fn honest() -> FactoryReading {
    let implementation = "0xa16E02E87b7454126E5E10d957A927A7F5B5d2be".parse().unwrap();
    FactoryReading { implementation, probe: configured().address(PROBE.0, PROBE.1) }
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
    let misconfigured = SubAccountFactory { init_code_hash: engine_core::eip712::B256::repeat_byte(3), ..configured() };
    assert!(honest().refusal(&misconfigured).is_some());
}
