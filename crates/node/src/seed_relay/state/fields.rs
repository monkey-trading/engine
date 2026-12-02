//! The `BeaconState`'s fields by fork, as far as hashing them needs: their SSZ types, and the roots
//! their serializations give (consensus specifications at v1.7.0-beta.5, mainnet preset).

use anyhow::{Context, ensure};

use crate::seed_relay::ssz::{
    active_fields, container_root, element_list_root, hash, merkleize, merkleize_progressive, mix_in_length, pack,
    packed_list_root, progressive_element_root, progressive_packed_root,
};

pub(super) const VALIDATOR: [usize; 8] = [48, 32, 8, 1, 8, 8, 8, 8];
const ETH1_DATA: [usize; 3] = [32, 8, 32];
const HISTORICAL_SUMMARY: [usize; 2] = [32, 32];
pub(super) const PENDING_DEPOSIT: [usize; 5] = [48, 32, 8, 96, 8];
const PENDING_PARTIAL_WITHDRAWAL: [usize; 3] = [8, 8, 8];
const PENDING_CONSOLIDATION: [usize; 2] = [8, 8];
/// `ExecutionPayloadHeader` before its `extra_data`, which sits between `timestamp` and
/// `base_fee_per_gas`.
pub(super) const PAYLOAD_HEADER_HEAD: [usize; 10] = [32, 20, 32, 32, 256, 32, 8, 8, 8, 8];
pub(super) const PAYLOAD_HEADER_TAIL: [usize; 6] = [32, 32, 32, 32, 8, 8];
const MAX_EXTRA_DATA_BYTES: usize = 32;
const BUILDER: [usize; 6] = [48, 1, 20, 8, 8, 8];
const BUILDER_PENDING_WITHDRAWAL: [usize; 3] = [20, 8, 8];
const WITHDRAWAL: [usize; 4] = [8, 8, 20, 8];
/// `BuilderPendingPayment`: `weight`, a `BuilderPendingWithdrawal`, and `proposer_index`.
const BUILDER_PENDING_PAYMENT: usize = 8 + 36 + 8;
/// `ExecutionPayloadBid`'s 12 fields: 10 fixed ones, then `blob_kzg_commitments`, a list of 48-byte
/// commitments its offset points to, then `execution_requests_root`.
pub(super) const PAYLOAD_BID_HEAD: [usize; 10] = [32, 32, 32, 32, 20, 8, 8, 8, 8, 8];
const PAYLOAD_BID_FIELDS: usize = 12;
/// `PayloadTimelinessCommitteeWindow`: 96 committees of 512 validator indices.
const PTC_WINDOW: usize = 96;
const PTC_SIZE: usize = 512;

/// A field's SSZ type, as far as hashing it needs.
#[derive(Clone, Copy)]
pub(super) enum Field {
    /// A fixed-size container of these field sizes, or a basic type or short byte vector (one size).
    Fixed(&'static [usize]),
    /// `Vector[Root, n]` or `Vector[Bytes32, n]`.
    Roots(usize),
    /// `Vector[uint64, n]`, packed.
    Integers(usize),
    /// `List[Root, limit]`.
    RootList(u64),
    /// A list of fixed-size containers of these field sizes.
    Elements(&'static [usize], u64),
    /// `List[uint64, limit]` or `List[uint8, limit]`: the integer size and the limit.
    PackedList(usize, u64),
    /// `SyncCommittee`: 512 public keys and their aggregate.
    SyncCommittee,
    /// `ExecutionPayloadHeader`, variable in size through its `extra_data`.
    PayloadHeader,
    /// `Bitvector[n]`.
    Bits(usize),
    /// A `ProgressiveList` of fixed-size containers of these field sizes.
    ProgressiveElements(&'static [usize]),
    /// A `ProgressiveList` of integers of this size.
    ProgressivePacked(usize),
    /// `BuilderPendingPayments`: 64 `BuilderPendingPayment`s.
    PendingPayments,
    /// `PayloadTimelinessCommitteeWindow`.
    PtcWindow,
    /// `ExecutionPayloadBid`, a progressive container, variable in size through its commitments.
    PayloadBid,
}

/// The Fulu `BeaconState`'s 38 fields, in order.
pub(super) const FULU: [Field; 38] = [
    Field::Fixed(&[8]),                                    // genesis_time
    Field::Fixed(&[32]),                                   // genesis_validators_root
    Field::Fixed(&[8]),                                    // slot
    Field::Fixed(&[4, 4, 8]),                              // fork
    Field::Fixed(&[8, 8, 32, 32, 32]),                     // latest_block_header
    Field::Roots(8192),                                    // block_roots
    Field::Roots(8192),                                    // state_roots
    Field::RootList(1 << 24),                              // historical_roots
    Field::Fixed(&ETH1_DATA),                              // eth1_data
    Field::Elements(&ETH1_DATA, 2048),                     // eth1_data_votes
    Field::Fixed(&[8]),                                    // eth1_deposit_index
    Field::Elements(&VALIDATOR, 1 << 40),                  // validators
    Field::PackedList(8, 1 << 40),                         // balances
    Field::Roots(65536),                                   // randao_mixes
    Field::Integers(8192),                                 // slashings
    Field::PackedList(1, 1 << 40),                         // previous_epoch_participation
    Field::PackedList(1, 1 << 40),                         // current_epoch_participation
    Field::Fixed(&[1]),                                    // justification_bits
    Field::Fixed(&[8, 32]),                                // previous_justified_checkpoint
    Field::Fixed(&[8, 32]),                                // current_justified_checkpoint
    Field::Fixed(&[8, 32]),                                // finalized_checkpoint
    Field::PackedList(8, 1 << 40),                         // inactivity_scores
    Field::SyncCommittee,                                  // current_sync_committee
    Field::SyncCommittee,                                  // next_sync_committee
    Field::PayloadHeader,                                  // latest_execution_payload_header
    Field::Fixed(&[8]),                                    // next_withdrawal_index
    Field::Fixed(&[8]),                                    // next_withdrawal_validator_index
    Field::Elements(&HISTORICAL_SUMMARY, 1 << 24),         // historical_summaries
    Field::Fixed(&[8]),                                    // deposit_requests_start_index
    Field::Fixed(&[8]),                                    // deposit_balance_to_consume
    Field::Fixed(&[8]),                                    // exit_balance_to_consume
    Field::Fixed(&[8]),                                    // earliest_exit_epoch
    Field::Fixed(&[8]),                                    // consolidation_balance_to_consume
    Field::Fixed(&[8]),                                    // earliest_consolidation_epoch
    Field::Elements(&PENDING_DEPOSIT, 1 << 27),            // pending_deposits
    Field::Elements(&PENDING_PARTIAL_WITHDRAWAL, 1 << 27), // pending_partial_withdrawals
    Field::Elements(&PENDING_CONSOLIDATION, 1 << 18),      // pending_consolidations
    Field::Integers(64),                                   // proposer_lookahead
];

/// The Gloas `BeaconState`'s 46 fields, in order, all active in its progressive container: Fulu's, with
/// its per-validator and pending lists progressive (`historical_roots`, `eth1_data_votes` and
/// `historical_summaries` keep their limits), `latest_block_hash` in place of the execution payload
/// header, and the builders' fields after `proposer_lookahead`.
pub(super) const GLOAS: [Field; 46] = [
    Field::Fixed(&[8]),                                      // genesis_time
    Field::Fixed(&[32]),                                     // genesis_validators_root
    Field::Fixed(&[8]),                                      // slot
    Field::Fixed(&[4, 4, 8]),                                // fork
    Field::Fixed(&[8, 8, 32, 32, 32]),                       // latest_block_header
    Field::Roots(8192),                                      // block_roots
    Field::Roots(8192),                                      // state_roots
    Field::RootList(1 << 24),                                // historical_roots
    Field::Fixed(&ETH1_DATA),                                // eth1_data
    Field::Elements(&ETH1_DATA, 2048),                       // eth1_data_votes
    Field::Fixed(&[8]),                                      // eth1_deposit_index
    Field::ProgressiveElements(&VALIDATOR),                  // validators
    Field::ProgressivePacked(8),                             // balances
    Field::Roots(65536),                                     // randao_mixes
    Field::Integers(8192),                                   // slashings
    Field::ProgressivePacked(1),                             // previous_epoch_participation
    Field::ProgressivePacked(1),                             // current_epoch_participation
    Field::Fixed(&[1]),                                      // justification_bits
    Field::Fixed(&[8, 32]),                                  // previous_justified_checkpoint
    Field::Fixed(&[8, 32]),                                  // current_justified_checkpoint
    Field::Fixed(&[8, 32]),                                  // finalized_checkpoint
    Field::ProgressivePacked(8),                             // inactivity_scores
    Field::SyncCommittee,                                    // current_sync_committee
    Field::SyncCommittee,                                    // next_sync_committee
    Field::Fixed(&[32]),                                     // latest_block_hash
    Field::Fixed(&[8]),                                      // next_withdrawal_index
    Field::Fixed(&[8]),                                      // next_withdrawal_validator_index
    Field::Elements(&HISTORICAL_SUMMARY, 1 << 24),           // historical_summaries
    Field::Fixed(&[8]),                                      // deposit_requests_start_index
    Field::Fixed(&[8]),                                      // deposit_balance_to_consume
    Field::Fixed(&[8]),                                      // exit_balance_to_consume
    Field::Fixed(&[8]),                                      // earliest_exit_epoch
    Field::Fixed(&[8]),                                      // consolidation_balance_to_consume
    Field::Fixed(&[8]),                                      // earliest_consolidation_epoch
    Field::ProgressiveElements(&PENDING_DEPOSIT),            // pending_deposits
    Field::ProgressiveElements(&PENDING_PARTIAL_WITHDRAWAL), // pending_partial_withdrawals
    Field::ProgressiveElements(&PENDING_CONSOLIDATION),      // pending_consolidations
    Field::Integers(64),                                     // proposer_lookahead
    Field::ProgressiveElements(&BUILDER),                    // builders
    Field::Fixed(&[8]),                                      // next_withdrawal_builder_index
    Field::Bits(8192),                                       // execution_payload_availability
    Field::PendingPayments,                                  // builder_pending_payments
    Field::ProgressiveElements(&BUILDER_PENDING_WITHDRAWAL), // builder_pending_withdrawals
    Field::PayloadBid,                                       // latest_execution_payload_bid
    Field::ProgressiveElements(&WITHDRAWAL),                 // payload_expected_withdrawals
    Field::PtcWindow,                                        // ptc_window
];

impl Field {
    /// The field's size in the state's fixed part, or `None` for a variable-size field, which an
    /// offset stands in for.
    pub(super) fn fixed_size(self) -> Option<usize> {
        match self {
            Field::Fixed(sizes) => Some(sizes.iter().sum()),
            Field::Roots(count) => Some(32 * count),
            Field::Integers(count) => Some(8 * count),
            Field::SyncCommittee => Some(48 * 512 + 48),
            Field::Bits(count) => Some(count / 8),
            Field::PendingPayments => Some(64 * BUILDER_PENDING_PAYMENT),
            Field::PtcWindow => Some(PTC_WINDOW * PTC_SIZE * 8),
            Field::RootList(_)
            | Field::Elements(..)
            | Field::PackedList(..)
            | Field::PayloadHeader
            | Field::ProgressiveElements(_)
            | Field::ProgressivePacked(_)
            | Field::PayloadBid => None,
        }
    }

    /// The field's `hash_tree_root` from its serialization.
    /// Error cases:
    /// - the bytes do not fit the field's type
    pub(super) fn root(self, bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
        match self {
            Field::Fixed(sizes) if sizes.len() == 1 => {
                ensure!(bytes.len() == sizes[0], "a {}-byte field holds {} bytes", sizes[0], bytes.len());
                Ok(pack(bytes)[0])
            }
            Field::Fixed(sizes) => container_root(bytes, sizes),
            Field::Roots(count) => merkleize(pack(bytes), count as u64),
            Field::Integers(count) => merkleize(pack(bytes), (8 * count as u64).div_ceil(32)),
            Field::RootList(limit) => {
                ensure!(bytes.len().is_multiple_of(32), "a list of roots holds {} bytes", bytes.len());
                Ok(mix_in_length(merkleize(pack(bytes), limit)?, (bytes.len() / 32) as u64))
            }
            Field::Elements(sizes, limit) => {
                element_list_root(bytes, sizes.iter().sum(), limit, |element| container_root(element, sizes))
            }
            Field::PackedList(size, limit) => packed_list_root(bytes, size, limit),
            Field::SyncCommittee => {
                let (keys, aggregate) = bytes.split_at(48 * 512);
                let keys = keys.chunks(48).map(|key| merkleize(pack(key), 2)).collect::<anyhow::Result<_>>()?;
                Ok(hash(&merkleize(keys, 512)?, &merkleize(pack(aggregate), 2)?))
            }
            Field::PayloadHeader => payload_header_root(bytes),
            Field::Bits(count) => merkleize(pack(bytes), (count as u64).div_ceil(256)),
            Field::ProgressiveElements(sizes) => {
                progressive_element_root(bytes, sizes.iter().sum(), |element| container_root(element, sizes))
            }
            Field::ProgressivePacked(size) => progressive_packed_root(bytes, size),
            Field::PendingPayments => {
                let payments = bytes.chunks(BUILDER_PENDING_PAYMENT).map(pending_payment_root);
                merkleize(payments.collect::<anyhow::Result<_>>()?, 64)
            }
            Field::PtcWindow => {
                let committees =
                    bytes.chunks(PTC_SIZE * 8).map(|committee| merkleize(pack(committee), (PTC_SIZE * 8 / 32) as u64));
                merkleize(committees.collect::<anyhow::Result<_>>()?, PTC_WINDOW as u64)
            }
            Field::PayloadBid => payload_bid_root(bytes),
        }
    }
}

/// `ExecutionPayloadHeader`'s root: its fixed fields, then `extra_data`, a list of at most 32 bytes
/// its offset points to, at the end.
/// Error cases:
/// - the header is cut short, its offset is not its fixed part's end, or `extra_data` is too long
fn payload_header_root(bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
    let head: usize = PAYLOAD_HEADER_HEAD.iter().sum();
    let tail: usize = PAYLOAD_HEADER_TAIL.iter().sum();
    let fixed = head + 4 + tail;
    ensure!(bytes.len() >= fixed, "an execution payload header of {} bytes is cut short", bytes.len());
    let offset = u32::from_le_bytes(bytes[head..head + 4].try_into().context("offset")?) as usize;
    ensure!(offset == fixed, "an execution payload header's extra data starts at {offset}, not {fixed}");
    let extra = &bytes[fixed..];
    ensure!(extra.len() <= MAX_EXTRA_DATA_BYTES, "extra data of {} bytes exceeds 32", extra.len());
    let mut chunks = Vec::with_capacity(17);
    let mut at = 0;
    for &size in &PAYLOAD_HEADER_HEAD {
        chunks.push(field_chunk(&bytes[at..at + size])?);
        at += size;
    }
    chunks.push(mix_in_length(merkleize(pack(extra), 1)?, extra.len() as u64));
    at += 4;
    for &size in &PAYLOAD_HEADER_TAIL {
        chunks.push(field_chunk(&bytes[at..at + size])?);
        at += size;
    }
    let count = chunks.len() as u64;
    merkleize(chunks, count)
}

/// `ExecutionPayloadBid`'s root: its fields' progressive root beside its 12 active fields, with
/// `blob_kzg_commitments` a progressive list of 48-byte commitments its offset points to, at the end.
/// Error cases:
/// - the bid is cut short, its offset is not its fixed part's end, or the commitments are not whole
fn payload_bid_root(bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
    let head: usize = PAYLOAD_BID_HEAD.iter().sum();
    let fixed = head + 4 + 32;
    ensure!(bytes.len() >= fixed, "an execution payload bid of {} bytes is cut short", bytes.len());
    let offset = u32::from_le_bytes(bytes[head..head + 4].try_into().context("offset")?) as usize;
    ensure!(offset == fixed, "an execution payload bid's commitments start at {offset}, not {fixed}");
    let mut chunks = Vec::with_capacity(PAYLOAD_BID_FIELDS);
    let mut at = 0;
    for &size in &PAYLOAD_BID_HEAD {
        chunks.push(field_chunk(&bytes[at..at + size])?);
        at += size;
    }
    chunks.push(progressive_element_root(&bytes[fixed..], 48, |commitment| merkleize(pack(commitment), 2))?);
    chunks.push(field_chunk(&bytes[head + 4..fixed])?);
    Ok(hash(&merkleize_progressive(&chunks)?, &active_fields(PAYLOAD_BID_FIELDS)))
}

/// A `BuilderPendingPayment`'s root: `weight`, its withdrawal's root, and `proposer_index`.
/// Error cases:
/// - the payment is not 52 bytes
fn pending_payment_root(bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
    ensure!(bytes.len() == BUILDER_PENDING_PAYMENT, "a pending payment of {} bytes", bytes.len());
    let withdrawal = container_root(&bytes[8..44], &BUILDER_PENDING_WITHDRAWAL)?;
    merkleize(vec![pack(&bytes[..8])[0], withdrawal, pack(&bytes[44..])[0]], 3)
}

/// One field's chunk in a container: itself if it fits in one, else its packed tree's root.
/// Error cases:
/// - none in practice; see `merkleize`
fn field_chunk(bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
    if bytes.len() <= 32 { Ok(pack(bytes)[0]) } else { merkleize(pack(bytes), bytes.len().div_ceil(32) as u64) }
}
