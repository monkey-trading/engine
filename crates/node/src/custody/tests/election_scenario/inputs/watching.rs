//! Each leg's watcher: the node stops, its log is copied, the custody quorum's proxies read again, and a watcher over
//! the copy, naming the input proof and proving from an account of its own, polls the chain.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, keccak256};
use alloy::rpc::types::TransactionReceipt;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::chain::Chain;
use super::{Stage, epochStruckCall, hasCheckpointCall, latestSeqCall};
use crate::custody::WatchReader;
use crate::log::{CheckpointDomain, ReplayWorkers};
use crate::standby::Follower;
use crate::test_support::{Alert, SEGMENT_COMMANDS, copy_dir, scratch_dir, wait_for};
use crate::watch::inputs::rules::{Counted, InputFault, Proof};
use crate::watch::{WatchConfig, Watcher};

sol! {
    struct InputCounter { uint64 count; bytes32 hash; }
    function proveMismatch(uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, address recipient)
        external returns (uint64, address, uint256);
    function proveStale(
        uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, uint64 index, address recipient
    ) external returns (uint64, address, uint256);
    function mismatchCommitment(uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, address recipient)
        external view returns (bytes32);
    function staleCommitment(
        uint64 seq, uint64 epoch, InputCounter[6] counters, uint8 source, uint64 index, address recipient
    ) external view returns (bytes32);
    function keep(uint64[] seqs) external;
    function struck(uint64 seq, uint64 epoch, bytes32 inputs) external view returns (uint64, uint16, uint64);
    function checkpointAt(uint64 seq) external view returns (
        bytes32, bytes32, bytes32, bytes32, bytes32, bytes32, address, uint64, uint16, uint64, uint64, uint64, uint64
    );
    event InputsProven(
        uint64 indexed epoch, uint64 indexed seq, address indexed prover, uint8 kind, uint8 source, address member,
        address recipient, uint256 taken
    );
}

/// The watcher's polls: often, so its proofs follow the posting closely.
const POLL_MS: u64 = 100;

/// A leg's watcher, the copy's chain and the account it proves from.
pub(super) struct Watching<'a> {
    chain: Chain,
    alerts: &'a mut UnboundedReceiver<Alert>,
    data: std::path::PathBuf,
    key: std::sync::Arc<crate::tee::EnclaveKey>,
    log_heads: Address,
    name: &'static str,
}

impl<'a> Watching<'a> {
    /// Stops `stage`'s node, copies its log into a data directory named for `name`, and lets the proxies read again.
    pub(super) async fn over(stage: Stage, alerts: &'a mut UnboundedReceiver<Alert>, name: &'static str) -> Self {
        let Stage { chain, node, key, log_heads } = stage;
        let log = node.dir.clone();
        node.stop().await;
        let data = scratch_dir(&format!("watch-inputs-{name}"));
        copy_dir(&log, &data.join("copy"));
        chain.hold_custody_reads(false);
        Watching { chain, alerts, data, key, log_heads, name }
    }

    /// Has the checkpoints the node signed over the lie at seq `lie` on the vault, from the copy of its log
    /// (`lies::post_lie`): the seq of the first.
    pub(super) async fn post_lie(&self, lie: u64) -> u64 {
        let posted = super::lies::post_lie(&self.chain, &self.data.join("copy"), &self.key, lie).await;
        println!("PASS: checkpoint {posted}, over the lie at seq {lie}, signed with the node's key, is on the vault");
        posted
    }

    /// Polls until the watcher pages `watch_inputs_false` for the checkpoints at and past `posted` with `expected`'s
    /// source and kind, every checkpoint over the lie, and proves the first; then checks that the vault struck its
    /// epoch, that the watcher kept the checkpoints, and that the commitment the proof's call names is the input
    /// proof's own.
    pub(super) async fn proven(self, posted: u64, expected: (&str, &str)) {
        let Watching { chain, alerts, data, key, log_heads, name } = self;
        let recipient = Address::from_slice(&keccak256(format!("the {name} watcher's recipient"))[12..]);
        let (cfg, account) = config(&chain, &data, (log_heads, &key), recipient).await;
        let inputs = stored_inputs(&chain, posted).await;
        let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
        let copy = open_copy(&chain, &data.join("copy"), &key);
        let mut watcher = Watcher::open_over(&cfg, reader, copy).await.expect("the watcher opens");
        let (mut paged, mut submitted) = (Vec::new(), None);
        wait_for("the watcher to page and prove the false checkpoint", async {
            while submitted.is_none() {
                watcher.step().await.expect("a poll");
                while let Ok(alert) = alerts.try_recv() {
                    match alert["alert"].as_str() {
                        "watch_inputs_false" => paged.push(alert),
                        "watch_proof_submitted" => submitted = Some(alert),
                        "watch_proof_failed" => panic!("no proof fails: {alert:?}"),
                        _ => println!("    alert: {alert:?}"),
                    }
                }
                tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
            }
        })
        .await;
        let submitted = submitted.expect("submitted");
        for page in &paged {
            assert_eq!(
                (page["source"].as_str(), page["kind"].as_str(), page["epoch"].as_str()),
                (expected.0, expected.1, "1")
            );
            let at: u64 = page["seq"].parse().expect("a seq");
            assert!(at >= posted, "a checkpoint over the lie: {at} against {posted}");
        }
        assert_eq!(submitted["contract"], "InputProof");
        let seq: u64 = submitted["seq"].parse().expect("a seq");
        assert_eq!(seq, posted, "the first checkpoint over the lie is proven");
        assert!(paged.iter().any(|page| page["seq"] == submitted["seq"]), "and was paged: {paged:?}");
        let hash: B256 = submitted["transaction"].parse().expect("the proof's transaction");
        let proof = receipt(&chain, hash).await;
        assert_eq!(proof.from, account, "sent from the watcher's account");
        let event =
            proof.inner.logs().iter().find_map(|log| InputsProven::decode_log(&log.inner).ok()).expect("proven");
        let kind = if expected.1 == "stale" { 2 } else { 0 };
        let source = if expected.0 == "staking" { 1 } else { 0 };
        assert_eq!((event.epoch, event.seq, event.kind, event.source), (1, seq, kind, source));
        let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
        assert!(chain.view(store, epochStruckCall { epoch: 1 }).await, "the vault struck epoch 1");
        let refused = !chain.view(chain.vault, hasCheckpointCall {}).await
            || chain.view(chain.vault, latestSeqCall {}).await < posted;
        assert!(refused, "the false checkpoint is refused");
        let kept = chain.view(chain.input_proof, struckCall { seq: posted, epoch: 1, inputs }).await;
        assert_ne!(kept._2, 0, "the input proof keeps the false checkpoint");
        let keeps = sent_to(&chain, account, chain.input_proof).await;
        assert!(keeps.iter().any(|input| keepCall::abi_decode(input).is_ok()), "the watcher kept the checkpoints");
        let input = transaction_input(&chain, hash).await;
        let (contract, ours) = commitments(&chain, &input, recipient).await;
        assert_eq!(contract, ours, "the watcher's commitment is the input proof's own");
        println!(
            "PASS: the watcher paged watch_inputs_false for checkpoint {seq} ({}, {}), kept the vault's checkpoints \
             with the input proof, and proved it in {hash}, using {} gas: the vault struck epoch 1 and refused the \
             checkpoint",
            expected.0, expected.1, proof.gas_used
        );
    }

    /// Polls until the watcher's walk has settled past the block the checkpoint at `posted` landed by, which it does
    /// only once its judgment of the checkpoint's counters at a final block is done, and checks that it paged and
    /// proved nothing, that `judged`, its logged judgments, show that judgment on a vault count of `vault`, and that the
    /// vault still holds the checkpoint.
    pub(super) async fn nothing_proven(self, posted: u64, vault: u64, judged: &mut UnboundedReceiver<Alert>) {
        let Watching { chain, alerts, data, key, log_heads, name } = self;
        let recipient = Address::from_slice(&keccak256(format!("the {name} watcher's recipient"))[12..]);
        let (cfg, _) = config(&chain, &data, (log_heads, &key), recipient).await;
        let landed_by: u64 =
            chain.provider.request::<_, alloy::primitives::U64>("eth_blockNumber", ()).await.unwrap().to();
        let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("the custody quorum");
        let copy = open_copy(&chain, &data.join("copy"), &key);
        let mut watcher = Watcher::open_over(&cfg, reader, copy).await.expect("the watcher opens");
        let settled = || {
            let state: serde_json::Value = std::fs::read(data.join("state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            state["settled_through"].as_u64().unwrap_or_default()
        };
        wait_for("the watcher to judge the checkpoints final and settle past them", async {
            while settled() < landed_by {
                watcher.step().await.expect("a poll");
                chain.finalize().await;
                tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
            }
        })
        .await;
        while let Ok(alert) = alerts.try_recv() {
            let name = alert["alert"].as_str();
            assert!(!matches!(name, "watch_inputs_false" | "watch_proof_submitted"), "nothing is proven: {alert:?}");
        }
        assert!(!data.join("inputs.json").exists(), "no input fault was ever kept open");
        let judgments: Vec<Alert> = std::iter::from_fn(|| judged.try_recv().ok()).collect();
        let at_final = judgments.iter().find(|judgment| {
            judgment["inputs_judged"] == posted.to_string().as_str() && judgment["final_block"] == "true"
        });
        let at_final =
            at_final.unwrap_or_else(|| panic!("checkpoint {posted} is judged at a final block: {judgments:?}"));
        assert_eq!(at_final["vault"], vault.to_string().as_str(), "on the vault's count once reorganised");
        assert_eq!(at_final["faults"], "0");
        let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
        assert!(!chain.view(store, epochStruckCall { epoch: 1 }).await, "epoch 1 is not struck");
        assert!(chain.view(chain.vault, latestSeqCall {}).await >= posted, "the vault still holds the checkpoint");
        println!(
            "PASS: the watcher judged checkpoint {posted}'s counters against the reorganised chain at a final block, \
             on a vault count of {vault}, and proved and paged nothing"
        );
    }
}

/// The watcher's config: `config/watch.toml` for `chain`'s vault and its proxies, with its data in `data`, `LogHeads`
/// at `log_heads`, following no operator under `key`'s ML-DSA key, naming the input proof, and proving for `recipient`
/// from an account of its own, funded; with that account.
async fn config(
    chain: &Chain,
    data: &std::path::Path,
    (log_heads, key): (Address, &crate::tee::EnclaveKey),
    recipient: Address,
) -> (WatchConfig, Address) {
    std::fs::create_dir_all(data).unwrap();
    let account = SigningKey::from_slice(&keccak256(data.display().to_string().as_bytes()).0).expect("a key");
    let address = Address::from(engine_core::eip712::address(account.verifying_key()).0);
    chain.rpc("anvil_setBalance", json!([format!("{address:#x}"), "0xde0b6b3a7640000"])).await;
    let key_file = data.join("watcher.key");
    std::fs::write(&key_file, format!("0x{}", hex::encode(account.to_bytes()))).unwrap();
    let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let mut text = std::fs::read_to_string(template).unwrap();
    let replacements = [
        ("data/watch-alerts".to_owned(), data.join("alerts").display().to_string()),
        ("data/watch".to_owned(), data.display().to_string()),
        ("poll_interval = \"1s\"".to_owned(), format!("poll_interval = \"{POLL_MS}ms\"")),
        ("0xCf7Ed3AccA5a467e9e704C703E8D87F634fB0Fc9".to_owned(), format!("{log_heads:#x}")),
        ("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512".to_owned(), format!("{:#x}", chain.vault)),
        ("http://127.0.0.1:8545".to_owned(), chain.proxies[0].clone()),
        ("http://127.0.0.1:8546".to_owned(), chain.proxies[1].clone()),
        ("http://127.0.0.1:8547".to_owned(), chain.proxies[2].clone()),
        ("https://127.0.0.1:8080".to_owned(), "https://127.0.0.1:9".to_owned()),
        (format!("0x{}", "0".repeat(64)), format!("{}", B256::from(key.pq_public_key().key_id()))),
    ];
    for (from, to) in replacements {
        assert!(text.contains(&from), "the template has no {from}");
        text = text.replace(&from, &to);
    }
    let text = format!(
        "input_proof = \"{:#x}\"\n{text}\n[prove]\nfault_proof = \"{:#x}\"\nkey_file = \"{}\"\n\
         recipient = \"{recipient:#x}\"\nmin_balance = \"0.01\"\n",
        chain.input_proof,
        chain.dispute_fault_proof,
        key_file.display()
    );
    let path = data.join("watch.toml");
    std::fs::write(&path, text).unwrap();
    (WatchConfig::load(&path, true).expect("the watcher's config loads"), address)
}

/// The copy of the log in `dir`, opened for `chain`'s vault, sealed and signed by `key`.
fn open_copy(chain: &Chain, dir: &std::path::Path, key: &crate::tee::EnclaveKey) -> Follower {
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let signers = [AccountId(key.address())].into_iter().collect();
    let records = (None, None, None, None, Vec::new(), None);
    tokio::task::block_in_place(|| {
        Follower::open_pinned(
            dir,
            SEGMENT_COMMANDS,
            ReplayWorkers::available(),
            domain,
            AccountId(key.address()),
            signers,
            records,
            (None, &[]),
            None,
            |_| Ok(()),
        )
    })
    .expect("the copy opens")
}

/// The inputs digest the vault's store keeps for checkpoint `seq`.
async fn stored_inputs(chain: &Chain, seq: u64) -> B256 {
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    chain.view(store, checkpointAtCall { seq }).await._2
}

/// The commitment the input proof's view computes for the proof `input` calls, and the one the watcher computes.
async fn commitments(chain: &Chain, input: &Bytes, recipient: Address) -> (B256, B256) {
    let counted = |seq, epoch, counters: [InputCounter; 6]| Counted {
        seq,
        root: B256::ZERO,
        epoch,
        turn: 0,
        position: 0,
        stamp: 0,
        inputs: B256::ZERO,
        counters: counters.map(|c| engine_core::inputs::InputCounter { count: c.count, hash: c.hash }),
    };
    let fault = |checkpoint, source, proof| InputFault { checkpoint, source, proof, why: String::new() };
    if let Ok(call) = proveMismatchCall::abi_decode(input) {
        let ours = fault(counted(call.seq, call.epoch, call.counters.clone()), call.source, Proof::Mismatch);
        let view = mismatchCommitmentCall {
            seq: call.seq,
            epoch: call.epoch,
            counters: call.counters,
            source: call.source,
            recipient,
        };
        return (chain.view(chain.input_proof, view).await, ours.commitment(recipient));
    }
    let call = proveStaleCall::abi_decode(input).expect("a mismatch or stale proof");
    let proof = Proof::Stale { index: call.index };
    let ours = fault(counted(call.seq, call.epoch, call.counters.clone()), call.source, proof);
    let view = staleCommitmentCall {
        seq: call.seq,
        epoch: call.epoch,
        counters: call.counters,
        source: call.source,
        index: call.index,
        recipient,
    };
    (chain.view(chain.input_proof, view).await, ours.commitment(recipient))
}

/// The inputs of the transactions `from` sent to `to`, from its first block on.
async fn sent_to(chain: &Chain, from: Address, to: Address) -> Vec<Bytes> {
    let latest: u64 = chain.provider.request::<_, alloy::primitives::U64>("eth_blockNumber", ()).await.unwrap().to();
    let mut inputs = Vec::new();
    for number in 0..=latest {
        let block: serde_json::Value =
            chain.provider.request("eth_getBlockByNumber", (format!("{number:#x}"), true)).await.expect("a block");
        for tx in block["transactions"].as_array().into_iter().flatten() {
            let sender = tx["from"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&format!("{from:#x}")));
            let target = tx["to"].as_str().is_some_and(|t| t.eq_ignore_ascii_case(&format!("{to:#x}")));
            if sender && target {
                inputs.push(tx["input"].as_str().expect("an input").parse().expect("hex"));
            }
        }
    }
    inputs
}

/// The receipt of the mined transaction `hash`.
async fn receipt(chain: &Chain, hash: B256) -> TransactionReceipt {
    let found: Option<TransactionReceipt> =
        chain.provider.request("eth_getTransactionReceipt", (hash,)).await.expect("a receipt read");
    found.expect("the transaction is mined")
}

/// The input of the transaction `hash`.
async fn transaction_input(chain: &Chain, hash: B256) -> Bytes {
    let found: serde_json::Value = chain.provider.request("eth_getTransactionByHash", (hash,)).await.expect("a read");
    found["input"].as_str().expect("an input").parse().expect("hex")
}
