//! Asking for a vouch for the standby key: from a serving operator's own vouching, the followed
//! operator's API, or the turn's members, each vouch usable once the schedule takes its voucher.

use anyhow::Context;
use engine_core::types::AccountId;
use futures_util::future::BoxFuture;
use tracing::warn;

use crate::liveness::link::{Asking, Reply, Request, Tcp, describe};
use crate::node::member::standby::{Standby, VOUCH_TIMEOUT};
use crate::standby::Followed;
use crate::standby_key::chain::{StandbyChain, may_vouch};
use crate::standby_key::vouch::{StandbyRegistration, VouchReply, VouchRequest};

impl Standby {
    /// The first usable registration for `request`: a serving operator's own vouch, a vouch from
    /// `operator`'s API, then from each member of the turn's set but this one, passing over any that
    /// does not recover to its voucher or whose voucher the schedule does not take (`usable`).
    pub(super) async fn vouched(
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
        let voucher = (registration.voucher, registration.voucher_pq_key_id);
        anyhow::ensure!(self.takes(voucher).await?, "the schedule takes no vouch from {}'s pair", reply.voucher);
        Ok(registration)
    }

    /// Whether the schedule takes a vouch from the pair `voucher`, an address and its ML-DSA-65 key's PQ key id, at
    /// the latest agreed block (`may_vouch`).
    /// Error cases:
    /// - the read fails
    pub(super) async fn takes(&self, voucher: (AccountId, alloy::primitives::B256)) -> anyhow::Result<bool> {
        let read: BoxFuture<'_, anyhow::Result<bool>> = Box::pin(async move {
            let block = self.chain.latest().await?;
            may_vouch(&block, &self.domain, voucher).await
        });
        read.await
    }
}

/// `operator`'s vouch for `request` over its API.
/// Error cases:
/// - the request fails, times out, or is refused
async fn vouch_from_api(operator: &Followed, request: &VouchRequest) -> anyhow::Result<VouchReply> {
    let client = crate::standby::node_client(operator.danger_accept_invalid_certs, VOUCH_TIMEOUT)?;
    let url = format!("{}/v1/standby/vouch", operator.origin.trim_end_matches('/'));
    let response = tokio::time::timeout(VOUCH_TIMEOUT, client.post(&url).json(request).send())
        .await
        .context("the vouch request timed out")??;
    let status = response.status();
    let body = response.bytes().await.context("reading the vouch")?;
    anyhow::ensure!(status.is_success(), "{status}: {}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).context("the vouch does not parse")
}
