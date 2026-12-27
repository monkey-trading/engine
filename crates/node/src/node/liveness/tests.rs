//! The operator's wiring of the liveness rule: what a confirmed handover leaves sealed, and the rule's permission
//! bounding the history the API's v2 answers name.

use super::*;
use crate::tee::keys::KeySet;
use crate::tee::sealing::MockSealer;
use crate::test_support::{dev_config, scratch_dir};

#[test]
fn a_confirmed_handover_deletes_the_sealed_copy_it_gave_away_and_keeps_other_generations() {
    let dir = scratch_dir("liveness-forget");
    let mut cfg = dev_config();
    cfg.tee.sealing = Some(toml::from_str(&format!("dir = {:?}", dir.display().to_string())).unwrap());
    let sealer = MockSealer { launch_digest: [0x11; 48] };
    let given = KeyStore::create(&dir, &sealer, cfg.file_sha256, 4, KeySet::generate().unwrap()).unwrap();
    let kept = KeyStore::create(&dir, &sealer, cfg.file_sha256, 5, KeySet::generate().unwrap()).unwrap();
    forget(&cfg, Some(&given));
    let file = |store: &KeyStore| crate::tee::sealing::file_for(&dir, &store.release(), store.generation());
    assert!(!file(&given).exists(), "the generation handed over no longer opens on this host");
    assert!(file(&kept).exists(), "another generation's keys stay");
    assert!(KeyStore::open(&dir, &sealer, cfg.file_sha256, 4).unwrap().is_none());
    forget(&cfg, Some(&given));
}

#[test]
fn the_api_names_history_only_where_the_rule_lets_the_poster_sign() {
    let (gate, (signing, _)) = (Gate::default(), watch::channel(Signable::default()));
    let signed = watch::channel(None).1;
    let wiring = Wiring { gate, signing, signed, vault_signer: watch::channel(None).0 };
    let tip = engine_wire::Head { epoch: 2, turn: 0, position: 0, seq: 40, prefix: [0x40; 32] };
    let (_tip_tx, tip_rx) = watch::channel(Some(tip));
    let cfg = dev_config();
    let time = crate::test_support::trusted(Arc::new(crate::clock::test_clock::TestClock::default()));
    let key = Arc::new(crate::tee::EnclaveKey::test_key());
    let signing =
        Signing::new(key, cfg.custody.chain_id, cfg.custody.vault.parse().unwrap(), cfg.api.heartbeat_interval, time);
    let api = Serving { shared: Some(wiring.shares()), vouching: None }.signing(signing).with_history(tip_rx);
    assert_eq!(api.history(), None, "nothing before the rule's first read");
    wiring.signing.send_replace(Signable::Tip(None, u64::MAX));
    assert_eq!(api.history(), Some(tip));
}
