//! Startup refuses a sub-account factory the chain does not hold as the config names it, and one it cannot read,
//! with a Critical alert for each, before anything is written; a factory that agrees lets it go on.

use engine_core::sub_accounts::SubAccountFactory;
use engine_core::types::AccountId;

use crate::custody::sub_accounts::{FactoryReading, PROBE};
use crate::node::preflight::check_factory;
use crate::test_support::capture_alerts;

/// A factory from the shared derivation vectors, whose implementation is its nonce-1 address.
fn configured() -> SubAccountFactory {
    SubAccountFactory {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().unwrap(),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().unwrap(),
    }
}

/// What the configured factory answers.
fn honest() -> FactoryReading {
    let implementation = "0xa16E02E87b7454126E5E10d957A927A7F5B5d2be".parse().unwrap();
    FactoryReading { implementation, probe: configured().address(PROBE.0, PROBE.1) }
}

#[tokio::test]
async fn startup_refuses_a_factory_that_differs_and_one_it_cannot_read() {
    let (_guard, mut alerts) = capture_alerts();
    for differs in [
        FactoryReading { implementation: AccountId([1; 20]), ..honest() },
        FactoryReading { probe: AccountId([2; 20]), ..honest() },
    ] {
        check_factory(&configured(), Ok(differs)).unwrap_err();
        let alert = alerts.try_recv().expect("a mismatch raises Critical");
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("sub_account_factory_mismatch", "ERROR"));
    }
    check_factory(&configured(), Err(anyhow::anyhow!("the providers name no final block"))).unwrap_err();
    let alert = alerts.try_recv().expect("an unread factory raises Critical");
    assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("checkpoint_startup_failed", "ERROR"));
}

#[tokio::test]
async fn a_factory_that_agrees_lets_the_start_go_on() {
    let (_guard, mut alerts) = capture_alerts();
    check_factory(&configured(), Ok(honest())).unwrap();
    assert!(alerts.try_recv().is_err(), "no alert");
}
