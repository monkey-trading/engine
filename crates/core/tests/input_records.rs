//! The records and running hashes of the events the engine mirrors, against the vectors the contracts' tests share
//! (`tests/fixtures/input_records.json`, computed with `cast` apart from either side): each record by the definition,
//! then each chain rebuilt from the commands the node mirrors its events as, counted through `Engine::apply` from
//! `V121`, and the vault's from the receipts each finalised frontier passes.

mod common;

use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use common::Harness;
use common::close_spread::{ceilings, install_expect};
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate};
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::governance::{PassedProposal, decode_command};
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputRecord, InputSource, MirroredInput};
use engine_core::inputs::{ReceiptEvent, vault_record};
use engine_core::operator_faults::ProvenFault;
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakeSlash;
use engine_core::turns::{RegistryRotationSet, RegistryTurn, SetMember, TurnReason};
use engine_core::types::AccountId;
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    chains: Vec<Chain>,
}

#[derive(Deserialize)]
struct Chain {
    contract: String,
    records: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    event: String,
    kind: B256,
    block: u64,
    time: u64,
    fields: alloy_primitives::Bytes,
    record: alloy_primitives::Bytes,
    record_hash: B256,
    hash: B256,
}

#[test]
fn every_vector_chains_as_the_definition_says() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/input_records.json")).expect("the vectors parse");
    assert_eq!(
        fixture.chains.iter().map(|chain| chain.contract.as_str()).collect::<Vec<_>>(),
        ["staking", "registry", "schedule", "vote", "fault_proof", "vault"]
    );
    for chain in &fixture.chains {
        assert!(chain.records.len() >= 4, "{} has too few vectors", chain.contract);
        let mut hash = B256::ZERO;
        for (n, vector) in chain.records.iter().enumerate() {
            let at = format!("{} record {}", chain.contract, n + 1);
            assert_eq!(vector.kind, keccak256(vector.event.as_bytes()), "{at}: kind");
            let record =
                InputRecord { kind: vector.kind, block: vector.block, time: vector.time, fields: &vector.fields };
            assert_eq!(record.encode(), vector.record.to_vec(), "{at}: record");
            assert_eq!(keccak256(record.encode()), vector.record_hash, "{at}: record hash");
            hash = record.chain(hash);
            assert_eq!(hash, vector.hash, "{at}: running hash");
        }
    }
}

#[test]
fn the_engine_counts_every_chain_from_the_commands_it_mirrors_as_its_contract_does() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/input_records.json")).expect("the vectors parse");
    let mut h = counted();
    for chain in fixture.chains.iter().filter(|chain| chain.contract != "vault") {
        let source = source(&chain.contract);
        for (n, vector) in chain.records.iter().enumerate() {
            let at = format!("{} record {}", chain.contract, n + 1);
            let cmd = mirrored(vector, &decoded(vector), n as u64 + 1);
            let record = cmd.input_record(vector.time).unwrap_or_else(|e| panic!("{at}: {e}"));
            assert_eq!(record.as_record().encode(), vector.record.to_vec(), "{at}: record");
            h.cmd(cmd);
            let counter = h.engine.input_counters().and_then(|counters| counters.get(source)).expect("counted");
            assert_eq!(counter, InputCounter { count: n as u64 + 1, hash: vector.hash }, "{at}: counter");
        }
    }
    let vault = fixture.chains.iter().find(|chain| chain.contract == "vault").expect("the vault's chain");
    let receipts: Vec<DepositReceipt> =
        vault.records.iter().enumerate().map(|(n, vector)| deposit(vector, n)).collect();
    for (receipt, vector) in receipts.iter().zip(&vault.records) {
        let record = vault_record(receipt).expect("a counted receipt");
        assert_eq!(record.as_record().encode(), vector.record.to_vec(), "vault record {}", receipt.deposit_id + 1);
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() })));
        let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).expect("credited").updated_at_seq;
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt: receipt.clone(), observed_at_seq })));
    }
    // A frontier at each block, which passes every deposit up to its last there.
    for (n, receipt) in receipts.iter().enumerate() {
        if receipts.get(n + 1).is_some_and(|next| next.block == receipt.block) {
            continue;
        }
        let checkpoint =
            CustodyCheckpoint { block: receipt.block, block_hash: receipt.block_hash, deposit_count: n as u64 + 1 };
        assert!(h.cmd(Command::CustodyFinalised(checkpoint)).is_empty(), "the frontier at {}", receipt.block);
        let counter = h.engine.input_counters().and_then(|counters| counters.vault).expect("counted");
        assert_eq!(
            counter,
            InputCounter { count: n as u64 + 1, hash: vault.records[n].hash },
            "vault record {}",
            n + 1
        );
    }
}

/// A log at the latest version with staking and every source counted from zero, before any scan completes.
fn counted() -> Harness {
    let mut h = Harness::v37();
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let zero = Some(InputCounter::default());
    let counters =
        InputCounters { vault: zero, staking: zero, registry: zero, schedule: zero, vote: zero, fault_proof: zero };
    let init = InputCountersInit { block: 1, block_hash: B256::repeat_byte(1), counters };
    h.admin(AdminCommand::InitInputCounters(init));
    h
}

/// The source a chain of the vectors is.
fn source(contract: &str) -> InputSource {
    match contract {
        "staking" => InputSource::Staking,
        "registry" => InputSource::Registry,
        "schedule" => InputSource::Schedule,
        "vote" => InputSource::Vote,
        "fault_proof" => InputSource::FaultProof,
        other => panic!("no source {other}"),
    }
}

/// A vector's fields, decoded by its event's signature.
fn decoded(vector: &Vector) -> Vec<DynSolValue> {
    let params = &vector.event[vector.event.find('(').expect("a signature")..];
    let tuple = DynSolType::parse(params).expect("the signature's types").abi_decode_params(&vector.fields);
    tuple.expect("the fields decode").as_tuple().expect("a tuple").to_vec()
}

/// The command the node mirrors the vector's event as, at index `index`.
fn mirrored(vector: &Vector, v: &[DynSolValue], index: u64) -> Command {
    let (block, chain_ref) = (vector.block, format!("0x{}:{index}", vector.event));
    let input = Some(MirroredInput { index, time: vector.time });
    let name = &vector.event[..vector.event.find('(').expect("a signature")];
    match name {
        "Staked" => Command::Stake { account: account(&v[0]), amount: units(&v[1]), block, chain_ref, input },
        "UnstakeCompleted" => {
            Command::Unstake { account: account(&v[0]), amount: units(&v[1]), block, chain_ref, input }
        }
        "Slashed" => Command::Slash(StakeSlash {
            account: account(&v[0]),
            amount: units(&v[3]),
            block,
            chain_ref,
            slasher: Some(account(&v[1])),
            recipient: Some(account(&v[2])),
            unstaking: Some(units(&v[4])),
            bond: Some(units(&v[5])),
            input,
        }),
        "RotationChanged" => {
            Command::SwitchRotation { enabled: flag(&v[0]), election_cancelled: flag(&v[1]), block, chain_ref, input }
        }
        "Elected" => Command::ElectOperator(RegistryElection {
            epoch: int(&v[0]),
            candidate: account(&v[1]),
            admin_key: account(&v[2]),
            admin_pq_key_id: nonzero(word(&v[3])),
            effective_at: int(&v[5]) as i64 * 1_000,
            block,
            chain_ref,
            release: Some(word(&v[4])),
            input,
        }),
        "OperatorInstalled" => Command::InstallOperator(RegistryInstallation {
            candidate: account(&v[0]),
            admin_key: account(&v[1]),
            admin_pq_key_id: nonzero(word(&v[3])),
            block,
            chain_ref,
            release: Some(word(&v[2])),
            input,
        }),
        "RotationSetAdopted" => {
            let list = |value: &DynSolValue| value.as_array().expect("a list").to_vec();
            let (candidates, keys, pq_keys, weights) = (list(&v[4]), list(&v[5]), list(&v[6]), list(&v[7]));
            let members = (0..candidates.len())
                .map(|at| SetMember {
                    candidate: account(&candidates[at]),
                    admin_key: account(&keys[at]),
                    admin_pq_key_id: nonzero(word(&pq_keys[at])),
                    weight: units(&weights[at]),
                })
                .collect();
            Command::AdoptRotationSet(RegistryRotationSet {
                set: int(&v[0]) as u32,
                epoch: int(&v[1]),
                effective_at: int(&v[2]) as i64 * 1_000,
                quorum: flag(&v[3]),
                members,
                block,
                chain_ref,
                input,
            })
        }
        "TurnAssigned" => Command::AssignTurn(RegistryTurn {
            turn: int(&v[0]),
            set: int(&v[1]) as u32,
            position: int(&v[2]) as u16,
            reason: [TurnReason::Draw, TurnReason::Skip, TurnReason::Promotion][int(&v[3]) as usize],
            candidate: account(&v[4]),
            admin_key: account(&v[5]),
            block,
            chain_ref,
            release: Some(word(&v[6])),
            generation: Some(int(&v[7])),
            input,
        }),
        "ProposalPassed" => {
            let bytes = Bytes::copy_from_slice(v[6].as_bytes().expect("the command's bytes"));
            let command = decode_command(&bytes);
            let command_bytes = command.is_none().then_some(bytes);
            Command::PassProposal(Box::new(PassedProposal {
                proposal: int(&v[0]),
                fast: flag(&v[2]),
                command_hash: word(&v[5]),
                command,
                block,
                chain_ref,
                set: Some(int(&v[1]) as u32),
                yes_weight: Some(units(&v[3])),
                total_weight: Some(units(&v[4])),
                command_bytes,
                input,
            }))
        }
        "FaultProven" => Command::ProveFault(ProvenFault {
            member: account(&v[0]),
            turn: int(&v[1]),
            position: int(&v[2]) as u16,
            signer_epoch: int(&v[3]),
            seq: int(&v[4]),
            block,
            chain_ref,
            input,
        }),
        other => panic!("no command mirrors {other}"),
    }
}

/// The receipt the node records the vault's `n`-th deposit event as, which names deposit id `n`.
fn deposit(vector: &Vector, n: usize) -> DepositReceipt {
    let v = decoded(vector);
    assert_eq!(int(&v[0]), n as u64, "the n-th deposit event names deposit id n - 1");
    let name = &vector.event[..vector.event.find('(').expect("a signature")];
    let (beneficiary, from, amount) = match name {
        "Deposited" => (DepositBeneficiary::Trader { account: account(&v[1]) }, Some(account(&v[2])), &v[3]),
        "HouseDeposited" => (DepositBeneficiary::House, Some(account(&v[1])), &v[2]),
        "SurplusBooked" => (DepositBeneficiary::House, None, &v[1]),
        other => panic!("no receipt records {other}"),
    };
    DepositReceipt {
        block: vector.block,
        block_hash: B256::left_padding_from(&vector.block.to_be_bytes()),
        tx_hash: B256::repeat_byte(n as u8 + 1),
        log_index: n as u64,
        transaction_deposit_index: 0,
        deposit_id: n as u64,
        beneficiary,
        amount: Fixed::from_raw(i128::try_from(units(amount).0 * 1_000).expect("an amount in range")),
        event: Some(ReceiptEvent { time: vector.time, from }),
    }
}

fn account(value: &DynSolValue) -> AccountId {
    let address: Address = value.as_address().expect("an address");
    AccountId(address.into_array())
}

fn units(value: &DynSolValue) -> TokenUnits {
    TokenUnits(u128::try_from(value.as_uint().expect("a uint").0).expect("an amount within u128"))
}

fn int(value: &DynSolValue) -> u64 {
    let (uint, _): (U256, usize) = value.as_uint().expect("a uint");
    u64::try_from(uint).expect("a value within u64")
}

fn flag(value: &DynSolValue) -> bool {
    value.as_bool().expect("a bool")
}

fn word(value: &DynSolValue) -> B256 {
    B256::from_slice(value.as_fixed_bytes().expect("a bytes32").0)
}

fn nonzero(id: B256) -> Option<B256> {
    (id != B256::ZERO).then_some(id)
}
