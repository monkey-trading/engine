//! These tests run the quote check against a fake `PriceVote` and checkpoint store. They check:
//!
//! - each suspect's course through a covering checkpoint that is missing, past its window, already challenged or open;
//! - that only the checkpoints that the judge agreed, at their root and prefix, cover a suspect, while any checkpoint
//!   past its window lets a suspect go;
//! - that the bond is approved before a challenge, and that a refusal is warned of and resolved;
//! - that a challenge is sent only while the latest block holds its rule set and checkpoint, and is counted once it
//!   went out;
//! - that after a refusal for a new rule set, the quote is judged again, and the refusal is not paged;
//! - that after a refusal for a bond above the one read, the higher bond is approved and the quote is challenged
//!   again, and the refusal is not paged;
//! - one challenge a poll, and one challenge a checkpoint at a time;
//! - that a challenge that disappears is made again, and one whose vote ended is let go;
//! - that a new rule set judges a suspect again, and that a poll that cannot read the rule set checks nothing;
//! - that the copy is read again before a page or a challenge;
//! - that the histories are read in turn;
//! - that the alerts are raised at every poll by market and source, raised again after a restart that challenges
//!   nothing again, and resolved at a start;
//! - that a quote stamped far ahead holds back no other;
//! - that a bond below the one read lets a challenge, and a stored challenge, go out unchanged;
//! - that the log lines an operator reads name the rule set that judged the quote;
//! - what the stored file stores.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use alloy::primitives::{B256, Bytes, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AssetClass;
use k256::ecdsa::SigningKey;

use self::fake::{Fake, vault_store};
use super::*;
use crate::checkpoints::store::{StoredCheckpoint, checkpointAtCall, parentOfCall, payableFromCall};
use crate::clock::test_clock::TestClock;
use crate::test_support::scratch_dir;
use crate::vote::SourcesSection;
use crate::vote::chain::{
    Challenge, Committers, Opening, Rules as RuleSet, challengeCountCall, challengeOfCall, escrowCall, rulesOfCall,
    storeCall,
};
use crate::vote::tests::{BTC, TS, fixed, listing, mark_checked, node_config, prices, write_segment};
use crate::watch::quotes::challenge::{
    QuoteName, allowanceCall, approveCall, balanceOfCall, bondOfCall, challengeCall, decidedCall, hasCheckpointAtCall,
    openChallengeCall, rulesVersionCall, subjectOfCall, usdcCall,
};
use crate::watch::quotes::check::{Deferred, Progress, Suspect};
use crate::watch::quotes::judged::{CheckpointId, Judged, Judgment};
use crate::watch::quotes::record::SeriesKey;
use crate::watch::quotes::state::{Unchecked, Unrecorded};

mod alerts;
mod challenges;
mod courses;
mod fake;
mod guarded;
mod history;
mod judged;
mod kept;
mod lower_bond;
mod restarts;
mod rule_lines;

const VOTE: Address = Address::repeat_byte(0x7e);
const ESCROW: Address = Address::repeat_byte(0xe5);
const USDC: Address = Address::repeat_byte(0xdc);
const VAULT: Address = Address::repeat_byte(0x11);
const BOND: u64 = 25_000_000_000;
const AT: BlockRef = BlockRef { number: 1, hash: B256::ZERO };
/// The latest agreed block, which a challenge reads again right before it is sent.
const LATEST: BlockRef = BlockRef { number: 2, hash: B256::repeat_byte(2) };
/// The agreed block's time at which the tests poll, in seconds. It is a minute past the publication of the window
/// around `TS`.
const NOW: u64 = (TS as u64 + 330_000) / 1_000 + 60;
/// The challenger's key.
const KEY: [u8; 32] = [0x71; 32];

/// The Coinbase quotes that the tests' copies hold, each a seq and a mid at `TS`.
const QUOTES: [(u64, &str); 3] = [(3, "102.5"), (4, "102.6"), (7, "102.7")];

/// Returns a data directory named `name`, whose checked copy holds BTC's listing and `QUOTES`.
fn data_dir(name: &str) -> PathBuf {
    let dir = scratch_dir(name);
    let mut entries = vec![listing(1, BTC, AssetClass::Crypto)];
    entries.extend(QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)])));
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    dir
}

/// Returns the root that the fake store holds at `seq` unless a test names another. The judge agrees the checkpoint at
/// this root and at `prefix`'s prefix.
fn root(seq: u64) -> B256 {
    B256::from(U256::from(seq))
}

fn prefix(seq: u64) -> B256 {
    B256::from(U256::from(seq + 1_000))
}

/// Returns the checkpoint at `seq` as the judge agrees it.
fn id(seq: u64) -> CheckpointId {
    CheckpointId { seq, root: root(seq), prefix: prefix(seq) }
}

/// Returns the check in `dir`, with or without a challenger, reading no venue's published history. Its record holds
/// Coinbase's BTC books from 100 to 102 around `TS`, and its clock reads `TS` plus 40 s.
fn checker(dir: &Path, challenger: bool) -> Checker {
    checker_reading(dir, challenger, &SourcesSection::default())
}

/// Returns `checker`'s check, reading the published histories that `sources` names.
fn checker_reading(dir: &Path, challenger: bool, sources: &SourcesSection) -> Checker {
    checker_with(dir, challenger, Sources::open(sources).unwrap())
}

/// Returns `checker`'s check, reading the published histories through `sources`.
fn checker_with(dir: &Path, challenger: bool, sources: Sources) -> Checker {
    checker_clocked(dir, challenger, sources, Arc::new(TestClock::at(TS + 40_000)))
}

/// Returns `checker_with`'s check, telling the time by `clock`, which the test may move on.
fn checker_clocked(dir: &Path, challenger: bool, sources: Sources, clock: Arc<TestClock>) -> Checker {
    let mut record = Record::new(3_600_000);
    let key = SeriesKey { source: "coinbase".into(), market: BTC, contract: None };
    record.declare(key.clone());
    for (ts, mid) in [(TS - 40_000, "100"), (TS, "101"), (TS + 1_500, "102")] {
        record.insert(&key, fixed(mid), ts);
    }
    let account = Account::from_key(SigningKey::from_slice(&KEY).unwrap(), 31_337);
    Checker::open(Parts {
        vote: VOTE,
        copy: dir.join("copy"),
        venues: crate::vote::load_venues(&node_config(dir)).unwrap(),
        record: Arc::new(Mutex::new(record)),
        sources,
        clock,
        challenger: challenger.then_some(account),
        kept: KeptFile::in_dir(dir),
        nonces: Nonces::open(dir, (31_337, VAULT)).unwrap(),
    })
    .unwrap()
}

/// Empties `checker`'s record, in the same way as a start does. The record still declares Coinbase's BTC series.
fn forget_books(checker: &Checker) {
    let mut record = Record::new(3_600_000);
    record.declare(SeriesKey { source: "coinbase".into(), market: BTC, contract: None });
    *checker.record.lock().unwrap() = record;
}

/// Returns the suspect of the quote at `seq` in `QUOTES`, found under rule set 1 and outside its published history.
/// `paged` sets whether the suspect is paged.
fn judged(seq: u64, paged: bool) -> Suspect {
    let mid = QUOTES.iter().find(|(at, _)| *at == seq).expect("a quote of the copy").1;
    Suspect {
        seq,
        market: BTC,
        source: "coinbase".into(),
        mid: mid.into(),
        ts: TS as u64,
        contract: None,
        class: AssetClass::Crypto,
        rules_version: 1,
        window_from: TS - 30_000,
        window_to: TS + 30_000,
        tolerance_bps: 15,
        record: ("100".into(), "102".into()),
        found_at: NOW,
        progress: Progress { history: Some(("100".into(), "101".into())), paged, ..Progress::default() },
    }
}

/// Runs one poll of `checker` over `fake` at `NOW`, at a new agreed block. Since the last poll, the judge has agreed
/// the postings at `agreed`, at their roots and prefixes.
async fn poll(checker: &mut Checker, fake: &Fake, agreed: &[u64]) {
    poll_at(checker, fake, NOW, agreed).await;
}

/// Runs `poll` at `time`.
async fn poll_at(checker: &mut Checker, fake: &Fake, time: u64, agreed: &[u64]) {
    let judged: Vec<_> =
        agreed.iter().map(|seq| ((*seq, root(*seq)), Judgment::Agrees { prefix: prefix(*seq) })).collect();
    poll_judged(checker, fake, time, &judged).await;
}

/// Runs one poll of `checker` over `fake` at `time`, at a new agreed block. Since the last poll, the judge has found
/// `judged`. The checkpoints that it found are stored in the checker's data directory, in the same way as the watcher
/// stores them.
async fn poll_judged(checker: &mut Checker, fake: &Fake, time: u64, judged: &[((u64, B256), Judgment)]) {
    poll_result(checker, fake, time, judged).await.unwrap();
}

/// Runs `poll_judged`, and returns what the poll came to.
async fn poll_result(
    checker: &mut Checker,
    fake: &Fake,
    time: u64,
    judged: &[((u64, B256), Judgment)],
) -> anyhow::Result<()> {
    let dir = checker.copy().parent().expect("the data directory").to_path_buf();
    checker.read_listings();
    let mut found = Judged::open(&dir).unwrap();
    for (posting, judgment) in judged {
        found.note(*posting, *judgment, time);
    }
    fake.mine();
    checker.poll(fake, (AT, time), &mut found).await?;
    found.save().unwrap();
    Ok(())
}

/// Returns the checkpoints that the judge found, as `dir` stores them.
fn found(dir: &Path) -> crate::watch::quotes::judged::Kept {
    Judged::open(dir).unwrap().kept()
}

/// Returns the resolutions of the alert `name` logged so far, of any market and source. A start resolves at its first
/// poll whatever may stand from an earlier run. A test therefore reads only the resolutions of the alert it is about.
fn resolved(
    alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>,
    name: &str,
) -> Vec<crate::test_support::Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).filter(|alert| alert["alert_resolved"] == name).collect()
}

/// Returns the field `key` of each alert logged so far, such as each alert's name.
fn raised(alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>, key: &str) -> Vec<String> {
    std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert[key].clone()).collect()
}
