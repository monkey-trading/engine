//! The committed custody indexes on the actual vault (`scripts/dev-custody-indexes.sh`): a node whose config names the
//! operator's ML-DSA-65 key, held at `V118`, takes the house's and a trader's deposits, restarts onto the latest
//! version over their receipts and takes the trader's trade, and its API's exit proof, whose terms the committed
//! indexes give, passes the verifier's reads a wallet makes, previews the trader's equity, and is the proof the public
//! log gives at its seq.

use std::path::Path;
use std::time::Duration;

use alloy::primitives::U256;
use anyhow::{Context, ensure};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use serde_json::Value;
use tokio::time::{sleep, timeout};

use crate::exit::{ExitSubject, exit_bundle};
use crate::log::LogEntry;
use crate::sequencer::withdrawal_scenario::HELD_VERSION;
use crate::sequencer::withdrawal_scenario::client::User;
use crate::sequencer::withdrawal_scenario::exit::served_proof;
use crate::sequencer::withdrawal_scenario::exit_wallet::wallet_check;
use crate::sequencer::withdrawal_scenario::flows::{entries, last_seq};
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::latestSeqCall;
use crate::test_support::{DEV_CONFIG, DEV_STAMP_TOLERANCE, LOADED_WAIT, checkpoint_terms};

/// Deposits a scenario's trader makes after its first, of 10 USDC each, while its node holds the log at `V118`.
const HELD_DEPOSITS: u64 = 20;

/// A node held at `V118` takes the house's deposit of 50 USDC and a trader's of 100, then twenty more of the trader's,
/// and restarts onto the latest version, whose activation builds the custody indexes over those receipts. The restarted
/// feed moves BTC to 101 and the trader buys at it, and once a checkpoint covering the trade is past its challenge
/// window, the trader's exit proof from the API, whose terms hold every deposit, passes the verifier's reads a wallet
/// makes, previews the trader's equity, and is the proof the public log gives at that seq.
/// Error cases:
/// - any node, chain or proof step differs from the above
pub(super) async fn exit_proof_from_the_committed_indexes() -> anyhow::Result<()> {
    let held = |cfg: &mut Value| {
        let dev: toml::Value = toml::from_str(&std::fs::read_to_string(DEV_CONFIG)?)?;
        let key = dev.get("operator").and_then(|operator| operator.get("pq_public_key")).and_then(toml::Value::as_str);
        cfg["operator"]["pq_public_key"] = key.context("the dev config names the operator's ML-DSA-65 key")?.into();
        // The node holds its log at the version before the latest until the file goes.
        let dir = cfg["node"]["log_dir"].as_str().map(Path::new).and_then(Path::parent).context("the node's dir")?;
        std::fs::write(dir.join(HELD_VERSION), "v118")?;
        Ok(())
    };
    let mut node = Node::start_with("custody-indexes-exit", checkpoint_terms(DEV_STAMP_TOLERANCE), held).await?;
    let trader = User::new(1)?;
    node.chain.deposit(node.chain.funder, 50, true).await?;
    node.client.wait_house_cash("50").await?;
    node.chain.deposit(trader.address(), 100, false).await?;
    node.client.declare(&trader).await?;
    for _ in 0..HELD_DEPOSITS {
        node.chain.deposit(trader.address(), 10, false).await?;
    }
    node.client.wait_balance(&trader, &(100 + 10 * HELD_DEPOSITS).to_string()).await?;
    let log = node.dir.join("log");
    ensure!(activation(&log)?.is_none(), "the held node stays before the latest version");
    node.stop().await?;
    std::fs::remove_file(node.dir.join(HELD_VERSION))?;
    node.restart().await?;
    // The activation waits for the restarted node's first stamp (`Sequencer::sequence_queued`).
    let activated = timeout(LOADED_WAIT, async {
        loop {
            if let Some(seq) = activation(&log)? {
                return anyhow::Ok(seq);
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("the restarted node activating the latest version")??;
    // Each receipt is recorded by the custody watcher's credit, screened or not, before the activation.
    let credited = entries(&log)?
        .into_iter()
        .filter(|entry| {
            let LogEntry::Command(command) = entry else { return false };
            let credit =
                matches!(&command.sequenced.cmd, Command::AccessCustodyDeposit { .. } | Command::CustodyDeposit(_));
            credit && command.sequenced.seq < activated
        })
        .count() as u64;
    ensure!(credited >= 2 + HELD_DEPOSITS, "the activation follows every receipt: {credited} recorded before it");
    // The mark survives the restart, so the trader waits for one the restarted feed moved before buying.
    node.services.set_price(101);
    node.client.wait_mark(101).await?;
    let events = node.client.order(&trader, Side::Buy, "0.1").await?;
    ensure!(events.iter().any(|event| matches!(event, Event::Fill(_))), "the trader's buy did not fill: {events:?}");
    let traded = last_seq(&log)?;
    timeout(LOADED_WAIT, async {
        while node.chain.read(node.chain.vault, latestSeqCall {}).await? < traded {
            sleep(Duration::from_millis(200)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("a checkpoint covering the trade reaching the vault")??;
    // The API serves each proof at the newest checkpoint past its challenge window, which follows the one covering
    // the trade within a block or two.
    let served = timeout(LOADED_WAIT, async {
        loop {
            let proof = served_proof(&node, &trader).await?;
            if proof.seq >= traded {
                return anyhow::Ok(proof);
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("an exit proof from the API at a checkpoint covering the trade")??;
    let deposits = 2 + HELD_DEPOSITS;
    ensure!(served.terms.terms.deposit_cursor == deposits, "the terms hold every deposit: {:?}", served.terms.terms);
    let previewed = wallet_check(&node.chain, trader.account, &served).await?;
    let equity = served.account.as_ref().and_then(|held| held.equity()).context("the served account's equity")?;
    ensure!(
        previewed == U256::from(equity.raw().max(0) / 1_000),
        "the verifier previews {previewed} for the served proof, whose equity is {equity}"
    );
    node.stop().await?;
    let from_log = exit_bundle(&log, served.seq, ExitSubject::Account(trader.account))?;
    ensure!(from_log.account.as_ref() == Some(&served), "the API's proof is not the one the public log gives");
    println!("PASS: the API's exit proof from the committed custody indexes verifies against the vault's previewClaim");
    Ok(())
}

/// The seq of the applied activation of the latest version in the log at `log`, if any. A fresh log's activation
/// starts custody finality as it activates the version.
/// Error cases:
/// - the log cannot be read
fn activation(log: &Path) -> anyhow::Result<Option<u64>> {
    Ok(entries(log)?.into_iter().find_map(|entry| {
        let LogEntry::Command(command) = entry else { return None };
        let latest = matches!(
            &command.sequenced.cmd,
            Command::Admin(
                AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. }
            ) if *version == ProtocolVersion::LATEST
        );
        let applied = command.events.as_ref().is_some_and(|events| events.contains(&Event::AdminApplied));
        (latest && applied).then_some(command.sequenced.seq)
    }))
}
