//! Computes the digests a key signs to open or hand on a reserved defence, from the node's own terms. The trading
//! server signs a digest only when the game gives the same one, and so does `engine admin sign-take-over`.

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol;
use alloy::sol_types::{SolStruct, eip712_domain};

use crate::dispute::play::Deployment;

/// The domain `ReplayDispute.reservedDigest` hashes first.
const RESERVED_DOMAIN: &[u8] = b"engine.replay-defence.v1";

sol! {
    /// The type both halves of a pair sign to hand a reserved defence from one defender to another.
    struct TakeOver {
        address vault;
        uint256 game;
        address from;
        address to;
        uint64 lastHandOver;
    }
}

/// Returns the digest `ReplayDispute.reservedDigest` gives for `defender` in challenge `id` of `deployment`'s game:
/// keccak-256 of `engine.replay-defence.v1`, the chain id, the vault, the game, the challenge and the defender, packed.
pub(crate) fn reserved_digest(deployment: &Deployment, id: u64, defender: Address) -> B256 {
    let mut packed = Vec::with_capacity(RESERVED_DOMAIN.len() + 8 + 3 * 20 + 32);
    packed.extend_from_slice(RESERVED_DOMAIN);
    packed.extend_from_slice(&deployment.chain_id.to_be_bytes());
    packed.extend_from_slice(deployment.vault.as_slice());
    packed.extend_from_slice(deployment.game.as_slice());
    packed.extend_from_slice(&U256::from(id).to_be_bytes::<32>());
    packed.extend_from_slice(defender.as_slice());
    keccak256(packed)
}

/// Returns the EIP-712 domain separator and struct hash of the digest that `ReplayDispute.takeOverDigest` gives. The
/// digest hands the reserved defence `game` from `from` to `to`, for the game `contract` over `vault` on chain
/// `chain_id`. The struct is `TakeOver(vault, game, from, to, lastHandOver)`, under the game's domain,
/// `EngineReplayDispute` version 1. `last_hand_over` is the game's `takenOverAt(game)`, the due time of the move in
/// which the defence last changed hands.
pub(crate) fn take_over_typed_hashes(
    (chain_id, vault, contract): (u64, Address, Address),
    game: u64,
    (from, to): (Address, Address),
    last_hand_over: u64,
) -> (B256, B256) {
    let domain = eip712_domain! {
        name: "EngineReplayDispute",
        version: "1",
        chain_id: chain_id,
        verifying_contract: contract,
    };
    let typed = TakeOver { vault, game: U256::from(game), from, to, lastHandOver: last_hand_over };
    (domain.separator(), typed.eip712_hash_struct())
}

/// Returns the digest `ReplayDispute.takeOverDigest` gives to hand the reserved defence `game` of `deployment`'s game
/// from `from` to `to`: the typed digest of `take_over_typed_hashes`.
pub(crate) fn take_over_digest(
    deployment: &Deployment,
    game: u64,
    defenders: (Address, Address),
    last_hand_over: u64,
) -> B256 {
    let terms = (deployment.chain_id, deployment.vault, deployment.game);
    let (separator, struct_hash) = take_over_typed_hashes(terms, game, defenders, last_hand_over);
    crate::admin::ledger::typed_digest(separator, struct_hash)
}
