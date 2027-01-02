//! Finds the genesis end that a promoted member goes on from after a strike that left the vault no checkpoint.
//!
//! A strike rejects the struck epoch's checkpoints that are still inside their challenge window, and every later
//! checkpoint. In the first hour after a launch, every checkpoint the vault holds is inside its window. A strike then
//! leaves the vault no checkpoint, and the promotion after it fixes none. No payment was made against the commands after
//! the genesis, because every checkpoint over them was inside its window. The promoted member therefore cuts its copy
//! back to the genesis end and goes on from there.
//!
//! The genesis end is the `pq` seal over the genesis's house capital credit, which is the genesis's last command. The
//! sequencer writes that seal before any later command (`Sequencer::sequence_queued`). A cut right after the seal keeps
//! every run end in the log sealed, in the same way as a promotion's cut back to its predecessor's last seal. A log with
//! no such seal holds no genesis end, and the promoted start rejects it.
//!
//! The copy up to the genesis end must hold only what a node's start under the member's config sequences on a fresh log
//! (`sequencer::genesis::check_genesis_prefix`). Recovery then holds the recorded client auth, access policy and
//! contracts to the config. The recorded operator is an exception. It is the launch operator, whose admin key a
//! member's config does not name, so recovery checks only its chain and vault. A genesis that carried another log's
//! state must also carry from the source vault's last accepted checkpoint (`fixed::carried_refusal`).
//!
//! This module only finds the genesis end. `fixed` decides whether to cut the copy back to it, and cuts it.

use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::auth::Operator;
use engine_core::command::Command;
use engine_core::types::AccountId;

use crate::config::Genesis;
use crate::log::{LogEntry, SegmentedLog, Stop};
use crate::sequencer::genesis::{check_genesis_prefix, is_carry_part, is_genesis_credit};

/// Returns the seq of the genesis credit in the copy in `dir`, when the copy holds a genesis end that a node's start
/// under a config with `genesis` and `operator` would write. The copy is read from its first segment, and the read
/// stops at the seal.
/// Error cases:
/// - the copy cannot be read, or its first command is not at seq 0
/// - a command follows the credit before a `pq` seal over it, or the copy ends before such a seal
/// - the seal over the credit is by another key than the one that sealed the credit's command
/// - the commands up to the credit differ from the config's fresh log (`check_genesis_prefix`)
pub(super) fn genesis_end(dir: &Path, genesis: &Genesis, operator: Operator) -> anyhow::Result<u64> {
    // The credit's seq and the key that sealed its command, once the read passes it.
    let mut credit: Option<(u64, Option<AccountId>)> = None;
    // The commands up to the credit, without the carried parts, which a carry file of up to 1 GiB holds.
    let mut kept: Vec<(u64, Command)> = Vec::new();
    let (mut next, mut end) = (0, None);
    let read = SegmentedLog::open(dir, |entry| {
        match (entry, credit) {
            (LogEntry::Command(command), None) => {
                let seq = command.sequenced.seq;
                ensure!(seq == next, "the copy holds seq {seq} where seq {next} comes first");
                next = seq + 1;
                if is_genesis_credit(&command.sequenced.cmd) {
                    credit = Some((seq, command.seal.as_ref().map(|seal| seal.signer)));
                }
                if !is_carry_part(&command.sequenced.cmd) {
                    kept.push((seq, command.sequenced.cmd));
                }
            }
            (LogEntry::Command(command), Some((seq, _))) => {
                bail!(
                    "the command at seq {} follows the genesis credit at seq {seq} before a seal over the credit",
                    command.sequenced.seq
                );
            }
            (LogEntry::Pq(seal), Some((seq, sealer))) if seal.seq == seq => {
                ensure!(
                    sealer == Some(seal.signer),
                    "the seal over the genesis credit at seq {seq} is by {}, not by the key that sealed the credit",
                    seal.signer
                );
                end = Some(seq);
                return Err(Stop.into());
            }
            _ => {}
        }
        Ok(())
    });
    match read {
        Err(e) if e.is::<Stop>() => {}
        read => drop(read?),
    }
    let end = end.context("the copy ends before a seal over its genesis credit")?;
    check_genesis_prefix(&kept, genesis, operator)?;
    Ok(end)
}
