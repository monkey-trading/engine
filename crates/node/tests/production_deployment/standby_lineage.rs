//! These tests check the standby lineage's cap on a chain of vouches. The deployment's inputs record the value that the
//! contract fixes, and both runbooks read it back.

use std::fs;

use serde::Deserialize;

use super::{MOVE, RUNBOOK, inputs};

/// `StandbyLineage.MAX_DEPTH` (`contracts/src/StandbyLineage.sol`), which the contract fixes and its tests read.
const MAX_DEPTH: u8 = 4;

/// The most standby keys that one chain of vouches may hold.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StandbyLineage {
    max_depth: u8,
}

#[test]
fn the_chain_cap_is_the_contracts_and_both_runbooks_read_it_back() {
    let depth = inputs().standby_lineage.max_depth;
    assert_eq!(depth, MAX_DEPTH, "the contract fixes another cap");
    // Each page's sentence on what its lineage check prints ends with the cap.
    let pages = [
        ("deploy-and-rollback.md", RUNBOOK, format!("checkpoint store, and `{depth}`.")),
        ("vault-move.md", MOVE, format!("`$STORE` and `{depth}`.")),
    ];
    for (page, path, printed) in pages {
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("'MAX_DEPTH()(uint8)'"), "{page} does not read the cap back");
        assert!(text.contains(&printed), "{page} does not say that the cap check prints {depth}");
        assert!(text.contains("`[standby_lineage]`"), "{page} does not name the value in the deployment's inputs");
    }
}
