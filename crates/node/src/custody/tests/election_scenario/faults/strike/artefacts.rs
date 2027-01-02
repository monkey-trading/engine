//! The strike scenario's chain pieces: the contracts' calls and events it reads, the artefacts `FaultProof.strike`
//! takes, the checkpoint a thief holding a signer epoch's key forges, the node's own seal and prefix at a seq, and
//! the transactions it sends with room for the promotion a strike runs.

use std::path::Path;

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::rpc::types::{TransactionReceipt, TransactionRequest};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AccountId;

use super::super::super::chain::Chain;
use crate::checkpoints::scenario::transact;
use crate::checkpoints::store::{CheckpointCall, checkpointAtCall, postCheckpointCall};
use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{CheckpointDomain, CheckpointParent, CheckpointV3, CommandSeal, LogEntry};
use crate::tee::EnclaveKey;

sol! {
    struct Artefact { uint8 kind; bytes fields; bytes signature; bytes pqSignature; }
    function commit(bytes32 commitment) external;
    function commitmentOf(Artefact a, Artefact b, address recipient) external view returns (bytes32);
    function strike(Artefact a, Artefact b, address recipient) external returns (uint64, address, uint256);
    function strikePaused() external view returns (bool);
    function PROMOTION_GAS() external view returns (uint256);
    function epochStruck(uint64 epoch) external view returns (bool);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function checkpointEpochAt(uint64 seq) external view returns (uint64);
    function payableFrom(uint64 seq) external view returns (uint256);
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function boundUnder(uint64 turn, uint16 position, uint64 epoch) external view returns (bool);
    function struckEpoch() external view returns (uint64);
    function usedNonces(address account, uint64 nonce) external view returns (bool);
    function lockedBond(address candidate) external view returns (uint256);
    function balanceOf(address account) external view returns (uint256);
    function totalSupply() external view returns (uint256);
    #[derive(Debug, PartialEq, Eq)]
    struct Hold { address member; uint64 heldAt; bool released; uint64 epoch; uint192 amount; }
    function holdOf(uint256 holdId) external view returns (Hold memory);
    function settle(uint64 epoch) external returns (address recipient, uint256 amount);
    struct Withdrawal {
        address account;
        uint256 amount;
        uint64 nonce;
        uint64 approvedSeq;
        uint64 signerEpoch;
        uint64 issuedAt;
        uint64 expiresAt;
    }
    function withdrawalDigest(Withdrawal withdrawal) external view returns (bytes32);
    function withdraw(Withdrawal withdrawal, uint64 checkpointSeq, bytes32[] siblings, bytes signature, bytes pqSignature) external;
    event CheckpointsStruck(
        uint64 indexed epoch, address indexed by, address signer, uint64 firstSeq, uint64 refused, bool hasCheckpoint,
        uint64 latestSeq, address retired
    );
    event EquivocationProven(
        uint64 indexed epoch, uint64 seq, address indexed prover, uint8 kindA, uint8 kindB, bool hybrid, address member,
        address recipient, uint256 taken
    );
    event SignerRetired(address indexed signer, uint64 signerEpoch);
    error ChallengeWindowOpen(uint64 seq, uint256 payableFrom);
    error UnknownCheckpoint();
    error WithdrawalAlreadyPaid();
}

/// The vault's checkpoint store, at the vault's CREATE nonce 2.
pub(super) fn store(chain: &Chain) -> Address {
    crate::checkpoints::store::address(AccountId(chain.vault.into()))
}

/// `FaultProof.Kind`'s numbers, as the contract declares them.
pub(super) const CHECKPOINT: u8 = 0;
pub(super) const HEAD_V2: u8 = 2;
pub(super) const SEAL: u8 = 3;

/// A transaction's gas: room for a strike's slash and the promotion it runs, which a gas estimate would leave out, as
/// the promotion's failure inside its try does not revert the strike. The strike keeps `FaultProof.PROMOTION_GAS`, 10M,
/// for the promotion after its two ML-DSA-65 verifications of about 1.6M gas each.
const STRIKE_GAS: u64 = 19_000_000;

/// The node's own commitment at one seq of its log: the seq, the cumulative command prefix after it, its command's
/// stamp, and its v2 seal with the seal chain's link it signs.
pub(super) struct Sealed {
    pub seq: u64,
    pub prefix: B256,
    pub stamp: u64,
    pub seal: CommandSeal,
    pub link: B256,
}

/// A checkpoint and both halves of its signature, as the store and `FaultProof` take them.
pub(super) struct Forged {
    pub checkpoint: CheckpointCall,
    pub signature: Bytes,
    pub pq: Bytes,
}

/// The node's commitment at seq `seq` of the log in `dir`, a quiescent copy, whose replay `replayed` is: the seal
/// chain walked from the last checkpoint before it, and the seal checked against that link.
pub(super) fn sealed_at(dir: &Path, replayed: &crate::sequencer::Replayed, seq: u64) -> Sealed {
    let (prefix, stamp) = super::super::head_at(dir, replayed, seq);
    let mut link = None;
    let mut seal = None;
    for entry in crate::test_support::log_entries(dir) {
        match entry {
            LogEntry::Checkpoint(checkpoint) => link = Some(checkpoint_link(&checkpoint).expect("a checkpoint link")),
            LogEntry::Command(command) => {
                link = link.map(|previous| command_link(previous, &command).expect("a command link"));
                if command.sequenced.seq == seq {
                    seal = command.seal;
                    break;
                }
            }
            _ => {}
        }
    }
    let (seal, link) = (seal.expect("the command is sealed"), link.expect("a checkpoint before the seq"));
    seal.verify(seq, link).expect("the seal signs the link the chain walks to");
    Sealed { seq, prefix, stamp, seal, link }
}

/// The checkpoint a thief holding `key`, signer epoch `epoch`'s key, signs at `sealed`'s seq over another history: a
/// prefix and seal link the node's log does not hold, and a root whose one leaf approves `amount` USDC base units to
/// `attacker`, extending the vault's latest checkpoint `parent`, naming the assignment `(turn, position, release,
/// generation)`.
pub(super) async fn forge(
    chain: &Chain,
    (key, epoch): (&EnclaveKey, u64),
    sealed: &Sealed,
    parent: (u64, B256),
    assignment: crate::log::Assignment,
    (attacker, amount): (Address, U256),
) -> Forged {
    let parent_stamp = chain.view(store(chain), checkpointAtCall { seq: parent.0 }).await.stamp;
    let root = approval_root(attacker, amount, 0, sealed.seq);
    let v3 = CheckpointV3 {
        prefix: keccak256(b"another history's prefix"),
        stamp: parent_stamp.max(chain.latest_timestamp().await * 1000),
        inputs: B256::ZERO,
        epoch,
        assignment,
        seal_link: keccak256(b"another history's seal link"),
        points: keccak256(b"another history's points"),
    };
    let parent = CheckpointParent { has_checkpoint: true, seq: parent.0, root: parent.1 };
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(chain.vault.into()) };
    let signed = key.sign_checkpoint_v3(domain, sealed.seq, &root.0, parent, &v3).expect("both halves sign");
    let checkpoint = CheckpointCall {
        seq: sealed.seq,
        root,
        hasParent: true,
        parentSeq: parent.seq,
        parentRoot: parent.root,
        prefix: v3.prefix,
        stamp: v3.stamp,
        inputs: v3.inputs,
        epoch,
        turn: assignment.turn,
        position: assignment.position,
        release: assignment.release,
        generation: assignment.generation,
        sealLink: v3.seal_link,
        points: v3.points,
    };
    let pq = crate::log_heads::pq_bytes(&signed.pq).expect("an ML-DSA-65 half");
    Forged { checkpoint, signature: signed.ecdsa.parse().expect("an ECDSA half"), pq: pq.into() }
}

/// Posts `forged` to the vault's checkpoint store from `from`.
pub(super) async fn post(chain: &Chain, from: Address, forged: &Forged) -> TransactionReceipt {
    let call = postCheckpointCall {
        checkpoint: forged.checkpoint.clone(),
        signature: forged.signature.clone(),
        pqSignature: forged.pq.clone(),
    };
    send(chain, from, store(chain), call.abi_encode()).await
}

/// The withdrawal approving `amount` to `account` at `nonce`, approved at `approved_seq`, signed by `key` in signer
/// epoch `epoch` now, with both halves, as the vault's `withdraw` takes it against checkpoint `seq` whose root is the
/// approval's leaf alone (`approval_root`).
pub(super) async fn withdrawal_against(
    chain: &Chain,
    (key, epoch): (&EnclaveKey, u64),
    (account, amount, nonce, approved_seq): (Address, U256, u64, u64),
    seq: u64,
) -> withdrawCall {
    let issued = chain.latest_timestamp().await;
    let withdrawal = Withdrawal {
        account,
        amount,
        nonce,
        approvedSeq: approved_seq,
        signerEpoch: epoch,
        issuedAt: issued,
        expiresAt: issued + 86_400,
    };
    let digest = chain.view(chain.vault, withdrawalDigestCall { withdrawal: withdrawal.clone() }).await;
    let signed = key.sign_hybrid(digest.0).expect("both halves sign");
    let pq = crate::log_heads::pq_bytes(&signed.pq).expect("an ML-DSA-65 half");
    withdrawCall {
        withdrawal,
        checkpointSeq: seq,
        siblings: Vec::new(),
        signature: signed.ecdsa.parse().expect("an ECDSA half"),
        pqSignature: pq.into(),
    }
}

/// The state root of a tree holding one approval leaf, `amount` to `account` at `nonce`, approved at `approved_seq`,
/// as the vault's withdrawal proof checks it with no siblings.
fn approval_root(account: Address, amount: U256, nonce: u64, approved_seq: u64) -> B256 {
    let key = keccak256([&[32u8][..], account.as_slice(), &nonce.to_be_bytes()].concat());
    let value = keccak256((account, amount, nonce, approved_seq).abi_encode_params());
    keccak256([&[0u8][..], key.as_slice(), value.as_slice()].concat())
}

/// `forged`, signed, as an artefact.
pub(super) fn checkpoint(forged: &Forged) -> Artefact {
    Artefact {
        kind: CHECKPOINT,
        fields: forged.checkpoint.abi_encode().into(),
        signature: forged.signature.clone(),
        pqSignature: forged.pq.clone(),
    }
}

/// A v2 head signed under `epoch`, as an artefact.
pub(super) fn head((head, signature, pq): &super::super::heads::Signed, epoch: u64) -> Artefact {
    Artefact {
        kind: HEAD_V2,
        fields: (epoch, super::super::heads::abi(head)).abi_encode_params().into(),
        signature: signature.clone(),
        pqSignature: pq.clone(),
    }
}

/// The node's seal at `sealed`'s seq, as an artefact.
pub(super) fn seal(sealed: &Sealed) -> Artefact {
    let epoch = sealed.seal.epoch.expect("a v2 seal names its epoch");
    Artefact {
        kind: SEAL,
        fields: (sealed.seq, epoch, sealed.link).abi_encode_params().into(),
        signature: sealed.seal.signature.parse().expect("a seal's ECDSA signature"),
        pqSignature: Bytes::new(),
    }
}

/// A v2 command seal `key` signs at `(seq, epoch)` over `link`, as an artefact: what a forger holding the key's ECDSA
/// half can sign over any history.
pub(in crate::custody::tests::election_scenario) fn forged_seal(
    chain: &Chain,
    key: &EnclaveKey,
    (seq, epoch): (u64, u64),
    link: B256,
) -> Artefact {
    let domain = CheckpointDomain { chain_id: 31337, vault: AccountId(chain.vault.into()) };
    let digest = crate::log::command_seal::seal_digest_v2(domain, seq, epoch, link);
    Artefact {
        kind: SEAL,
        fields: (seq, epoch, link).abi_encode_params().into(),
        signature: key.sign_digest(digest).parse().expect("an ECDSA signature"),
        pqSignature: Bytes::new(),
    }
}

/// The commitment `FaultProof` keeps for the proof `a` and `b` paying `recipient`.
pub(super) async fn commitment(chain: &Chain, a: &Artefact, b: &Artefact, recipient: Address) -> B256 {
    let call = commitmentOfCall { a: a.clone(), b: b.clone(), recipient };
    chain.view(chain.dispute_fault_proof, call).await
}

/// `strike(a, b, recipient)` on the vault's fault proof.
pub(in crate::custody::tests::election_scenario) fn strike_call(
    a: &Artefact,
    b: &Artefact,
    recipient: Address,
) -> Vec<u8> {
    strikeCall { a: a.clone(), b: b.clone(), recipient }.abi_encode()
}

/// Sends a transaction from an unlocked account with `STRIKE_GAS`, asserting it succeeds.
pub(in crate::custody::tests::election_scenario) async fn send(
    chain: &Chain,
    from: Address,
    to: Address,
    input: Vec<u8>,
) -> TransactionReceipt {
    let request = TransactionRequest::default().from(from).to(to).input(input.into()).gas_limit(STRIKE_GAS);
    let receipt = transact(&chain.provider, request).await;
    assert!(receipt.status(), "transaction to {to} reverted");
    receipt
}

/// Sends a transaction with `STRIKE_GAS` to the pool while the chain mines only when asked, returning its hash.
pub(super) async fn send_pending(chain: &Chain, from: Address, to: Address, input: Vec<u8>) -> B256 {
    let request = TransactionRequest::default().from(from).to(to).input(input.into()).gas_limit(STRIKE_GAS);
    chain.provider.request("eth_sendTransaction", (request,)).await.expect("the pool takes the transaction")
}

/// The receipt of the mined transaction `hash`.
pub(super) async fn receipt(chain: &Chain, hash: B256) -> TransactionReceipt {
    let receipt: Option<TransactionReceipt> =
        chain.provider.request("eth_getTransactionReceipt", (hash,)).await.expect("a receipt read");
    receipt.expect("the transaction is mined")
}
