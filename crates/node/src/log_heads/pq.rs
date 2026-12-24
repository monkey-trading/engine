//! The off-chain check of a posted log head's ML-DSA half. `LogHeads` verifies the ML-DSA half only of a head that
//! binds an epoch, latches an assignment or moves what the key holder is read from; every other head lands on its
//! ECDSA half, which binds the ML-DSA half its post carried (`hybrid`). Before the node acts on a posted head, by
//! freezing on it or refusing to start below it, it verifies that half under the signer epoch's PQ key: the half is
//! read from the head's log, which carries it (`Quorum::posted_half`), by the keccak-256 `LogHeads` stored, and checked
//! over the digest stored beside it (`pqCommitments`), both read through the custody quorum. A head whose half fails
//! had its ECDSA half forged: the node never acts on it, and raises Critical `log_head_pq_invalid`, one episode whatever
//! signer epoch the head is in, which a read finding a head the node can stand on resolves, also after a restart or a
//! change of signer epoch.

use alloy::primitives::{Address, B256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context as _, ensure};
use engine_wire::PqPublicKey;
use tracing::{error, info, warn};

use super::{Head, HeadsChain};
use crate::standby_key::chain::AgreedBlock;

// `LogHeads`' and the vault's reads, as `contracts/src/` declares them.
sol! {
    function heads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
    function verifiedHeads(uint64 epoch) external view returns (uint64 seq, bytes32 link, uint64 signedAt, uint64 boundBlock, uint64 postedAt);
    function pqCommitments(uint64 epoch) external view returns (bytes32 digest, bytes32 pqHash);
    function verifyHead(uint64 epoch, bytes pqSignature) external;
    function signerAtEpoch(uint64 epoch) external view returns (address signer);
    function signerPqAtEpoch(uint64 epoch) external view returns (bytes32);
}

/// What the check found of a posted head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The epoch's signer signed it: its ML-DSA half verifies under the epoch's PQ key, or the vault records no key
    /// for the epoch, which a vault that installs every signer as a pair records for none, and its ECDSA half alone
    /// is checked.
    Signed,
    /// Its ML-DSA half does not verify, and why: its ECDSA half was forged.
    Forged(String),
}

/// The verdict on `head`, the newest head `contract` holds for signer epoch `epoch` at `block`, under `key`, the PQ
/// key the checker holds for the epoch's signer, if any. Every read is at `block`.
/// Error cases:
/// - a read fails or does not decode, the head is not the epoch's newest at `block`, the vault names a PQ key for the
///   epoch and the checker holds none or another, or no provider shows the head's log with its half
///   (`Quorum::posted_half`)
pub(crate) async fn verdict(
    block: &impl AgreedBlock,
    (contract, vault): (Address, Address),
    (epoch, head): (u64, Head),
    key: Option<&PqPublicKey>,
) -> anyhow::Result<Verdict> {
    let key_id = block.call("signer_pq_at_epoch", vault, signerPqAtEpochCall { epoch }.abi_encode().into()).await?;
    let key_id = signerPqAtEpochCall::abi_decode_returns(&key_id).context("decoding the epoch's PQ key id")?;
    // The vault records no key for the epoch: its pair names ECDSA alone.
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
    let half = engine_wire::encode_pq_signature(&half);
    Ok(match engine_wire::verify_pq(key, &commitment.digest.0, &half) {
        Ok(()) => Verdict::Signed,
        Err(e) => Verdict::Forged(format!("its ML-DSA half does not verify under the epoch's key: {e}")),
    })
}

/// The head a start binds its log to (`rpc::startup_heads`), read at `block`: signer epoch `epoch`'s newest head,
/// `current`, when its signer signed it (`verdict`, under `key`), else the epoch's verified head, whose ML-DSA half
/// `LogHeads` checked. While the epoch holds neither, and `signer` signs it, the same of each earlier epoch of the same
/// signer pair, newest first, back to the first another pair signed: a `setSigner` that reinstalls the pair starts an
/// empty epoch whose earlier epochs' heads still bind this log. A forged head is never acted on, so no start is refused
/// on it: it raises Critical `log_head_pq_invalid`, naming the head's epoch. With the head, whether it is `current`
/// because its signer signed it, which no fallback to a verified head is, even one naming the same seq and link.
/// Error cases:
/// - a read fails or does not decode, or as `verdict`
pub(crate) async fn start_anchor(
    block: &impl AgreedBlock,
    (contract, vault): (Address, Address),
    (signer, key): (Address, Option<&PqPublicKey>),
    (epoch, current): (u64, Option<Head>),
) -> anyhow::Result<(Option<(u64, Head)>, bool)> {
    if let Some(head) = current {
        let (anchor, signed) = epoch_anchor(block, (contract, vault), (epoch, head), key).await?;
        if anchor.is_some() {
            return Ok((anchor, signed));
        }
    }
    if epoch <= 1 {
        return Ok((None, false));
    }
    let pair = pair_at(block, vault, epoch).await?;
    if pair.0 != signer {
        return Ok((None, false));
    }
    for earlier in (1..epoch).rev() {
        if pair_at(block, vault, earlier).await? != pair {
            break;
        }
        let held = block.call("earlier_log_head", contract, headsCall { epoch: earlier }.abi_encode().into()).await?;
        let held = headsCall::abi_decode_returns(&held).context("decoding an earlier epoch's log head")?;
        // Seq 0 is the unattested empty log, as in the current epoch's read.
        if held.seq == 0 {
            continue;
        }
        let head = Head { seq: held.seq, link: held.link };
        if let (Some(anchor), _) = epoch_anchor(block, (contract, vault), (earlier, head), key).await? {
            return Ok((Some(anchor), false));
        }
    }
    Ok((None, false))
}

/// What signer epoch `epoch`'s newest head, `head`, binds a start to (`start_anchor`), and whether that is the head
/// because its signer signed it: the head, when its signer signed it, else, raising Critical `log_head_pq_invalid`, the
/// epoch's verified head, or none.
/// Error cases:
/// - a read fails or does not decode, or as `verdict`
async fn epoch_anchor(
    block: &impl AgreedBlock,
    (contract, vault): (Address, Address),
    (epoch, head): (u64, Head),
    key: Option<&PqPublicKey>,
) -> anyhow::Result<(Option<(u64, Head)>, bool)> {
    let why = match verdict(block, (contract, vault), (epoch, head), key).await? {
        Verdict::Signed => return Ok((Some((epoch, head)), true)),
        Verdict::Forged(why) => why,
    };
    let verified = block.call("verified_log_head", contract, verifiedHeadsCall { epoch }.abi_encode().into()).await?;
    let verified = verifiedHeadsCall::abi_decode_returns(&verified).context("decoding the epoch's verified head")?;
    let standing = (verified.seq > 0).then_some((epoch, Head { seq: verified.seq, link: verified.link }));
    let instead = match standing {
        Some((_, head)) => format!("the epoch's verified head, at seq {}", head.seq),
        None => "an earlier epoch's head of the same signer pair, if one holds one".to_owned(),
    };
    error!(
        alert = "log_head_pq_invalid",
        "the on-chain log head of signer epoch {epoch} at seq {} (link {}) carries an ML-DSA half that is not the \
         signer's ({why}): its ECDSA half was forged; the start checks the log against {instead}",
        head.seq,
        head.link
    );
    Ok((standing, false))
}

/// Signer epoch `epoch`'s pair as the vault records it: its address and its PQ key id.
/// Error cases:
/// - a read fails or does not decode
pub(crate) async fn pair_at(block: &impl AgreedBlock, vault: Address, epoch: u64) -> anyhow::Result<(Address, B256)> {
    let signer = block.call("signer_at_epoch", vault, signerAtEpochCall { epoch }.abi_encode().into()).await?;
    let signer = signerAtEpochCall::abi_decode_returns(&signer).context("decoding the vault's signer at an epoch")?;
    let id = block.call("signer_pq_at_epoch", vault, signerPqAtEpochCall { epoch }.abi_encode().into()).await?;
    Ok((signer, signerPqAtEpochCall::abi_decode_returns(&id).context("decoding the epoch's PQ key id")?))
}

/// The poster's head checks: the forged head it last raised `log_head_pq_invalid` for, and whether it has found a head
/// to stand on since it started, before which the alert's state is unknown.
#[derive(Debug, Default)]
pub(super) struct Checks {
    forged: Option<(u64, Head)>,
    reconciled: bool,
}

impl Checks {
    /// Whether the poster freezes on `posted`, signer epoch `epoch`'s on-chain head, which runs ahead of its log or
    /// names another prefix at a seq it holds: only when `key` signed it. A forged head raises Critical
    /// `log_head_pq_invalid`, once while it stands, and a head the check could not read raises
    /// `log_head_read_failed` in the poster's read episode (`read_failed`); neither freezes. A head found forged stays
    /// so while it stands, with no read again; one the check could not read is checked again at the next read. A check
    /// that reads, or a head already found forged, ends the read episode, as the poster skips the rest of its read on a
    /// forged head, unless the turn read failed (`turn_failed`), which only a turn read that goes through ends.
    pub(super) async fn freezes_on(
        &mut self,
        chain: &impl HeadsChain,
        key: &PqPublicKey,
        (epoch, posted): (u64, Head),
        (read_failed, turn_failed): (&mut bool, bool),
    ) -> bool {
        if self.forged == Some((epoch, posted)) {
            read_again(read_failed, turn_failed);
            return false;
        }
        match chain.verdict(epoch, posted, Some(key)).await {
            Ok(Verdict::Signed) => {
                read_again(read_failed, turn_failed);
                self.stands(epoch);
                true
            }
            Ok(Verdict::Forged(why)) => {
                read_again(read_failed, turn_failed);
                self.forged = Some((epoch, posted));
                error!(
                    alert = "log_head_pq_invalid",
                    "the on-chain log head of signer epoch {epoch} at seq {} (link {}) carries an ML-DSA half that is \
                     not this enclave's ({why}): its ECDSA half was forged; acting on nothing it says",
                    posted.seq,
                    posted.link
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
            self.reconciled = true;
            info!(
                alert_resolved = "log_head_pq_invalid",
                "the forged log head of signer epoch {forged_epoch} at seq {} is no longer the epoch's posted head",
                forged.seq
            );
        }
    }

    /// Signer epoch `epoch`'s on-chain head is one the poster stands on: one this log holds, one its signer signed, or
    /// none. The first time since a start, this ends a `log_head_pq_invalid` episode that the start's check, for this
    /// epoch or one it walked back to, or an earlier process, under any epoch, opened; one with none open is dropped.
    pub(super) fn stands(&mut self, epoch: u64) {
        if self.forged.is_none() && !std::mem::replace(&mut self.reconciled, true) {
            info!(alert_resolved = "log_head_pq_invalid", "signer epoch {epoch}'s posted log head is not forged");
        }
    }
}

/// The posted head and its check read: ends the poster's `log_head_read_failed` episode, if one is open and no turn
/// read failed (`turn_failed`).
fn read_again(read_failed: &mut bool, turn_failed: bool) {
    if !turn_failed && std::mem::take(read_failed) {
        info!(alert_resolved = "log_head_read_failed", "reading the posted log head recovered");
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
        let started =
            start_anchor(&block, (LOG_HEADS, VAULT), (Address::ZERO, Some(key.pq_public_key())), (1, Some(head(4))));
        Ok(started.await?.0)
    }

    fn signed_half() -> Vec<u8> {
        super::super::pq_bytes(&EnclaveKey::test_key().sign_pq(DIGEST).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_start_binds_to_the_newest_head_when_its_signer_signed_it() {
        assert_eq!(checked(signed_half(), 2, true).await.unwrap(), Some((1, head(4))));
        // An epoch the vault records no ML-DSA key for checks ECDSA alone.
        assert_eq!(checked(vec![0x5a; 3309], 2, false).await.unwrap(), Some((1, head(4))));
    }

    /// A forged newest head refuses no start: the epoch's verified head stands in its place, or none, and Critical
    /// `log_head_pq_invalid` names the forged head's epoch.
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
        let refused = start_anchor(&block, (LOG_HEADS, VAULT), (Address::ZERO, None), (1, Some(head(4)))).await;
        let refused = refused.unwrap_err();
        assert!(format!("{refused:#}").contains("no ML-DSA key is held"), "{refused:#}");
    }
}
