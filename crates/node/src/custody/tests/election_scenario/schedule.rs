//! The schedule the rotation scenarios deploy, with the LogHeads companion its heartbeat rule reads
//! (#595), and the standby key pairs a close adopts only members with.

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use engine_wire::PqPublicKey;

use super::chain::Chain;
use crate::checkpoints::scenario::{deploy, store_key};
use crate::tee::EnclaveKey;

sol! {
    struct StandbyVouch {
        address candidate;
        address key;
        bytes32 pqKeyId;
        bytes32 codeHash0;
        bytes32 codeHash1;
        bytes32 release;
        uint64 nonce;
        uint64 expiry;
    }
    function standbyCheck() external view returns (address);
    function vouchDigest(StandbyVouch vouch) external view returns (bytes32);
    function registerStandby(
        address key, bytes pqPublicKey, bytes32[2] codeHashes, uint64 nonce, uint64 expiry, bytes vouch, bytes pqVouch
    ) external;
}

/// The heartbeat rule the scenarios deploy with, as the forge tests' defaults: 60 s slots, 30 s
/// tolerance, 5 misses, 200 blocks; its bounds, whose longest tolerance each deployment replaces with its
/// rule's own; the switch budget and the pinned block time.
const LIVENESS: (u64, u64, u16, u16) = (60, 30, 5, 200);
const MINIMUMS: (u64, u64, u16, u16) = (30, 5, 2, 10);
const MAXIMUMS: (u64, u64, u16, u16) = (120, 60, 9, 256);
const SWITCH_BUDGET_SECS: u64 = 20;
const BLOCK_MILLIS: u64 = 250;

/// The least take window (#596) the bounds, a longest tolerance of `tolerance` and `switch_budget`
/// admit, as its minimum, its value and half its maximum: one slot past the minimum's first exceeds the
/// budget plus the longest tolerance at the shortest interval. Under the scenarios' rules its misses
/// leave a skip's member a take before the untaken-turn promotion, which the schedule requires.
fn take_window(switch_budget: u64, tolerance: u64) -> (u16, u16, u16) {
    let least = u16::try_from((switch_budget + tolerance) / MINIMUMS.0 + 2).expect("a take window in slots");
    (least, least, 2 * least)
}

impl Chain {
    /// Deploys the LogHeads companion of the vault and the schedule over the seed `receiver`, and
    /// returns both.
    pub(super) async fn deploy_schedule(&self, receiver: Address) -> (Address, Address) {
        self.deploy_schedule_with(receiver, LIVENESS, SWITCH_BUDGET_SECS).await
    }

    /// `deploy_schedule` with the heartbeat rule `rule` and the switch budget `switch_budget`, in
    /// seconds.
    pub(super) async fn deploy_schedule_with(
        &self,
        receiver: Address,
        rule: (u64, u64, u16, u16),
        switch_budget: u64,
    ) -> (Address, Address) {
        let from = self.accounts[0];
        let log_heads =
            deploy(&self.provider, from, "LogHeads.sol/LogHeads.json", &(self.vault,).abi_encode_params()).await;
        let (window, maximums) = (take_window(switch_budget, rule.1), (MAXIMUMS.0, rule.1, MAXIMUMS.2, MAXIMUMS.3));
        let args = (self.registry, receiver, log_heads, rule, MINIMUMS, maximums, window, switch_budget, BLOCK_MILLIS);
        let schedule =
            deploy(&self.provider, from, "OperatorSchedule.sol/OperatorSchedule.json", &args.abi_encode_params()).await;
        (schedule, log_heads)
    }

    /// Registers a fresh standby key pair for each of `members` (candidate and its release's id), vouched
    /// by the vault's signer `signer`, from each candidate's own account.
    pub(super) async fn register_standbys(&self, members: &[(Address, B256)], signer: &EnclaveKey) {
        for &(candidate, release) in members {
            let key = EnclaveKey::generate();
            self.register_standby(candidate, release, (Address::from(key.address()), key.pq_public_key()), signer)
                .await;
        }
    }

    /// Registers the pair `key` and `pq` as `candidate`'s standby key for its release `release`, vouched by both
    /// halves of `signer`, from the candidate's own account. The key's blob goes into the key store first, from
    /// the deployer's account, so the registration finds it stored; the digest is the one the node builds for the
    /// blob's code hashes it computes, held to the one the schedule's check reads.
    pub(super) async fn register_standby(
        &self,
        candidate: Address,
        release: B256,
        (key, pq): (Address, &PqPublicKey),
        signer: &EnclaveKey,
    ) {
        let schedule = self.schedule.expect("the schedule is deployed");
        store_key(&self.provider, self.accounts[0], self.key_store, pq).await;
        let expiry = self.latest_timestamp().await + 3_600;
        let [code_hash0, code_hash1] = engine_wire::pq_blob::code_hashes(pq).map(B256::from);
        let pq_key_id = B256::from(pq.key_id());
        let vouch = StandbyVouch {
            candidate,
            key,
            pqKeyId: pq_key_id,
            codeHash0: code_hash0,
            codeHash1: code_hash1,
            release,
            nonce: 1,
            expiry,
        };
        let check = self.view(schedule, standbyCheckCall {}).await;
        let digest = self.view(check, vouchDigestCall { vouch }).await;
        let signed = signer.sign_hybrid(digest.0).expect("AWS-LC signs");
        let call = registerStandbyCall {
            key,
            pqPublicKey: Bytes::from(pq.as_bytes().to_vec()),
            codeHashes: [code_hash0, code_hash1],
            nonce: 1,
            expiry,
            vouch: signed.ecdsa.parse().expect("65 bytes of hex"),
            pqVouch: engine_wire::decode_pq_signature(&signed.pq).expect("an ML-DSA-65 signature").into(),
        }
        .abi_encode();
        let request =
            alloy::rpc::types::TransactionRequest::default().from(candidate).to(schedule).input(call.clone().into());
        if let Err(e) = self.provider.request::<_, Bytes>("eth_call", (request, "latest")).await {
            panic!("registerStandby for {candidate} would revert: {e}");
        }
        self.send(candidate, schedule, call).await;
    }
}
