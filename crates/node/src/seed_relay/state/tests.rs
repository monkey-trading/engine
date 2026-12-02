//! The state's field roots and branches, checked against mainnet's Fulu fields and Sepolia's Gloas
//! fields and their roots, recorded in `tests/fixtures/seed-relay-state-fields.json` and
//! `tests/fixtures/seed-relay-gloas-state-fields.json`.

use super::*;
use crate::seed_relay::ssz::{container_root, is_valid_merkle_branch};
use crate::seed_relay::state::fields::{PENDING_DEPOSIT, VALIDATOR};

const FULU_VERSION: [u8; 4] = [6, 0, 0, 0];
const GLOAS_VERSION: [u8; 4] = [0x90, 0, 0, 0x76];
const PTC_WINDOW_FIELD: usize = 45;
const PTC_WINDOW_BYTES: usize = 96 * 512 * 8;
/// Each layout with the generalized indices `SeedRelay` checks: `fork.current_version`'s and
/// `randao_mixes`', and the lengths of the branches to them and to a mix.
const LAYOUTS: [Indices; 2] =
    [(Layout::Electra, FULU_VERSION, 269, 77, (8, 22)), (Layout::Gloas, GLOAS_VERSION, 169, 360, (7, 24))];

/// A layout, a fork version in it, its two generalized indices, and its two branches' lengths.
type Indices = (Layout, [u8; 4], usize, usize, (usize, usize));

#[test]
fn a_proof_from_a_state_verifies_at_the_indices_the_relay_checks() {
    let epoch = 500_000;
    for (layout, version, fork_index, mixes_index, lengths) in LAYOUTS {
        let state = synthetic_state(layout, (epoch + 3) * SLOTS_PER_EPOCH + 5, version, dev_mix);
        let proof = prove_mix(&state, layout, epoch).unwrap();
        assert_eq!(proof.mix.0, dev_mix(epoch));
        assert_eq!(proof.fork_version, version);
        assert_eq!((proof.fork_proof.len(), proof.mix_proof.len()), lengths, "{layout:?}");
        let mut leaf = [0u8; 32];
        leaf[..4].copy_from_slice(&version);
        assert!(is_valid_merkle_branch(leaf, &proof.fork_proof, fork_index, proof.state_root.0), "{layout:?}");
        let mix_index = (mixes_index << MIXES_DEPTH) | (epoch % EPOCHS_PER_HISTORICAL_VECTOR) as usize;
        assert!(is_valid_merkle_branch(proof.mix.0, &proof.mix_proof, mix_index, proof.state_root.0));
        // Another epoch's mix sits elsewhere: the branch for this one does not prove it.
        assert!(!is_valid_merkle_branch(dev_mix(epoch - 1), &proof.mix_proof, mix_index, proof.state_root.0));
        assert!(!is_valid_merkle_branch(proof.mix.0, &proof.mix_proof, mix_index - 1, proof.state_root.0));
        // The other layout's indices are refused, as `SeedRelay` refuses them: at another depth.
        let (_, _, other_fork, other_mixes, _) = LAYOUTS.into_iter().find(|other| other.0 != layout).unwrap();
        assert!(!is_valid_merkle_branch(leaf, &proof.fork_proof, other_fork, proof.state_root.0));
        let other_mix = (other_mixes << MIXES_DEPTH) | (epoch % EPOCHS_PER_HISTORICAL_VECTOR) as usize;
        assert!(!is_valid_merkle_branch(proof.mix.0, &proof.mix_proof, other_mix, proof.state_root.0));
    }
}

/// The consensus specifications' light client indices at v1.7.0-beta.5 name fields where each layout
/// puts them: `FINALIZED_ROOT_GINDEX` (the second leaf of `finalized_checkpoint`, field 20), and
/// `CURRENT_SYNC_COMMITTEE_GINDEX` and `NEXT_SYNC_COMMITTEE_GINDEX` (fields 22 and 23), Electra's and
/// Gloas's.
#[test]
fn each_layout_puts_fields_at_the_specifications_indices() {
    let roots: Vec<[u8; 32]> = (0u8..46).map(|i| [i.wrapping_mul(7) ^ 0x33; 32]).collect();
    for (layout, finalized_root, current, next) in [(Layout::Electra, 169, 86, 87), (Layout::Gloas, 735, 2945, 2946)] {
        let roots = &roots[..layout.fields().len()];
        for (field, gindex) in [(20, finalized_root / 2), (22, current), (23, next)] {
            let (root, siblings) = layout.branch(roots, field).unwrap();
            assert!(is_valid_merkle_branch(roots[field], &siblings, gindex, root), "{layout:?} field {field}");
        }
    }
}

#[test]
fn a_state_read_in_another_layout_is_refused() {
    let slot = 500_001 * SLOTS_PER_EPOCH;
    let fulu = synthetic_state(Layout::Electra, slot, FULU_VERSION, dev_mix);
    let gloas = synthetic_state(Layout::Gloas, slot, GLOAS_VERSION, dev_mix);
    assert!(prove_mix(&fulu, Layout::Gloas, 500_000).is_err());
    assert!(prove_mix(&gloas, Layout::Electra, 500_000).is_err());
    assert_eq!(fork_version(&gloas).unwrap(), GLOAS_VERSION);
    assert_eq!(fork_version(&fulu).unwrap(), FULU_VERSION);
    assert!(fork_version(&fulu[..CURRENT_VERSION_AT + 3]).is_err());
}

#[test]
fn a_state_whose_epoch_has_not_ended_or_has_reused_its_index_is_refused() {
    let epoch = 500_000;
    let last_slot = (epoch + 1) * SLOTS_PER_EPOCH - 1;
    for (layout, version, ..) in LAYOUTS {
        let state = |slot| synthetic_state(layout, slot, version, dev_mix);
        let early = prove_mix(&state(last_slot), layout, epoch).unwrap_err();
        assert!(early.to_string().contains("not past epoch"), "{early:#}");
        prove_mix(&state(last_slot + 1), layout, epoch).unwrap();
        let reuse = (epoch + EPOCHS_PER_HISTORICAL_VECTOR) * SLOTS_PER_EPOCH;
        let late = prove_mix(&state(reuse), layout, epoch).unwrap_err();
        assert!(late.to_string().contains("reused"), "{late:#}");
        prove_mix(&state(reuse - 1), layout, epoch).unwrap();
    }
}

#[test]
fn a_cut_or_misordered_state_is_refused() {
    let epoch = 500_000;
    // The last list's elements: Fulu's pending consolidations, Gloas's expected withdrawals.
    for ((layout, version, ..), last) in LAYOUTS.into_iter().zip(["16-byte elements", "44-byte elements"]) {
        let state = synthetic_state(layout, (epoch + 1) * SLOTS_PER_EPOCH, version, dev_mix);
        let fields = layout.fields();
        let fixed: usize = fields.iter().map(|field| field.fixed_size().unwrap_or(4)).sum();
        assert!(prove_mix(&state[..fixed - 1], layout, epoch).unwrap_err().to_string().contains("fixed part"));
        // A payload header or bid is the one variable field with content, so cutting the end cuts it.
        assert!(prove_mix(&state[..state.len() - 1], layout, epoch).is_err());
        // The first offset must point at the end of the fixed part.
        let first_offset: usize = fields[..7].iter().map(|field| field.fixed_size().unwrap()).sum();
        let mut shifted = state.clone();
        shifted[first_offset..first_offset + 4].copy_from_slice(&(fixed as u32 + 1).to_le_bytes());
        assert!(prove_mix(&shifted, layout, epoch).unwrap_err().to_string().contains("offsets"));
        // Trailing bytes after the last list make it a list of partial elements.
        let mut padded = state;
        padded.push(0);
        assert!(prove_mix(&padded, layout, epoch).unwrap_err().to_string().contains(last), "{layout:?}");
    }
}

/// Fields of mainnet's state at slot 15583232, whose root matched its block's state root, each with
/// the root that state gave it: every list and container type the state holds non-empty there, and
/// validators and pending deposits whose every field is non-zero as elements.
#[test]
fn mainnet_fields_hash_to_the_roots_their_state_gave_them() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/seed-relay-state-fields.json")).unwrap();
    let fields = fixture["fields"].as_array().unwrap();
    assert!(fields.len() >= 12);
    for field in fields {
        let index = field["index"].as_u64().unwrap() as usize;
        assert_eq!(
            FULU[index].root(&decode(&field["bytes"])).unwrap().to_vec(),
            decode(&field["root"]),
            "field {index}"
        );
    }
    for (name, sizes) in [("validators", &VALIDATOR[..]), ("pendingDeposits", &PENDING_DEPOSIT[..])] {
        for element in fixture[name].as_array().unwrap() {
            assert_eq!(container_root(&decode(&element["bytes"]), sizes).unwrap().to_vec(), decode(&element["root"]));
        }
    }
}

/// Sepolia's Gloas state at slot 11706912, whose root matched its block's state root: every field's
/// root, which together give the state root, and the bytes of each field whose type Gloas brought,
/// non-empty where that state holds it so, `ptc_window`'s compressed apart.
#[test]
fn sepolia_gloas_fields_hash_to_the_roots_their_state_gave_them() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/seed-relay-gloas-state-fields.json")).unwrap();
    let roots: Vec<[u8; 32]> =
        fixture["roots"].as_array().unwrap().iter().map(|root| decode(root).try_into().unwrap()).collect();
    assert_eq!(roots.len(), GLOAS.len());
    let fields = fixture["fields"].as_array().unwrap();
    assert!(fields.len() >= 10);
    for field in fields {
        let index = field["index"].as_u64().unwrap() as usize;
        assert_eq!(GLOAS[index].root(&decode(&field["bytes"])).unwrap(), roots[index], "field {index}");
    }
    let window = include_bytes!("../../../tests/fixtures/seed-relay-gloas-ptc-window.ssz.zst");
    let window = zstd::bulk::decompress(window, PTC_WINDOW_BYTES).unwrap();
    assert_eq!(GLOAS[PTC_WINDOW_FIELD].root(&window).unwrap(), roots[PTC_WINDOW_FIELD]);
    let state_root: [u8; 32] = decode(&fixture["stateRoot"]).try_into().unwrap();
    let (root, to_fork) = Layout::Gloas.branch(&roots, FORK_FIELD).unwrap();
    assert_eq!(root, state_root);
    // `fork` is node 42 and `randao_mixes` node 360, the relay's indices less their last levels.
    assert!(is_valid_merkle_branch(roots[FORK_FIELD], &to_fork, 42, state_root));
    let (_, to_mixes) = Layout::Gloas.branch(&roots, RANDAO_MIXES_FIELD).unwrap();
    assert!(is_valid_merkle_branch(roots[RANDAO_MIXES_FIELD], &to_mixes, 360, state_root));
}

/// Records that fixture from a downloaded state, refusing one whose root is not the expected one:
/// `SEED_RELAY_STATE=<state.ssz> SEED_RELAY_STATE_ROOT=<0x…> cargo test -p engine-node --lib
/// seed_relay::state::tests::record_mainnet_fields -- --ignored --nocapture > fields.json`.
#[test]
#[ignore = "reads a downloaded mainnet state; records tests/fixtures/seed-relay-state-fields.json"]
fn record_mainnet_fields() {
    let state = std::fs::read(std::env::var("SEED_RELAY_STATE").unwrap()).unwrap();
    let expected = std::env::var("SEED_RELAY_STATE_ROOT").unwrap();
    let fields = split(&state, &FULU).unwrap();
    let roots: Vec<[u8; 32]> = FULU.iter().zip(&fields).map(|(field, bytes)| field.root(bytes).unwrap()).collect();
    let (state_root, _) = crate::seed_relay::ssz::branch(roots.clone(), STATE_DEPTH, 0).unwrap();
    assert_eq!(format!("0x{}", hex::encode(state_root)), expected, "the state's root is not the block's");
    let recorded: Vec<_> = [3, 4, 8, 9, 17, 18, 19, 20, 22, 24, 35, 36, 37]
        .into_iter()
        .map(|index| serde_json::json!({"index": index, "bytes": hex(fields[index]), "root": hex(&roots[index])}))
        .collect();
    let element = |bytes: &[u8], sizes: &[usize]| serde_json::json!({"bytes": hex(bytes), "root": hex(&container_root(bytes, sizes).unwrap())});
    // Elements whose every field is non-zero, so a layout that moves a boundary changes their root:
    // a slashed validator, an activated and exited one, and deposits with a slot.
    let word = |bytes: &[u8], at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let validators: Vec<&[u8]> = fields[11].chunks(VALIDATOR.iter().sum()).collect();
    let slashed = validators.iter().find(|v| v[88] == 1 && word(v, 89) != 0 && word(v, 97) != 0).unwrap();
    let exited = validators
        .iter()
        .find(|v| v[88] == 0 && word(v, 89) != 0 && word(v, 97) != 0 && word(v, 105) != u64::MAX)
        .unwrap();
    let deposits: Vec<_> = fields[34]
        .chunks(PENDING_DEPOSIT.iter().sum())
        .filter(|d| word(d, 184) != 0)
        .take(2)
        .map(|d| element(d, &PENDING_DEPOSIT))
        .collect();
    let fixture = serde_json::json!({
        "slot": u64::from_le_bytes(fields[SLOT_FIELD].try_into().unwrap()),
        "stateRoot": expected,
        "fields": recorded,
        "validators": [element(slashed, &VALIDATOR), element(exited, &VALIDATOR)],
        "pendingDeposits": deposits,
    });
    println!("{}", serde_json::to_string_pretty(&fixture).unwrap());
}

/// Records the Gloas fixtures from a downloaded Sepolia state, refusing one whose root is not the
/// expected one: `SEED_RELAY_STATE=<state.ssz> SEED_RELAY_STATE_ROOT=<0x…>
/// SEED_RELAY_PTC_WINDOW=tests/fixtures/seed-relay-gloas-ptc-window.ssz.zst cargo test -p engine-node --lib
/// seed_relay::state::tests::record_gloas_fields -- --ignored --nocapture > fields.json`.
#[test]
#[ignore = "reads a downloaded Sepolia state; records tests/fixtures/seed-relay-gloas-state-fields.json"]
fn record_gloas_fields() {
    let state = std::fs::read(std::env::var("SEED_RELAY_STATE").unwrap()).unwrap();
    let expected = std::env::var("SEED_RELAY_STATE_ROOT").unwrap();
    let fields = split(&state, &GLOAS).unwrap();
    let roots: Vec<[u8; 32]> = GLOAS.iter().zip(&fields).map(|(field, bytes)| field.root(bytes).unwrap()).collect();
    let (state_root, _) = Layout::Gloas.branch(&roots, 0).unwrap();
    assert_eq!(format!("0x{}", hex::encode(state_root)), expected, "the state's root is not the block's");
    let window = zstd::bulk::compress(fields[PTC_WINDOW_FIELD], 19).unwrap();
    std::fs::write(std::env::var("SEED_RELAY_PTC_WINDOW").unwrap(), window).unwrap();
    // `fork`, `latest_block_header`, the progressive lists of integers, `latest_block_hash` and every
    // field Gloas added but `ptc_window`, which takes 384 KiB and is written apart.
    let recorded: Vec<_> = [3, 4, 12, 15, 24, 38, 39, 40, 41, 42, 43, 44]
        .into_iter()
        .map(|index| serde_json::json!({"index": index, "bytes": hex(fields[index])}))
        .collect();
    let fixture = serde_json::json!({
        "slot": u64::from_le_bytes(fields[SLOT_FIELD].try_into().unwrap()),
        "stateRoot": expected,
        "roots": roots.iter().map(|root| hex(root)).collect::<Vec<_>>(),
        "fields": recorded,
    });
    println!("{}", serde_json::to_string_pretty(&fixture).unwrap());
}

// ── Helpers ──

/// The mix the dev scenario's stand-in gives epoch `epoch`.
fn dev_mix(epoch: u64) -> [u8; 32] {
    crate::seed_relay::ssz::hash(&[0xd5; 32], &{
        let mut chunk = [0u8; 32];
        chunk[..8].copy_from_slice(&epoch.to_le_bytes());
        chunk
    })
}

fn decode(value: &serde_json::Value) -> Vec<u8> {
    hex::decode(value.as_str().unwrap().trim_start_matches("0x")).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}
