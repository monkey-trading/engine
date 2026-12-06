//! A member with a promotable standby key: its statuses count on the ECDSA key the schedule lists, under the
//! Warning `standby_key_unattested`, until this enclave verifies the attestation of that key, as while the
//! member's vendor collateral does not answer; from then on they count only on both halves, whether or not the
//! attestation still answers, across the process's turns. A link not up at the members read is asked again with
//! its first answered status.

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

/// The member quotes its attestation afresh once a turn and before its collateral lapses. An operator
/// that verified the key keeps it for as long as the schedule lists it, checking none of the member's later
/// attestations, even one that no longer verifies; the next turn's operator verifies the one the member serves
/// then. Neither counts the member's statuses on ECDSA alone, nor raises `standby_key_unattested`, while the first
/// verification of each ends any episode an earlier process of the node left open.
#[tokio::test(start_paused = true)]
async fn a_refreshed_attestation_keeps_both_halves_across_operators_with_no_warning() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let keys = StandbyKeys::for_test(&scratch_dir("operator-refreshed"));
    let quoted = || request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, AccountId([MEMBER; 20]), TRUE_MS);
    let (first, refreshed) = (quoted().await.unwrap(), quoted().await.unwrap());
    let mut lapsed = first.clone();
    lapsed.nonce += 1;
    for (turn, served, later) in [("this", first, Some(lapsed)), ("the next", refreshed, None)] {
        let rig = verified(&keys, served, 10).await;
        assert_eq!(rig.gate.confirmed(), 10, "{turn} turn: both halves confirmed nothing");
        assert_eq!(named(&mut resolved, "standby_key_unattested").len(), 1, "{turn} turn's first verification");
        if let Some(later) = later {
            rig.members.2.lock().unwrap().insert("member:1".into(), later);
            tokio::time::sleep(MEMBERS_EVERY).await;
            settle().await;
        }
        rig.members.3.lock().unwrap().insert("member:1".into());
        rig.answer(Some(12));
        settle().await;
        assert_eq!(rig.gate.confirmed(), 10, "{turn} turn: another key's ML-DSA-65 half confirmed the log");
        rig.members.3.lock().unwrap().clear();
        rig.answer(Some(14));
        settle().await;
        assert_eq!(rig.gate.confirmed(), 14, "{turn} turn: both halves confirmed nothing");
        assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "{turn} turn raised the Warning");
        rig.task.abort();
    }
}

/// A member link that does not answer the members read's attestation question, as the outgoing operator's while
/// it reopens its standby side after a handover, raises no Warning; once it is up, its first answered status asks
/// it again, and counts only on both halves.
#[tokio::test(start_paused = true)]
async fn a_member_link_up_after_the_members_read_counts_its_first_status_on_both_halves() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let rig = Rig::spawn(14);
    let keys = StandbyKeys::for_test(&scratch_dir("operator-reopened"));
    rig.chain.set(|chain| {
        chain.members[1].2 = Address::from(keys.address().0);
        chain.release = B256::from(keys.release().id());
    });
    rig.members.0.lock().unwrap().clear();
    settle().await;
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "a link that was not up raised the Warning");
    // The link comes up serving its attestation; its first status carries another key's ML-DSA-65 half.
    let member = AccountId([MEMBER; 20]);
    let attestation = request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, member, TRUE_MS).await.unwrap();
    rig.members.2.lock().unwrap().insert("member:1".into(), attestation);
    let signing = Arc::new(keys.signing_for_test());
    rig.members.0.lock().unwrap().insert("member:1".into(), (member, signing, None));
    rig.members.3.lock().unwrap().insert("member:1".into());
    rig.answer(Some(12));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 0, "the first status counted on the ECDSA half alone");
    rig.members.3.lock().unwrap().clear();
    rig.answer(Some(14));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 14, "both halves confirmed nothing");
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "the link that came up raised the Warning");
    rig.task.abort();
}

/// A second ask of a member link's attestation that its round cuts short, during the chain reads or the ask,
/// stays pending: the member's next status asks it again, and counts on both halves.
#[tokio::test(start_paused = true)]
async fn an_attestation_check_a_round_cuts_short_is_asked_again_with_the_next_status() {
    for chain_reads in [true, false] {
        let (operator, _sequencer, rig) = Rig::built(14, 0, Arc::default());
        let keys = StandbyKeys::for_test(&scratch_dir("operator-cut-short"));
        rig.chain.set(|chain| {
            chain.members[1].2 = Address::from(keys.address().0);
            chain.release = B256::from(keys.release().id());
        });
        let candidate = AccountId([MEMBER; 20]);
        let member = crate::liveness::chain::Member {
            candidate,
            endpoint: "member:1".into(),
            standby: Some(keys.address()),
            standby_pq: None,
            admin_key: candidate,
            held: false,
        };
        // The link is not up at the members read.
        rig.members.0.lock().unwrap().clear();
        let block = crate::standby_key::chain::StandbyChain::latest(&rig.chain).await.unwrap();
        let listed = operator.attested(&block, &DOMAIN.standby, vec![member.clone()]).await;
        assert_eq!(listed[0].standby_pq, None, "a link that was not up attested");
        // It comes up, and the round ends before the check does: in its chain reads, or in the ask.
        let attestation = request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, candidate, TRUE_MS).await.unwrap();
        rig.members.2.lock().unwrap().insert("member:1".into(), attestation);
        match chain_reads {
            true => rig.chain.set(|chain| chain.latency = Duration::from_secs(2)),
            false => _ = rig.members.1.lock().unwrap().insert("member:1".into(), Duration::from_secs(2)),
        }
        let cut = tokio::time::timeout(Duration::from_secs(1), operator.status_pq(&member)).await;
        assert!(cut.is_err(), "chain reads {chain_reads}: the check was not cut short");
        rig.chain.set(|chain| chain.latency = Duration::ZERO);
        rig.members.1.lock().unwrap().clear();
        let checked = operator.status_pq(&member).await;
        assert_eq!(checked.as_ref(), Some(keys.pq_public_key()), "chain reads {chain_reads}: no second check");
    }
}

/// A key the process's rule verified in an earlier turn keeps both halves in its next, with the member's attestation
/// withheld: the turn's rule takes no status on the ECDSA half alone, and raises no Warning.
#[tokio::test(start_paused = true)]
async fn a_key_verified_in_an_earlier_turn_keeps_both_halves_in_the_next() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let keys = StandbyKeys::for_test(&scratch_dir("operator-earlier-turn"));
    let quoted = request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, AccountId([MEMBER; 20]), TRUE_MS);
    let attestation = quoted.await.unwrap();
    let kept = Arc::new(Kept::default());
    let earlier = verified_keeping(&keys, attestation, 10, kept.clone()).await;
    assert_eq!(earlier.gate.confirmed(), 10, "the earlier turn confirmed nothing");
    earlier.task.abort();
    let rig = Rig::keeping(14, 0, kept);
    rig.chain.set(|chain| {
        chain.members[1].2 = Address::from(keys.address().0);
        chain.release = B256::from(keys.release().id());
    });
    let signing = Arc::new(keys.signing_for_test());
    rig.members.0.lock().unwrap().insert("member:1".into(), (AccountId([MEMBER; 20]), signing, None));
    rig.members.3.lock().unwrap().insert("member:1".into());
    rig.answer(Some(12));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 0, "the next turn took another key's ML-DSA-65 half");
    rig.members.3.lock().unwrap().clear();
    rig.answer(Some(14));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 14, "both halves confirmed nothing");
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "a kept key raised the Warning");
    rig.task.abort();
}

/// An attestation whose quote does not verify keeps one Warning episode while the member serves it, and the fresh
/// quote the member serves next ends it.
#[tokio::test(start_paused = true)]
async fn an_attestation_that_failed_keeps_one_episode_until_the_member_serves_a_fresh_one() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let keys = StandbyKeys::for_test(&scratch_dir("operator-stale"));
    let quoted = request(&QUOTING, &MockAttestor, &keys, &DOMAIN.standby, AccountId([MEMBER; 20]), TRUE_MS);
    let fresh = quoted.await.unwrap();
    let mut lapsed = fresh.clone();
    lapsed.nonce += 1;
    let rig = verified(&keys, lapsed, 10).await;
    assert_eq!(rig.gate.confirmed(), 10, "the listed ECDSA key confirmed nothing");
    assert_eq!(named(&mut alerts, "standby_key_unattested").len(), 1);
    tokio::time::sleep(MEMBERS_EVERY).await;
    settle().await;
    assert!(named(&mut alerts, "standby_key_unattested").is_empty(), "the Warning repeated within its episode");
    assert!(named(&mut resolved, "standby_key_unattested").is_empty(), "the same quote verified on a second look");
    rig.members.2.lock().unwrap().insert("member:1".into(), fresh);
    tokio::time::sleep(MEMBERS_EVERY).await;
    settle().await;
    assert_eq!(named(&mut resolved, "standby_key_unattested").len(), 1, "the fresh quote ended the episode");
    rig.members.3.lock().unwrap().insert("member:1".into());
    rig.answer(Some(12));
    settle().await;
    assert_eq!(rig.gate.confirmed(), 10, "another key's ML-DSA-65 half confirmed the log");
    rig.task.abort();
}

/// A rule over a chain listing `keys` as the other member's promotable standby key, whose link serves
/// `attestation`: the rule has read the members, and the member answered a copy durable through `answered`.
async fn verified(keys: &StandbyKeys, attestation: crate::standby_key::vouch::VouchRequest, answered: u64) -> Rig {
    verified_keeping(keys, attestation, answered, Arc::default()).await
}

/// `verified`, the rule keeping the standby keys of `kept`.
async fn verified_keeping(
    keys: &StandbyKeys,
    attestation: crate::standby_key::vouch::VouchRequest,
    answered: u64,
    kept: Arc<Kept>,
) -> Rig {
    let rig = Rig::keeping(14, 0, kept);
    rig.chain.set(|chain| {
        chain.members[1].2 = Address::from(keys.address().0);
        chain.release = B256::from(keys.release().id());
    });
    let signing = Arc::new(keys.signing_for_test());
    rig.members.0.lock().unwrap().insert("member:1".into(), (AccountId([MEMBER; 20]), signing, None));
    rig.members.2.lock().unwrap().insert("member:1".into(), attestation);
    rig.answer(Some(answered));
    settle().await;
    rig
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
