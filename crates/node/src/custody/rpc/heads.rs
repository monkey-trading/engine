//! A log head's reads: the newest posted head, and a head's posts, as an off-chain checker reads them to find the
//! ML-DSA half a post carried: the `HeadPosted` and `HeadPostedV2` logs of one head of one signer epoch, each with the
//! input of the transaction that made it, as `contracts/src/LogHeads.sol` declares the events.

use alloy::eips::BlockId;
use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::{Filter, Log, TransactionRequest};
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::Context as _;

use crate::custody::evm::{BlockRef, HeadPost, PostedHead};
use crate::custody::rpc::{VaultRpc, headsCall, signerEpochCall};

sol! {
    event HeadPosted(uint64 indexed epoch, uint64 indexed seq, bytes32 link, bytes32 pqHash);
    event HeadPostedV2(
        uint64 indexed epoch,
        uint64 indexed seq,
        bytes32 link,
        uint64 turn,
        uint16 position,
        uint8 hold,
        uint64 signedAt,
        bytes32 pqHash
    );
}

impl VaultRpc {
    /// The newest posted log head for the vault's current signer epoch, both calls in the canonical block `at`;
    /// `None` before the epoch's first post.
    /// Error cases:
    /// - a call fails or times out, or an answer does not decode
    pub(super) async fn read_log_head(&self, contract: Address, at: BlockRef) -> anyhow::Result<PostedHead> {
        let block = BlockId::hash_canonical(at.hash);
        let epoch = signerEpochCall::abi_decode_returns(
            &self.call(signerEpochCall {}.abi_encode(), block).await.context("reading the vault's signer epoch")?,
        )
        .context("decoding the vault's signer epoch")?;
        let request = TransactionRequest::default().to(contract).input(headsCall { epoch }.abi_encode().into());
        let out: Bytes = self.deadline("eth_call", self.client.request("eth_call", (request, block))).await?;
        let returned = headsCall::abi_decode_returns(&out).context("decoding the log-head contract's head")?;
        // Seq 0 is the unattested empty log: the contract initializes to it and nothing posts it.
        Ok(PostedHead { epoch, head: (returned.seq > 0).then_some((returned.seq, returned.link)) })
    }

    /// The posts of head `seq` of signer epoch `epoch` at `contract` in blocks `from..=to`, each with its event's
    /// ML-DSA hash and its transaction's input, `None` where the endpoint does not return the transaction.
    /// Error cases:
    /// - the log read or a transaction read fails or times out, or a log does not decode
    pub(super) async fn read_head_posts(
        &self,
        contract: Address,
        (epoch, seq): (u64, u64),
        from: u64,
        to: u64,
    ) -> anyhow::Result<Vec<HeadPost>> {
        let filter = Filter::new()
            .address(contract)
            .event_signature(vec![HeadPosted::SIGNATURE_HASH, HeadPostedV2::SIGNATURE_HASH])
            .topic1(B256::from(U256::from(epoch)))
            .topic2(B256::from(U256::from(seq)))
            .from_block(from)
            .to_block(to);
        let logs = self.deadline("eth_getLogs", self.client.request::<_, Vec<Log>>("eth_getLogs", (filter,))).await?;
        let mut posts = Vec::with_capacity(logs.len());
        for log in logs {
            let pq_hash = pq_hash(&log)?;
            let hash = log.transaction_hash.context("a log-head post names no transaction")?;
            let found: Option<PostTransaction> = self
                .deadline("eth_getTransactionByHash", self.client.request("eth_getTransactionByHash", (hash,)))
                .await?;
            posts.push(HeadPost { pq_hash, input: found.map(|tx| tx.input) });
        }
        Ok(posts)
    }
}

/// What a post's transaction answer is read for: its input.
#[derive(Debug, serde::Deserialize)]
struct PostTransaction {
    input: Bytes,
}

/// The ML-DSA hash a `HeadPosted` or `HeadPostedV2` log names.
/// Error cases:
/// - the log is neither, or does not decode
fn pq_hash(log: &Log) -> anyhow::Result<B256> {
    match log.topic0() {
        Some(&HeadPosted::SIGNATURE_HASH) => {
            Ok(HeadPosted::decode_log(&log.inner).context("decoding a HeadPosted log")?.pqHash)
        }
        Some(&HeadPostedV2::SIGNATURE_HASH) => {
            Ok(HeadPostedV2::decode_log(&log.inner).context("decoding a HeadPostedV2 log")?.pqHash)
        }
        _ => anyhow::bail!("a log-head post's log is neither HeadPosted nor HeadPostedV2"),
    }
}
