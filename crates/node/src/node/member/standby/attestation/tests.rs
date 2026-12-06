//! When a member quotes its standby key's attestation afresh, and why: a quote its operator verifies stops
//! verifying once the collateral's revocation list lapses.

use super::*;
use crate::config::TeeProvider;
use crate::handover::evidence::{Evidence, verify};
use crate::seed_relay::schedule::next_boundary;
use engine_verify::fixtures::{
    LAUNCH_DIGEST, REPORTED_TCB, collateral_of, cpu_model, crl_signed, forged_report, pem_wrap, test_chain,
};

/// A day, in seconds.
const DAY: u64 = 24 * 60 * 60;

/// Once a turn, `LEAD` before each boundary, so the next turn's operator is served a fresh quote; never within
/// `QUIET` of a boundary, where the member may be taking its turn, nor within `RETRY_AFTER` of the last try, whether
/// or not one is served; and from a day before the collateral lapses.
#[test]
fn a_member_quotes_afresh_before_each_boundary_outside_its_quiet_window_and_a_day_before_its_collateral_lapses() {
    let boundary = next_boundary(1_800_000_000);
    let served = |quoted, lapses| Some(Served { quoted, lapses });
    let due = |served, now| refresh_due(served, None, now);
    assert!(due(None, boundary - TURN_SECS / 2), "nothing served");
    // A quote at the lead serves the boundary after it, and the next quote is due at the next boundary's lead.
    let quoted = boundary - LEAD;
    assert!(!due(served(quoted, None), quoted + RETRY_AFTER), "just quoted");
    assert!(!due(served(quoted, None), boundary + TURN_SECS - LEAD - 1), "before the next lead");
    assert!(due(served(quoted, None), boundary + TURN_SECS - LEAD), "at the next lead");
    // A quote within two leads before a boundary serves for it; one earlier is due at the lead.
    assert!(!due(served(boundary - 2 * LEAD, None), boundary - LEAD), "within two leads");
    assert!(due(served(boundary - 2 * LEAD - 1, None), boundary - LEAD), "past two leads");
    // A day-old quote, or none, waits out the quiet window either side of a boundary.
    let old = boundary - TURN_SECS;
    for now in [boundary - QUIET + 1, boundary, boundary + QUIET - 1] {
        let from = i128::from(now) - i128::from(boundary);
        assert!(!due(served(old, None), now), "quoted afresh {from}s from the boundary");
        assert!(!due(None, now), "the first quote {from}s from the boundary");
    }
    assert!(due(served(old, None), boundary + QUIET), "past the quiet window");
    // A failed try waits before the next, whether or not one is served.
    let tried = Some(boundary + QUIET);
    for served in [served(old, None), None] {
        assert!(!refresh_due(served, tried, boundary + QUIET + RETRY_AFTER - 1), "within the retry wait");
        assert!(refresh_due(served, tried, boundary + QUIET + RETRY_AFTER), "past the retry wait");
    }
    // A fresh quote whose collateral lapses within a day, and one that does not parse.
    let now = boundary + LEAD;
    let margin = i64::try_from(now + DAY).unwrap();
    assert!(!due(served(quoted, Some(margin + 1)), now), "a second before the margin");
    assert!(due(served(quoted, Some(margin)), now), "at the margin");
    assert!(due(served(quoted, Some(i64::MIN)), now), "a list that does not parse");
}

/// No quote time or try a request or the clock can hold makes the rule overflow: a quote time with no boundary
/// after it is due.
#[test]
fn the_refresh_rule_holds_at_the_clocks_extremes() {
    for quoted in [0, u64::MAX - 2 * LEAD, u64::MAX] {
        for lapses in [None, Some(i64::MIN), Some(i64::MAX)] {
            for now in [0, u64::MAX] {
                let _ = refresh_due(Some(Served { quoted, lapses }), Some(quoted), now);
                let _ = refresh_due(None, Some(u64::MAX), now);
            }
        }
    }
    assert!(stale(Served { quoted: u64::MAX, lapses: None }, 0), "a quote time past the clock's last boundary");
    assert_eq!(boundary_after(u64::MAX), None);
    assert_eq!(boundary_after(1_800_000_000), Some(next_boundary(1_800_000_000)));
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
    assert!(refresh_due(Some(Served { quoted: afresh - 1, lapses: Some(lapses) }), None, afresh));
    at(lapses - day).expect("the quote served when the member quotes afresh");
    assert!(
        Evidence::served("mock".into(), "00".into(), None).lapses_at().unwrap().is_none(),
        "a mock quote never lapses"
    );
}

mod attesting;
