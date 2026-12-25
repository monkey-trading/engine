//! The strike leg's end, once the member the liveness promotion named serves and the third member follows it: two
//! command seals the promoted member's key signs at one seq over different links prove that it signed two histories.
//! Anyone submits the proof. The vault refuses that epoch's checkpoints inside their window, retires the key, pauses
//! payments and, in the same transaction, promotes the third member, whose standby key the first epoch vouched for.
//! The struck member refuses client requests. The third member starts in process from its copy, cut back to the
//! checkpoint its promotion fixed: its notice names that rollback, every market is in its pre-open window and the order
//! it takes waits. Its first checkpoint lands over the fixed one, and its log replays across the three signing keys.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256};
use anyhow::{Context, ensure};
use engine_core::event::Event;
use engine_core::types::{AccountId, Side};
use tokio::time::{sleep, timeout};

use super::nodes::Seat;
use super::{START_BUDGET, latestSeqCall, until};
use crate::custody::tests::election_scenario::chain::Chain;
use crate::custody::tests::election_scenario::faults::strike::artefacts::{forged_seal, send, strike_call};
use crate::custody::tests::election_scenario::liveness::{checkpointSignerCall, signerEpochCall};
use crate::log::CheckpointDomain;
use crate::sequencer::replay_path_with_attested;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::tee::EnclaveKey;

/// Strikes signer epoch `epoch`, whose key the member `seats[p]` holds since the liveness promotion, and checks the
/// third member's start past the strike, `trader` ordering through it; `first` is the first epoch's key, A's.
/// Error cases:
/// - the strike promotes no member or another, the struck member keeps taking orders, or the third member's start,
///   rollback, first checkpoint or replay is not as the module docs say
pub(super) async fn strike_and_resume(
    chain: &Chain,
    seats: &mut [Seat],
    (p, epoch): (usize, u64),
    trader: &User,
    first: &EnclaveKey,
) -> anyhow::Result<()> {
    let vault = chain.vault;
    let q = (1..seats.len()).find(|index| *index != p).context("a third member")?;
    let (struck, next) = (seats[p].name, seats[q].name);
    let seq = chain.view(vault, latestSeqCall {}).await + 1;
    let a = forged_seal(chain, &seats[p].standby_signing, (seq, epoch), B256::repeat_byte(0xa1));
    let b = forged_seal(chain, &seats[p].standby_signing, (seq, epoch), B256::repeat_byte(0xa2));
    send(chain, chain.accounts[0], chain.dispute_fault_proof, strike_call(&a, &b, Address::ZERO)).await;
    let promoted = chain.view(vault, signerEpochCall {}).await;
    let signer = AccountId(chain.view(vault, checkpointSignerCall {}).await.into());
    ensure!(promoted == epoch + 1, "the strike promoted into epoch {promoted}, not {}", epoch + 1);
    ensure!(signer == seats[q].standby, "the strike installed {signer}, not {next}'s standby key");
    let fixed = chain.view(vault, latestSeqCall {}).await;
    let struck_at = Instant::now();
    println!(
        "PASS: the proof struck {struck}'s epoch {epoch} and promoted {next} in epoch {promoted} past seq {fixed}"
    );

    // The struck member reads the strike and refuses client requests.
    let refusing = seats[p].client(vault)?;
    until("the struck member to refuse orders", Duration::from_secs(60), seats, async || {
        let refused = refusing.order(trader, Side::Buy, "1").await.err()?;
        format!("{refused:#}").contains("503").then_some(())
    })
    .await?;
    println!("PASS: {struck} refuses client requests once its key is struck");

    // The third member starts from its copy, cut back to the checkpoint the promotion fixed: the order it takes waits.
    let resumed = seats[q].client(vault)?;
    let order = timeout(START_BUDGET, async {
        loop {
            seats[q].check()?;
            if let Ok(events) = resumed.order(trader, Side::Sell, "1").await
                && events.iter().any(|event| matches!(event, Event::OrderAccepted { .. }))
            {
                return anyhow::Ok(events);
            }
            sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .with_context(|| format!("{next} took no order within the start budget"))??;
    println!("PASS: {next}'s first order came {:.1} s after the strike", struck_at.elapsed().as_secs_f64());
    super::rollback::opened_the_windows(&resumed, next, &order).await?;
    let notice = resumed.get("/v1/notice").await?;
    let at = notice["rollback"]["checkpoint_seq"].as_u64();
    ensure!(at == Some(fixed), "{next}'s rollback resumes from {at:?}, not the fixed checkpoint at seq {fixed}");
    println!("PASS: {next}'s rollback resumes from the checkpoint its promotion fixed, seq {fixed}");

    // Its first checkpoint lands over the fixed one, and its log replays across the three signing keys.
    until("the third member's first checkpoint", Duration::from_secs(120), seats, async || {
        let latest = chain.view(vault, latestSeqCall {}).await;
        (latest > fixed).then_some(latest)
    })
    .await?;
    for seat in seats.iter_mut().filter(|seat| seat.name != "A") {
        seat.stop().await?;
    }
    let keys: BTreeSet<AccountId> = [AccountId(first.address()), seats[p].standby, signer].into();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) };
    let replayed = replay_path_with_attested(&seats[q].log_dir(), Some(domain), keys, Default::default())?;
    ensure!(replayed.checkpoint_signers.contains(&signer), "{next}'s log holds no checkpoint of its own");
    println!("PASS: {next}'s first checkpoint landed over seq {fixed}, and its log replays across the signing keys");
    Ok(())
}
