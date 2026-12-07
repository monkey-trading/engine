//! An admission recovers its signer only for the deployment, key, ML-DSA-65 key and release it names, an
//! admission from before the ML-DSA-65 id pairs with no ML-DSA-65 key, and a successor sends only an admission of
//! its own standby key for its own release, each to the holder that reads it.

use super::*;

use crate::test_support::scratch_dir;

const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 42161, vault: AccountId([0x7a; 20]) };

fn signer() -> k256::ecdsa::SigningKey {
    k256::ecdsa::SigningKey::from_slice(&[0x66; 32]).unwrap()
}

/// `signer()`'s admission of `key` for `release` from before the ML-DSA-65 id, as an earlier `engine admin`
/// writes it.
fn classical(key: AccountId, release: [u8; 32]) -> Admission {
    Admission::sign_classical(&signer(), DOMAIN, key, release)
}

#[test]
fn an_admission_recovers_its_signer_only_for_its_domain_key_ml_dsa_key_and_release() {
    let (key, pq_key_id, release) = (AccountId([0x5b; 20]), [0x3c; 32], [0x2e; 32]);
    let admission = Admission::sign(&signer(), DOMAIN, (key, pq_key_id), release);
    let address = eip712::address(signer().verifying_key());
    assert_eq!(admission.signer(DOMAIN), Some(address));
    assert!(admission.names((key, pq_key_id), release), "{admission:?}");
    assert!(!admission.names((AccountId([0x5c; 20]), pq_key_id), release), "another key");
    assert!(!admission.names((key, [0x3d; 32]), release), "another ML-DSA-65 key");
    assert!(!admission.names((key, pq_key_id), [0x2f; 32]), "another release");
    let other_vault = CheckpointDomain { vault: AccountId([0x7b; 20]), ..DOMAIN };
    let moved_key = Admission { key: AccountId([0x5c; 20]), ..admission.clone() };
    let moved_pq = Admission { pq_key_id: Some(B256::repeat_byte(0x3d)), ..admission.clone() };
    let moved_release = Admission { release: B256::repeat_byte(0x2f), ..admission.clone() };
    for (what, admission, domain) in [
        ("another vault", &admission, other_vault),
        ("another key", &moved_key, DOMAIN),
        ("another ML-DSA-65 key", &moved_pq, DOMAIN),
        ("another release", &moved_release, DOMAIN),
    ] {
        assert_ne!(admission.signer(domain), Some(address), "{what}");
    }
}

/// Review 5's pairing: an admission from before the ML-DSA-65 id names no ML-DSA-65 key, and its signature is
/// no signature over any admission that names one.
#[test]
fn an_admission_from_before_the_ml_dsa_id_pairs_with_no_ml_dsa_key() {
    let (key, release) = (AccountId([0x5b; 20]), [0x2e; 32]);
    let earlier = classical(key, release);
    let address = eip712::address(signer().verifying_key());
    assert_eq!(earlier.signer(DOMAIN), Some(address), "it recovers its signer as a holder from before reads it");
    assert!(!earlier.names((key, [0x3c; 32]), release), "it names an ML-DSA-65 key");
    let paired = Admission { pq_key_id: Some(B256::repeat_byte(0x3c)), ..earlier };
    assert_ne!(paired.signer(DOMAIN), Some(address), "its signature admits the key with an ML-DSA-65 key");
}

#[test]
fn a_successor_sends_only_an_admission_of_its_own_key_for_its_own_release() {
    let dir = scratch_dir("handover-admission-requester");
    let keys = Arc::new(StandbyKeys::for_test(&dir));
    let (own, pq_key_id, release) = (keys.address(), keys.pq_public_key().key_id(), keys.release().id());
    let write =
        |admission: &Admission| std::fs::write(dir.join(ADMISSION_FILE), serde_json::to_vec(admission).unwrap());
    assert_eq!(Requester::with_admission(keys.clone(), &dir).admission, None, "no file");

    let admitted = Admission::sign(&signer(), DOMAIN, (own, pq_key_id), release);
    write(&admitted).unwrap();
    let requester = Requester::with_admission(keys.clone(), &dir);
    assert_eq!(requester.admission_in(Signatures::Hybrid), Some(admitted));
    assert_eq!(requester.admission_in(Signatures::Classical), None, "one naming the id, to a holder from before it");

    let earlier = classical(own, release);
    write(&earlier).unwrap();
    let requester = Requester::with_admission(keys.clone(), &dir);
    assert_eq!(requester.admission_in(Signatures::Classical), Some(earlier), "one from before the id, for the upgrade");
    assert_eq!(requester.admission_in(Signatures::Hybrid), None, "one from before the id, to a holder with it");

    for (what, admission) in [
        ("another key", Admission::sign(&signer(), DOMAIN, (AccountId([0x5c; 20]), pq_key_id), release)),
        ("another ML-DSA-65 key", Admission::sign(&signer(), DOMAIN, (own, [0x3d; 32]), release)),
        ("another release", Admission::sign(&signer(), DOMAIN, (own, pq_key_id), [0x2f; 32])),
    ] {
        write(&admission).unwrap();
        assert_eq!(Requester::with_admission(keys.clone(), &dir).admission, None, "{what}");
    }
    std::fs::write(dir.join(ADMISSION_FILE), br#"{"key":"0x00","release":"0x00","signature":"0x00","more":1}"#)
        .unwrap();
    assert!(Admission::read(&dir).is_err(), "a file that does not parse");
    assert_eq!(Requester::with_admission(keys, &dir).admission, None, "a file that does not parse");
}

/// A successor whose admission is not of the form its holder reads is refused as one with none, and says how the
/// key that answers for the release admits its standby key in that form.
#[test]
fn a_refusal_names_the_admission_form_the_holder_reads() {
    let dir = scratch_dir("handover-admission-refused");
    let keys = Arc::new(StandbyKeys::for_test(&dir));
    let (own, pq_key_id, release) = (keys.address(), keys.pq_public_key().key_id(), keys.release().id());
    std::fs::write(dir.join(ADMISSION_FILE), serde_json::to_vec(&classical(own, release)).unwrap()).unwrap();
    let requester = Requester::with_admission(keys, &dir);
    let cfg = crate::test_support::dev_config();
    let refused = |signatures| {
        let reason = ("keys", "no admission names it");
        format!("{:#}", super::refused(&cfg, reason, Some(&requester), signatures))
    };
    let hybrid = refused(Signatures::Hybrid);
    assert!(hybrid.contains(&format!("--pq-key-id 0x{}", hex::encode(pq_key_id))), "{hybrid}");
    assert_eq!(refused(Signatures::Classical), "the predecessor keeps its keys: no admission names it");
    let unadmitted = Requester { admission: None, ..requester };
    let classical = format!(
        "{:#}",
        super::refused(&cfg, ("keys", "no admission names it"), Some(&unadmitted), Signatures::Classical)
    );
    assert!(classical.contains("from before hybrid member messages"), "{classical}");
}
