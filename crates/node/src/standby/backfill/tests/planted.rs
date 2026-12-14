//! A copy holding `signer` lines a mirror's archive, or a takeover's copy, planted where no MAC of the operator's binds
//! them: each key is a candidate until a seal of its signer verifies under it, so the operator's genuine key is adopted
//! at its seal, a planted one never, and none refuses the copy or holds it up.

use super::*;
use crate::log::SignerKey;
use crate::sequencer::{Expected, Identities, replay_copy_from};
use crate::test_support::sealed_ticks;

/// A mirror's archive puts, before the operator's first `signer` entry, one of its own for the operator's signer and
/// one for a standby that has not sealed. The cold start takes the mirror's copy, pages nothing, and its replay adopts
/// the operator's genuine key at its seal and neither planted one.
#[tokio::test]
async fn a_signer_line_a_mirror_plants_is_never_adopted_and_refuses_nothing() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let operator = scratch_dir("backfill-planted-operator");
    sealed_ticks(&operator, 12).await;
    let mirror = archive_of(&operator, "backfill-planted");
    let (standby, planted) = plant(&mirror);
    let followed = followed(&serve(&operator).await, &serve(&mirror).await);
    let dir = scratch_dir("backfill-planted-copy");

    start(&followed, &dir, signers()).await.unwrap();
    assert!(named(&mut alerts, "alert").is_none(), "the planted lines refused the backfill");
    let entry = LogEntry::Signer(SignerKey::of(standby, &planted));
    assert!(log_entries(&dir).contains(&entry), "the copy followed is not the mirror's");
    adopts_the_genuine_key_alone(&dir, standby, &Identities::default());
}

/// A takeover replays its copy as `replay_copy_from` does, with no identity for the operator or expecting its key by
/// `pq_key_id`: a copy holding the planted lines replays either way, adopting the operator's genuine key at its seal
/// and neither planted one.
#[tokio::test]
async fn a_takeover_copy_with_planted_signer_lines_adopts_the_genuine_key_at_its_seal() {
    let operator = scratch_dir("takeover-planted-operator");
    sealed_ticks(&operator, 12).await;
    let copy = archive_of(&operator, "takeover-planted-copy");
    let (standby, _) = plant(&copy);
    let key_id = Expected::KeyId(EnclaveKey::test_key().pq_public_key().key_id());
    for identities in [Identities::default(), [(operator_signer(), key_id)].into()] {
        adopts_the_genuine_key_alone(&copy, standby, &identities);
    }
}

/// Puts a `signer` line for the operator's signer and one for a standby, each under a key no seal verifies under,
/// before the first `signer` entry of the first segment of the archive in `dir`, relisting it as a mirror serving its
/// own manifest does. Returns the standby and the planted key.
fn plant(dir: &Path) -> (AccountId, engine_wire::PqPublicKey) {
    let (standby, planted) = (AccountId([0x5a; 20]), EnclaveKey::generate().pq_public_key().clone());
    let file = format!("{:020}.jsonl", 0);
    let bytes = std::fs::read(dir.join(&file)).unwrap();
    let mut lines: Vec<Vec<u8>> = bytes.split_inclusive(|byte| *byte == b'\n').map(<[u8]>::to_vec).collect();
    let signer_entry = |line: &Vec<u8>| matches!(serde_json::from_slice(line), Ok(LogEntry::Signer(_)));
    let at = lines.iter().position(signer_entry).expect("the operator's signer entry in the first segment");
    assert!(at > 0, "a signer entry after the segment's first command");
    for signer in [standby, operator_signer()] {
        let line = serde_json::to_vec(&LogEntry::Signer(SignerKey::of(signer, &planted))).unwrap();
        lines.insert(at, [line, b"\n".to_vec()].concat());
    }
    let bytes = lines.concat();
    std::fs::write(dir.join(&file), &bytes).unwrap();
    let text: String = Manifest::load(dir)
        .unwrap()
        .segments
        .iter()
        .cloned()
        .map(|mut listed| {
            if listed.file == file {
                (listed.bytes, listed.sha256) = (bytes.len() as u64, hex::encode(Sha256::digest(&bytes)));
            }
            serde_json::to_string(&listed).unwrap() + "\n"
        })
        .collect();
    std::fs::write(dir.join(MANIFEST), text).unwrap();
    (standby, planted)
}

/// Requires the copy in `dir` to replay as a takeover replays it, under `identities`, adopting the operator's genuine
/// key and no key of `standby`'s.
fn adopts_the_genuine_key_alone(dir: &Path, standby: AccountId, identities: &Identities) {
    let replayed = replay_copy_from(None, dir, DOMAIN, signers(), (Default::default(), identities));
    let (replayed, _) = replayed.unwrap_or_else(|e| panic!("{identities:?}: the copy does not replay: {e:#}"));
    let keys = replayed.origin.cover().keys();
    let genuine = EnclaveKey::test_key().pq_public_key().clone();
    assert_eq!(keys.get(&operator_signer()), Some(&genuine), "{identities:?}: the genuine key was not adopted");
    assert!(!keys.contains_key(&standby), "{identities:?}: a planted key was adopted");
}

/// The test sequencer's enclave, the operator's signer.
fn operator_signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}
