use super::*;
use crate::tee::EnclaveKey;

fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId([7; 20]) }
}

fn seal(key: &EnclaveKey) -> PqSeal {
    let mut seal = PqSeal {
        signer: AccountId(key.address()),
        domain: domain(),
        seq: 41,
        link: B256::from([1; 32]),
        prefix: B256::from([2; 32]),
        previous: Some(40),
        signature: String::new(),
    };
    seal.signature = key.sign_pq(seal.digest()).unwrap();
    seal
}

#[test]
fn a_mac_verifies_only_at_its_own_offset_over_its_link_and_lines_in_its_deployment_under_its_key() {
    let key = JournalKey::derive(&[9; 32]);
    let (at, link, lines) = (Offset { seq: 5, index: 2 }, B256::from([3; 32]), B256::from([5; 32]));
    let mac = key.entry(domain(), at, link, lines);
    assert_eq!(mac.tag.len(), 2 * MAC_BYTES, "a 128-bit tag in hex");
    assert!(key.verifies(&mac, domain(), at, link, lines));
    assert!(!key.verifies(&mac, domain(), at.next(), link, lines), "moved to another index");
    assert!(!key.verifies(&mac, domain(), Offset { seq: 6, index: 2 }, link, lines), "moved to another seq");
    assert!(!key.verifies(&mac, domain(), at, B256::from([4; 32]), lines), "over another link");
    assert!(!key.verifies(&mac, domain(), at, link, B256::from([6; 32])), "over other lines");
    let other = CheckpointDomain { chain_id: 1, ..domain() };
    assert!(!key.verifies(&mac, other, at, link, lines), "in another deployment");
    assert!(!JournalKey::derive(&[8; 32]).verifies(&mac, domain(), at, link, lines), "under another journal key");
    let short = JournalMac { tag: mac.tag[..30].to_owned(), lines: None };
    assert!(!key.verifies(&short, domain(), at, link, lines), "a truncated tag");
    let garbled = JournalMac { tag: "zz".repeat(MAC_BYTES), lines: None };
    assert!(!key.verifies(&garbled, domain(), at, link, lines), "a tag that is not hex");
}

#[test]
fn the_journal_mac_key_is_not_the_chart_historys() {
    let key = EnclaveKey::test_key();
    assert_ne!(key.journal_mac_key().0, key.marks_key(), "the two keys derive under their own tags");
}

/// A field a test changes in a seal, by name.
type Change = (&'static str, Box<dyn Fn(&mut PqSeal)>);

#[test]
fn a_seal_verifies_under_its_signers_key_and_its_digest_binds_every_field() {
    let key = EnclaveKey::test_key();
    let sealed = seal(&key);
    sealed.verify(key.pq_public_key()).unwrap();
    let other = EnclaveKey::generate();
    assert!(sealed.verify(other.pq_public_key()).is_err(), "another key's seal");
    let changes: [Change; 8] = [
        ("signer", Box::new(|s| s.signer.0[0] ^= 1)),
        ("chain", Box::new(|s| s.domain.chain_id += 1)),
        ("vault", Box::new(|s| s.domain.vault.0[0] ^= 1)),
        ("seq", Box::new(|s| s.seq += 1)),
        ("link", Box::new(|s| s.link.0[0] ^= 1)),
        ("prefix", Box::new(|s| s.prefix.0[0] ^= 1)),
        ("previous", Box::new(|s| s.previous = Some(39))),
        ("no previous", Box::new(|s| s.previous = None)),
    ];
    for (what, change) in changes {
        let mut changed = sealed.clone();
        change(&mut changed);
        assert!(changed.verify(key.pq_public_key()).is_err(), "a seal with another {what} verified");
    }
}

#[test]
fn a_seal_round_trips_as_a_log_line() {
    let key = EnclaveKey::test_key();
    let entry = crate::log::LogEntry::Pq(seal(&key));
    let line = serde_json::to_string(&entry).unwrap();
    assert!(line.starts_with(r#"{"entry":"pq","#), "{line}");
    assert_eq!(serde_json::from_str::<crate::log::LogEntry>(&line).unwrap(), entry);
    let first = PqSeal { previous: None, ..seal(&key) };
    assert!(!serde_json::to_string(&first).unwrap().contains("previous"), "a first seal names no previous");
}

/// A signer entry gives the key it carries; the cover holds it to the identity expected of its signer
/// (`origin::pq::meets`).
#[test]
fn a_signer_entry_gives_the_key_it_carries() {
    let key = EnclaveKey::test_key();
    let entry = SignerKey::of(AccountId(key.address()), key.pq_public_key());
    assert_eq!(entry.key().unwrap(), *key.pq_public_key());
    let garbled = SignerKey { pq_public_key: "AAAA".into(), ..entry };
    assert!(garbled.key().is_err(), "a key that is not 1,952 bytes");
}

/// A restart finds its last seal however the host spells the seal's JSON, as the replay reads it.
#[test]
fn the_last_seal_is_found_whatever_its_lines_spelling() {
    let key = EnclaveKey::test_key();
    let dir = crate::test_support::scratch_dir("journal-last-seal-spelling");
    std::fs::create_dir_all(&dir).unwrap();
    let mut earlier = PqSeal { seq: 40, previous: None, ..seal(&key) };
    earlier.signature = key.sign_pq(earlier.digest()).unwrap();
    let earlier = serde_json::to_string(&crate::log::LogEntry::Pq(earlier));
    let last = serde_json::to_value(crate::log::LogEntry::Pq(seal(&key))).unwrap();
    // Reordered fields and spaces: the same entry to the replay's parser.
    let fields: Vec<_> =
        last.as_object().unwrap().iter().rev().map(|(name, value)| format!("{name:?} : {value}")).collect();
    let respelled = format!("{{ {} }}", fields.join(" , "));
    let segment = format!("{}\n{respelled}\n", earlier.unwrap());
    std::fs::write(dir.join(crate::log::segments::segment_name(0)), segment).unwrap();
    assert_eq!(last_seal(&dir, AccountId(key.address()), key.pq_public_key(), |_| true).unwrap(), Some(41));
    // A seal the replay does not vouch for is passed over.
    assert_eq!(last_seal(&dir, AccountId(key.address()), key.pq_public_key(), |seal| seal.seq < 41).unwrap(), Some(40));
}
