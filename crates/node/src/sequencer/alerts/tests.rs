use super::*;
use crate::trusted_time::tests::logs::Logs;

#[test]
fn a_benchmark_with_no_rate_raises_a_critical_alert() {
    let (logs, _guard) = Logs::capture();
    BenchmarkAlerts::default().note(&Event::BenchmarkRateMissing { benchmark: "Sofr".into(), markets: vec![11] });
    assert_eq!(logs.critical("benchmark_rate_missing"), 1);
    assert_eq!(logs.count("benchmark=\"Sofr\""), 1);
}

#[test]
fn corporate_action_failure_raises_a_critical_alert_with_its_identity() {
    let (logs, _guard) = Logs::capture();
    alert_on(&Event::CorporateActionFailed {
        id: "split-input".into(),
        market: 40,
        at: 2000,
        reason: "inexact ratio".into(),
    });
    assert_eq!(logs.critical("corporate_action_failed"), 1);
    assert_eq!(logs.count("action=\"split-input\""), 1);
}

#[test]
fn a_refused_staking_mirror_raises_a_critical_alert() {
    let (logs, _guard) = Logs::capture();
    alert_on(&Event::StakingRejected {
        account: engine_core::types::AccountId([1; 20]),
        amount: engine_core::emissions::TokenUnits(5),
        chain_ref: "0xstake:0".into(),
        reason: engine_core::event::Reject::InsufficientStake,
    });
    assert_eq!(logs.critical("staking_rejected"), 1);
    assert_eq!(logs.count("chain_ref=\"0xstake:0\""), 1);
}

#[test]
fn a_refused_registry_mirror_raises_a_critical_alert() {
    let (logs, _guard) = Logs::capture();
    alert_on(&Event::ElectionRejected { chain_ref: "0xelect:0".into(), reason: "rotation is off".into() });
    assert_eq!(logs.critical("election_rejected"), 1);
    assert_eq!(logs.count("chain_ref=\"0xelect:0\""), 1);
}

#[test]
fn a_handover_the_operators_ml_dsa_key_refuses_raises_a_warning_naming_its_key() {
    let (logs, _guard) = Logs::capture();
    let (candidate, admin_key) = (engine_core::types::AccountId([1; 20]), engine_core::types::AccountId([2; 20]));
    let reason = "it names an admin key with no ML-DSA-65 key id".to_owned();
    alert_on(&Event::ElectionRefused { epoch: 3, candidate, admin_key, reason: reason.clone() });
    alert_on(&Event::InstallationRefused { candidate, admin_key, reason: reason.clone() });
    alert_on(&Event::RotationRefused { admin_key, reason });
    for name in ["election_refused", "installation_refused", "rotation_refused"] {
        assert_eq!(logs.warnings(name), 1, "{name}");
    }
    assert_eq!(logs.count(&format!("admin_key={admin_key}")), 3);
}
