//! The `engine admin sign-take-over` command. It signs, with both halves of an admin key pair, the hand-over of a
//! reserved defence to a new defender (`ReplayDispute.takeOver`), on the replay dispute game the config names.
//!
//! The member a checkpoint identifies, whose self-bond a strike slashes, signs it to defend its own checkpoint. It does
//! so when the signing key has moved on to a member that does not defend it. The game takes a hand-over only from a
//! defender that has left a move unmade for half the move's time. For an empty slot, it takes one once half the first
//! move's time has passed.
//!
//! The EIP-712 digest covers the vault, the reserved defence's game, both defenders and the defence's last hand-over.
//! An empty slot's defender is zero. The ECDSA half signs from a key file or a Ledger, and the ML-DSA-65 half from its
//! passphrase-encrypted file. The command prints what `takeOver` takes, and any account may send it.

use alloy::primitives::{Address, B256};
use anyhow::Context;
use clap::Args;
use engine_core::eip712::Signature;
use engine_core::hybrid::PqAuth;

use crate::admin::AdminSigner;
use crate::config::NodeConfig;
use crate::dispute::contract::SLOTS;
use crate::dispute::defend::take_over_typed_hashes;

#[derive(Args)]
pub struct TakeOverArgs {
    /// The reserved defence's game: its challenge's id times four.
    #[arg(long)]
    game: u64,
    /// The defender the game holds now: the first field of the game's `gameAt(<game>)`, or the zero address for an
    /// empty slot.
    #[arg(long)]
    from: String,
    /// The account that defends from now on and plays the game: the member's `[replay_dispute] relayer`.
    #[arg(long)]
    to: String,
    /// The due time of the move in which the defence last changed hands: the game's `takenOverAt(<game>)`, zero while
    /// it never has.
    #[arg(long, default_value_t = 0)]
    last_hand_over: u64,
}

/// A hand-over signed with both halves of an admin key pair, over its digest.
#[derive(Debug)]
pub(crate) struct Signed {
    pub digest: B256,
    pub ecdsa: Signature,
    pub pq: PqAuth,
}

/// Signs the hand-over `args` names with `signer`, which must hold an ML-DSA-65 key. It signs for `cfg`'s custody
/// chain, vault and replay dispute game. It prints the digest, the admin key and both signatures.
/// Error cases:
/// - see `sign_for`
pub(super) async fn sign(cfg: &NodeConfig, signer: &AdminSigner, args: &TakeOverArgs) -> anyhow::Result<()> {
    let signed = sign_for(cfg, signer, args).await?;
    println!("take-over digest: {}", signed.digest);
    println!("admin key: {}", Address::from(signer.address().0));
    println!("game: {}", args.game);
    println!("to: {}", args.to);
    println!("signature: 0x{}", hex::encode(signed.ecdsa));
    println!("pqSignature: 0x{}", hex::encode(signed.pq.signature.as_bytes()));
    Ok(())
}

/// Returns the hand-over `args` names, signed by `signer` for `cfg`'s deployment.
/// Error cases:
/// - the config names no replay dispute game, or its vault is not an address
/// - a defender is not an address, the game is not a reserved defence, or the new defender is zero
/// - the signer holds no ML-DSA-65 key, or cannot sign (see `AdminSigner::sign_typed`)
pub(super) async fn sign_for(cfg: &NodeConfig, signer: &AdminSigner, args: &TakeOverArgs) -> anyhow::Result<Signed> {
    let contract = cfg.replay_dispute.as_ref().context("the config names no replay dispute game ([replay_dispute])")?;
    let vault: Address = cfg.custody.vault.parse().context("custody.vault")?;
    let terms = (cfg.custody.chain_id, vault, contract.contract);
    let from: Address = args.from.parse().map_err(|e| anyhow::anyhow!("--from is not an address: {e}"))?;
    let to: Address = args.to.parse().map_err(|e| anyhow::anyhow!("--to is not an address: {e}"))?;
    // Challenge ids start at 1, so game 0 is no challenge's.
    anyhow::ensure!(
        args.game != 0 && args.game.is_multiple_of(SLOTS),
        "game {} is no reserved defence, which is its challenge's id times four",
        args.game
    );
    anyhow::ensure!(!to.is_zero(), "--to is the zero address, which defends nothing");
    signer.pq_public_key().context("a take-over needs the admin key's ML-DSA-65 half (--pq-key-file)")?;
    let (separator, struct_hash) = take_over_typed_hashes(terms, args.game, (from, to), args.last_hand_over);
    let signed = signer.sign_typed(separator, struct_hash).await?;
    let pq = signed.pq.context("the signer gave no ML-DSA-65 half")?;
    Ok(Signed { digest: crate::admin::ledger::typed_digest(separator, struct_hash), ecdsa: signed.ecdsa, pq })
}

#[cfg(test)]
mod tests;
