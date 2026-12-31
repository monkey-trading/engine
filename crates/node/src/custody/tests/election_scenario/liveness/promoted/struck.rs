//! The strike leg's end, once the member the liveness promotion named serves and the third member follows it.
//!
//! The third member's node first has its standby key vouched for again under the promoted epoch. It asks the promoted
//! member's signer key for the vouch, and sends it to the schedule's check from its liveness caller. The key keeps the
//! first epoch's vouch beside the new one.
//!
//! Two command seals the promoted member's key signs at one seq over different links then prove that it signed two
//! histories. Anyone submits the proof. The vault refuses that epoch's checkpoints inside their window, retires the
//! key, pauses payments and, in the same transaction, promotes the third member. That member's standby key still holds
//! the first epoch's vouch, which no strike marked. The struck member refuses client requests. The third member starts
//! in process from its copy, cut back to the checkpoint its promotion fixed. The failed first operator's host starts it
//! again as a member, which follows the third member and confirms its log, as the third member's liveness rule needs
//! before it takes a command: its notice names the rollback, every market is in its pre-open window and the order it
//! takes waits. Its first checkpoint lands over the fixed one, and its log replays with checkpoints of the first
//! epoch's key and its own alone, the struck epoch's past the fixed checkpoint cut.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256};
use anyhow::{Context, ensure};
use engine_core::event::Event;
use engine_core::types::{AccountId, Side};
use tokio::time::{sleep, timeout};

use super::nodes::Seat;
use super::{latestSeqCall, until};
use crate::custody::tests::election_scenario::chain::Chain;
use crate::custody::tests::election_scenario::faults::strike::artefacts::{forged_seal, send, strike_call};
use crate::custody::tests::election_scenario::liveness::{checkpointSignerCall, signerEpochCall};
use crate::log::CheckpointDomain;
use crate::sequencer::replay_path_with_attested;
use crate::sequencer::withdrawal_scenario::client::{Client, User};
use crate::sequencer::withdrawal_scenario::services::Services;
use crate::tee::EnclaveKey;

alloy::sol! {
    function checkpointSignerAt(uint64 seq) external view returns (address);
    function standbyCheck() external view returns (address);
    function vouchesOf(address key) external view returns (bool root, uint64[] memory epochs);
}

/// How long the third member's node may take to have its standby key vouched for under the promoted epoch: a stint of
/// its following, a vouch from the promoted member, and the transaction.
const REVOUCH_BUDGET: Duration = Duration::from_secs(180);

/// How long the third member may take from the strike to its first order: its start from its copy, and the first
/// operator's start as a member, which follows it and confirms its log.
const STRUCK_START_BUDGET: Duration = Duration::from_secs(240);

/// How often an order goes to the struck member until it refuses one: within its per-account rate, and short beside
/// the time between its read of the strike and its read of the promotion.
const REFUSAL_POLL: Duration = Duration::from_millis(100);

/// What the struck member logs as it reads the strike, which freezes its API, or the promotion the same transaction
/// made, which ends its run and closes its API.
const READS_OF_THE_STRIKE: [&str; 2] = [
    "client requests stopped: the vault retired this node's signer",
    "the vault names another key than this enclave's: ending this run",
];

/// Strikes signer epoch `epoch`, whose key the member `seats[p]` holds since the liveness promotion, on `chain` with
/// the stand-ins `services`, and checks the third member's start past the strike, `trader` ordering through it; `first`
/// is the first epoch's key, A's.
/// Error cases:
/// - the strike promotes no member or another, the struck member keeps taking orders, or the third member's start,
///   rollback, first checkpoint or replay is not as the module docs say
pub(super) async fn strike_and_resume(
    (chain, services): (&Chain, &Services),
    seats: &mut [Seat],
    (p, epoch): (usize, u64),
    trader: &User,
    first: &EnclaveKey,
) -> anyhow::Result<()> {
    let vault = chain.vault;
    let q = (1..seats.len()).find(|index| *index != p).context("a third member")?;
    let (struck, next) = (seats[p].name, seats[q].name);
    let check = chain.view(chain.schedule.context("the schedule")?, standbyCheckCall {}).await;
    let key = Address::from(seats[q].standby.0);
    let kept = until("the third member's re-vouch", REVOUCH_BUDGET, seats, async || {
        let kept = chain.view(check, vouchesOfCall { key }).await;
        kept.epochs.contains(&epoch).then_some(kept.epochs)
    })
    .await?;
    ensure!(kept.contains(&1), "{next}'s key keeps the first epoch's vouch beside epoch {epoch}'s: {kept:?}");
    println!("PASS: {next}'s node had its standby key vouched for under epoch {epoch}, which keeps epochs {kept:?}");
    let seq = chain.view(vault, latestSeqCall {}).await + 1;
    let a = forged_seal(chain, &seats[p].standby_signing, (seq, epoch), B256::repeat_byte(0xa1));
    let b = forged_seal(chain, &seats[p].standby_signing, (seq, epoch), B256::repeat_byte(0xa2));
    let log = seats[p].log();
    let from = std::fs::metadata(&log).map_or(0, |metadata| metadata.len());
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

    // The struck member reads the strike and refuses client requests. It answers the strike's 503 only until it reads
    // the promotion and ends its run, which closes its API and can come at once, so a refused connection counts too
    // once its log shows either read.
    let refusing = seats[p].client(vault)?;
    let mut answer = String::new();
    let waited = timeout(Duration::from_secs(60), async {
        loop {
            for seat in seats.iter_mut() {
                seat.check()?;
            }
            match refusing.order(trader, Side::Buy, "1").await {
                Err(refused) if refuses_as_struck(&refused, (&log, from)) => return anyhow::Ok(()),
                Err(refused) => answer = format!("{refused:#}"),
                Ok(_) => answer = "it took the order".to_owned(),
            }
            sleep(REFUSAL_POLL).await;
        }
    })
    .await;
    waited.with_context(|| format!("waiting for the struck member to refuse orders; its last answer: {answer}"))??;
    println!("PASS: {struck} refuses client requests once its key is struck");

    // The failed first operator's host starts it again: as a member, it follows the operator in effect and confirms
    // its log, without which the promoted member's liveness rule takes no command.
    seats[0].start(services)?;

    // The third member starts from its copy, cut back to the checkpoint the promotion fixed: the order it takes waits.
    let resumed = seats[q].client(vault)?;
    let order = timeout(STRUCK_START_BUDGET, async {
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
    .with_context(|| format!("{next} took no order within {STRUCK_START_BUDGET:?} of the strike"))??;
    println!("PASS: {next}'s first order came {:.1} s after the strike", struck_at.elapsed().as_secs_f64());
    super::rollback::opened_the_windows(&resumed, next, &order).await?;
    let notice = resumed.get("/v1/notice").await?;
    let at = notice["rollback"]["checkpoint_seq"].as_u64();
    ensure!(at == Some(fixed), "{next}'s rollback resumes from {at:?}, not the fixed checkpoint at seq {fixed}");
    println!("PASS: {next}'s rollback resumes from the checkpoint its promotion fixed, seq {fixed}");

    // Its first checkpoint lands over the fixed one, and its log replays with no checkpoint the struck key signed past the
    // fixed one: the fixed checkpoint is the first epoch's here, as the strike refused the struck epoch's.
    until("the third member's first checkpoint", Duration::from_secs(120), seats, async || {
        let latest = chain.view(vault, latestSeqCall {}).await;
        (latest > fixed).then_some(latest)
    })
    .await?;
    for seat in seats.iter_mut() {
        seat.stop().await?;
    }
    let store = crate::checkpoints::store::address(AccountId(vault.into()));
    let fixed_by = chain.view(store, checkpointSignerAtCall { seq: fixed }).await;
    let keys: BTreeSet<AccountId> = [AccountId(first.address()), seats[p].standby, signer].into();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(vault.into()) };
    let replayed = replay_path_with_attested(&seats[q].log_dir(), Some(domain), keys, Default::default())?;
    let expected: BTreeSet<AccountId> = [AccountId(first.address()), AccountId(fixed_by.into()), signer].into();
    ensure!(
        replayed.checkpoint_signers == expected,
        "{next}'s log holds checkpoints of {:?}, not those up to the fixed one and its own",
        replayed.checkpoint_signers
    );
    println!("PASS: {next}'s first checkpoint landed over seq {fixed}, and its log keeps no struck checkpoint past it");
    Ok(())
}

/// Whether `refused`, the struck member's answer to an order, refuses it for the strike: the strike's 503, or a refused
/// connection once the member's log at `log`, from byte `from` on, shows it read the strike or the promotion.
fn refuses_as_struck(refused: &anyhow::Error, (log, from): (&Path, u64)) -> bool {
    if format!("{refused:#}").contains(crate::api::frozen::STRUCK) {
        return true;
    }
    let unreachable =
        refused.chain().any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_connect));
    let logged = || {
        let written = std::fs::read(log).unwrap_or_default();
        let since = written.get(usize::try_from(from).unwrap_or(usize::MAX)..).unwrap_or_default();
        let since = String::from_utf8_lossy(since);
        READS_OF_THE_STRIKE.iter().any(|line| since.contains(line))
    };
    unreachable && logged()
}

/// A refusal counts as the strike's only as the strike's 503, or as a refused connection once the member's log shows,
/// after the strike, that it read the strike or the promotion: another 503, another failure, or a log line written
/// before the strike counts as nothing.
#[tokio::test]
async fn only_the_strikes_refusal_counts() {
    let dir = crate::test_support::scratch_dir("struck-refusal");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("node.log");
    let struck = anyhow::anyhow!(
        "local API /v1/orders returned 503 Service Unavailable: {}",
        serde_json::json!({ "error": crate::api::frozen::STRUCK })
    );
    let busy = anyhow::anyhow!(
        "local API /v1/orders returned 503 Service Unavailable: {}",
        serde_json::json!({ "error": "engine unavailable" })
    );
    // A port nothing listens on, as the struck member's once its run ends.
    let closed = crate::test_support::quiet_addr().port();
    let unreachable =
        Client::new(closed, Address::ZERO).unwrap().order(&User::new(7).unwrap(), Side::Buy, "1").await.unwrap_err();
    let other = anyhow::anyhow!("decoding the order's events");

    let before = format!("{}\n", READS_OF_THE_STRIKE[1]);
    std::fs::write(&log, &before).unwrap();
    let from = u64::try_from(before.len()).unwrap();
    assert!(refuses_as_struck(&struck, (&log, from)), "the strike's 503 counts");
    assert!(!refuses_as_struck(&busy, (&log, from)), "another 503 counts as nothing");
    assert!(!refuses_as_struck(&unreachable, (&log, from)), "a log line from before the strike counts as nothing");
    for read in READS_OF_THE_STRIKE {
        std::fs::write(&log, format!("{before}2026-12-26T17:11:53.467667Z  INFO engine_node: {read} epoch=2\n"))
            .unwrap();
        assert!(refuses_as_struck(&unreachable, (&log, from)), "a refused connection counts after {read:?}");
        assert!(!refuses_as_struck(&other, (&log, from)), "another failure counts as nothing after {read:?}");
    }
    std::fs::remove_file(&log).unwrap();
    assert!(!refuses_as_struck(&unreachable, (&log, from)), "with no log, a refused connection counts as nothing");
}
