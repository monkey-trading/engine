//! Before a promotion fixes a signer epoch's verified head, a member's liveness caller makes the epoch's newest head on
//! chain its verified head (`LogHeads.verifyHead`): the call is read first, then sent from the caller's account under
//! its send lock, as every other call of the account is, its failures in the caller's send episodes.

use futures_util::future::BoxFuture;
use tracing::{debug, warn};

use super::{Caller, Sending, heads, report};
use crate::liveness::chain::View;
use crate::liveness::fallback::Account;
use crate::standby_key::chain::StandbyChain;

impl<C: StandbyChain, S: Sending> Caller<C, S> {
    /// Whether a promotion due in `view`'s epoch goes now: once the epoch's newest head is its verified head, or the
    /// chain refused the head's half (`verify_newest`), so the verified head stands; after a read or send failure, only
    /// once the failures have lasted a heartbeat interval of chain time from the first, so that a head whose half no
    /// provider shows holds no promotion off for longer. `failing` holds the epoch and time of the first failure in a
    /// row for the promotion due now, which `run` clears on a poll that decides none; `read` is `verify_call`'s;
    /// `episodes` are the account's `liveness_caller_unfunded` and the caller's `liveness_caller_send_failed`, held under
    /// the account's send lock.
    pub(super) async fn verified_before_promotion(
        &self,
        (view, now): (&View, u64),
        failing: &mut Option<(u64, u64)>,
        read: anyhow::Result<Option<Vec<u8>>>,
        episodes: (&mut Account, &mut bool),
    ) -> bool {
        let time = view.time.max(now);
        if self.verify_newest(view.epoch, read, episodes).await {
            *failing = None;
            return true;
        }
        let since = match *failing {
            Some((epoch, since)) if epoch == view.epoch => since,
            _ => failing.insert((view.epoch, time)).1,
        };
        let waited = time.saturating_sub(since) >= view.rule.interval;
        if waited {
            warn!(
                epoch = view.epoch,
                "verifying the epoch's newest head failed for a heartbeat interval: the promotion goes on from the \
                 epoch's verified head"
            );
        }
        waited
    }

    /// The `verifyHead` call that makes signer epoch `epoch`'s newest head on chain its verified head before a promotion
    /// fixes the verified head (`heads::verify_newest`), read at the latest block before the account's send lock is
    /// taken; `None` when it is the verified head already.
    /// Error cases:
    /// - as `heads::verify_newest`
    pub(super) async fn verify_call(&self, epoch: u64) -> anyhow::Result<Option<Vec<u8>>> {
        let signed = self.copy.signed();
        let read = async {
            let block = self.chain.latest().await?;
            heads::verify_newest(&block, &self.domain, epoch, signed.as_ref()).await
        };
        let read: BoxFuture<'_, anyhow::Result<Option<Vec<u8>>>> = Box::pin(read);
        read.await
    }

    /// Sends `read`'s `verifyHead`, under the account's send lock, and says whether the newest head is settled: it is
    /// the verified one, `verifyHead` went out, or the chain's estimate refused the head's half, so the verified head
    /// stands. A read or send that failed settles nothing; a send's failure raises its episode, as the caller's other
    /// sends do (`report`).
    async fn verify_newest(
        &self,
        epoch: u64,
        read: anyhow::Result<Option<Vec<u8>>>,
        episodes: (&mut Account, &mut bool),
    ) -> bool {
        match read {
            Ok(Some(data)) => {
                let sent = self.sending.send(self.domain.log_heads, data).await;
                let settled = sent.is_ok();
                report(format_args!("verifyHead (epoch {epoch}), before the promotion"), sent, episodes);
                settled
            }
            Ok(None) => true,
            Err(e) => {
                debug!(epoch, "reading the newest head before the promotion failed: {e:#}");
                false
            }
        }
    }
}
