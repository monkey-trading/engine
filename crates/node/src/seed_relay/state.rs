//! The Fulu and Gloas `BeaconState`s (consensus specifications at v1.7.0-beta.5, mainnet preset), field
//! by field: what a serialized state's fields hash to, and the two branches `SeedRelay` checks from its
//! root, to `fork.current_version` and to one epoch's RANDAO mix. The state comes from a beacon API the
//! host reaches, so every length and offset is checked before it is read, and the root it gives is
//! compared with the beacon block's `state_root` before anything is sent.

mod fields;

use alloy::primitives::B256;
use anyhow::{Context, bail, ensure};

use crate::seed_relay::ssz::{active_fields, branch, hash, pack, progressive_branch};
use crate::seed_relay::state::fields::{FULU, Field, GLOAS};

/// An Electra-layout state's fields fill a 64-leaf tree.
const STATE_DEPTH: usize = 6;
pub(crate) const FORK_FIELD: usize = 3;
pub(crate) const RANDAO_MIXES_FIELD: usize = 13;
const SLOT_FIELD: usize = 2;
/// `Fork` is `(previous_version, current_version, epoch)`, a 4-leaf tree.
const FORK_DEPTH: usize = 2;
pub(crate) const EPOCHS_PER_HISTORICAL_VECTOR: u64 = 65536;
const MIXES_DEPTH: usize = 16;
const SLOTS_PER_EPOCH: u64 = 32;
/// Where `fork.current_version` sits in every fork's serialized state: after `genesis_time`,
/// `genesis_validators_root`, `slot` and `fork.previous_version`.
const CURRENT_VERSION_AT: usize = 8 + 32 + 8 + 4;

/// How a fork's `BeaconState` is merkleized, as `SeedRelay.forkLayout` names it, which fixes where
/// `fork` and `randao_mixes` sit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// The fields fill a 64-leaf tree: Electra's and Fulu's states, of which the relayer reads Fulu's.
    Electra,
    /// A progressive container (EIP-7495) of 46 fields, all active: Gloas's states.
    Gloas,
}

/// What proves one epoch's RANDAO mix from a state: `SeedRelay`'s witness, less the block header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixProof {
    pub slot: u64,
    pub state_root: B256,
    pub fork_version: [u8; 4],
    /// From `fork.current_version` up to the state root.
    pub fork_proof: Vec<B256>,
    pub mix: B256,
    /// From the mix up to the state root.
    pub mix_proof: Vec<B256>,
}

impl Layout {
    /// The fields of the states the relayer reads in this layout.
    fn fields(self) -> &'static [Field] {
        match self {
            Layout::Electra => &FULU,
            Layout::Gloas => &GLOAS,
        }
    }

    /// The state's root from its fields' roots, and the siblings of field `field` up to it.
    /// Error cases:
    /// - none in practice; see `branch` and `progressive_branch`
    fn branch(self, roots: &[[u8; 32]], field: usize) -> anyhow::Result<([u8; 32], Vec<B256>)> {
        match self {
            Layout::Electra => branch(roots.to_vec(), STATE_DEPTH, field),
            Layout::Gloas => {
                let (root, mut siblings) = progressive_branch(roots, field)?;
                let active = active_fields(roots.len());
                siblings.push(B256::from(active));
                Ok((hash(&root, &active), siblings))
            }
        }
    }
}

/// The `fork.current_version` a serialized state names, read before its root is known: the root it
/// hashes to decides whether the state is the header's.
/// Error cases:
/// - the state is too short to hold it
pub fn fork_version(state: &[u8]) -> anyhow::Result<[u8; 4]> {
    let version = state.get(CURRENT_VERSION_AT..CURRENT_VERSION_AT + 4).context("a state too short for a fork")?;
    Ok(version.try_into().expect("four bytes"))
}

/// `MixProof` for the mix at the end of `epoch`, from a serialized state of `layout`.
/// Error cases:
/// - see `prove_mixes`
pub fn prove_mix(state: &[u8], layout: Layout, epoch: u64) -> anyhow::Result<MixProof> {
    Ok(prove_mixes(state, layout, &[epoch])?.remove(0))
}

/// A `MixProof` for the mix at the end of each of `epochs`, from a serialized state of `layout` hashed
/// once.
/// Error cases:
/// - the bytes are not a state of the layout, or one past the slot at which `randao_mixes` reuses an
///   epoch's index, or one where an epoch has not ended
pub fn prove_mixes(state: &[u8], layout: Layout, epochs: &[u64]) -> anyhow::Result<Vec<MixProof>> {
    let fields = split(state, layout.fields())?;
    let slot = u64::from_le_bytes(fields[SLOT_FIELD].try_into().context("slot")?);
    for &epoch in epochs {
        let first_after = |epochs: u64| epoch.checked_add(epochs)?.checked_mul(SLOTS_PER_EPOCH);
        ensure!(first_after(1).is_some_and(|end| slot >= end), "the state's slot {slot} is not past epoch {epoch}");
        ensure!(
            first_after(EPOCHS_PER_HISTORICAL_VECTOR).is_none_or(|reuse| slot < reuse),
            "the state's slot {slot} has reused epoch {epoch}'s mix index"
        );
    }
    let roots = layout
        .fields()
        .iter()
        .zip(&fields)
        .map(|(field, bytes)| field.root(bytes))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let (state_root, top_to_fork) = layout.branch(&roots, FORK_FIELD)?;
    let (_, top_to_mixes) = layout.branch(&roots, RANDAO_MIXES_FIELD)?;
    // `previous_version`, `current_version` and `epoch`, one chunk each.
    let fork = fields[FORK_FIELD];
    let fork_leaves = vec![pack(&fork[..4])[0], pack(&fork[4..8])[0], pack(&fork[8..])[0]];
    let (fork_root, fork_proof) = branch(fork_leaves, FORK_DEPTH, 1)?;
    ensure!(fork_root == roots[FORK_FIELD], "the fork's branch does not give the fork's root");
    let fork_version: [u8; 4] = fork[4..8].try_into().context("fork version")?;
    let fork_proof: Vec<B256> = fork_proof.into_iter().chain(top_to_fork).collect();
    let mixes = pack(fields[RANDAO_MIXES_FIELD]);
    epochs
        .iter()
        .map(|&epoch| {
            let index = (epoch % EPOCHS_PER_HISTORICAL_VECTOR) as usize;
            let (_, mix_proof) = branch(mixes.clone(), MIXES_DEPTH, index)?;
            Ok(MixProof {
                slot,
                state_root: B256::from(state_root),
                fork_version,
                fork_proof: fork_proof.clone(),
                mix: B256::from(mixes[index]),
                mix_proof: mix_proof.into_iter().chain(top_to_mixes.iter().copied()).collect(),
            })
        })
        .collect()
}

/// The state's fields' serializations, in order: each fixed field in place, and each variable one
/// between its offset and the next.
/// Error cases:
/// - the fixed part is cut short, or the offsets do not run in order from its end to the end
fn split<'a>(state: &'a [u8], fields: &[Field]) -> anyhow::Result<Vec<&'a [u8]>> {
    let fixed: usize = fields.iter().map(|field| field.fixed_size().unwrap_or(4)).sum();
    ensure!(state.len() >= fixed, "{} bytes are fewer than the state's fixed part", state.len());
    let mut spans = Vec::with_capacity(fields.len());
    let mut variable = Vec::new();
    let mut at = 0;
    for field in fields {
        match field.fixed_size() {
            Some(size) => {
                spans.push(Some((at, at + size)));
                at += size;
            }
            None => {
                let offset = u32::from_le_bytes(state[at..at + 4].try_into().context("offset")?) as usize;
                variable.push((spans.len(), offset));
                spans.push(None);
                at += 4;
            }
        }
    }
    let ends = variable.iter().skip(1).map(|(_, offset)| *offset).chain([state.len()]);
    let mut previous = fixed;
    for ((index, start), end) in variable.iter().copied().zip(ends) {
        if start != previous || end < start {
            bail!("the state's offsets do not run in order from {fixed} to {}", state.len());
        }
        spans[index] = Some((start, end));
        previous = end;
    }
    Ok(spans.into_iter().map(|span| span.map(|(start, end)| &state[start..end]).unwrap_or_default()).collect())
}

/// A state of `layout` at `slot` with every list empty, `version` as both fork versions, and each
/// `randao_mixes` index holding `mix` of the latest epoch at or before the state's to use it, the
/// dev scenario's stand-in for a beacon node's.
#[cfg(test)]
pub(crate) fn synthetic_state(layout: Layout, slot: u64, version: [u8; 4], mix: impl Fn(u64) -> [u8; 32]) -> Vec<u8> {
    use crate::seed_relay::state::fields::{PAYLOAD_BID_HEAD, PAYLOAD_HEADER_HEAD, PAYLOAD_HEADER_TAIL};

    let fields = layout.fields();
    let fixed_len: usize = fields.iter().map(|field| field.fixed_size().unwrap_or(4)).sum();
    let epoch = slot / SLOTS_PER_EPOCH;
    let (mut fixed, mut variable) = (Vec::new(), Vec::new());
    for (index, field) in fields.iter().enumerate() {
        let Some(size) = field.fixed_size() else {
            fixed.extend(u32::try_from(fixed_len + variable.len()).unwrap().to_le_bytes());
            // A container with a list inside holds its fixed part and an offset to the list's end.
            let (head, tail) = match field {
                Field::PayloadHeader => {
                    (PAYLOAD_HEADER_HEAD.iter().sum::<usize>(), PAYLOAD_HEADER_TAIL.iter().sum::<usize>())
                }
                Field::PayloadBid => (PAYLOAD_BID_HEAD.iter().sum(), 32),
                _ => continue,
            };
            let mut container = vec![0u8; head + 4 + tail];
            container[head..head + 4].copy_from_slice(&u32::try_from(head + 4 + tail).unwrap().to_le_bytes());
            variable.extend(container);
            continue;
        };
        match index {
            SLOT_FIELD => fixed.extend(slot.to_le_bytes()),
            FORK_FIELD => fixed.extend(version.iter().chain(&version).copied().chain(epoch.to_le_bytes())),
            RANDAO_MIXES_FIELD => fixed.extend((0..EPOCHS_PER_HISTORICAL_VECTOR).flat_map(|index| {
                let behind = (epoch + EPOCHS_PER_HISTORICAL_VECTOR - index) % EPOCHS_PER_HISTORICAL_VECTOR;
                epoch.checked_sub(behind).map(&mix).unwrap_or_default()
            })),
            _ => fixed.extend(vec![0u8; size]),
        }
    }
    fixed.extend(variable);
    fixed
}

#[cfg(test)]
mod tests;
