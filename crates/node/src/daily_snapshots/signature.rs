//! The enclave key's hybrid signature over a daily snapshot: its deployment, its checkpoint's offset in the log and
//! root, the SHA-256 of its engine's encoding (`state_digest`), which binds the parts of the state the root leaves
//! out, the SHA-256s of the replay state it carries and of its history anchors, each as written, and its signer's PQ
//! key id (`tee::stored`). A start from a snapshot takes the state and what it carries only on the word of the pair
//! that signed the snapshot's checkpoint, as the vault records it for that checkpoint's signer epoch, so it requires
//! this signature by that same pair (`open_signed`); a replay in ranges, which compares the states where its ranges
//! meet, needs none, and `engine replay --custody-config` checks it against the vault's epochs
//! (`replay_audit::pq`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use engine_core::types::AccountId;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::Sha256;
use sha3::{Digest, Keccak256};

use crate::daily_snapshots::{DailySnapshot, MAX_SNAPSHOT_BYTES, SCHEMA, ensure_engine, ensure_named};
use crate::log::{Checkpoint, CheckpointDomain, Offset};
use crate::sequencer::replay::Carried;
use crate::tee::{EnclaveKey, SignerPair, StoredSignature, verify_stored};

/// What signs the daily snapshots a node writes: its enclave key, which signs its checkpoints, in its
/// deployment.
#[derive(Clone)]
pub(crate) struct Signing {
    pub key: Arc<EnclaveKey>,
    pub domain: CheckpointDomain,
}

/// A daily snapshot whose signature, by `signer`, the pair the vault records for its checkpoint, covers its state and
/// what it carries, read from `path` with its indexes rebuilt (`open_signed`).
pub(crate) struct Signed {
    pub snapshot: DailySnapshot,
    pub signer: SignerPair,
    pub path: PathBuf,
}

#[cfg(test)]
impl Signing {
    /// The published mock key, in a stand-in deployment: for a test whose snapshots no member starts from.
    pub(crate) fn for_tests() -> Self {
        let domain = CheckpointDomain { chain_id: 1, vault: AccountId([0x11; 20]) };
        Self { key: Arc::new(EnclaveKey::test_key()), domain }
    }
}

/// The SHA-256s a snapshot's signature covers besides its checkpoint's: its engine's encoding, the replay state
/// it carries and its history anchors, each as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Covered {
    pub state: [u8; 32],
    pub carried: [u8; 32],
    pub history: [u8; 32],
}

impl Signing {
    /// The hybrid signature over the snapshot of the checkpoint at `offset` with `root`, whose parts hash to
    /// `covered`.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign(&self, offset: Offset, root: B256, covered: Covered) -> anyhow::Result<StoredSignature> {
        self.key.sign_stored(|pq_key_id| digest(self.domain, offset, root, covered, pq_key_id))
    }
}

/// The digest a daily snapshot's signature signs: a tag no other signature of the enclave's uses, the
/// deployment, the checkpoint's offset and root, the SHA-256s of what the snapshot holds besides, and the signer's
/// PQ key id.
pub(crate) fn digest(
    domain: CheckpointDomain,
    offset: Offset,
    root: B256,
    covered: Covered,
    pq_key_id: B256,
) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.daily-snapshot.v3");
    hash.update(domain.chain_id.to_be_bytes());
    hash.update(domain.vault.0);
    hash.update(offset.seq.to_be_bytes());
    hash.update(offset.index.to_be_bytes());
    hash.update(root.0);
    hash.update(covered.state);
    hash.update(covered.carried);
    hash.update(covered.history);
    hash.update(pq_key_id.0);
    hash.finalize().into()
}

/// The SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    <Sha256 as sha2::Digest>::digest(bytes).into()
}

/// What a daily snapshot of the format this build writes signs, and its signature: its offset, its checkpoint, the
/// SHA-256s of its parts as written, and both halves with the ML-DSA key it carries.
pub(crate) struct Covering {
    pub offset: Offset,
    pub checkpoint: Checkpoint,
    pub covered: Covered,
    pub signed: StoredSignature,
}

/// A snapshot of the format this build writes, its parts' bytes held as they are.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    schema: u32,
    offset: Offset,
    checkpoint: Checkpoint,
    #[serde(borrow)]
    engine: &'a RawValue,
    state: String,
    #[serde(borrow)]
    carried: &'a RawValue,
    #[serde(borrow)]
    history: &'a RawValue,
    signature: String,
    pq_public_key: String,
    pq_signature: String,
}

/// The parts of a snapshot its signature covers by their SHA-256s, as written.
struct Parts<'a> {
    engine: &'a RawValue,
    carried: &'a RawValue,
    history: &'a RawValue,
}

impl Covering {
    /// Checks that the snapshot's signature is `expected`'s in `domain` (`tee::verify_stored`).
    /// Error cases:
    /// - its checkpoint's root is malformed, or its signature is not `expected`'s
    pub(crate) fn verify(&self, domain: CheckpointDomain, expected: SignerPair) -> anyhow::Result<()> {
        let root: B256 = self.checkpoint.root.parse().context("the snapshot's checkpoint root")?;
        let (offset, covered) = (self.offset, self.covered);
        verify_stored(expected, |pq_key_id| digest(domain, offset, root, covered, pq_key_id), &self.signed)
    }
}

/// What the daily snapshot at `path` signs and its signature, of the format this build writes, its engine's bytes
/// hashing to the state it names, read whole and nothing decoded but its envelope.
/// Error cases:
/// - as `open_signed`'s for its format, its name, offset and checkpoint, and its state digest
pub(crate) fn covering(path: &Path) -> anyhow::Result<Covering> {
    let text = read_text(path)?;
    envelope(path, &text).map(|(covering, _)| covering)
}

/// Reads the daily snapshot at `path` for a start, in `domain`: of the format this build writes, at most
/// `MAX_SNAPSHOT_BYTES` long, whose engine's bytes as written hash to the state its signature covers, with the replay
/// state and history anchors it carries as written, whose checkpoint is `expected`'s, the pair the vault records for
/// that checkpoint's signer epoch, and whose hybrid signature is by that pair (`Covering::verify`); then its engine
/// and replay state are decoded, the engine checked to stand at its offset with what a start needs, as `load` checks
/// it, its resting-order index rebuilt from its accounts' orders and its transient indexes restored. The signature is
/// checked before anything is decoded, so only what such a signer vouched for reaches the engine's own code. Its root
/// and the replay state's agreement with the engine are the caller's to check (`Replay::resume`).
/// Error cases:
/// - the file cannot be read, is longer than the bound, or is not a snapshot of the format this build writes
/// - its name, offset and checkpoint name different offsets (`ensure_named`), or its engine does not stand at its
///   offset or predates `V27` or custody finality (`ensure_engine`)
/// - its engine's bytes do not hash to the state it names, its checkpoint is signed by another address than
///   `expected`'s, or its signature is malformed or not `expected`'s in `domain`
/// - its replay state does not decode
pub(crate) fn open_signed(path: &Path, domain: CheckpointDomain, expected: SignerPair) -> anyhow::Result<Signed> {
    let text = read_text(path)?;
    let (covering, Parts { engine, carried, history }) = envelope(path, &text)?;
    let checkpoint_signer: AccountId =
        covering.checkpoint.signer.parse().context("the snapshot's checkpoint signer")?;
    ensure!(
        checkpoint_signer == expected.address,
        "daily snapshot {}'s checkpoint is signed by {checkpoint_signer}, not {}",
        path.display(),
        expected.address
    );
    covering.verify(domain, expected).with_context(|| {
        format!(
            "daily snapshot {} is not signed by {checkpoint_signer}, its checkpoint's signer, in this deployment",
            path.display()
        )
    })?;
    let decoded: Carried = serde_json::from_str(carried.get())
        .with_context(|| format!("decoding daily snapshot {}'s replay state", path.display()))?;
    let history = Some(RawValue::from_string(history.get().to_owned()).context("the snapshot's history anchors")?);
    let engine: Engine = serde_json::from_str(engine.get())
        .with_context(|| format!("decoding daily snapshot {}'s engine", path.display()))?;
    drop(text);
    let Covering { offset, checkpoint, covered, signed } = covering;
    let mut snapshot = DailySnapshot {
        schema: SCHEMA,
        offset,
        checkpoint,
        engine,
        state: Some(hex::encode(covered.state)),
        carried: Some(decoded),
        history,
        signature: Some(signed.signature),
        pq_public_key: Some(signed.pq_public_key),
        pq_signature: Some(signed.pq_signature),
    };
    ensure_engine(path, &snapshot)?;
    snapshot.engine.rebuild_resting();
    snapshot.engine.restore_indexes();
    Ok(Signed { snapshot, signer: expected, path: path.to_owned() })
}

/// The daily snapshot at `path` as text: at most `MAX_SNAPSHOT_BYTES` long, and of no earlier format by its first
/// bytes, where every writer puts its format, read with no parse of the whole file.
/// Error cases:
/// - the file cannot be read, is longer than the bound, or names an earlier format
fn read_text(path: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::metadata(path).with_context(|| format!("opening daily snapshot {}", path.display()))?.len();
    ensure!(bytes <= MAX_SNAPSHOT_BYTES, "daily snapshot {} is longer than the bound", path.display());
    let text = std::fs::read_to_string(path).with_context(|| format!("reading daily snapshot {}", path.display()))?;
    ensure!(
        !super::earlier_format(text.as_bytes()),
        "daily snapshot {} is of an earlier format, which carries no hybrid signature for a start, not {SCHEMA}",
        path.display()
    );
    Ok(text)
}

/// The envelope of the snapshot `text`, read from `path`, of the format this build writes, named by its offset, whose
/// engine's bytes hash to the state it names.
/// Error cases:
/// - `text` is not a snapshot of the format this build writes
/// - its name, offset and checkpoint name different offsets (`ensure_named`)
/// - its state digest is not 32 bytes of hex, or not the SHA-256 of its engine's bytes
fn envelope<'a>(path: &Path, text: &'a str) -> anyhow::Result<(Covering, Parts<'a>)> {
    let Envelope {
        schema,
        offset,
        checkpoint,
        engine,
        state,
        carried,
        history,
        signature,
        pq_public_key,
        pq_signature,
    } = serde_json::from_str(text)
        .with_context(|| format!("daily snapshot {} is not one of format {SCHEMA}", path.display()))?;
    ensure!(schema == SCHEMA, "daily snapshot {} is of format {schema}, not {SCHEMA}", path.display());
    ensure_named(path, offset, &checkpoint)?;
    let state: [u8; 32] = hex::decode(state.trim_start_matches("0x"))
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .with_context(|| format!("daily snapshot {}'s state digest is not 32 bytes of hex", path.display()))?;
    ensure!(
        sha256(engine.get().as_bytes()) == state,
        "daily snapshot {}'s state is not the state its signature covers",
        path.display()
    );
    let covered =
        Covered { state, carried: sha256(carried.get().as_bytes()), history: sha256(history.get().as_bytes()) };
    let signed = StoredSignature { signature, pq_public_key, pq_signature };
    Ok((Covering { offset, checkpoint, covered, signed }, Parts { engine, carried, history }))
}
