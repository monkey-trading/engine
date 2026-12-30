//! The replay dispute scenario's players beside the liar: the node's defender and availability responder over the
//! chain, as `[replay_dispute]` and `[availability]` start them, the watcher's dispute part over the custody quorum, as
//! `engine watch` runs it with `[dispute]`, and the forger of a checkpoint with a false root.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::rpc::client::RpcClient;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;
use k256::ecdsa::SigningKey;
use serde_json::json;

use super::super::chain::dispute::{Deployed, prover_key};
use super::super::chain::{AvailabilityContracts, Chain, approveCall};
use super::super::node::Node;
use crate::availability::chain::Endpoint as PublishingEndpoint;
use crate::availability::{LogSource, Responder};
use crate::checkpoints::store::{CheckpointCall, postCheckpointCall};
use crate::config::{AvailabilitySection, CheckpointSection, CustodySection};
use crate::custody::{StandbyReader, WatchReader};
use crate::dispute::chain::Endpoint;
use crate::dispute::claims::LogClaims;
use crate::dispute::defend::Defender;
use crate::dispute::play::Deployment;
use crate::dispute::prove::Prover;
use crate::log::{CheckpointDomain, CheckpointParent, CheckpointV3};
use crate::tee::EnclaveKey;
use crate::watch::dispute::{DisputeWatch, Disputes};

/// The USDC each bonding account holds: enough for bonds doubled twice and a publication's deposit.
const BONDING_UNITS: u64 = 1_000_000_000_000;

/// The custody section the node's readers and the watcher take over the scenario chain.
pub(super) fn custody(chain: &Chain, node: &Node) -> CustodySection {
    let mut custody = super::super::node::custody_section(chain, &node.dir, crate::test_support::dev_config().custody);
    custody.vault = format!("{:#x}", chain.vault);
    custody
}

/// The game's terms, read as a side reads them at its start.
pub(super) async fn deployment(chain: &Chain, custody: &CustodySection, game: Address) -> Deployment {
    let log_heads = chain.availability.expect("the availability contracts").log_heads;
    let reader = StandbyReader::connect_named(custody, log_heads, "replay_dispute").expect("a reader");
    crate::dispute::deployment(&reader, (31_337, chain.vault, game)).await.expect("the game's terms")
}

/// An account of Anvil's sending moves through its unlocked key, as a development stack's side does.
pub(super) fn endpoint(chain: &Chain, sender: Address) -> Endpoint {
    Endpoint::new(RpcClient::new_http(chain.url.parse().unwrap()), sender, 31_337, Duration::from_secs(10))
}

/// Mints `account` the USDC its bonds take and approves the game for them.
pub(super) async fn bonding(chain: &Chain, dispute: Deployed, account: Address) {
    chain.mint_usdc(account, U256::from(BONDING_UNITS)).await;
    chain.send(account, chain.usdc, approveCall { spender: dispute.game, amount: U256::MAX }.abi_encode()).await;
}

/// The node's defence of its checkpoints, as `[replay_dispute]` starts it under its key `key`, from `relayer`, proving
/// with the stand-in prover when `proves`, over the node's log.
pub(super) fn defender(
    chain: &Chain,
    (node, key, custody): (&Node, &Arc<EnclaveKey>, &CustodySection),
    (deployment, relayer): (Deployment, Address),
    proves: bool,
) -> (Defender<StandbyReader, Endpoint>, KeySlot) {
    let log_heads = chain.availability.expect("the availability contracts").log_heads;
    let reader = StandbyReader::connect_named(custody, log_heads, "replay_dispute").expect("a reader");
    let readers = (0..crate::dispute::defend::PLAYS_AT_ONCE)
        .map(|_| StandbyReader::connect_named(custody, log_heads, "replay_dispute").expect("a reader"))
        .collect();
    let (slot, key) = tokio::sync::watch::channel(Some(key.clone()));
    let prover = proves.then(|| Prover::stand_in(prover_key()));
    // As `dispute::spawn` builds them: the states a follower of the node's log stores, which the games replay from.
    let states = Arc::new(crate::dispute::states::States::default());
    let log = LogClaims::new(&node.dir);
    let follower = crate::dispute::states::Follower::new(log.clone(), states.clone()).checking_roots();
    tokio::spawn(follower.run(Duration::from_millis(200)));
    let claims = log.with_states(states);
    let poll = (prover, Duration::from_millis(200));
    (Defender::new((reader, readers), endpoint(chain, relayer), deployment, key, claims, poll), slot)
}

/// The slot the node's run holds its key in, which the scenario empties as a turn's end does.
pub(super) type KeySlot = tokio::sync::watch::Sender<Option<Arc<EnclaveKey>>>;

/// The node's availability responder over the chain, publishing from `relayer`.
pub(super) fn responder(
    chain: &Chain,
    (node, custody): (&Node, &CustodySection),
    contracts: AvailabilityContracts,
    relayer: Address,
) -> Responder<StandbyReader, PublishingEndpoint> {
    let reader = StandbyReader::connect_named(custody, contracts.log_heads, "availability").expect("a reader");
    let checkpoints: CheckpointSection = toml::from_str(&format!(
        "rpc_url = {:?}\nrelayer = '{relayer:#x}'\nretry_interval = '40ms'\nrpc_timeout = '5s'",
        chain.url
    ))
    .unwrap();
    let section: AvailabilitySection =
        toml::from_str(&format!("contract = '{:#x}'\nrelayer = '{relayer:#x}'", contracts.availability)).unwrap();
    let endpoint = PublishingEndpoint::new(&checkpoints, &section, 31_337).expect("an endpoint");
    let log = LogSource::poster(node.dir.clone(), node.state.manifest.clone());
    Responder::new(reader, endpoint, (section.contract, relayer), log, Duration::from_millis(200))
}

/// The watcher's dispute part, as `engine watch` runs it with `[dispute]`: its own key, funded and bonding, and the
/// stand-in prover or the release's.
pub(super) struct Watcher {
    pub disputes: Disputes,
    pub reader: WatchReader,
    pub address: Address,
}

impl Watcher {
    /// Starts the watcher's dispute part over `custody`, its files in a scratch directory, proving with the stand-in
    /// prover.
    pub(super) async fn start(chain: &Chain, custody: &CustodySection, dispute: Deployed) -> Self {
        Self::start_proving(chain, custody, dispute, None).await
    }

    /// Starts the watcher's dispute part in the same way as `start`, proving with the release's prover `prover` where
    /// it is set.
    pub(super) async fn start_proving(
        chain: &Chain,
        custody: &CustodySection,
        dispute: Deployed,
        prover: Option<crate::config::ProverSection>,
    ) -> Self {
        let dir = crate::test_support::scratch_dir("replay-dispute-watcher");
        std::fs::create_dir_all(&dir).unwrap();
        let key = SigningKey::from_slice(&[0x5c; 32]).expect("the watcher's key");
        let address = Address::from(engine_core::eip712::address(key.verifying_key()).0);
        let (key_file, prover_file) = (dir.join("dispute.key"), dir.join("prover.key"));
        std::fs::write(&key_file, hex::encode(key.to_bytes())).unwrap();
        std::fs::write(&prover_file, hex::encode(prover_key().to_bytes())).unwrap();
        chain.rpc("anvil_setBalance", json!([format!("{address:#x}"), "0x56bc75e2d63100000"])).await;
        chain.mint_usdc(address, U256::from(BONDING_UNITS)).await;
        let section = DisputeWatch {
            contract: dispute.game,
            key_file,
            defend: false,
            stand_in_prover_key_file: prover.is_none().then_some(prover_file),
            prover,
        };
        let disputes = Disputes::open(&section, 31_337, dir.join("copy"), Default::default())
            .expect("the watcher's disputes open");
        let log_heads = chain.availability.expect("the availability contracts").log_heads;
        let reader = WatchReader::connect(custody, log_heads).expect("a reader");
        Self { disputes, reader, address }
    }

    /// One poll at a block mined for it, the judge having found each posting in `differs` other than the copy at
    /// `copy` reaches.
    pub(super) async fn step(&mut self, chain: &Chain, differs: &[(u64, B256)], copy: &std::path::Path) {
        chain.mine_at(chain.latest_timestamp().await + 1).await;
        let observed = self.reader.observe().await.expect("the agreed block");
        let block = (observed.at, observed.time, observed.finalized);
        self.disputes.step(&self.reader, block, differs, Some(copy.to_path_buf())).await.expect("the states follow");
    }
}

/// Posts a checkpoint at `seq` signed with `key` over the vault's latest, with the command prefix `prefix` the log
/// holds there and the false root `root`, stamped `stamp`.
pub(super) async fn forge(chain: &Chain, key: &EnclaveKey, (seq, root, prefix): (u64, B256, B256), stamp: u64) {
    let call = signed_post(chain, key, (seq, root, prefix), stamp).await;
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    chain.next_block_at((stamp / 1000).max(chain.latest_timestamp().await + 1)).await;
    chain.send(chain.accounts[1], store, call.abi_encode()).await;
}

/// The store's call posting a checkpoint at `seq` signed with `key` over the vault's latest, with the command prefix
/// `prefix` and the root `root`, stamped `stamp`, and a false seal link and points.
pub(super) async fn signed_post(
    chain: &Chain,
    key: &EnclaveKey,
    (seq, root, prefix): (u64, B256, B256),
    stamp: u64,
) -> postCheckpointCall {
    use super::{latestRootCall, latestSeqCall, signerEpochCall};
    let (parent_seq, parent_root) =
        (chain.view(chain.vault, latestSeqCall {}).await, chain.view(chain.vault, latestRootCall {}).await);
    let epoch = chain.view(chain.vault, signerEpochCall {}).await;
    let v3 = CheckpointV3 {
        prefix,
        stamp,
        inputs: B256::ZERO,
        epoch,
        assignment: Default::default(),
        seal_link: super::liar::false_word(b"seal link", seq),
        points: super::liar::false_word(b"points", seq),
    };
    let parent = CheckpointParent { has_checkpoint: true, seq: parent_seq, root: parent_root };
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId(chain.vault.into()) };
    let signed = key.sign_checkpoint_v3(domain, seq, &root.0, parent, &v3).expect("both halves sign");
    let checkpoint = CheckpointCall {
        seq,
        root,
        hasParent: true,
        parentSeq: parent_seq,
        parentRoot: parent_root,
        prefix,
        stamp,
        inputs: B256::ZERO,
        epoch,
        turn: 0,
        position: 0,
        release: B256::ZERO,
        generation: 0,
        sealLink: v3.seal_link,
        points: v3.points,
    };
    let pq = crate::log_heads::pq_bytes(&signed.pq).expect("an ML-DSA-65 half");
    postCheckpointCall { checkpoint, signature: signed.ecdsa.parse().expect("an ECDSA half"), pqSignature: pq.into() }
}
