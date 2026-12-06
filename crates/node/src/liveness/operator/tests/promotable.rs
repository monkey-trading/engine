//! A member with a promotable standby key: its statuses count on the ECDSA key the schedule lists, under the
//! Warning `standby_key_unattested`, until this enclave verifies the attestation of that key, as while the
//! member's vendor collateral does not answer; from then on they count only on both halves, whether or not the
//! attestation still answers.

use super::*;
use crate::config::TeeProvider;
use crate::handover::evidence::Quoting;
use crate::standby_key::StandbyKeys;
use crate::standby_key::vouch::request;
use crate::tee::MockAttestor;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};

const QUOTING: Quoting<'static> = Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "" };

#[tokio::test(start_paused = true)]
async fn a_promotable_member_counts_on_ecdsa_until_its_attestation_verifies_and_on_both_halves_after() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let rig = Rig::spawn(14);
    let keys = StandbyKeys::for_test(&scratch_dir("operator-promotable"));
    rig.chain.set(|chain| {
        chain.members[1].2 = Address::from(keys.address().0);
        chain.release = B256::from(keys.release().id());
    });
    let signing = Arc::new(keys.signing_for_test());
    rig.members.0.lock().unwrap().insert("member:1".into(), (AccountId([MEMBER; 20]), signing, None));
    // The member's attestation does not answer, as while its vendor collateral answers 503: its statuses count on
    // the schedule's ECDSA key, under the Warning.
    rig.answer(Some(10));
    tokio::time::sleep(MEMBERS_EVERY).await;
    settle().await;
    assert_eq!(rig.gate.confirmed(), 10, "the promotable key's ECDSA half confirmed nothing");
    let warned = named(&mut alerts, "standby_key_unattested");
    assert_eq!(warned.len(), 1, "one Warning for the episode: {warned:?}");
    assert_eq!(warned[0]["member"], AccountId([MEMBER; 20]).to_string());
    // Its ML-DSA-65 half is not checked while the operator holds no ML-DSA-65 key for it.
    rig.members.3.lock().unwrap().insert("member:1".into());
    rig.answer(Some(11));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 11, "an unchecked half refused a status on the listed key");
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "the Warning repeated within its episode");

    // The collateral arrives: the attestation verifies at the next read, and the episode ends.
    let attestation = request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, AccountId([MEMBER; 20]), TRUE_MS);
    let attestation = attestation.await.unwrap();
    rig.members.2.lock().unwrap().insert("member:1".into(), attestation);
    tokio::time::sleep(MEMBERS_EVERY).await;
    settle().await;
    let ended = named(&mut resolved, "standby_key_unattested");
    assert_eq!(ended.len(), 1, "{ended:?}");
    // From then on, both halves: another key's ML-DSA-65 half confirms nothing, even once the attestation stops
    // answering again.
    rig.answer(Some(12));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 11, "a status with another key's ML-DSA-65 half confirmed the log");
    rig.members.2.lock().unwrap().clear();
    tokio::time::sleep(MEMBERS_EVERY).await;
    settle().await;
    assert_eq!(rig.gate.confirmed(), 11, "the key went back to ECDSA alone once its attestation stopped answering");
    rig.members.3.lock().unwrap().clear();
    rig.answer(Some(13));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 13, "both halves confirmed nothing");
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "the Warning came back for a verified key");
    rig.task.abort();
}

/// The alerts, or their resolutions, named `name` that `lines` has received.
fn named(
    lines: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>,
    name: &str,
) -> Vec<crate::test_support::Alert> {
    let matches = |alert: &crate::test_support::Alert| {
        alert.get("alert").or(alert.get("alert_resolved")).is_some_and(|got| got == name)
    };
    std::iter::from_fn(|| lines.try_recv().ok()).filter(matches).collect()
}
