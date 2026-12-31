//! Asking for a vouch for the standby key: from a serving operator's own vouching, the followed
//! operator's API, or the turn's members, each vouch usable once the schedule takes its voucher.

use anyhow::Context;
use futures_util::future::BoxFuture;
use tracing::warn;

use crate::liveness::link::{Asking, Reply, Request, Tcp, describe};
use crate::node::member::standby::{Standby, VOUCH_TIMEOUT};
use crate::standby::Followed;
use crate::standby_key::chain::{StandbyChain, may_vouch};
use crate::standby_key::vouch::{StandbyRegistration, VouchReply, VouchRequest};
use crate::tee::SignerPair;

impl Standby {
    /// The first usable registration for `request`: a serving operator's own vouch, a vouch from
    /// `operator`'s API, then from each member of the turn's set but this one, passing over any whose
    /// halves do not both verify under its voucher's pair or whose voucher's pair the schedule does not
    /// take (`usable`).
    pub(super) async fn vouched(
        &self,
        request: &VouchRequest,
        operator: Option<&Followed>,
    ) -> Option<StandbyRegistration> {
        if let Some(registration) = self.vouched_by_operator(request, operator).await {
            return Some(registration);
        }
        self.vouched_by_member(request).await
    }

    /// The first usable registration for `request` from the operator alone: a serving operator's own vouch, then a
    /// vouch from `operator`'s API. A member vouches with its standby key, never with the vault's signer key, so a
    /// re-vouch under a new signer epoch asks no member (`revouch`).
    pub(super) async fn vouched_by_operator(
        &self,
        request: &VouchRequest,
        operator: Option<&Followed>,
    ) -> Option<StandbyRegistration> {
        if let Some(own) = &self.vouching {
            match own.vouch(request).await.map(|reply| self.usable(request, reply)) {
                Ok(usable) => match usable.await {
                    Ok(registration) => return Some(registration),
                    Err(e) => warn!("this operator's own vouch is unusable: {e:#}"),
                },
                Err(e) => warn!("this operator did not vouch for its standby key: {e:#}"),
            }
        }
        if let Some(operator) = operator {
            match vouch_from_api(operator, request).await.map(|reply| self.usable(request, reply)) {
                Ok(usable) => match usable.await {
                    Ok(registration) => return Some(registration),
                    Err(e) => warn!(operator = %operator.origin, "the operator's vouch is unusable: {e:#}"),
                },
                Err(e) => warn!(operator = %operator.origin, "the operator did not vouch for the standby key: {e:#}"),
            }
        }
        None
    }

    /// The first usable registration for `request` from a member of the turn's set but this one.
    async fn vouched_by_member(&self, request: &VouchRequest) -> Option<StandbyRegistration> {
        let members = self.turn_members().await.unwrap_or_default();
        let ask = Request::Vouch { request: Box::new(request.clone()) };
        for member in members.iter().filter(|member| member.candidate != self.candidate && !member.endpoint.is_empty())
        {
            match Tcp.ask(&member.endpoint, &ask).await {
                Ok(Reply::Vouch { reply }) => match self.usable(request, reply).await {
                    Ok(registration) => return Some(registration),
                    Err(e) => warn!(member = %member.candidate, "the member's vouch is unusable: {e:#}"),
                },
                Ok(other) => warn!(member = %member.candidate, "the member did not vouch: {}", describe(&other)),
                Err(e) => warn!(member = %member.candidate, "asking a member to vouch failed: {e:#}"),
            }
        }
        None
    }

    /// The registration `reply` makes for `request`, once both halves of its vouch verify under the voucher's pair
    /// and the schedule takes that pair as a voucher at the latest agreed block.
    /// Error cases:
    /// - either half of the vouch is not its voucher's, the schedule does not take the voucher's pair, or the
    ///   read fails
    async fn usable(&self, request: &VouchRequest, reply: VouchReply) -> anyhow::Result<StandbyRegistration> {
        let registration = StandbyRegistration::new(&self.domain, request, &reply)?;
        anyhow::ensure!(
            self.takes(registration.voucher).await?,
            "the schedule takes no vouch from {}'s pair",
            reply.voucher
        );
        Ok(registration)
    }

    /// Whether the schedule takes a vouch from the pair `voucher`, an address and its ML-DSA-65 key's PQ key id, at
    /// the latest agreed block (`may_vouch`).
    /// Error cases:
    /// - the read fails
    pub(super) async fn takes(&self, voucher: SignerPair) -> anyhow::Result<bool> {
        let read: BoxFuture<'_, anyhow::Result<bool>> = Box::pin(async move {
            let block = self.chain.latest().await?;
            may_vouch(&block, &self.domain, voucher).await
        });
        read.await
    }
}

/// The most bytes of a vouch reply: an address, the voucher's ML-DSA-65 public key (1,952 bytes) and signature (3,309
/// bytes) in base64 and an ECDSA signature in hex, about 7.3 KB of JSON. 64 KiB is about nine times it.
const MAX_VOUCH_BYTES: usize = 64 * 1024;
/// The most bytes of a refused vouch's text kept in an error.
const EXCERPT_BYTES: usize = 1024;

/// The start of `body` as text, at most `EXCERPT_BYTES`.
fn excerpt(body: &[u8]) -> String {
    String::from_utf8_lossy(&body[..body.len().min(EXCERPT_BYTES)]).into_owned()
}

/// `operator`'s vouch for `request` over its API.
/// Error cases:
/// - the request fails, times out, or is refused
/// - the reply is over `MAX_VOUCH_BYTES`, declared or as it streams, before any of it is read whole
async fn vouch_from_api(operator: &Followed, request: &VouchRequest) -> anyhow::Result<VouchReply> {
    let client = crate::standby::node_client(operator.danger_accept_invalid_certs, VOUCH_TIMEOUT)?;
    let url = format!("{}/v1/standby/vouch", operator.origin.trim_end_matches('/'));
    let response = tokio::time::timeout(VOUCH_TIMEOUT, client.post(&url).json(request).send())
        .await
        .context("the vouch request timed out")??;
    let status = response.status();
    let body = crate::standby::read_bounded(response, MAX_VOUCH_BYTES, "the vouch").await?;
    anyhow::ensure!(status.is_success(), "{status}: {}", excerpt(&body));
    serde_json::from_slice(&body).context("the vouch does not parse")
}

#[cfg(test)]
mod tests;
