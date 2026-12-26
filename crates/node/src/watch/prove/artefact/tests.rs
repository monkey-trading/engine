use alloy::primitives::{U256, address, b256};

use super::*;

/// A checkpoint of `epoch` at `seq` naming `root`, `prefix` and `seal_link`, signed with placeholder halves.
fn checkpoint(epoch: u64, seq: u64, (root, prefix, seal_link): (u8, u8, u8)) -> Signed {
    let call = postCheckpointCall {
        checkpoint: crate::checkpoints::store::CheckpointCall {
            seq,
            root: B256::repeat_byte(root),
            hasParent: true,
            parentSeq: seq - 1,
            parentRoot: B256::ZERO,
            prefix: B256::repeat_byte(prefix),
            stamp: 1,
            inputs: B256::ZERO,
            epoch,
            turn: 7,
            position: 1,
            release: B256::ZERO,
            generation: 1,
            sealLink: B256::repeat_byte(seal_link),
            points: B256::ZERO,
        },
        signature: Bytes::from(vec![1; 65]),
        pqSignature: Bytes::from(vec![2; 3309]),
    };
    Signed::checkpoint(&call, Source::Vault)
}

/// A seal of `epoch` at `seq` over the link `link`.
fn seal(epoch: u64, seq: u64, link: u8) -> Signed {
    let seal = CommandSeal {
        domain: crate::log::CheckpointDomain { chain_id: 1, vault: engine_core::types::AccountId([0; 20]) },
        signer: engine_core::types::AccountId([0; 20]),
        signature: format!("0x{}", "11".repeat(65)),
        epoch: Some(epoch),
    };
    Signed::seal(seq, &seal, B256::repeat_byte(link)).unwrap()
}

/// A v1 head of `epoch` at `seq` naming the link `link`.
fn head(epoch: u64, seq: u64, link: u8) -> Signed {
    let call = postCall {
        seq,
        link: B256::repeat_byte(link),
        parentSeq: 0,
        parentLink: B256::ZERO,
        signature: Bytes::from(vec![3; 65]),
        pqSignature: Bytes::from(vec![4; 3309]),
    };
    Signed::head_v1(epoch, &call)
}

#[test]
fn artefacts_conflict_as_the_fault_proof_judges_them() {
    // Two checkpoints of one epoch and seq: any of root, prefix or seal link differing is a conflict.
    let honest = checkpoint(2, 10, (1, 1, 1));
    assert!(conflicts(&honest, &checkpoint(2, 10, (9, 1, 1))), "another root");
    assert!(conflicts(&honest, &checkpoint(2, 10, (1, 9, 1))), "another prefix");
    assert!(conflicts(&honest, &checkpoint(2, 10, (1, 1, 9))), "another seal link");
    assert!(!conflicts(&honest, &checkpoint(2, 10, (1, 1, 1))), "the same history");
    // Another epoch or seq proves nothing.
    assert!(!conflicts(&honest, &checkpoint(3, 10, (9, 9, 9))), "another epoch");
    assert!(!conflicts(&honest, &checkpoint(2, 11, (9, 9, 9))), "another seq");
    // A checkpoint and a head compare prefixes; a checkpoint and a seal compare seal links.
    assert!(conflicts(&honest, &head(2, 10, 9)));
    assert!(!conflicts(&honest, &head(2, 10, 1)));
    assert!(conflicts(&honest, &seal(2, 10, 9)));
    assert!(!conflicts(&honest, &seal(2, 10, 1)));
    // A seal never compares with a head's prefix, whatever each names.
    assert!(!conflicts(&seal(2, 10, 9), &head(2, 10, 1)));
    // Two seals or two heads compare their links.
    assert!(conflicts(&seal(2, 10, 1), &seal(2, 10, 9)));
    assert!(conflicts(&head(2, 10, 1), &head(2, 10, 9)));
}

#[test]
fn the_pairs_that_pay_come_before_those_that_hold_a_seal() {
    let forged = checkpoint(2, 10, (9, 9, 9));
    let (copy_seal, kept_head) = (seal(2, 10, 1), head(2, 10, 1));
    let all = |artefacts: &[Signed]| pairs(artefacts).collect::<Vec<_>>();
    let found = [forged.clone(), copy_seal.clone(), kept_head.clone()];
    assert_eq!(all(&found), [(0, 2), (0, 1)], "the checkpoint and the head both carry both halves, the seal does not");
    assert_eq!(all(&[forged.clone(), copy_seal]), [(0, 1)], "alone, the seal strikes");
    assert!(all(&[forged.clone(), head(2, 10, 9), seal(2, 10, 9)]).is_empty(), "nothing conflicts");
    assert!(all(std::slice::from_ref(&kept_head)).is_empty(), "one artefact proves nothing");
    // Two heads that name turn zero name no member, so a pair with the checkpoint, which names one, comes first.
    assert!(pays(&forged, &kept_head) && !pays(&kept_head, &head(2, 10, 9)));
    assert_eq!(all(&[kept_head.clone(), head(2, 10, 9), forged.clone()]), [(0, 2), (0, 1)]);
    // A signer's thousands of conflicting heads cost the first pair, not every pair.
    let many: Vec<Signed> = (0..4_096).map(|i| head(2, 10, (i % 251) as u8)).collect();
    assert_eq!(pairs(&many).next(), Some((0, 1)));
}

#[test]
fn the_commitment_is_the_fault_proofs_over_both_artefacts_and_the_recipient() {
    let artefact = |kind: u8, byte: u8| Artefact {
        kind,
        fields: Bytes::from(vec![byte]),
        signature: Bytes::from(vec![byte, byte]),
        pqSignature: Bytes::new(),
    };
    let (a, b) = (artefact(0, 0xa1), artefact(2, 0xb2));
    let recipient = address!("0x00000000000000000000000000000000000000aa");
    // `abi.encode(a, b)` laid out by hand: two offsets, then each tuple's kind, three offsets and three byte strings.
    let word = |value: u64| U256::from(value).to_be_bytes::<32>().to_vec();
    let bytes = |data: &[u8]| {
        let mut out = word(data.len() as u64);
        if !data.is_empty() {
            let mut padded = data.to_vec();
            padded.resize(32, 0);
            out.extend(padded);
        }
        out
    };
    let tuple = |artefact: &Artefact| {
        let (fields, signature) = (bytes(&artefact.fields), bytes(&artefact.signature));
        let mut out = word(u64::from(artefact.kind));
        out.extend(word(0x80));
        out.extend(word(0x80 + fields.len() as u64));
        out.extend(word(0x80 + (fields.len() + signature.len()) as u64));
        out.extend(fields);
        out.extend(signature);
        out.extend(bytes(&artefact.pqSignature));
        out
    };
    let (first, second) = (tuple(&a), tuple(&b));
    let mut encoded = word(0x40);
    encoded.extend(word(0x40 + first.len() as u64));
    encoded.extend(first);
    encoded.extend(second);
    let proof = keccak256(&encoded);
    let expected = keccak256([proof.as_slice(), &[0u8; 12], recipient.as_slice()].concat());
    assert_eq!(commitment(&a, &b, recipient), expected);
    assert_ne!(commitment(&b, &a, recipient), expected, "the order of the artefacts is part of the proof");
    assert_ne!(commitment(&a, &b, Address::ZERO), expected, "so is the recipient");
}

#[test]
fn each_artefacts_fields_decode_as_the_fault_proof_reads_its_kind() {
    let seal = seal(3, 44, 7);
    let (seq, epoch, link) = <(u64, u64, B256)>::abi_decode_params(&seal.fields).unwrap();
    assert_eq!((seq, epoch, link), (44, 3, B256::repeat_byte(7)));
    assert!(seal.pq_signature.is_empty() && !seal.hybrid());
    let head = head(3, 44, 7);
    let fields = <(u64, u64, B256, u64, B256)>::abi_decode_params(&head.fields).unwrap();
    assert_eq!((fields.0, fields.1, fields.2), (3, 44, B256::repeat_byte(7)));
    let checkpoint = checkpoint(3, 44, (1, 2, 3));
    let decoded = crate::checkpoints::store::CheckpointCall::abi_decode(&checkpoint.fields).unwrap();
    assert_eq!((decoded.epoch, decoded.seq, decoded.sealLink), (3, 44, B256::repeat_byte(3)));
    assert_eq!((checkpoint.kind.code(), head.kind.code(), seal.kind.code()), (0, 1, 3));
    assert_eq!(Kind::HeadV2.code(), 2);
}

#[test]
fn a_revert_is_named_by_the_error_it_decodes_as() {
    use alloy::sol_types::SolError;
    assert_eq!(
        revert_reason(&NotDisputeContract { account: Address::ZERO }.abi_encode()),
        "NotDisputeContract(address)"
    );
    assert_eq!(revert_reason(&InvalidPqSignature {}.abi_encode()), "InvalidPqSignature()");
    assert_eq!(revert_reason(&[]), "no revert data");
    assert_eq!(
        revert_reason(&b256!("0x1234567800000000000000000000000000000000000000000000000000000000").0[..4]),
        "0x12345678"
    );
}
