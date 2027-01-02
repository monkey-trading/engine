//! Writes a protocol reference log: a session through every command and main path, with each command's state
//! root. Run once per protocol version and commit the output; it refuses to overwrite. Usage:
//! `cargo run -p engine-core --example reference_log -- crates/core/tests/reference/v<N>.jsonl`, and with a second
//! path the log a carried genesis opens from the session under the latest version, `v<N>-carried.jsonl`. With
//! `--vault <path>` it also writes the vault log under the latest version, `v<N>-vault.jsonl` (`v125::vault`).

#[path = "../../tests/common/mod.rs"]
mod common;
mod helpers;
mod late;
mod session;
mod stress;
mod v10;
mod v100;
mod v101;
mod v102;
mod v103;
mod v104;
mod v105;
mod v106;
mod v107;
mod v108;
mod v109;
mod v11;
mod v110;
mod v111;
mod v112;
mod v113;
mod v114;
mod v115;
mod v116;
mod v117;
mod v118;
mod v119;
mod v12;
mod v120;
mod v121;
mod v122;
mod v123;
mod v124;
mod v125;
mod v126;
mod v127;
mod v128;
mod v14;
mod v15;
mod v16;
mod v17;
mod v18;
mod v19;
mod v20;
mod v21;
mod v22;
mod v23;
mod v24;
mod v25;
mod v26;
mod v27;
mod v28;
mod v29;
mod v30;
mod v31;
mod v32;
mod v33;
mod v34;
mod v35;
mod v37;
mod v38;
mod v39;
mod v40;
mod v41;
mod v42;
mod v43;
mod v44;
mod v45;
mod v46;
mod v47;
mod v48;
mod v49;
mod v50;
mod v51;
mod v52;
mod v53;
mod v54;
mod v55;
mod v56;
mod v57;
mod v58;
mod v59;
mod v60;
mod v61;
mod v62;
mod v63;
mod v64;
mod v65;
mod v66;
mod v67;
mod v68;
mod v69;
mod v70;
mod v71;
mod v72;
mod v73;
mod v74;
mod v75;
mod v76;
mod v77;
mod v78;
mod v79;
mod v80;
mod v81;
mod v82;
mod v83;
mod v84;
mod v85;
mod v86;
mod v87;
mod v88;
mod v89;
mod v90;
mod v91;
mod v92;
mod v93;
mod v94;
mod v95;
mod v96;
mod v97;
mod v98;
mod v99;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use common::reference::{ReferenceEntry, root_hex};
use engine_core::Engine;
use engine_core::command::Sequenced;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;
use helpers::{event_kind, write_entries};

pub(crate) const SOL: MarketId = 10;
pub(crate) const GOLD: MarketId = 11;
pub(crate) const OIL: MarketId = 12;

/// Writes the session to the given path and prints the event counts. Given a second path, it writes there the log
/// whose genesis carries the session's last state under the latest version (`v93::carried`). Given `--vault`, it
/// writes the vault log under the latest version to the path after it (`v125::vault`).
/// Fails if a path is missing, already exists, or cannot be written.
fn main() -> anyhow::Result<()> {
    let usage = || anyhow!("usage: reference_log <output.jsonl> [<carried.jsonl>] [--vault <vault.jsonl>]");
    let mut args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let vault = match args.iter().position(|arg| arg.as_os_str() == "--vault") {
        Some(at) if at + 1 < args.len() => Some(args.drain(at..=at + 1).nth(1).ok_or_else(usage)?),
        Some(_) => return Err(usage()),
        None => None,
    };
    let mut args = args.into_iter();
    let path = args.next().ok_or_else(usage)?;
    let mut session = session::session();
    write(&path, session.log.clone())?;
    if let Some(carried) = args.next() {
        write(&carried, v93::carried(&mut session, ProtocolVersion::LATEST))?;
    }
    if let Some(vault) = vault {
        write(&vault, v125::vault(ProtocolVersion::LATEST))?;
    }
    Ok(())
}

/// Applies `log` to a new engine and writes it with each command's root to `path`, printing the event counts.
/// Fails if a command does not apply, or `path` already exists or cannot be written.
fn write(path: &Path, log: Vec<Sequenced>) -> anyhow::Result<()> {
    let mut engine = Engine::new();
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = Vec::new();
    for sequenced in log {
        for event in engine.apply(&sequenced)? {
            *tally.entry(event_kind(&event)).or_default() += 1;
        }
        entries.push(ReferenceEntry { sequenced, root: root_hex(engine.state_root()) });
    }
    write_entries(path, &entries)?;
    println!("wrote {} commands to {}", entries.len(), path.display());
    tally.iter().for_each(|(kind, count)| println!("{count:>5} {kind}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_runs_every_part_to_the_latest_version_without_writing_a_log() {
        // Each part asserts its own rules as it goes; the log the session builds then replays.
        let mut engine = Engine::new();
        for sequenced in session::session().log {
            engine.apply(&sequenced).expect("the session's log replays");
        }
        assert_eq!(engine.protocol_version(), ProtocolVersion::LATEST);
    }

    #[test]
    fn the_v92_carried_log_replays_from_a_new_engine() {
        let mut engine = Engine::new();
        for sequenced in v92::carried(&mut session::session()) {
            engine.apply(&sequenced).expect("the carried log replays");
        }
        assert!(engine.carried_from().is_some());
    }

    #[test]
    fn the_latest_vault_log_replays_from_a_new_engine_and_records_the_rule() {
        let mut engine = Engine::new();
        for sequenced in v125::vault(ProtocolVersion::LATEST) {
            engine.apply(&sequenced).expect("the vault log replays");
        }
        assert!(engine.records_deposit_receipts_required());
        assert_eq!(engine.protocol_version(), ProtocolVersion::LATEST);
    }

    #[test]
    fn the_latest_carried_log_replays_from_a_new_engine_with_its_stakes_mirrored_again() {
        let mut engine = Engine::new();
        for sequenced in v93::carried(&mut session::session(), ProtocolVersion::LATEST) {
            engine.apply(&sequenced).expect("the carried log replays");
        }
        assert!(engine.carried_from().is_some() && !engine.remirroring());
    }
}
