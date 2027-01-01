use std::time::Duration;

use alloy::primitives::Address;
use engine_core::eip712::recover;

use super::*;
use crate::config::ReplayDisputeSection;

/// A hand-over is signed under a config that names a replay dispute game, for a reserved defence and a new defender,
/// with both halves of the admin key pair. Without the game, the ML-DSA-65 half, a reserved defence or a defender, it
/// signs nothing. Game 0 is no challenge's, and game 5 is an open defence.
#[tokio::test]
async fn a_take_over_needs_a_game_an_ml_dsa_half_a_reserved_defence_and_a_defender() {
    let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
    let paired = AdminSigner::from_key(key.clone(), Some(crate::admin::PqKey::twin(&key)));
    let to = format!("{:#x}", Address::with_last_byte(0x0b));
    let mut cfg = crate::test_support::dev_config();
    let error = sign_for(&cfg, &paired, &args(4, &to)).await.unwrap_err().to_string();
    assert!(error.contains("names no replay dispute game"), "{error}");
    cfg.replay_dispute = Some(game());
    let error = sign_for(&cfg, &AdminSigner::from_key(key, None), &args(4, &to)).await.unwrap_err().to_string();
    assert!(error.contains("ML-DSA-65 half"), "{error}");
    for game in [0, 5] {
        let error = sign_for(&cfg, &paired, &args(game, &to)).await.unwrap_err().to_string();
        assert!(error.contains("no reserved defence"), "game {game}: {error}");
    }
    let error = sign_for(&cfg, &paired, &args(4, &format!("{:#x}", Address::ZERO))).await.unwrap_err().to_string();
    assert!(error.contains("defends nothing"), "{error}");
}

/// Both halves sign the digest the game gives for the config's deployment, the defence, both defenders and the last
/// hand-over: the ECDSA half recovers the admin key's address, and the ML-DSA-65 half verifies under its key.
#[tokio::test]
async fn both_halves_sign_the_games_digest() {
    let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
    let paired = AdminSigner::from_key(key.clone(), Some(crate::admin::PqKey::twin(&key)));
    let mut cfg = crate::test_support::dev_config();
    cfg.replay_dispute = Some(game());
    let to = Address::with_last_byte(0x0b);
    let take_over = TakeOverArgs { last_hand_over: 1_600, ..args(8, &format!("{to:#x}")) };
    let signed = sign_for(&cfg, &paired, &take_over).await.unwrap();
    let vault: Address = cfg.custody.vault.parse().unwrap();
    let terms = (cfg.custody.chain_id, vault, Address::with_last_byte(0x0a));
    let (separator, struct_hash) = take_over_typed_hashes(terms, 8, (Address::ZERO, to), 1_600);
    assert_eq!(signed.digest, crate::admin::ledger::typed_digest(separator, struct_hash));
    assert_eq!(recover(&signed.digest, &signed.ecdsa), Some(paired.address()), "the ECDSA half");
    let key_id = paired.pq_key_id().expect("the ML-DSA-65 key");
    assert!(signed.pq.verifies(key_id, signed.digest), "the ML-DSA-65 half");
}

// ── Helpers ──

/// Returns the arguments of a hand-over of `game` from an empty slot to `to`.
fn args(game: u64, to: &str) -> TakeOverArgs {
    TakeOverArgs { game, from: format!("{:#x}", Address::ZERO), to: to.to_owned(), last_hand_over: 0 }
}

/// Returns a replay dispute section naming the game at `0x…0a`.
fn game() -> ReplayDisputeSection {
    ReplayDisputeSection {
        contract: Address::with_last_byte(0x0a),
        relayer: Address::with_last_byte(0x0b),
        poll_interval: Duration::from_secs(5),
        prover: None,
        stand_in_prover_key_file: None,
    }
}
