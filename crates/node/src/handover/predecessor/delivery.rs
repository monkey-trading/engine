//! The predecessor's delivery once it has stopped: the keys sealed to the successor with this enclave's quote over
//! them, the log segments past the successor's tip, each checked against its sealed listing, or the entries past
//! that tip, and the confirmation both sides sign on both halves of the signing key.

use anyhow::{Context, anyhow, ensure};
use engine_core::types::AccountId;
use engine_wire::{Signer, verify_hybrid};
use sha2::Digest as _;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::info;

use crate::checkpoints::CheckpointChain;
use crate::handover::evidence::{self, Quoting};
use crate::handover::tail::{read_tail, send_tail};
use crate::handover::{
    Confirm, Predecessor, REPLY_TIMEOUT, Reply, confirm_digest, keys_report_data, receive, seal_keys, send, send_bytes,
    sign_confirmed,
};
use crate::log::{Manifest, SegmentInfo};
use crate::tee::keys::Head;

impl<C: CheckpointChain> Predecessor<C> {
    /// Every segment past the successor's tip, newest last: the sealed listings the drain wrote.
    /// Empty when the head already ends the successor's copy.
    /// Error cases:
    /// - the manifest cannot be read
    pub(super) fn tail_listings(&self, head: &Head, tip: Option<u64>) -> anyhow::Result<Vec<SegmentInfo>> {
        let manifest = Manifest::load(&self.log_dir)?;
        let tails: Vec<_> =
            manifest.segments.iter().filter(|listed| tip.is_none_or(|tip| listed.last_seq > tip)).cloned().collect();
        ensure!(
            tails.last().is_none_or(|listed| listed.last_seq == head.seq),
            "the log's last segment ends at seq {}, not the final seq {}",
            tails.last().map_or(0, |listed| listed.last_seq),
            head.seq
        );
        Ok(tails)
    }

    /// Reads one segment and verifies it against its sealed listing.
    /// Error cases:
    /// - the segment cannot be read, or the bytes differ from the listing
    pub(super) fn segment_bytes(&self, listed: &SegmentInfo) -> anyhow::Result<Vec<u8>> {
        let bytes =
            std::fs::read(self.log_dir.join(&listed.file)).with_context(|| format!("reading {}", listed.file))?;
        ensure!(
            bytes.len() as u64 == listed.bytes && hex::encode(sha2::Sha256::digest(&bytes)) == listed.sha256,
            "the log segment {} differs from its listing",
            listed.file
        );
        Ok(bytes)
    }

    /// Sends the keys and `head` encrypted to `public_key`, with this enclave's quote over them,
    /// the segments past the successor's tip named inside the ciphertext, and each segment's bytes
    /// behind them as one raw frame per listing — or, with `after`, the entries the log holds past
    /// that seq, listed inside the ciphertext and sent as raw frames — and waits for the successor to
    /// sign `report_data`'s confirmation with the signing key, on both halves, and acknowledges it the same way.
    /// Error cases:
    /// - the tail cannot be read (see `tail::read_tail`)
    /// - encryption, quoting, or the exchange fails, or the confirmation is missing or either half is not the
    ///   key's
    pub(super) async fn hand_over(
        &self,
        stream: &mut TcpStream,
        public_key: &[u8],
        report_data: &[u8; 64],
        head: Head,
        tails: Vec<SegmentInfo>,
        after: Option<u64>,
    ) -> anyhow::Result<()> {
        let tail = after.map(|after| read_tail(&self.log_dir, after, &head)).transpose()?;
        let tails = if tail.is_some() { Vec::new() } else { tails };
        let mut keys = self.store.keys();
        // The checkpoint this release was handed anchors only its own log, and a release before it refuses the field.
        (keys.predecessor_head, keys.handed_checkpoint) = (Some(head), None);
        keys.handover_tails = tails.clone();
        keys.handover_tail = tail.as_ref().map(|(listing, _)| listing.clone());
        // Certificates stay with the member whose hostname they name (`tee::certificates`), so one an
        // earlier release sealed with the keys does not leave with them.
        keys.certificate = None;
        let (encapped_key, ciphertext) = seal_keys(self.domain, public_key, report_data, &keys)?;
        let bound = keys_report_data(self.domain, report_data, &encapped_key, &ciphertext);
        let quoting =
            Quoting { provider: self.provider, processor: self.processor.as_deref(), kds_base: &self.kds_base };
        let evidence = evidence::produce(&quoting, self.attestor.as_ref(), &self.store.platform(), bound).await?;
        let keys =
            Reply::Keys { encapped_key: hex::encode(encapped_key), ciphertext: hex::encode(ciphertext), evidence };
        send(stream, &keys).await?;
        for listed in &tails {
            let bytes = self.segment_bytes(listed)?;
            send_bytes(stream, &bytes).await?;
            info!(file = %listed.file, "sent a log segment with the keys");
        }
        if let Some((listing, bytes)) = &tail {
            send_tail(stream, bytes).await?;
            info!(
                entries = listing.entries,
                bytes = listing.bytes,
                after = listing.after,
                "sent the tail past the successor's tip"
            );
        }
        info!("sent the keys to the successor");
        // The successor replays the whole restored log before it seals and confirms, so the wait
        // covers a replay, not one message.
        let confirm: Confirm = timeout(REPLY_TIMEOUT, receive(stream)).await.context("no confirmation in time")??;
        let key = self.store.keys().enclave_key()?;
        ensure!(AccountId(key.address()) == self.signer, "the keys no longer hold the signing key");
        let identity = Signer::hybrid(key.address(), key.pq_public_key().clone());
        let digest = confirm_digest(self.domain, report_data);
        verify_hybrid(&identity, &digest, &confirm.signature, confirm.pq_signature.as_deref())
            .map_err(|e| anyhow!("the confirmation is not the signing key's: {e}"))?;
        let acknowledged = sign_confirmed(&key, self.domain, report_data)?;
        let reply = Reply::Confirmed { signature: acknowledged.ecdsa, pq_signature: Some(acknowledged.pq) };
        send(stream, &reply).await
    }
}
