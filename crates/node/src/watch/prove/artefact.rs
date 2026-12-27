//! The signed artefacts a proof of equivocation takes, as `FaultProof.strike` reads them
//! (`contracts/src/FaultProof.sol`): a v3 checkpoint, an `engine.log-head.v1` or `v2` head, an
//! `engine.command-origin.seal.v2` command seal, or an `engine.response.v2` answer or `engine.frame.v2` stream frame,
//! each with what it says of its signer epoch's history at its seq. Two conflict as the contract judges it: one epoch
//! and seq, and a different state root, command prefix or seal link where both name one. A seal, and a frame between
//! chain points, carries an ECDSA half alone, so a conflict that holds one strikes and pays nothing; every other
//! artefact carries both halves.

use alloy::primitives::{Address, B256, Bytes, keccak256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::checkpoints::store::postCheckpointCall;
use crate::log::{Checkpoint, CommandSeal};
use crate::log_heads::SignedHead;
use crate::log_heads::v2::HeadV2Call;

// `FaultProof`'s ABI, and the checkpoint store's and `LogHeads`' parts a proof reads, as `contracts/src/` declares
// them.
sol! {
    struct Artefact { uint8 kind; bytes fields; bytes signature; bytes pqSignature; }
    function commit(bytes32 commitment) external;
    function commitments(bytes32 commitment) external view returns (uint256 blockNumber);
    function strike(Artefact a, Artefact b, address recipient)
        external
        returns (uint64 epoch, address member, uint256 taken);
    function rewards(uint64 epoch) external view returns (
        address recipient, uint64 committedAt, address member, uint64 settlesAt, address token, uint256 amount
    );
    function paid(uint64 epoch) external view returns (bool);
    function settle(uint64 epoch) external returns (address recipient, uint256 amount);
    function strikes(uint64 epoch) external view returns (uint256);
    function post(
        uint64 seq, bytes32 link, uint64 parentSeq, bytes32 parentLink, bytes signature, bytes pqSignature
    ) external;
    event EquivocationProven(
        uint64 indexed epoch, uint64 seq, address indexed prover, uint8 kindA, uint8 kindB, bool hybrid, address member,
        address recipient, uint256 taken
    );
    event RewardPaid(uint64 indexed epoch, address indexed recipient, uint256 amount);
    event CheckpointsStruck(
        uint64 indexed epoch, address indexed by, address signer, uint64 firstSeq, uint64 refused, bool hasCheckpoint,
        uint64 latestSeq, address retired
    );
    error NotConflicting();
    error InvalidSigner();
    error InvalidPqSignature();
    error PromotionGasShort(uint256 left);
    error NotDisputeContract(address account);
    error UnknownEpoch(uint64 epoch);
    error NoReward(uint64 epoch);
    error AlreadyPaid(uint64 epoch);
    error RewardOpen(uint64 epoch, uint256 settlesAt);
}

/// An artefact's kind, numbered as `FaultProof.Kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Checkpoint,
    HeadV1,
    HeadV2,
    Seal,
    Answer,
    Frame,
}

/// Where the watcher holds an artefact from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    /// A checkpoint the vault's checkpoint store accepted, in the signed form its posting transaction carried.
    Vault,
    /// A head `LogHeads` took, in the signed form its posting transaction carried.
    LogHeads,
    /// The copy of the log: a checkpoint entry, or a command's seal.
    Copy,
    /// A signed head the watcher keeps, which the operator's stream carried or `LogHeads` took.
    Kept,
    /// A v2 answer or frame a client handed the watcher in its file (`[prove.client]`).
    Client,
    /// A v2 frame the operator's stream carried that a chain point signs: at the point, or just before a bare point.
    Stream,
}

/// One signed artefact, with what it says of its signer epoch's history at its seq: the state root, command prefix
/// and seal link where its kind names them, and the turn assignment it signs, `(0, 0)` for none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signed {
    pub kind: Kind,
    pub source: Source,
    pub epoch: u64,
    pub seq: u64,
    pub root: Option<B256>,
    pub prefix: Option<B256>,
    pub seal_link: Option<B256>,
    pub turn: u64,
    pub position: u16,
    /// `Artefact.fields`, `signature` and `pqSignature` as `FaultProof` takes them.
    pub fields: Bytes,
    pub signature: Bytes,
    pub pq_signature: Bytes,
}

impl Kind {
    /// `FaultProof.Kind`'s number for it.
    pub(crate) fn code(self) -> u8 {
        match self {
            Kind::Checkpoint => 0,
            Kind::HeadV1 => 1,
            Kind::HeadV2 => 2,
            Kind::Seal => 3,
            Kind::Answer => 4,
            Kind::Frame => 5,
        }
    }

    /// The domain tag of a v2 answer's or frame's digest; `None` for any other kind.
    pub(crate) fn v2_tag(self) -> Option<&'static [u8]> {
        match self {
            Kind::Answer => Some(engine_wire::RESPONSE_TAG_V2),
            Kind::Frame => Some(engine_wire::FRAME_TAG_V2),
            Kind::Checkpoint | Kind::HeadV1 | Kind::HeadV2 | Kind::Seal => None,
        }
    }
}

impl Signed {
    /// The checkpoint `call` posts or relays, signed under its own epoch.
    pub(crate) fn checkpoint(call: &postCheckpointCall, source: Source) -> Self {
        let c = &call.checkpoint;
        Signed {
            kind: Kind::Checkpoint,
            source,
            epoch: c.epoch,
            seq: c.seq,
            root: Some(c.root),
            prefix: Some(c.prefix),
            seal_link: Some(c.sealLink),
            turn: c.turn,
            position: c.position,
            fields: c.abi_encode().into(),
            signature: call.signature.clone(),
            pq_signature: call.pqSignature.clone(),
        }
    }

    /// The copy's checkpoint entry `entry`, a v3 checkpoint with both halves.
    /// Error cases:
    /// - it is not a v3 checkpoint, or a field or half is malformed (`checkpoints::store::post_call`)
    pub(crate) fn entry(entry: &Checkpoint) -> anyhow::Result<Self> {
        let call = crate::checkpoints::store::post_call(entry)?;
        anyhow::ensure!(!call.pqSignature.is_empty(), "checkpoint {} carries no ML-DSA half", entry.seq);
        Ok(Self::checkpoint(&call, Source::Copy))
    }

    /// The copy's v2 seal `seal` of the command at `seq`, over the seal chain's link `link` there.
    /// Error cases:
    /// - it is a v1 seal, which names no seq or epoch, or its signature is malformed
    pub(crate) fn seal(seq: u64, seal: &CommandSeal, link: B256) -> anyhow::Result<Self> {
        let epoch = seal.epoch.with_context(|| format!("the seal at seq {seq} is a v1 seal, which names no epoch"))?;
        Ok(Signed {
            kind: Kind::Seal,
            source: Source::Copy,
            epoch,
            seq,
            root: None,
            prefix: None,
            seal_link: Some(link),
            turn: 0,
            position: 0,
            fields: (seq, epoch, link).abi_encode_params().into(),
            signature: seal.signature.parse().with_context(|| format!("the seal at seq {seq}'s signature"))?,
            pq_signature: Bytes::new(),
        })
    }

    /// The signed v2 head `head`, from `source`.
    /// Error cases:
    /// - a half is malformed
    pub(crate) fn head_v2(head: &SignedHead, source: Source) -> anyhow::Result<Self> {
        let call: HeadV2Call = head.head.call();
        Ok(Signed {
            kind: Kind::HeadV2,
            source,
            epoch: head.epoch,
            seq: call.seq,
            root: None,
            prefix: Some(call.link),
            seal_link: None,
            turn: call.turn,
            position: call.position,
            fields: (head.epoch, call).abi_encode_params().into(),
            signature: head.signature.parse().context("a head's ECDSA half")?,
            pq_signature: crate::log_heads::pq_bytes(&head.pq_signature)?.into(),
        })
    }

    /// The v1 head `call` posted under signer epoch `epoch`.
    pub(crate) fn head_v1(epoch: u64, call: &postCall) -> Self {
        Signed {
            kind: Kind::HeadV1,
            source: Source::LogHeads,
            epoch,
            seq: call.seq,
            root: None,
            prefix: Some(call.link),
            seal_link: None,
            turn: 0,
            position: 0,
            fields: (epoch, call.seq, call.link, call.parentSeq, call.parentLink).abi_encode_params().into(),
            signature: call.signature.clone(),
            pq_signature: call.pqSignature.clone(),
        }
    }

    /// A v2 answer or frame (`kind`) naming `head`, whose inner hash is `inner`, with its ECDSA half and, but for a frame
    /// no chain point signs, its ML-DSA half, from `source`.
    pub(crate) fn v2(
        kind: Kind,
        (head, inner): (&engine_wire::Head, B256),
        (signature, pq_signature): (Bytes, Bytes),
        source: Source,
    ) -> Self {
        let fields = (head.epoch, head.turn, head.position, head.seq, B256::from(head.prefix), inner);
        Signed {
            kind,
            source,
            epoch: head.epoch,
            seq: head.seq,
            root: None,
            prefix: Some(B256::from(head.prefix)),
            seal_link: None,
            turn: head.turn,
            position: head.position,
            fields: fields.abi_encode_params().into(),
            signature,
            pq_signature,
        }
    }

    /// A v2 frame the operator's stream carried that a chain point signs; `None` if a half does not decode.
    pub(crate) fn stream_frame(frame: &crate::liveness::link::frames::KeptFrame) -> Option<Self> {
        let signature: Bytes = frame.sig.parse().ok()?;
        let pq: Bytes = engine_wire::decode_pq_signature(&frame.pq).ok()?.into();
        Some(Self::v2(Kind::Frame, (&frame.head, B256::from(frame.inner)), (signature, pq), Source::Stream))
    }

    /// The digest a v2 answer's or frame's halves sign, recomputed from its fields as `FaultProof.answerDigest` does;
    /// `None` for any other kind, or fields that do not decode.
    pub(crate) fn v2_digest(&self, chain_id: u64, vault: Address) -> Option<[u8; 32]> {
        let tag = self.kind.v2_tag()?;
        let (epoch, turn, position, seq, prefix, inner) =
            <(u64, u64, u16, u64, B256, B256)>::abi_decode_params(&self.fields).ok()?;
        let head = engine_wire::Head { epoch, turn, position, seq, prefix: prefix.0 };
        let deployment = engine_wire::Deployment { chain_id, vault: vault.into_array() };
        Some(engine_wire::digest_of_inner(tag, &deployment, &head, &inner.0))
    }

    /// Whether it carries both halves of its signer's signature: all but a seal, and a frame no chain point signs.
    pub(crate) fn hybrid(&self) -> bool {
        match self.kind {
            Kind::Seal => false,
            Kind::Answer | Kind::Frame => !self.pq_signature.is_empty(),
            Kind::Checkpoint | Kind::HeadV1 | Kind::HeadV2 => true,
        }
    }

    /// It as `FaultProof` takes it.
    pub(crate) fn artefact(&self) -> Artefact {
        Artefact {
            kind: self.kind.code(),
            fields: self.fields.clone(),
            signature: self.signature.clone(),
            pqSignature: self.pq_signature.clone(),
        }
    }
}

/// Whether `a` and `b` conflict as `FaultProof._conflicts` judges two artefacts of one epoch and seq: a different
/// root, prefix or seal link where both name one. A seal names no prefix, so it is never compared with one.
pub(crate) fn conflicts(a: &Signed, b: &Signed) -> bool {
    let differ = |x: Option<B256>, y: Option<B256>| matches!((x, y), (Some(x), Some(y)) if x != y);
    a.epoch == b.epoch
        && a.seq == b.seq
        && (differ(a.root, b.root) || differ(a.prefix, b.prefix) || differ(a.seal_link, b.seal_link))
}

/// Whether a proof of `a` and `b` can pay: both carry both halves, and one names a turn, so `FaultProof` can name the
/// member whose assignment it was. A pair whose artefacts both name turn zero names no member, and only strikes.
pub(crate) fn pays(a: &Signed, b: &Signed) -> bool {
    a.hybrid() && b.hybrid() && (a.turn != 0 || b.turn != 0)
}

/// The positions of every pair of `artefacts` that proves a conflict, best first: those that can pay before those that
/// only strike, as a pair holding a seal does; among equals in the order given. Lazy, so a caller that takes the first
/// it can use never visits the rest, however many conflicting heads a signer made.
pub(crate) fn pairs(artefacts: &[Signed]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let of = move |paying: bool| {
        (0..artefacts.len()).flat_map(move |i| (i + 1..artefacts.len()).map(move |j| (i, j))).filter(move |&(i, j)| {
            let (a, b) = (&artefacts[i], &artefacts[j]);
            pays(a, b) == paying && conflicts(a, b)
        })
    };
    of(true).chain(of(false))
}

/// The commitment `FaultProof.commitmentOf(a, b, recipient)` computes: the keccak-256 of the proof's own hash and the
/// recipient, which names neither artefact. Computed here, so no provider sees the proof before its commitment lands.
pub(crate) fn commitment(a: &Artefact, b: &Artefact, recipient: Address) -> B256 {
    let proof = keccak256((a.clone(), b.clone()).abi_encode_params());
    keccak256((proof, recipient).abi_encode_params())
}

/// The calldata of `strike(a, b, recipient)`.
pub(crate) fn strike_call(a: &Signed, b: &Signed, recipient: Address) -> Vec<u8> {
    strikeCall { a: a.artefact(), b: b.artefact(), recipient }.abi_encode()
}

/// What a revert's data names: the `FaultProof` or checkpoint store error whose selector it starts with, by its
/// signature, or its bytes.
pub(crate) fn revert_reason(data: &[u8]) -> String {
    use alloy::sol_types::SolError;
    let known = [
        (NotConflicting::SELECTOR, NotConflicting::SIGNATURE),
        (InvalidSigner::SELECTOR, InvalidSigner::SIGNATURE),
        (InvalidPqSignature::SELECTOR, InvalidPqSignature::SIGNATURE),
        (PromotionGasShort::SELECTOR, PromotionGasShort::SIGNATURE),
        (NotDisputeContract::SELECTOR, NotDisputeContract::SIGNATURE),
        (UnknownEpoch::SELECTOR, UnknownEpoch::SIGNATURE),
        (NoReward::SELECTOR, NoReward::SIGNATURE),
        (AlreadyPaid::SELECTOR, AlreadyPaid::SIGNATURE),
        (RewardOpen::SELECTOR, RewardOpen::SIGNATURE),
    ];
    match known.iter().find(|(selector, _)| data.starts_with(selector)) {
        Some((_, signature)) => (*signature).to_owned(),
        None if data.is_empty() => "no revert data".to_owned(),
        None => format!("0x{}", hex::encode(data)),
    }
}

/// A pair's identity: the hash of the two artefacts as `FaultProof` takes them, in either order.
pub(crate) fn pair_id(a: &Signed, b: &Signed) -> B256 {
    pair_of(artefact_hash(a), artefact_hash(b))
}

/// An artefact's hash as `FaultProof` takes it.
pub(crate) fn artefact_hash(artefact: &Signed) -> B256 {
    keccak256(artefact.artefact().abi_encode())
}

/// The identity of the pair of artefacts whose hashes are `x` and `y`, in either order.
pub(crate) fn pair_of(x: B256, y: B256) -> B256 {
    let (first, second) = if x <= y { (x, y) } else { (y, x) };
    keccak256([first.0, second.0].concat())
}

#[cfg(test)]
mod tests;
