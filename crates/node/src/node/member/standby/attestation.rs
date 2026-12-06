//! The attestation of a member's standby key that its member link serves, from which the operator in effect
//! takes the key's ML-DSA-65 half: quoted afresh, with fresh vendor collateral, at each turn boundary the
//! member follows past and from a day before the collateral's revocation list lapses, past which a verifier
//! refuses the quote, so each turn's operator is served one that verifies. A failed quote keeps the one held
//! and is tried again at the member's next call.

use std::time::Duration;

use engine_core::types::Millis;
use tracing::warn;

use super::Standby;
use crate::handover::evidence::Quoting;
use crate::seed_relay::schedule::next_boundary;
use crate::standby_key::vouch::{VouchRequest, request};
use crate::tee::Attestor;

/// How long before the served collateral's revocation list lapses the member quotes afresh.
const LAPSE_MARGIN: Duration = Duration::from_secs(24 * 60 * 60);

/// When the served attestation was quoted and when its collateral's revocation list lapses, in Unix seconds:
/// `None` for a quote with no collateral, a mock one, or a list that names no `nextUpdate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Served {
    quoted: u64,
    lapses: Option<i64>,
}

impl Standby {
    /// Quotes the standby key's attestation afresh at `reached`, trusted time's lower bound, once
    /// `refresh_due`, for the member link to serve.
    pub(super) async fn refresh_attestation(
        &mut self,
        quoting: &Quoting<'_>,
        attestor: &dyn Attestor,
        reached: Millis,
    ) {
        if !refresh_due(self.served, u64::try_from(reached / 1000).unwrap_or(0)) {
            return;
        }
        match request(quoting, attestor, &self.keys, &self.domain, self.candidate, reached).await {
            Ok(request) => self.serve(&request, reached),
            Err(e) => {
                warn!("quoting the standby key's attestation failed, so the member serves the one it holds: {e:#}")
            }
        }
    }

    /// Serves `request`, quoted at `reached`, on the member link. A collateral whose revocation list does not
    /// parse is served as lapsed, so the next call quotes afresh.
    pub(super) fn serve(&mut self, request: &VouchRequest, reached: Millis) {
        let lapses = request.evidence.lapses_at().unwrap_or_else(|e| {
            warn!("reading when the quote's collateral lapses failed, so it is quoted again: {e:#}");
            Some(i64::MIN)
        });
        self.served = Some(Served { quoted: u64::try_from(reached / 1000).unwrap_or(0), lapses });
        self.copy.attested(request);
    }
}

/// Whether the member quotes its standby key's attestation afresh at `now`, Unix seconds: while it serves none,
/// once a turn boundary has passed since it quoted the one it serves, and from `LAPSE_MARGIN` before that one's
/// collateral lapses.
pub(super) fn refresh_due(served: Option<Served>, now: u64) -> bool {
    let Some(Served { quoted, lapses }) = served else { return true };
    let margin = i64::try_from(LAPSE_MARGIN.as_secs()).unwrap_or(i64::MAX);
    let lapsing = lapses.is_some_and(|lapses| i64::try_from(now).unwrap_or(i64::MAX).saturating_add(margin) >= lapses);
    now >= next_boundary(quoted) || lapsing
}

#[cfg(test)]
mod tests;
