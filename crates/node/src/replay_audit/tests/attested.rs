//! Replays against independently attested signers, one per signer epoch.

use super::*;

#[test]
fn attested_replay_verifies_each_signer_epoch_and_refuses_the_unattested() {
    for seals in seal_modes() {
        use std::collections::BTreeSet;

        use crate::tee::EnclaveKey;

        let fixture = Fixture::new("attested-multi-signer");
        let old = AccountId(fixture.old.address());
        let both: BTreeSet<_> = [old, fixture.signer()].into_iter().collect();
        let replayed =
            crate::replay_path_with_attested(&fixture.path, Some(fixture.domain), both.clone(), seals).unwrap();
        assert_eq!(replayed.checkpoint_signers, both, "both signer epochs verify, one attestation each");
        for signers in [
            [fixture.signer()].into_iter().collect(),
            [old].into_iter().collect(),
            [AccountId(EnclaveKey::generate().address())].into_iter().collect(),
            Default::default(),
        ] {
            assert!(
                crate::replay_path_with_attested(&fixture.path, Some(fixture.domain), signers, seals).is_err(),
                "the unattested set must not verify"
            );
        }
    }
}

#[test]
fn attested_replay_refuses_a_tail_no_attested_signer_authenticated() {
    for seals in seal_modes() {
        use std::collections::BTreeSet;

        use engine_core::command::{Command, Sequenced};

        let fixture = Fixture::new("attested-tail");
        let dir = fixture.path.parent().unwrap().join("attested-tail-forged.jsonl");
        // A host-appended command after the last checkpoint, with no seal: single-signer replay
        // never accepted this; the attested path must not either.
        let mut forged = fs::read_to_string(&fixture.path).unwrap();
        let tail = crate::log::LogEntry::Command(crate::log::CommandEntry {
            sequenced: Sequenced { seq: 99, ts: 1_000, cmd: Command::Tick },
            events: Some(Vec::new()),
            seal: None,
        });
        forged.push_str(&serde_json::to_string(&tail).unwrap());
        forged.push('\n');
        fs::write(&dir, forged).unwrap();
        let both: BTreeSet<_> = [AccountId(fixture.old.address()), fixture.signer()].into_iter().collect();
        assert!(
            crate::replay_path_with_attested(&dir, Some(fixture.domain), both.clone(), seals).is_err(),
            "an unsealed tail passed the attested audit"
        );
        // Sanity: the untouched fixture still passes.
        let replayed = crate::replay_path_with_attested(&fixture.path, Some(fixture.domain), both, seals).unwrap();
        assert_eq!(replayed.checkpoint_signers.len(), 2);
    }
}

/// `--signer` takes the key of the attestation naming its enclave, and is refused, naming it, when several
/// attestations name none: the first's key would be held to another enclave's seals.
#[test]
fn a_signer_none_of_several_attestations_names_is_refused() {
    let key = |byte: u8| engine_wire::PqPublicKey::from_bytes(&[byte; engine_wire::PQ_PUBLIC_KEY_BYTES]).unwrap();
    let attested = |byte: u8| crate::VerifiedAttestation {
        release_name: "test-release".into(),
        enclave_address: AccountId([byte; 20]),
        pq_public_key: key(byte),
        encryption_key: None,
        config_name: "node.toml".into(),
        tls_public_key_sha256: [byte; 32],
    };
    let verified = [attested(1), attested(2)];
    let named = replay_signer(Some(AccountId([2; 20])), None, &verified).unwrap();
    assert_eq!(named, Some((AccountId([2; 20]), key(2))));
    let refused = replay_signer(Some(AccountId([3; 20])), None, &verified).unwrap_err();
    assert!(refused.to_string().contains(&AccountId([3; 20]).to_string()), "{refused:#}");
    // One attestation is the audit's to reconcile with `--signer` (`reconcile_signer`).
    assert!(replay_signer(Some(AccountId([3; 20])), None, &verified[..1]).is_ok());
    // With no attestation, `--signer` needs its key named.
    let unnamed = replay_signer(Some(AccountId([3; 20])), None, &[]).unwrap_err();
    assert!(unnamed.to_string().contains("--pq-key or --attestation"), "{unnamed:#}");
}
