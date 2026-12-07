//! The off-chain check of a posted log head's ML-DSA half. `LogHeads` verifies the ML-DSA half only of a head that
//! binds an epoch, latches an assignment or moves what the key holder is read from; every other head lands on its
//! ECDSA half, which binds the ML-DSA half its post carried (`hybrid`). Before the node acts on a posted head, by
//! freezing on it or refusing to start below it, it verifies that half under the signer epoch's PQ key: the half is
//! read from the post's transaction (`Quorum::posted_half`) by the keccak-256 `LogHeads` stored, and checked over
//! the digest stored beside it (`pqCommitments`), both read through the custody quorum. A head whose half fails had
//! its ECDSA half forged: the node never acts on it, and raises Critical `log_head_pq_invalid`.

use alloy::primitives::{Address, B256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context as _, ensure};
use engine_wire::PqPublicKey;
use tracing::{error, info, warn};

use super::{Head, HeadsChain};
use crate::custody::PostedHalf;
use crate::standby_key::chain::AgreedBlock;

// `LogHeads`' and the vault's reads, as `contracts/src/` declares them.
sol! {
    function heads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
    function verifiedHeads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
    function pqCommitments(uint64 epoch) external view returns (bytes32 digest, bytes32 pqHash);
    function verifyHead(uint64 epoch, bytes pqSignature) external;
    function signerPqAtEpoch(uint64 epoch) external view returns (bytes32);
}

/// What the check found of a posted head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The epoch's signer signed it: its ML-DSA half verifies under the epoch's PQ key, or the epoch holds none and
    /// checks ECDSA alone (#1602).
    Signed,
    /// Its ML-DSA half does not verify, or its post carried no ML-DSA-65 signature, and why: its ECDSA half was
    /// forged.
    Forged(String),
}

/// The verdict on `head`, the newest head `contract` holds for signer epoch `epoch` at `block`, under `key`, the PQ
/// key the checker holds for the epoch's signer, if any. Every read is at `block`.
/// Error cases:
/// - a read fails or does not decode, the head is not the epoch's newest at `block`, the vault names a PQ key for the
///   epoch and the checker holds none or another, or no provider shows the post's half (`Quorum::posted_half`)
pub(crate) async fn verdict(
    block: &impl AgreedBlock,
    (contract, vault): (Address, Address),
    (epoch, head): (u64, Head),
    key: Option<&PqPublicKey>,
) -> anyhow::Result<Verdict> {
    let key_id = block.call("signer_pq_at_epoch", vault, signerPqAtEpochCall { epoch }.abi_encode().into()).await?;
    let key_id = signerPqAtEpochCall::abi_decode_returns(&key_id).context("decoding the epoch's PQ key id")?;
    // An epoch a promotion began holds no PQ key and checks ECDSA alone (#1602).
    if key_id == B256::ZERO {
        return Ok(Verdict::Signed);
    }
    let key = key.with_context(|| format!("no ML-DSA key is held for signer epoch {epoch}'s signer"))?;
    ensure!(key_id.0 == key.key_id(), "the vault names another ML-DSA key for signer epoch {epoch} than {key:?}");
    let held = block.call("log_head_posted_at", contract, headsCall { epoch }.abi_encode().into()).await?;
    let held = headsCall::abi_decode_returns(&held).context("decoding the epoch's posted head")?;
    ensure!(
        (held.seq, held.link) == (head.seq, head.link),
        "signer epoch {epoch}'s posted head is no longer seq {}",
        head.seq
    );
    let commitment = block.call("log_head_pq", contract, pqCommitmentsCall { epoch }.abi_encode().into()).await?;
    let commitment = pqCommitmentsCall::abi_decode_returns(&commitment).context("decoding the head's ML-DSA hash")?;
    let half = block.posted_half(contract, (epoch, head.seq), held.postedAt, commitment.pqHash).await?;
    Ok(match half {
        PostedHalf::Malformed => Verdict::Forged("its post carried no ML-DSA-65 signature".into()),
        PostedHalf::Found(half) => {
            let half = engine_wire::encode_pq_signature(&half);
            match engine_wire::verify_pq(key, &commitment.digest.0, &half) {
                Ok(()) => Verdict::Signed,
                Err(e) => Verdict::Forged(format!("its ML-DSA half does not verify under the epoch's key: {e}")),
            }
        }
    })
}

/// The head a start binds its log to (`rpc::startup_heads`): `newest`, the newest head signer epoch `.0` holds over
/// the starting key's log at `block`, when its signer signed it (`verdict`, under `key`). A forged one is never acted
/// on, so no start is refused on it: it raises Critical `log_head_pq_invalid`, and the epoch's verified head, whose
/// ML-DSA half `LogHeads` checked, stands in its place, or none while the epoch holds none.
/// Error cases:
/// - as `verdict`, or the verified head's read fails or does not decode
pub(crate) async fn start_check(
    block: &impl AgreedBlock,
    (contract, vault): (Address, Address),
    newest: Option<(u64, Head)>,
    key: Option<&PqPublicKey>,
) -> anyhow::Result<Option<(u64, Head)>> {
    let Some((epoch, head)) = newest else { return Ok(None) };
    let why = match verdict(block, (contract, vault), (epoch, head), key).await? {
        Verdict::Signed => return Ok(newest),
        Verdict::Forged(why) => why,
    };
    let verified = block.call("verified_log_head", contract, verifiedHeadsCall { epoch }.abi_encode().into()).await?;
    let verified = verifiedHeadsCall::abi_decode_returns(&verified).context("decoding the epoch's verified head")?;
    let standing = (verified.seq > 0).then_some((epoch, Head { seq: verified.seq, link: verified.link }));
    error!(
        alert = "log_head_pq_invalid",
        epoch,
        seq = head.seq,
        link = %head.link,
        "the on-chain log head at seq {} carries an ML-DSA half that is not the signer's ({why}): its ECDSA half was \
         forged; the start checks the log against the epoch's verified head, at seq {}, instead",
        head.seq,
        verified.seq
    );
    Ok(standing)
}

/// The poster's head checks: the forged head it last raised `log_head_pq_invalid` for, and whether a check's read
/// failed, which the poster's read episode carries.
#[derive(Debug, Default)]
pub(super) struct Checks {
    forged: Option<(u64, Head)>,
}

impl Checks {
    /// Whether the poster freezes on `posted`, signer epoch `epoch`'s on-chain head, which runs ahead of its log or
    /// names another prefix at a seq it holds: only when `key` signed it. A forged head raises Critical
    /// `log_head_pq_invalid`, once while it stands, and a head the check could not read raises `log_head_read_failed`
    /// in the poster's read episode (`read_failed`); neither freezes. A head found forged stays so while it stands, with
    /// no read again; one the check could not read is checked again at the next read.
    pub(super) async fn freezes_on(
        &mut self,
        chain: &impl HeadsChain,
        key: &PqPublicKey,
        (epoch, posted): (u64, Head),
        read_failed: &mut bool,
    ) -> bool {
        if self.forged == Some((epoch, posted)) {
            return false;
        }
        match chain.verdict(epoch, posted, Some(key)).await {
            Ok(Verdict::Signed) => true,
            Ok(Verdict::Forged(why)) => {
                self.forged = Some((epoch, posted));
                error!(
                    alert = "log_head_pq_invalid",
                    epoch,
                    seq = posted.seq,
                    link = %posted.link,
                    "the on-chain log head at seq {} carries an ML-DSA half that is not this enclave's ({why}): its \
                     ECDSA half was forged; acting on nothing it says",
                    posted.seq
                );
                false
            }
            Err(cause) => {
                *read_failed = true;
                warn!(alert = "log_head_read_failed", "checking the posted log head's ML-DSA half failed: {cause:#}");
                false
            }
        }
    }

    /// Ends the `log_head_pq_invalid` episode once signer epoch `epoch`'s on-chain head is no longer the forged one.
    pub(super) fn read(&mut self, epoch: u64, on_chain: Option<Head>) {
        if let Some((forged_epoch, forged)) = self.forged
            && (forged_epoch, Some(forged)) != (epoch, on_chain)
        {
            self.forged = None;
            info!(
                alert_resolved = "log_head_pq_invalid",
                epoch = forged_epoch,
                seq = forged.seq,
                link = %forged.link,
                "the forged log head is no longer the epoch's posted head"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{U256, keccak256};

    use super::*;
    use crate::liveness::fake::{ChainState, FakeChain, LOG_HEADS, VAULT};
    use crate::standby_key::chain::StandbyChain as _;
    use crate::tee::EnclaveKey;

    const DIGEST: [u8; 32] = [0x6d; 32];

    /// The fake chain's head at `seq`: its link is its seq's word.
    fn head(seq: u64) -> Head {
        Head { seq, link: B256::from(U256::from(seq)) }
    }

    /// The verdict a start takes on epoch 1's newest head, when the post's half is `half` and the epoch's verified
    /// head is at `verified`, under the test key's id or none.
    async fn checked(half: Vec<u8>, verified: u64, id: bool) -> anyhow::Result<Option<(u64, Head)>> {
        let key = EnclaveKey::test_key();
        let id = if id { B256::from(key.pq_public_key().key_id()) } else { B256::ZERO };
        let pq = (id, B256::from(DIGEST), keccak256(&half), Some(half));
        let state = ChainState { epoch: 1, head: (4, 1_000, 900), pq, verified: (verified, 0), ..Default::default() };
        let chain = std::sync::Arc::new(FakeChain::new(state));
        let block = chain.latest().await?;
        start_check(&block, (LOG_HEADS, VAULT), Some((1, head(4))), Some(key.pq_public_key())).await
    }

    fn signed_half() -> Vec<u8> {
        super::super::pq_bytes(&EnclaveKey::test_key().sign_pq(DIGEST).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_start_binds_to_the_newest_head_when_its_signer_signed_it() {
        assert_eq!(checked(signed_half(), 2, true).await.unwrap(), Some((1, head(4))));
        // An epoch with no ML-DSA key checks ECDSA alone (#1602).
        assert_eq!(checked(vec![0x5a; 3309], 2, false).await.unwrap(), Some((1, head(4))));
    }

    /// A forged newest head refuses no start: the epoch's verified head stands in its place, or none, and Critical
    /// `log_head_pq_invalid` names the forged head.
    #[tokio::test]
    async fn a_forged_newest_head_gives_way_to_the_epochs_verified_head() {
        let (_guard, mut router) = crate::alerts::capture_until_dropped();
        assert_eq!(checked(vec![0x5a; 3309], 2, true).await.unwrap(), Some((1, head(2))));
        assert_eq!(checked(vec![0x5a; 3309], 0, true).await.unwrap(), None);
        let raised = router.take().iter().filter(|line| line.name == "log_head_pq_invalid").count();
        assert_eq!(raised, 2);
    }

    #[tokio::test]
    async fn a_start_holding_no_key_for_an_epoch_that_names_one_reads_again() {
        let key = EnclaveKey::test_key();
        let pq = (B256::from(key.pq_public_key().key_id()), B256::from(DIGEST), B256::ZERO, Some(signed_half()));
        let state = ChainState { epoch: 1, head: (4, 1_000, 900), pq, ..Default::default() };
        let chain = std::sync::Arc::new(FakeChain::new(state));
        let block = chain.latest().await.unwrap();
        let refused = start_check(&block, (LOG_HEADS, VAULT), Some((1, head(4))), None).await.unwrap_err();
        assert!(format!("{refused:#}").contains("no ML-DSA key is held"), "{refused:#}");
    }
}
