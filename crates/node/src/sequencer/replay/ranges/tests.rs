use std::collections::BTreeMap;

use super::*;
use crate::sequencer::replay::Expected;
use crate::sequencer::replay::ranges::stitch::resolve;
use crate::tee::EnclaveKey;

/// A range's references resolve against the ranges before it: a typed payout's checkpoint by seq and root,
/// and a deferred approval's release once, each refused when no earlier range holds it.
#[test]
fn a_ranges_references_resolve_once_against_the_ranges_before_it() {
    let (account, amount) = (AccountId([4; 20]), Fixed::from_int(7));
    let roots: BTreeMap<u64, B256> = [(3, B256::repeat_byte(1)), (9, B256::repeat_byte(2))].into();
    let approval = (9, account, amount, 1);
    let refs =
        Refs { start: Some(12), payouts: vec![(3, B256::repeat_byte(1))], deferred: vec![approval], ..Refs::default() };
    let mut deferred = vec![(3, account, amount, 0), approval];
    resolve(&refs, &roots, &mut deferred).unwrap();
    assert_eq!(deferred, [(3, account, amount, 0)], "the release took its approval out");
    // Released again, or never deferred, or a payout at a seq no range holds or with another root.
    for (case, refs) in [
        ("a second release", Refs { deferred: vec![approval], ..Refs::default() }),
        ("an unknown checkpoint", Refs { payouts: vec![(4, B256::repeat_byte(1))], ..Refs::default() }),
        ("another root", Refs { payouts: vec![(9, B256::repeat_byte(1))], ..Refs::default() }),
    ] {
        assert!(resolve(&refs, &roots, &mut deferred.clone()).is_err(), "{case} resolved");
    }
}

/// The ranges' results come in log order whatever order their threads finish in, and once a range fails no
/// later range is taken: the results end at the earliest failure, which is the fault reported.
#[test]
fn ranges_report_in_log_order_and_end_at_the_earliest_failure() {
    let ranges: Vec<Range> = (0..8).map(|_| Range { start: None, end: None, whole: false }).collect();
    let at = |range: &Range| ranges.iter().position(|held| std::ptr::eq(held, range)).unwrap();
    for jobs in [1, 3, 8] {
        let jobs = NonZeroUsize::new(jobs).unwrap();
        let all = run(&ranges, jobs, |range, last| anyhow::Ok((at(range), last)));
        let all: Vec<_> = all.into_iter().map(Result::unwrap).collect();
        assert_eq!(all, (0..8).map(|n| (n, n == 7)).collect::<Vec<_>>(), "{jobs} jobs");
        let failing = run(&ranges, jobs, |range, _| {
            let n = at(range);
            if n == 2 || n == 5 { anyhow::bail!("range {n}") } else { anyhow::Ok(n) }
        });
        assert_eq!(failing.len(), 3, "{jobs} jobs: the results end at the earliest failure");
        assert_eq!(failing[2].as_ref().unwrap_err().to_string(), "range 2", "{jobs} jobs");
    }
}

/// The pass takes the ranges as one history only where each starts from the checkpoint and the state the
/// one before ends in: a range from no snapshot, at another checkpoint, or from another state is refused.
#[test]
fn each_range_starts_from_the_checkpoint_and_state_the_one_before_ends_in() {
    let at = |seq, state| {
        let checkpoint = Checkpoint {
            parent: None,
            seq,
            root: format!("0x{}", hex::encode([7; 32])),
            signature: "0x01".into(),
            signer: "0x02".into(),
            domain: None,
            pq_signature: None,
            deferred_withdrawals: false,
            v3: None,
        };
        Boundary { checkpoint, state: [state; 32], carried: None }
    };
    let range = |start, end| {
        let mut replayed = Replay::default().finish();
        replayed.checkpoints = 1;
        Ok(RangeReplayed { replayed, refs: None, anchored: false, start, file: None, end })
    };
    let trust = Trust::Pinned { domain: None, signer: None };
    stitch::stitch(vec![range(None, Some(at(4, 1))), range(Some(at(4, 1)), None)], 2, &trust, false).unwrap();
    for (case, start) in
        [("no snapshot", None), ("another checkpoint", Some(at(5, 1))), ("another state", Some(at(4, 2)))]
    {
        let error = stitch::stitch(vec![range(None, Some(at(4, 1))), range(start, None)], 2, &trust, false)
            .err()
            .unwrap_or_else(|| panic!("{case} was stitched"));
        assert!(error.to_string().contains("range 2 of 2 starts from another checkpoint or state"), "{case}: {error}");
    }
}

/// A failed range from a snapshot is the snapshot's fault when the snapshot starts from another checkpoint or
/// state than the range before ends in, whatever its replay then met, and otherwise the range's own, the
/// snapshot named either way.
#[test]
fn a_failed_range_from_a_snapshot_the_range_before_does_not_end_at_blames_the_snapshot() {
    let at = |state| Boundary {
        checkpoint: Checkpoint {
            parent: None,
            seq: 4,
            root: format!("0x{}", hex::encode([7; 32])),
            signature: "0x01".into(),
            signer: "0x02".into(),
            domain: None,
            pq_signature: None,
            deferred_withdrawals: false,
            v3: None,
        },
        state: [state; 32],
        carried: None,
    };
    let first = || {
        let mut replayed = Replay::default().finish();
        replayed.checkpoints = 1;
        Ok(RangeReplayed { replayed, refs: None, anchored: false, start: None, file: None, end: Some(at(1)) })
    };
    let failed = |state| {
        let from = FromSnapshot { start: at(state), file: PathBuf::from("snapshot.json") };
        Err(anyhow::anyhow!("events logged at seq 9 differ from the events replay gives").context(from))
    };
    let trust = Trust::Pinned { domain: None, signer: None };
    let error = |state| format!("{:#}", stitch::stitch(vec![first(), failed(state)], 2, &trust, false).err().unwrap());
    let blamed = error(2);
    assert!(
        blamed.starts_with(
            "range 2 of 2 starts from another checkpoint or state than range 1 ends in: daily snapshot snapshot.json \
             does not match the log"
        ),
        "{blamed}"
    );
    let own = error(1);
    assert!(
        own.starts_with("replaying range 2 of 2: from daily snapshot snapshot.json: events logged at seq 9 differ"),
        "{own}"
    );
}

/// A custody finality activation a range from a snapshot holds must list the legacy credits of the first
/// range's ledger, which holds every credit from before custody finality, as a whole replay requires.
#[test]
fn a_ranges_custody_activation_lists_the_first_ranges_ledger() {
    use engine_core::deposits::DepositBeneficiary;

    let credit = LegacyDeposit {
        chain_ref: "0xcredit".into(),
        beneficiary: DepositBeneficiary::House,
        amount: Fixed::from_int(5),
    };
    let boundary = || Boundary {
        checkpoint: Checkpoint {
            parent: None,
            seq: 4,
            root: format!("0x{}", hex::encode([7; 32])),
            signature: "0x01".into(),
            signer: "0x02".into(),
            domain: None,
            pq_signature: None,
            deferred_withdrawals: false,
            v3: None,
        },
        state: [1; 32],
        carried: None,
    };
    let range = |first: bool, ledger: Vec<LegacyDeposit>, ledgers: Vec<Vec<LegacyDeposit>>| {
        let mut replayed = Replay::default().finish();
        replayed.checkpoints = 1;
        replayed.legacy_deposits = ledger.into_iter().map(|credit| (credit.chain_ref.clone(), credit)).collect();
        let refs = Some(Refs { start: (!first).then_some(4), ledgers, ..Refs::default() });
        let (start, end) = if first { (None, Some(boundary())) } else { (Some(boundary()), None) };
        Ok(RangeReplayed { replayed, refs, anchored: false, start, file: None, end })
    };
    let trust = Trust::Pinned { domain: None, signer: None };
    let stitched = |ledgers| {
        stitch::stitch(vec![range(true, vec![credit.clone()], vec![]), range(false, vec![], ledgers)], 2, &trust, false)
    };
    stitched(vec![vec![credit.clone()]]).unwrap();
    for (case, ledgers) in [("none", vec![vec![]]), ("another", vec![vec![credit.clone()], vec![]])] {
        let error = stitched(ledgers).err().unwrap_or_else(|| panic!("{case} was stitched"));
        assert!(error.to_string().contains("legacy custody activation differs"), "{case}: {error}");
    }
}

/// A range from a daily snapshot holds the ML-DSA key its replay state carries for a signer to the key the caller names
/// for it, and does not take the carried key over it: one naming another key is refused as it goes on from the
/// snapshot, one naming the signer's own goes on to the log's end.
#[test]
fn a_snapshots_carried_key_is_held_to_the_key_the_caller_names() {
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    let run = crate::test_support::scratch_dir("ranges-carried-key");
    let (log, snapshots) = fixture::funded_log_with_snapshots(&run, domain, &[2]);
    let (offset, file) = daily_snapshots::list(&snapshots).unwrap().remove(0);
    let carried: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert!(carried["carried"].get("pq_keys").is_some(), "the snapshot carries its signer's key");
    let range = Range { start: Some((offset, file)), end: None, whole: true };
    let signer = AccountId(EnclaveKey::test_key().address());
    let trust = Trust::Pinned { domain: Some(domain), signer: Some(signer) };
    let replayed = |key: &EnclaveKey| {
        let identities = Identities::from([(signer, Expected::Key(key.pq_public_key().clone()))]);
        replay_range(&log, (&range, true), &trust, (SealChecks::RunEnds, &identities), &Engine::default).map(drop)
    };
    let error = format!("{:#}", replayed(&EnclaveKey::generate()).unwrap_err());
    assert!(error.contains("the ML-DSA key the snapshot carries") && error.contains("is not the expected"), "{error}");
    replayed(&EnclaveKey::test_key()).expect("the signer's own key");
}
