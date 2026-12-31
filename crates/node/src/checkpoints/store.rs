//! The vault's checkpoint store (`contracts/src/CheckpointStore.sol`): the contract the vault deploys in its
//! constructor, right after its `ExitVerifier`, at its CREATE nonce 2, which takes posted v3 checkpoints and keeps
//! every field of each. The node relays checkpoints to it and reads a checkpoint's stored fields from it.

use alloy::primitives::{Address, Bytes};
use alloy::sol;
use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::log::{Assignment, Checkpoint, CheckpointParent, CheckpointV3};

// `CheckpointStore`'s ABI, as `contracts/src/CheckpointStore.sol` declares it, and the vault's getter of it.
sol! {
    struct CheckpointCall {
        uint64 seq;
        bytes32 root;
        bool hasParent;
        uint64 parentSeq;
        bytes32 parentRoot;
        bytes32 prefix;
        uint64 stamp;
        bytes32 inputs;
        uint64 epoch;
        uint64 turn;
        uint16 position;
        bytes32 release;
        uint64 generation;
        bytes32 sealLink;
        bytes32 points;
    }
    function postCheckpoint(CheckpointCall checkpoint, bytes signature, bytes pqSignature) external;
    struct StoredCheckpoint {
        bytes32 root;
        bytes32 prefix;
        bytes32 inputs;
        bytes32 sealLink;
        bytes32 points;
        bytes32 release;
        address signer;
        uint64 epoch;
        uint16 position;
        uint64 stamp;
        uint64 turn;
        uint64 generation;
        uint64 postedAt;
    }
    function checkpointAt(uint64 seq) external view returns (StoredCheckpoint memory);
    function checkpointSignerAt(uint64 seq) external view returns (address);
    function checkpointStore() external view returns (address);
    function stampTolerance() external view returns (uint64);
    function maxInterval() external view returns (uint64);
    function challengeWindow() external view returns (uint64);
    function youngCapBps() external view returns (uint16);
    function youngFor() external view returns (uint64);
    function latestPastWindow() external view returns (bool found, uint64 seq, bytes32 root, uint64 since);
    function parentOf(uint64 seq) external view returns (bool hasParent, uint64 parentSeq, bytes32 parentPrefix);
    function payableFrom(uint64 seq) external view returns (uint256);
    function uncappedFrom(uint64 seq) external view returns (uint256);
}

/// The checkpoint store of the vault at `vault`: its CREATE address at nonce 2.
pub(crate) fn address(vault: AccountId) -> Address {
    Address::from(vault.0).create(2)
}

/// The store's `postCheckpoint` call relaying `cp`, with its ML-DSA half as its bytes, or none for a checkpoint
/// that carries none, which the store refuses.
/// Error cases:
/// - `cp` is not a v3 checkpoint, or its root or either signature is malformed
pub(crate) fn post_call(cp: &Checkpoint) -> anyhow::Result<postCheckpointCall> {
    let (Some(parent), Some(v3)) = (cp.parent, cp.v3.as_ref()) else {
        anyhow::bail!("checkpoint {} is not a v3 checkpoint, which alone the checkpoint store takes", cp.seq);
    };
    let pq_signature = match &cp.pq_signature {
        Some(pq) => engine_wire::decode_pq_signature(pq).context("checkpoint's ML-DSA signature is malformed")?,
        None => Vec::new(),
    };
    Ok(postCheckpointCall {
        checkpoint: CheckpointCall {
            seq: cp.seq,
            root: cp.root.parse()?,
            hasParent: parent.has_checkpoint,
            parentSeq: parent.seq,
            parentRoot: parent.root.0.into(),
            prefix: v3.prefix.0.into(),
            stamp: v3.stamp,
            inputs: v3.inputs.0.into(),
            epoch: v3.epoch,
            turn: v3.assignment.turn,
            position: v3.assignment.position,
            release: v3.assignment.release.0.into(),
            generation: v3.assignment.generation,
            sealLink: v3.seal_link.0.into(),
            points: v3.points.0.into(),
        },
        signature: cp.signature.parse::<Bytes>()?,
        pqSignature: pq_signature.into(),
    })
}

/// The checkpoint `call` relays in `domain`, with no signer, which the caller names from the checkpoint it judges
/// the call to serve.
pub(crate) fn decoded(call: &postCheckpointCall, domain: crate::log::CheckpointDomain) -> Checkpoint {
    let c = &call.checkpoint;
    Checkpoint {
        seq: c.seq,
        root: format!("{:#x}", c.root),
        signature: format!("{:#x}", call.signature),
        pq_signature: (!call.pqSignature.is_empty()).then(|| engine_wire::encode_pq_signature(&call.pqSignature)),
        signer: String::new(),
        domain: Some(domain),
        parent: Some(CheckpointParent {
            has_checkpoint: c.hasParent,
            seq: c.parentSeq,
            root: B256::from(c.parentRoot.0),
        }),
        deferred_withdrawals: false,
        v3: Some(CheckpointV3 {
            prefix: B256::from(c.prefix.0),
            stamp: c.stamp,
            inputs: B256::from(c.inputs.0),
            epoch: c.epoch,
            assignment: Assignment {
                turn: c.turn,
                position: c.position,
                release: B256::from(c.release.0),
                generation: c.generation,
            },
            seal_link: B256::from(c.sealLink.0),
            points: B256::from(c.points.0),
        }),
    }
}

/// A field the store keeps of a checkpoint that differs from the log's, named, with both values in its message.
#[derive(Debug)]
pub(crate) struct Differs {
    pub field: &'static str,
    pub message: String,
}

impl std::fmt::Display for Differs {
    /// The message, naming the field and both values.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Differs {}

impl StoredCheckpoint {
    /// What the store keeps at a seq it took no checkpoint at: every field zero.
    #[cfg(test)]
    pub(crate) fn absent() -> Self {
        let zero = alloy::primitives::B256::ZERO;
        Self {
            root: zero,
            prefix: zero,
            inputs: zero,
            sealLink: zero,
            points: zero,
            release: zero,
            signer: Address::ZERO,
            epoch: 0,
            position: 0,
            stamp: 0,
            turn: 0,
            generation: 0,
            postedAt: 0,
        }
    }

    /// Checks that this record, the store's at `cp`'s seq, holds every field `cp` signs and its signer. The fields the
    /// state and the log at the seq fix come first: the root, prefix, inputs digest, seal link and stamp. Then come
    /// those a checkpoint signed again, or over another parent, at the same seq may carry differently: the points root,
    /// epoch, assignment and signer. So the field named is one of the first kind whenever one of them differs.
    /// Error cases:
    /// - the store holds no checkpoint there, or a field differs (`Differs`, naming the first and both values)
    pub(crate) fn check(&self, cp: &Checkpoint) -> anyhow::Result<()> {
        let seq = cp.seq;
        ensure!(self.signer != Address::ZERO, "the checkpoint store holds no checkpoint at seq {seq}");
        let v3 = cp.v3.as_ref().with_context(|| format!("the log's checkpoint at seq {seq} is not v3"))?;
        let root: B256 = cp.root.parse().context("checkpoint root")?;
        let signer: AccountId = cp.signer.parse().context("checkpoint signer")?;
        let word = |value: alloy::primitives::B256| B256::from(value.0);
        let fields = [
            ("root", format!("{root}"), format!("{}", word(self.root))),
            ("prefix", format!("{}", v3.prefix), format!("{}", word(self.prefix))),
            ("inputs", format!("{}", v3.inputs), format!("{}", word(self.inputs))),
            ("seal link", format!("{}", v3.seal_link), format!("{}", word(self.sealLink))),
            ("stamp", v3.stamp.to_string(), self.stamp.to_string()),
            ("points root", format!("{}", v3.points), format!("{}", word(self.points))),
            ("epoch", v3.epoch.to_string(), self.epoch.to_string()),
            ("turn", v3.assignment.turn.to_string(), self.turn.to_string()),
            ("position", v3.assignment.position.to_string(), self.position.to_string()),
            ("release", format!("{}", v3.assignment.release), format!("{}", word(self.release))),
            ("generation", v3.assignment.generation.to_string(), self.generation.to_string()),
            ("signer", format!("{signer}"), format!("{}", AccountId(self.signer.0.0))),
        ];
        for (field, logged, stored) in fields {
            if logged != stored {
                let message = format!("checkpoint {seq}'s {field} is {logged} in the log and {stored} in the vault");
                return Err(Differs { field, message }.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::sol_types::SolCall;

    fn v3_checkpoint() -> Checkpoint {
        let key = crate::tee::EnclaveKey::test_key();
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([7; 20]) };
        let parent = CheckpointParent { has_checkpoint: true, seq: 4, root: B256::from([4; 32]) };
        let v3 = CheckpointV3 {
            prefix: B256::from([1; 32]),
            stamp: 1_800_000_000_000,
            inputs: B256::ZERO,
            epoch: 2,
            assignment: Assignment { turn: 9, position: 1, release: B256::from([3; 32]), generation: 5 },
            seal_link: B256::from([6; 32]),
            points: B256::from([8; 32]),
        };
        let root = [9; 32];
        let signed = key.sign_checkpoint_v3(domain, 12, &root, parent, &v3).unwrap();
        Checkpoint {
            parent: Some(parent),
            seq: 12,
            root: format!("0x{}", hex::encode(root)),
            signature: signed.ecdsa,
            pq_signature: Some(signed.pq),
            signer: key.address_hex(),
            domain: Some(domain),
            deferred_withdrawals: true,
            v3: Some(v3),
        }
    }

    /// The call relays every field and both halves, and decodes back to the checkpoint it relays.
    #[test]
    fn a_post_call_decodes_to_its_checkpoint() {
        let cp = v3_checkpoint();
        let call = post_call(&cp).unwrap();
        let decoded = postCheckpointCall::abi_decode_validate(&call.abi_encode()).unwrap();
        let back = super::decoded(&decoded, cp.domain.unwrap());
        assert_eq!(back, Checkpoint { signer: String::new(), deferred_withdrawals: false, ..cp.clone() });
        let v2 = Checkpoint { v3: None, ..cp };
        assert!(post_call(&v2).is_err(), "the store takes v3 alone");
    }

    /// A stored record matches the checkpoint it holds, and names the first field that differs, a field the state and
    /// the log fix before one a checkpoint signed again may carry differently.
    #[test]
    fn a_stored_record_is_checked_field_by_field() {
        let cp = v3_checkpoint();
        let v3 = cp.v3.unwrap();
        let word = |value: B256| alloy::primitives::B256::from(value.0);
        let stored = StoredCheckpoint {
            root: word(cp.root.parse().unwrap()),
            prefix: word(v3.prefix),
            inputs: word(v3.inputs),
            sealLink: word(v3.seal_link),
            points: word(v3.points),
            release: word(v3.assignment.release),
            signer: Address::from(crate::tee::EnclaveKey::test_key().address()),
            epoch: v3.epoch,
            position: v3.assignment.position,
            stamp: v3.stamp,
            turn: v3.assignment.turn,
            generation: v3.assignment.generation,
            postedAt: 1_800_000_001,
        };
        stored.check(&cp).unwrap();
        let other = StoredCheckpoint { stamp: v3.stamp + 1, ..stored.clone() };
        let error = other.check(&cp).unwrap_err().to_string();
        assert!(error.contains("stamp"), "{error}");
        let both = StoredCheckpoint { points: alloy::primitives::B256::repeat_byte(3), ..other.clone() };
        let error = both.check(&cp).unwrap_err();
        let field = error.downcast_ref::<Differs>().map(|differs| differs.field);
        assert_eq!(field, Some("stamp"), "a false stamp named before a points root that differs too");
        let absent = StoredCheckpoint { signer: Address::ZERO, ..stored };
        assert!(absent.check(&cp).is_err(), "no checkpoint at the seq");
    }
}
