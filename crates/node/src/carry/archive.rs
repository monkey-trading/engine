//! A member's check of its config's `[genesis.carry]` against the archived log's genesis, for when it holds no copy:
//! while rotation is off it registers its standby key before it follows, so it reads the operator's archive.

use anyhow::Context;
use engine_core::carry::{CarryPart, CarrySource};
use engine_core::command::{AdminCommand, Command};
use tracing::{error, warn};

use crate::archive::{ArchiveOrigins, Segments};
use crate::config::NodeConfig;
use crate::log::LogEntry;
use crate::standby::Followed;
use crate::standby::archive::ArchiveClient;
use crate::standby::archive::archive_client;

/// Refuses the log `operator` archives when its genesis carried from another source than the config's
/// `[genesis.carry]`, from any when the config names none, or from none when it names one
/// (`boot::check_carried_source`), paging Critical `carry_refused`; a failed read is a warning. An archive that does
/// not yet hold the whole genesis passes, as a fresh log's copy does.
/// Error cases:
/// - the archive cannot be read, or does not parse
/// - the archived genesis carried from another source than the config names
pub(crate) async fn check_archived(cfg: &NodeConfig, operator: &Followed) -> anyhow::Result<()> {
    let archive = archive_client(operator.danger_accept_invalid_certs)?.with_mirrors(&operator.mirrors);
    let source = archived_source(&archive, &operator.archive())
        .await
        .inspect_err(|e| warn!("reading the archived genesis to check [genesis.carry] failed: {e:#}"))?;
    let (carried, open) = source.map_or((None, true), |carried| (carried, false));
    super::boot::check_carried_source(carried, super::boot::configured(cfg), open)
        .inspect_err(|e| error!(alert = "carry_refused", "refusing to register the standby key: {e:#}"))
}

/// Whether a member preparing its standby key may register it: `checked` once the operator's archived genesis has
/// passed `check_archived`, which is then not read again; with no operator in effect, or a failed or refused check,
/// it may not.
pub(crate) async fn held(cfg: &NodeConfig, operator: Option<&Followed>, checked: &mut bool) -> bool {
    if !*checked && let Some(operator) = operator {
        *checked = check_archived(cfg, operator).await.is_ok();
    }
    *checked
}

/// The source the genesis of the log `origins` archive carried from, read from its segments in order up to the
/// house capital credit that ends genesis, from the bucket first when `origins` names one: `Some(None)` for a
/// genesis that carries nothing, `None` while the archive holds no whole genesis.
/// Error cases:
/// - the manifest or a segment cannot be fetched, differs from its listing, or holds a line that does not parse
pub(crate) async fn archived_source(
    archive: &ArchiveClient,
    origins: &(impl ArchiveOrigins + ?Sized),
) -> anyhow::Result<Option<Option<CarrySource>>> {
    let mut segments = Segments::new(archive, origins);
    for listed in segments.manifest().await? {
        let bytes = segments.segment(&listed).await?;
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
            let entry: LogEntry = serde_json::from_slice(line).with_context(|| format!("parsing {}", listed.file))?;
            let LogEntry::Command(command) = entry else { continue };
            match command.sequenced.cmd {
                Command::Admin(AdminCommand::CarryState(CarryPart::Begin { source, .. })) => {
                    return Ok(Some(Some(source)));
                }
                cmd if crate::sequencer::genesis::is_genesis_credit(&cmd) => return Ok(Some(None)),
                _ => {}
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
