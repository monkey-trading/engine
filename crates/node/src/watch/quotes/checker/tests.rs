//! The quote check against a fake `PriceVote` and checkpoint store: each suspect's course through a covering checkpoint
//! that is missing, past its window, challenged already or open; the checkpoints the judge found, of which only those
//! it agreed, at their root and prefix, cover a suspect, while any past its window lets one go; the bond approved before
//! a challenge, a refusal warned of and resolved, and a challenge sent only while the latest block holds its rule set
//! and checkpoint, and counted once it went out; the vote's refusal of a challenge naming a rule set or bond no
//! longer current judged again, not paged; one challenge a poll and one a checkpoint at a time; a challenge that
//! disappears made again, and one whose vote ended let go; a new rule set judging a suspect again, and a poll that
//! cannot read one checking nothing; the copy read again before a page or a challenge; the histories read in turn; the
//! alerts raised at every poll by market and source, again after a restart that challenges nothing again, and resolved
//! at a start; a quote stamped far ahead holding back no other; and what the kept file keeps.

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
/// The agreed block's time the tests poll at, in seconds: a minute past the publication of the window around `TS`.
const NOW: u64 = (TS as u64 + 330_000) / 1_000 + 60;
/// The challenger's key.
const KEY: [u8; 32] = [0x71; 32];

/// The Coinbase quotes the tests' copies hold, each a seq and a mid at `TS`.
const QUOTES: [(u64, &str); 3] = [(3, "102.5"), (4, "102.6"), (7, "102.7")];

/// A data directory named `name`, its checked copy holding BTC's listing and `QUOTES`.
fn data_dir(name: &str) -> PathBuf {
    let dir = scratch_dir(name);
    let mut entries = vec![listing(1, BTC, AssetClass::Crypto)];
    entries.extend(QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)])));
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    dir
}

/// The root and the prefix the fake store keeps at `seq` unless a test names others, and the judge agrees.
fn root(seq: u64) -> B256 {
    B256::from(U256::from(seq))
}

fn prefix(seq: u64) -> B256 {
    B256::from(U256::from(seq + 1_000))
}

/// The checkpoint at `seq` as the judge agrees it.
fn id(seq: u64) -> CheckpointId {
    CheckpointId { seq, root: root(seq), prefix: prefix(seq) }
}

/// The check in `dir`, its record holding Coinbase's BTC books from 100 to 102 around `TS`, its clock `TS` plus 40 s,
/// with or without a challenger, reading no venue's published history.
fn checker(dir: &Path, challenger: bool) -> Checker {
    checker_reading(dir, challenger, &SourcesSection::default())
}

/// `checker`, reading the published histories `sources` names.
fn checker_reading(dir: &Path, challenger: bool, sources: &SourcesSection) -> Checker {
    checker_with(dir, challenger, Sources::open(sources).unwrap())
}

/// `checker`, reading the published histories through `sources`.
fn checker_with(dir: &Path, challenger: bool, sources: Sources) -> Checker {
    checker_clocked(dir, challenger, sources, Arc::new(TestClock::at(TS + 40_000)))
}

/// `checker_with`, telling the time by `clock`, which the test may move on.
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

/// The suspect of the quote at `seq` in `QUOTES`, found under rule set 1 and outside its published history, paged or
/// not.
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

/// One poll of `checker` over `fake` at `NOW`, at a new agreed block, the judge having agreed the postings at `agreed`
/// at their roots and prefixes since the last.
async fn poll(checker: &mut Checker, fake: &Fake, agreed: &[u64]) {
    poll_at(checker, fake, NOW, agreed).await;
}

/// `poll`, at `time`.
async fn poll_at(checker: &mut Checker, fake: &Fake, time: u64, agreed: &[u64]) {
    let judged: Vec<_> =
        agreed.iter().map(|seq| ((*seq, root(*seq)), Judgment::Agrees { prefix: prefix(*seq) })).collect();
    poll_judged(checker, fake, time, &judged).await;
}

/// One poll of `checker` over `fake` at `time`, at a new agreed block, the judge having found `judged` since the last,
/// the checkpoints it found kept in the checker's data directory as the watcher keeps them.
async fn poll_judged(checker: &mut Checker, fake: &Fake, time: u64, judged: &[((u64, B256), Judgment)]) {
    poll_result(checker, fake, time, judged).await.unwrap();
}

/// `poll_judged`, giving what the poll came to.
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

/// The checkpoints the judge found, as `dir` keeps them.
fn found(dir: &Path) -> crate::watch::quotes::judged::Kept {
    Judged::open(dir).unwrap().kept()
}

/// The resolutions of the alert `name` logged so far, of any market and source. A start resolves at its first poll
/// whatever may stand from an earlier run, so a test reads only those of the alert it is about.
fn resolved(
    alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>,
    name: &str,
) -> Vec<crate::test_support::Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).filter(|alert| alert["alert_resolved"] == name).collect()
}

/// The names of the alerts raised so far.
fn raised(alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>, key: &str) -> Vec<String> {
    std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert[key].clone()).collect()
}
