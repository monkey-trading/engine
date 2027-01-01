use super::*;
use crate::log::SignerKey;
use crate::tee::EnclaveKey;

fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId([7; 20]) }
}

/// A log of commands, seals and checkpoints by one key, fed to a cover as a replay feeds it.
struct Log {
    key: EnclaveKey,
    cover: Cover,
    seq: u64,
    previous: Option<u64>,
}

impl Log {
    fn new(expected: Option<Expected>) -> Self {
        let key = EnclaveKey::test_key();
        let mut cover = Cover::default();
        if let Some(expected) = expected {
            cover.expect(AccountId(key.address()), expected);
        }
        Self { key, cover, seq: 0, previous: None }
    }

    fn signer(&self) -> AccountId {
        AccountId(self.key.address())
    }

    fn link(seq: u64) -> B256 {
        B256::from([seq as u8; 32])
    }

    fn prefix(seq: u64) -> B256 {
        B256::from([seq as u8 ^ 0xff; 32])
    }

    /// The next command, sealed by the log's key.
    fn command(&mut self) -> anyhow::Result<()> {
        let seq = self.seq;
        self.seq += 1;
        self.cover.command(seq, Some((self.signer(), domain())), Self::link(seq), seq as i64)?;
        self.cover.prefix(Self::prefix(seq));
        Ok(())
    }

    /// The seal of `seq`, signed by the log's key and naming the last seal as its previous.
    fn sealed(&self, seq: u64) -> PqSeal {
        let mut seal = PqSeal {
            signer: self.signer(),
            domain: domain(),
            seq,
            link: Self::link(seq),
            prefix: Self::prefix(seq),
            previous: self.previous,
            signature: String::new(),
        };
        seal.signature = self.key.sign_pq(seal.digest()).unwrap();
        seal
    }

    /// Takes `seal`, verified under the log's key as a replay with its identity would.
    fn take(&mut self, seal: &PqSeal) -> anyhow::Result<()> {
        let verified = self.cover.key_for(seal).map(|key| {
            let verified = seal.verify(&key);
            (key, verified)
        });
        self.cover.seal(seal, Some(domain()), verified)?;
        self.previous = Some(seal.seq);
        Ok(())
    }

    /// Seals the last command.
    fn seal(&mut self) -> anyhow::Result<()> {
        let seal = self.sealed(self.seq - 1);
        self.take(&seal)
    }

    fn signer_entry(&mut self) -> anyhow::Result<()> {
        let entry = SignerKey::of(self.signer(), self.key.pq_public_key());
        self.cover.signer(&entry)
    }
}

fn required() -> Option<Expected> {
    Some(Expected::Key(EnclaveKey::test_key().pq_public_key().clone()))
}

#[test]
fn a_log_whose_every_run_ends_on_a_seal_is_covered_through_its_last_seal() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.command().unwrap();
    log.seal().unwrap();
    log.command().unwrap();
    log.seal().unwrap();
    log.cover.checkpoint().unwrap();
    log.command().unwrap();
    log.command().unwrap();
    log.cover.finish().unwrap();
    let coverage = log.cover.coverage();
    assert_eq!(coverage, Coverage { through: Some(2), after: 2, checked: true, in_ranges: false });
    assert_eq!(coverage.to_string(), "PQ-covered through seq 2; 2 commands after it");
}

#[test]
fn a_run_that_ends_at_a_checkpoint_with_its_seal_removed_is_refused() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.seal().unwrap();
    log.command().unwrap();
    // The seal before the checkpoint is gone.
    let refused = log.cover.checkpoint().unwrap_err();
    assert!(format!("{refused:#}").contains("ends before the log does with no pq seal"), "{refused:#}");
}

#[test]
fn a_seal_whose_previous_was_removed_is_refused() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.seal().unwrap();
    log.command().unwrap();
    // The seal of seq 1 was written, and the host removed it.
    log.previous = Some(1);
    log.command().unwrap();
    let refused = log.seal().unwrap_err();
    assert!(format!("{refused:#}").contains("a seal was removed or added"), "{refused:#}");
}

#[test]
fn runs_before_a_signers_first_seal_are_covered_by_it_through_the_prefix() {
    let mut log = Log::new(required());
    // A release from before the seals wrote two checkpoint intervals.
    log.command().unwrap();
    log.cover.checkpoint().unwrap();
    log.command().unwrap();
    log.cover.checkpoint().unwrap();
    // Its successor seals.
    log.command().unwrap();
    log.seal().unwrap();
    log.cover.finish().unwrap();
    assert_eq!(log.cover.coverage().through, Some(2));
}

#[test]
fn runs_no_seal_of_their_signer_ever_covers_are_refused_given_its_identity() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.cover.checkpoint().unwrap();
    log.command().unwrap();
    let refused = log.cover.finish().unwrap_err();
    assert!(format!("{refused:#}").contains("no pq seal of"), "{refused:#}");
}

#[test]
fn a_replay_with_no_identity_requires_nothing_and_reports_its_cover_unchecked() {
    let mut log = Log::new(None);
    log.command().unwrap();
    log.cover.checkpoint().unwrap();
    log.command().unwrap();
    log.cover.finish().unwrap();
    // A seal with no signer entry to verify under is taken unchecked.
    log.seal().unwrap();
    let coverage = log.cover.finish().unwrap();
    assert!(!coverage.checked);
    assert_eq!(coverage.to_string(), "PQ cover unchecked: no expected ML-DSA key for the log's signers");
}

#[test]
fn an_expected_id_takes_the_key_from_the_signer_entry_and_requires_it() {
    let id = EnclaveKey::test_key().pq_public_key().key_id();
    let mut log = Log::new(Some(Expected::KeyId(id)));
    log.command().unwrap();
    let seal = log.sealed(0);
    let refused = log.cover.seal(&seal, Some(domain()), None).unwrap_err();
    assert!(format!("{refused:#}").contains("no ML-DSA key to verify under"), "{refused:#}");
    log.signer_entry().unwrap();
    log.take(&seal).unwrap();
    assert!(log.cover.coverage().checked);
    // An entry with another id is a candidate the identity never takes: the seal has no key to verify under.
    let mut other = Log::new(Some(Expected::KeyId([1; 32])));
    other.signer_entry().unwrap();
    other.command().unwrap();
    let refused = other.seal().unwrap_err();
    assert!(format!("{refused:#}").contains("no ML-DSA key to verify under"), "{refused:#}");
}

#[test]
fn a_seal_that_names_another_link_prefix_or_signature_is_refused() {
    let mut log = Log::new(required());
    log.command().unwrap();
    let good = log.sealed(0);
    let mut link = good.clone();
    link.link = B256::from([9; 32]);
    let key = log.key.pq_public_key().clone();
    let verified = || Some((key.clone(), Ok(())));
    assert!(format!("{:#}", log.cover.seal(&link, Some(domain()), verified()).unwrap_err()).contains("seal link"));
    let mut prefix = good.clone();
    prefix.prefix = B256::from([9; 32]);
    assert!(format!("{:#}", log.cover.seal(&prefix, Some(domain()), verified()).unwrap_err()).contains("prefix"));
    let mut forged = good.clone();
    forged.signature = EnclaveKey::generate().sign_pq(good.digest()).unwrap();
    assert!(log.take(&forged).is_err(), "another key's signature");
    let mut unknown = good;
    unknown.seq = 7;
    assert!(format!("{:#}", log.take(&unknown).unwrap_err()).contains("names no command"));
}

#[test]
fn a_floating_seal_covers_the_command_it_names_and_counts_those_after_it() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.command().unwrap();
    log.command().unwrap();
    // The seal over seq 0 comes after seqs 1 and 2.
    let seal = log.sealed(0);
    log.take(&seal).unwrap();
    assert_eq!(log.cover.coverage(), Coverage { through: Some(0), after: 2, checked: true, in_ranges: false });
    assert_eq!(log.cover.last_command(&log.signer()).map(|command| command.seq), Some(2));
    assert_eq!(log.cover.last_command(&AccountId([9; 20])), None, "another key seals the command");
}

/// A key the cover took from the log's own `signer` entry is provisional: an expectation of that key leaves what the
/// cover took standing, while one of another key, or of a key after seals taken under none, stands nowhere and is left
/// unset, for the caller to replay expecting it from the start.
#[test]
fn an_expectation_stands_only_on_what_the_cover_took_under_its_key() {
    let other = EnclaveKey::generate().pq_public_key().clone();
    let mut log = Log::new(None);
    log.signer_entry().unwrap();
    log.command().unwrap();
    log.seal().unwrap();
    let own = log.key.pq_public_key().clone();
    assert!(!log.cover.expect(log.signer(), Expected::Key(other.clone())), "another key stood");
    assert_eq!(log.cover.expected(&log.signer()), None, "a key that stands nowhere was set");
    assert!(log.cover.expect(log.signer(), Expected::Key(own.clone())), "the entry's own key did not stand");
    // Seals taken with no key to verify them under stand under none.
    let mut log = Log::new(None);
    log.command().unwrap();
    log.seal().unwrap();
    assert!(!log.cover.expect(log.signer(), Expected::Key(own)), "a key stood over unchecked seals");
    // Before any seal, an expectation stands whatever it names.
    assert!(Log::new(None).cover.expect(log.signer(), Expected::Key(other)));
}

fn own() -> Option<Expected> {
    Some(Expected::Own(EnclaveKey::test_key().pq_public_key().clone()))
}

/// The enclave's own recovery: its runs before its first seal, a release from before the seals', need no seal to come,
/// and from its first seal on each of its runs must end on one.
#[test]
fn the_enclaves_own_runs_end_on_seals_from_its_first_seal_on() {
    let mut log = Log::new(own());
    // A release from before the seals wrote a checkpoint interval, and no seal of this key ever covers it.
    log.command().unwrap();
    log.cover.checkpoint().unwrap();
    log.command().unwrap();
    log.seal().unwrap();
    log.cover.checkpoint().unwrap();
    log.cover.finish().unwrap();
    // A run end after the first seal whose seal was stripped is refused.
    log.command().unwrap();
    let refused = log.cover.checkpoint().unwrap_err();
    assert!(format!("{refused:#}").contains("ends before the log does with no pq seal"), "{refused:#}");
}

/// A replay that goes on from a snapshot takes each signer's last seal from it: the enclave's own run ends after it
/// must carry seals, and its next seal must name that one; a snapshot from before the seals names none, and the
/// runs after it pass as a release from before the seals wrote them.
#[test]
fn a_resumed_replay_holds_the_enclaves_runs_to_the_seals_its_snapshot_carries() {
    let mut log = Log::new(own());
    log.seq = 10;
    log.cover.resume(9, None, [(log.signer(), 9)].into(), Default::default()).unwrap();
    log.command().unwrap();
    let refused = log.cover.checkpoint().unwrap_err();
    assert!(format!("{refused:#}").contains("ends before the log does with no pq seal"), "{refused:#}");
    let mut log = Log::new(own());
    (log.seq, log.previous) = (10, None);
    log.cover.resume(9, None, [(log.signer(), 9)].into(), Default::default()).unwrap();
    log.command().unwrap();
    let refused = log.seal().unwrap_err();
    assert!(format!("{refused:#}").contains("a seal was removed or added"), "{refused:#}");
    let mut log = Log::new(own());
    log.seq = 10;
    log.cover.resume(9, None, Default::default(), Default::default()).unwrap();
    log.command().unwrap();
    log.cover.checkpoint().expect("a run after a snapshot from before the seals passes");
}

/// A last seal a snapshot carries is the snapshot's signer's to vouch for: an expectation set after a replay went on
/// from it stands, and the checkpoint's command, which that seal names, stands clean.
#[test]
fn an_expectation_stands_on_the_seal_a_snapshot_carries() {
    let mut log = Log::new(None);
    let base = Sealable { seq: 9, link: Log::link(9), prefix: Log::prefix(9), ts: 9 };
    log.cover.resume(9, Some(base), [(log.signer(), 9)].into(), Default::default()).unwrap();
    assert_eq!(log.cover.clean(), Some(base), "the snapshot's checkpoint stands clean");
    let own = log.key.pq_public_key().clone();
    assert!(log.cover.expect(log.signer(), Expected::Own(own)), "the carried seal refused the expectation");
}

/// A replay that expects a signer's key by its id and goes on from a snapshot reads no `signer` entry before it: the
/// key the snapshot carries verifies the signer's next seal, and with none carried that seal has no key to verify
/// under.
#[test]
fn a_resumed_replay_verifies_the_next_seal_under_the_key_its_snapshot_carries() {
    let id = EnclaveKey::test_key().pq_public_key().key_id();
    let mut log = Log::new(Some(Expected::KeyId(id)));
    (log.seq, log.previous) = (10, Some(9));
    let carried = [(log.signer(), log.key.pq_public_key().clone())].into();
    log.cover.resume(9, None, [(log.signer(), 9)].into(), carried).unwrap();
    log.command().unwrap();
    log.seal().expect("the seal after the snapshot verifies under the key it carries");
    assert!(log.cover.coverage().checked, "the seal after the snapshot was not checked");
    let mut log = Log::new(Some(Expected::KeyId(id)));
    (log.seq, log.previous) = (10, Some(9));
    log.cover.resume(9, None, [(log.signer(), 9)].into(), Default::default()).unwrap();
    log.command().unwrap();
    let refused = log.seal().unwrap_err();
    assert!(format!("{refused:#}").contains("no ML-DSA key to verify under"), "{refused:#}");
}

/// A key a snapshot carries must meet the identity the replay expects of its signer, whether that is set before the
/// replay goes on from the snapshot or after: another key and a key with another id are refused, the expected key
/// stands, and a later `signer` entry with another key is no candidate at all.
#[test]
fn a_carried_key_meets_the_identity_expected_before_or_after_the_resume() {
    let key = EnclaveKey::test_key().pq_public_key().clone();
    let other = EnclaveKey::generate().pq_public_key().clone();
    let resume = |log: &mut Log| {
        let carried = [(log.signer(), key.clone())].into();
        log.cover.resume(9, None, [(log.signer(), 9)].into(), carried)
    };
    let refusals = [
        (Expected::Key(other.clone()), "is not the expected"),
        (Expected::Own(other.clone()), "is not the expected"),
        (Expected::KeyId(other.key_id()), "is not the expected"),
    ];
    for (expected, said) in refusals {
        let refused = resume(&mut Log::new(Some(expected.clone()))).unwrap_err();
        assert!(format!("{refused:#}").contains(said), "{expected:?}: {refused:#}");
        let mut after = Log::new(None);
        resume(&mut after).unwrap();
        assert!(!after.cover.expect(after.signer(), expected.clone()), "{expected:?} stood on another key");
    }
    for expected in [Expected::Key(key.clone()), Expected::Own(key.clone()), Expected::KeyId(key.key_id())] {
        resume(&mut Log::new(Some(expected.clone()))).unwrap_or_else(|e| panic!("{expected:?}: {e:#}"));
        let mut after = Log::new(None);
        resume(&mut after).unwrap();
        assert!(after.cover.expect(after.signer(), expected.clone()), "{expected:?} did not stand on its own key");
    }
    let mut log = Log::new(None);
    resume(&mut log).unwrap();
    log.cover.signer(&SignerKey::of(log.signer(), &other)).unwrap();
    assert_eq!(log.cover.keys().get(&log.signer()), Some(&key), "the adopted key moved");
    assert!(log.cover.candidates().is_empty(), "a signer with a key adopted took a candidate");
}

/// A `signer` entry gives only a candidate key: a planted one, before or after the genuine entry, waits beside it and
/// never blocks it; the genuine key is adopted once a seal of its signer verifies under it, which drops the planted one;
/// and a candidate for a signer that never seals is never adopted, never reported as cover, and conflicts with no
/// expectation set later.
#[test]
fn a_planted_candidate_waits_beside_the_genuine_key_and_is_never_adopted() {
    let planted = EnclaveKey::generate().pq_public_key().clone();
    let standby = AccountId([0x5a; 20]);
    for planted_first in [true, false] {
        let mut log = Log::new(None);
        let plant = |log: &mut Log| log.cover.signer(&SignerKey::of(log.signer(), &planted)).unwrap();
        log.cover.signer(&SignerKey::of(standby, &planted)).unwrap();
        if planted_first {
            plant(&mut log);
        }
        log.signer_entry().unwrap();
        if !planted_first {
            plant(&mut log);
        }
        log.command().unwrap();
        log.seal().unwrap_or_else(|e| panic!("planted first: {planted_first}: {e:#}"));
        assert_eq!(
            log.cover.keys().get(&log.signer()),
            Some(log.key.pq_public_key()),
            "the genuine key was not adopted"
        );
        assert_eq!(log.cover.candidates().iter().map(|(by, _)| *by).collect::<Vec<_>>(), [standby], "candidates left");
        assert!(!log.cover.keys().contains_key(&standby), "a key no seal verified under was adopted");
        let genuine = EnclaveKey::generate().pq_public_key().clone();
        assert!(log.cover.expect(standby, Expected::Key(genuine)), "a candidate conflicted with an expectation");
    }
    // Under an expected id, only a candidate with that id is tried.
    let mut log = Log::new(Some(Expected::KeyId(EnclaveKey::test_key().pq_public_key().key_id())));
    log.signer_entry().unwrap();
    log.cover.signer(&SignerKey::of(log.signer(), &planted)).unwrap();
    log.command().unwrap();
    log.seal().unwrap();
    assert!(log.cover.coverage().checked);
}

/// Past `CANDIDATES`, a candidate gives way to its own signer's newer ones first: a flood of one signer's `signer` lines
/// after a genuine one, as a mirror may put between it and its seal, takes none of another signer's newest keys, so
/// the seal adopts the genuine key.
#[test]
fn a_flood_of_one_signers_lines_takes_no_other_signers_newest_key() {
    let mut log = Log::new(None);
    log.signer_entry().unwrap();
    let flooder = AccountId([0x5b; 20]);
    for _ in 0..CANDIDATES + 8 {
        log.cover.signer(&SignerKey::of(flooder, EnclaveKey::generate().pq_public_key())).unwrap();
    }
    assert_eq!(log.cover.candidates().len(), CANDIDATES, "the candidates are bounded");
    log.command().unwrap();
    log.seal().unwrap();
    assert_eq!(log.cover.keys().get(&log.signer()), Some(log.key.pq_public_key()), "the genuine key gave way");
}

/// The candidates waiting at a snapshot's checkpoint go on with the replay from it, so a seal after it adopts the key
/// whose `signer` entry came before it, as a whole replay does.
#[test]
fn a_resumed_replay_adopts_a_candidate_its_snapshot_carries() {
    let mut log = Log::new(None);
    (log.seq, log.previous) = (10, None);
    log.cover.resume(9, None, Default::default(), Default::default()).unwrap();
    let planted = EnclaveKey::generate().pq_public_key().clone();
    log.cover.resume_candidates([(log.signer(), log.key.pq_public_key().clone()), (log.signer(), planted)]);
    log.command().unwrap();
    log.seal().unwrap();
    assert_eq!(log.cover.keys().get(&log.signer()), Some(log.key.pq_public_key()));
}

/// In a gap, the commands a range published on chain holds and none of the log's other entries, a run that ends there
/// needs no seal, and the next seal may name a previous seal in it, which the gap lacks; outside a gap a seal naming a
/// previous the log never held is still refused.
#[test]
fn a_gaps_missing_seals_are_let_pass_and_no_others() {
    let mut log = Log::new(required());
    log.command().unwrap();
    log.seal().unwrap();
    log.cover.gap(1, 2);
    log.command().unwrap();
    log.command().unwrap();
    // The seal of seq 2 and the checkpoint after it are missing with the gap.
    log.cover.checkpoint().unwrap();
    log.previous = Some(2);
    log.command().unwrap();
    log.seal().unwrap();
    log.command().unwrap();
    // A seal of seq 4, outside any gap, was removed.
    log.previous = Some(4);
    log.command().unwrap();
    let refused = log.seal().unwrap_err();
    assert!(format!("{refused:#}").contains("a seal was removed or added"), "{refused:#}");
}

/// A rebuilt link right after its command, signed by a signer the replay holds to an identity, covers that command as a
/// seal there would: the run may end on it with no seal, and a log head stands there. A link by a signer the replay was
/// given no identity for covers nothing.
#[test]
fn a_link_after_its_command_covers_the_run_end_only_for_a_signer_with_an_identity() {
    let other = Some((AccountId([9; 20]), domain()));
    let run = |linker: Option<AccountId>| {
        let mut log = Log::new(Some(Expected::Key(EnclaveKey::test_key().pq_public_key().clone())));
        log.command().unwrap();
        log.seal().unwrap();
        log.command().unwrap();
        log.cover.cover_by_link(1, linker.unwrap_or_else(|| log.signer()));
        let head = log.cover.head().map(|head| head.seq);
        (head, log.cover.command(2, other, Log::link(2), 2))
    };
    let (head, ended) = run(None);
    assert_eq!(head, Some(1), "a log head stands at the linked command");
    ended.expect("the link covers the run's last command");
    let (head, ended) = run(Some(AccountId([9; 20])));
    assert_eq!(head, Some(0), "no head past the last seal");
    let refused = ended.expect_err("a link by a signer with no identity covers nothing");
    assert!(refused.to_string().contains("no pq seal on its last command"), "{refused:#}");
}
