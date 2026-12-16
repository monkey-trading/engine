//! `engine replay --custody-config`'s audit of a stopped node's log against the scenario's vault, through `audit` as
//! the command line calls it: the custody replay, then the ML-DSA check over the vault's signer epochs read through
//! the real `CheckpointRpc`.

use anyhow::{Context, ensure};
use engine_core::types::AccountId;

use crate::log::{CheckpointDomain, LogEntry, SealChecks};
use crate::replay_audit::audit;
use crate::sequencer::Expected;
use crate::sequencer::withdrawal_scenario::node::Node;
use crate::sequencer::withdrawal_scenario::rpc::latestSeqCall;

/// Audits the stopped `node`'s log as `engine replay --custody-config <its config> --signer --pq-key` does: the
/// report names the log's newest v2 checkpoint, whose halves verify under the node's ML-DSA key id; a copy whose checkpoint the vault took last
/// lacks its ML-DSA half is refused, naming its seq; and `--classical-only` checks no half.
/// Error cases:
/// - the audit fails, or reports otherwise
pub(super) async fn check(node: &Node) -> anyhow::Result<()> {
    let log = node.dir.join("log");
    let posted = node.chain.read(node.chain.vault, latestSeqCall {}).await?;
    let newest = super::flows::entries(&log)?
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) if checkpoint.parent.is_some() => Some(checkpoint.seq),
            _ => None,
        })
        .max()
        .context("the log holds a v2 checkpoint")?;
    let stripped = node.dir.join("log-stripped");
    crate::test_support::copy_dir(&log, &stripped);
    crate::test_support::strip_checkpoint_pq(&stripped, posted);
    let config = node.config.clone();
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(node.chain.vault.into()) };
    let (signer, key) = (node.chain.signer, node.chain.signer_pq.clone());
    let named = format!("newest checkpoint: seq {newest}, signer epoch ");
    let verdict = format!("both halves verify under ML-DSA key id 0x{}", hex::encode(key.key_id()));
    // `audit` runs its own runtime, as the command line does.
    tokio::task::spawn_blocking(move || {
        let replay = |path: &std::path::Path, expected| {
            let signer = (Some((signer, expected)), Some(domain));
            audit(path, None, SealChecks::default(), Some(config.clone()), signer, &[])
        };
        let (_, checks) = replay(&log, Expected::Key(key.clone()))?;
        let report = checks.log.context("a signer naming its ML-DSA key gets the ML-DSA check's report")?.to_string();
        ensure!(report.contains(&named) && report.contains(&verdict), "the newest checkpoint's verdict: {report}");
        let refused = replay(&stripped, Expected::Key(key)).err().context("a stripped half replayed")?;
        let refusal = format!("the checkpoint at seq {posted} carries no ML-DSA half");
        ensure!(format!("{refused:#}").contains(&refusal), "the stripped half's refusal: {refused:#}");
        let (_, checks) = replay(&log, Expected::Classical)?;
        ensure!(checks.log.is_none(), "--classical-only checked the ML-DSA halves");
        println!("PASS: the custody replay's ML-DSA check against the vault: {verdict}, a stripped half refused");
        Ok(())
    })
    .await?
}
