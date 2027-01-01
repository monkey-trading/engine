//! The replay dispute game a scenario's chain deploys beside its availability contracts. It deploys the take-over
//! extension, the extension, then the game, which deploys its INIT hasher and its proofs contract. It then deploys a
//! stand-in record of each release's program and a step verifier, the stand-in or `Sp1StepVerifier`. The game is
//! deployed unnamed, and the timelock names it, its verifier and its program record in one batch, as the deploy runbook
//! does.

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use k256::ecdsa::SigningKey;

use super::{Chain, DEPLOYER_DIGEST, Disputes};
use crate::checkpoints::scenario::deploy;
use crate::config::FinalityTag;
use crate::tee::EnclaveKey;
use crate::test_support::{CheckpointTerms, DEV_STAMP_TOLERANCE, WARPED_STAMP_TOLERANCE};

sol! {
    function addDisputeContract(address account) external;
    function setVerifier(address verifier) external;
    function setPrograms(address programs) external;
    function record(bytes32 release, bytes32 program) external;
    function currentRelease() external view returns (bytes32);
    function proofs() external view returns (address);
}

/// The game's move time, proof window and session time: an hour each, so the scenario moves at its own pace and warps
/// past a deadline it means to miss.
pub(in crate::custody::tests::election_scenario) const MOVE_SECS: u64 = 3_600;
pub(in crate::custody::tests::election_scenario) const PROOF_WINDOW_SECS: u64 = 3_600;
pub(in crate::custody::tests::election_scenario) const SESSION_SECS: u64 = 3_600;
/// W, the most a side's list may weigh: the deployment's value.
const MAX_LIST_WEIGHT: u64 = 150;
/// The rounds of 16 a command's micro-steps take: the deployment's eight.
pub(in crate::custody::tests::election_scenario) const HORIZON_LEVELS: u8 = 8;
/// The development key whose signature the stand-in step verifier takes for a proof.
pub(in crate::custody::tests::election_scenario) const PROVER_KEY: [u8; 32] = [0x5b; 32];
/// The program that the stand-in release record sets for the vault's current release.
const PROGRAM: B256 = B256::repeat_byte(0x9a);

/// The step verifier a scenario's game names.
#[derive(Clone, Copy, Debug)]
pub(in crate::custody::tests::election_scenario) enum StepVerifier {
    /// The stand-in, which accepts the development key's signature for a proof, under a stand-in program.
    StandIn,
    /// `Sp1StepVerifier`, under `program`. That is the program hash of the release's guest, which the release record
    /// sets for the vault's current release.
    Sp1 { program: B256 },
}

/// The game, as deployed and named.
#[derive(Clone, Copy, Debug)]
pub(in crate::custody::tests::election_scenario) struct Deployed {
    pub game: Address,
}

impl Chain {
    /// `start`, with a vault whose checkpoint store takes at most `max_interval` commands after a checkpoint's parent
    /// and holds stamps to `DEV_STAMP_TOLERANCE` of block time, so a checkpoint goes stale within the scenario's
    /// minutes.
    pub(in crate::custody::tests::election_scenario) async fn start_with_interval_cap(
        enclave: &EnclaveKey,
        deployer_key: &SigningKey,
        max_interval: u64,
    ) -> Self {
        let store = (1, Disputes::FaultProof, Some(max_interval));
        Self::launch(enclave, deployer_key, (DEPLOYER_DIGEST, FinalityTag::Latest), store).await
    }

    /// Deploys the replay dispute game over the vault, its escrow and its availability contract, and has the timelock
    /// name it among the vault's dispute contracts with the stand-in verifier and program record.
    pub(in crate::custody::tests::election_scenario) async fn deploy_dispute(&mut self) -> Deployed {
        self.deploy_dispute_with(StepVerifier::StandIn).await
    }

    /// Deploys the game in the same way as `deploy_dispute`, with `step_verifier` as its verifier and the verifier's
    /// program as the one that the record sets.
    pub(in crate::custody::tests::election_scenario) async fn deploy_dispute_with(
        &mut self,
        step_verifier: StepVerifier,
    ) -> Deployed {
        let contracts = self.availability.expect("a chain started with availability");
        let from = self.accounts[0];
        let genesis = B256::from(engine_core::Engine::new().state_root());
        let times = [MOVE_SECS, PROOF_WINDOW_SECS, SESSION_SECS];
        let (vault, escrow, availability) = (self.vault, contracts.escrow, contracts.availability);
        let terms = (vault, escrow, availability, genesis, times, MAX_LIST_WEIGHT);
        let artefact = "ReplayDisputeTakeOver.sol/ReplayDisputeTakeOver.json";
        let take_over = deploy(&self.provider, from, artefact, &terms.abi_encode_params()).await;
        let terms = (vault, escrow, availability, take_over, genesis, times, MAX_LIST_WEIGHT);
        let artefact = "ReplayDisputeExtension.sol/ReplayDisputeExtension.json";
        let extension = deploy(&self.provider, from, artefact, &terms.abi_encode_params()).await;
        // A uint8 encodes as the word a uint256 of its value does.
        let levels = U256::from(HORIZON_LEVELS);
        let args = (vault, escrow, availability, extension, genesis, times, MAX_LIST_WEIGHT, levels);
        let game =
            deploy(&self.provider, from, "ReplayDispute.sol/ReplayDispute.json", &args.abi_encode_params()).await;
        let proofs = self.view(game, proofsCall {}).await;
        let programs =
            deploy(&self.provider, from, "ReleaseProgramsStandIn.sol/ReleaseProgramsStandIn.json", &[]).await;
        let (verifier, program) = match step_verifier {
            StepVerifier::StandIn => {
                let prover = Address::from(engine_core::eip712::address(prover_key().verifying_key()).0);
                let args = (prover, 1u32).abi_encode_params();
                let artefact = "StepVerifierStandIn.sol/StepVerifierStandIn.json";
                (deploy(&self.provider, from, artefact, &args).await, PROGRAM)
            }
            StepVerifier::Sp1 { program } => {
                let deployed =
                    crate::dispute::prove::session::scenario::deploy_verifier(&self.provider, from, programs);
                (deployed.await, program)
            }
        };
        let release = self.view(self.vault, currentReleaseCall {}).await;
        self.send(from, programs, recordCall { release, program }.abi_encode()).await;
        let store = crate::checkpoints::store::address(engine_core::types::AccountId(self.vault.into()));
        self.govern_each(vec![
            (store, addDisputeContractCall { account: game }.abi_encode()),
            (proofs, setVerifierCall { verifier }.abi_encode()),
            (proofs, setProgramsCall { programs }.abi_encode()),
        ])
        .await;
        Deployed { game }
    }

    /// Mints `amount` of the chain's USDC to `account`, for its bonds.
    pub(in crate::custody::tests::election_scenario) async fn mint_usdc(&self, account: Address, amount: U256) {
        self.send(self.accounts[0], self.usdc, super::mintCall { to: account, amount }.abi_encode()).await;
    }
}

/// The stand-in prover's key.
pub(in crate::custody::tests::election_scenario) fn prover_key() -> SigningKey {
    SigningKey::from_slice(&PROVER_KEY).expect("the stand-in prover's key")
}

/// The store's terms, with its stamp tolerance at `DEV_STAMP_TOLERANCE` under an interval cap, so a checkpoint goes
/// stale within the scenario's minutes, else at the warped scenarios' own.
pub(super) const fn checkpoint_terms(interval_cap: Option<u64>) -> CheckpointTerms {
    let tolerance = if interval_cap.is_some() { DEV_STAMP_TOLERANCE } else { WARPED_STAMP_TOLERANCE };
    crate::test_support::checkpoint_terms(tolerance)
}
