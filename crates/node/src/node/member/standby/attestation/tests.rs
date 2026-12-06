//! When a member quotes its standby key's attestation afresh, and why: a quote its operator verifies stops
//! verifying once the collateral's revocation list lapses.

use super::*;
use crate::config::TeeProvider;
use crate::handover::evidence::{Evidence, verify};
use engine_verify::fixtures::{
    LAUNCH_DIGEST, REPORTED_TCB, collateral_of, cpu_model, crl_signed, forged_report, pem_wrap, test_chain,
};

/// A day, in seconds.
const DAY: u64 = 24 * 60 * 60;

#[test]
fn a_member_quotes_afresh_with_none_served_at_each_turn_boundary_and_a_day_before_its_collateral_lapses() {
    let quoted = 1_800_000_000;
    let boundary = next_boundary(quoted);
    let served = |lapses| Some(Served { quoted, lapses });
    assert!(refresh_due(None, quoted), "nothing served");
    assert!(!refresh_due(served(None), quoted), "just quoted");
    assert!(!refresh_due(served(None), boundary - 1), "before the boundary");
    assert!(refresh_due(served(None), boundary), "at the boundary");
    // Before the boundary, a day before the list lapses at the latest.
    let now = boundary.min(quoted + DAY) - 1;
    let margin = i64::try_from(now + DAY).unwrap();
    assert!(!refresh_due(served(Some(margin + 1)), now), "a second before the margin");
    assert!(refresh_due(served(Some(margin)), now), "at the margin");
    assert!(refresh_due(served(Some(i64::MIN)), quoted), "a list that does not parse");
}

/// A hardware quote verifies while its collateral's revocation list is current and never past its
/// `nextUpdate`, so a member serving one quote for good loses its ML-DSA-65 half at every later operator; the
/// member quotes afresh a day before then, when the quote still verifies.
#[test]
fn a_held_quote_stops_verifying_once_its_revocation_list_lapses_and_is_quoted_afresh_a_day_before() {
    let chip = [0x5a; 64];
    let chain = test_chain(chip, REPORTED_TCB);
    let report_data = [0x42; 64];
    let collateral = collateral_of(&chain, &crl_signed(&chain, &[], (2024, 1, 1), (2027, 2, 1), None));
    let evidence: Evidence = serde_json::from_value(serde_json::json!({
        "provider": "sev_guest",
        "quote": hex::encode(forged_report(&chain, LAUNCH_DIGEST, report_data, chip)),
        "collateral": String::from_utf8(collateral.to_json()).unwrap(),
    }))
    .unwrap();
    let root = pem_wrap(&collateral.root, "CERTIFICATE");
    let lapses = evidence.lapses_at().unwrap().expect("the list names its nextUpdate");
    assert_eq!(lapses, 1_801_440_000, "2027-02-01");
    let at =
        |secs: i64| verify(TeeProvider::ConfigfsTsm, &[cpu_model()], &evidence, &report_data, Some(secs), Some(&root));
    at(lapses).expect("current at its nextUpdate");
    let err = at(lapses + 1).unwrap_err();
    assert!(format!("{err:#}").contains("revocation list is expired"), "{err:#}");
    // However long since it was quoted, the member quotes afresh a day before the lapse at the latest, while the
    // quote it serves still verifies.
    let day = i64::try_from(DAY).unwrap();
    let afresh = u64::try_from(lapses - day).unwrap();
    assert!(refresh_due(Some(Served { quoted: afresh - 1, lapses: Some(lapses) }), afresh));
    at(lapses - day).expect("the quote served when the member quotes afresh");
    assert!(
        Evidence::served("mock".into(), "00".into(), None).lapses_at().unwrap().is_none(),
        "a mock quote never lapses"
    );
}
