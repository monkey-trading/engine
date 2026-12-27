//! The guest dev scenario's dev node (`scripts/dev-guest.sh`): a dev node on deterministic time, its keys sealed for a
//! release under the mock TEE, trades BTC through the signed order route, and every checkpoint its log holds binds that
//! release beside no turn. The log, and the release, are kept under `GUEST_SCENARIO_DIR` for the script, which writes
//! three of its micro-steps' guest inputs with `engine guest-inputs`, proves each on the CPU and verifies each natively
//! under the release's program.

use engine_core::eip712::B256;
use engine_core::types::MarketId;

use super::earned_leverage::wait;
use super::spreads::{fill_event, price};
use super::*;
use crate::tee::keys::KeySet;
use crate::tee::sealing::{KeyStore, MockSealer};

const BTC: MarketId = 1;
/// The mock TEE's launch measurement and the config hash the keys are sealed for, which name the release.
const LAUNCH_DIGEST: [u8; 48] = [0x47; 48];
const CONFIG: [u8; 32] = [0xc5; 32];
const GENERATION: u64 = 2;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "scripts/dev-guest.sh runs it, and keeps the log it writes under GUEST_SCENARIO_DIR"]
async fn dev_scenario_a_dev_nodes_log_whose_checkpoints_bind_its_release() {
    let out = std::path::PathBuf::from(std::env::var_os("GUEST_SCENARIO_DIR").expect("GUEST_SCENARIO_DIR is set"));
    let sealer = MockSealer { launch_digest: LAUNCH_DIGEST };
    let keys = scratch_dir("guest-dev-scenario-keys");
    let store = Arc::new(KeyStore::create(&keys, &sealer, CONFIG, GENERATION, KeySet::generate().unwrap()).unwrap());
    let release = B256::from(store.release().id());
    let genesis = crate::test_support::dev_config_with_fixtures().genesis;
    let flags = (true, true, false);
    let node =
        Node::start_sealed("guest-dev-scenario", flags, &genesis, ProtocolVersion::LATEST, false, Some(store)).await;

    println!("==> a wallet opens and closes a BTC long across two prices");
    let trader = key(0x91);
    node.onboard(&trader).await;
    price(&node, BTC, "100000").await;
    fill_event(&node, &trader, BTC, Side::Buy, "0.5", "100000").await;
    wait(&node, 1_000).await;
    price(&node, BTC, "100100").await;
    fill_event(&node, &trader, BTC, Side::Sell, "0.5", "100100").await;

    println!("==> every checkpoint binds the release {release} beside no turn");
    let checkpoints: Vec<_> = node
        .entries()
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => checkpoint.v3,
            _ => None,
        })
        .collect();
    assert!(!checkpoints.is_empty(), "the log holds checkpoints");
    for v3 in &checkpoints {
        let assignment = v3.assignment;
        assert_eq!((assignment.turn, assignment.release, assignment.generation), (0, release, GENERATION));
    }

    let log = out.join("log");
    std::fs::create_dir_all(&log).unwrap();
    for file in std::fs::read_dir(&node.dir).unwrap() {
        let file = file.unwrap();
        if file.file_type().unwrap().is_file() {
            std::fs::copy(file.path(), log.join(file.file_name())).unwrap();
        }
    }
    std::fs::write(out.join("release"), release.to_string()).unwrap();
    println!(
        "PASS: the dev node's log, {} checkpoints binding release {release}, is in {}",
        checkpoints.len(),
        log.display()
    );
}
