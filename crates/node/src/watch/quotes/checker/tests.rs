//! The quote check against a fake `PriceVote` and checkpoint store: each suspect's course through a covering checkpoint
//! that is missing, past its window, challenged already or open; the checkpoints the judge found, of which only those
//! it agreed, at their root and prefix, cover a suspect, while any past its window lets one go; the bond approved before
//! a challenge, a refusal warned of and resolved, and a challenge sent only while the latest block holds its rule set
//! and checkpoint, and counted once it went out; one challenge a poll and one a checkpoint at a time; a challenge that
//! disappears made again, and one whose vote ended let go; a new rule set judging a suspect again, and a poll that
//! cannot read one checking nothing; the copy read again before a page or a challenge; the histories read in turn; the
//! alerts raised at every poll by market and source, again after a restart that challenges nothing again, and resolved
//! at a start; a quote stamped far ahead holding back no other; and what the kept file keeps.

use std::collections::{BTreeMap, BTreeSet};

use alloy::consensus::{Transaction, TxEnvelope};
use alloy::eips::Decodable2718;
use alloy::primitives::{B256, Bytes, U256, keccak256};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AssetClass;
use k256::ecdsa::SigningKey;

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
use crate::watch::quotes::check::{Progress, Suspect};
use crate::watch::quotes::judged::{CheckpointId, Judged, Judgment};
use crate::watch::quotes::record::SeriesKey;

mod alerts;
mod challenges;
mod courses;
mod history;
mod judged;
mod restarts;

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

/// The fake vote, its escrow, USDC and the vault's checkpoint store.
struct Fake {
    /// The current rule set: its version and crypto's tolerance.
    rules: Mutex<(u64, u16)>,
    /// The current rule set's version at the latest block, the poll's where none is named.
    latest_rules: Mutex<Option<u64>>,
    /// The current rule set's window either side of a quote's time, in seconds.
    window: Mutex<u32>,
    /// The store the vote names, the vault's when none.
    store: Mutex<Option<Address>>,
    /// Whether the current rule set fails to read.
    rules_fail: Mutex<bool>,
    /// The store's checkpoints by seq, each with its epoch and when, in seconds, it is past its window.
    checkpoints: Mutex<BTreeMap<u64, (u64, u64)>>,
    /// The root and prefix the store keeps at a seq, `root(seq)` and `prefix(seq)` where none is named, and the prefix
    /// at the latest block where it is another.
    roots: Mutex<BTreeMap<u64, B256>>,
    prefixes: Mutex<BTreeMap<u64, B256>>,
    latest_prefixes: Mutex<BTreeMap<u64, B256>>,
    /// The subjects a challenge is open of, by its id, and those a vote decided.
    open: Mutex<BTreeMap<B256, u64>>,
    decided: Mutex<BTreeSet<B256>>,
    /// The challenges that ended without deciding their quote: each one's subject and status, by id; and the ids given.
    ended: Mutex<BTreeMap<u64, (B256, u8)>>,
    ids: Mutex<u64>,
    /// Whether no receipt reads, and whether each challenge sent is mined and reverts.
    receipts_fail: Mutex<bool>,
    reverts: Mutex<bool>,
    /// The seqs whose next read of the store fails.
    fails_once: Mutex<BTreeSet<u64>>,
    /// The kept file read as each challenge goes out, where one is named.
    peek: Mutex<Option<PathBuf>>,
    peeked: Mutex<Vec<String>>,
    allowance: Mutex<U256>,
    /// Whether the chain refuses every challenge.
    refuses: Mutex<bool>,
    /// Whether a challenge sent lands without the chain showing it, as an agreed block behind its landing shows.
    ignores: Mutex<bool>,
    /// Each call sent: its target, its nonce and its input.
    sent: Mutex<Vec<(Address, u64, Bytes)>>,
    /// The calls the agreed block counts, those sent before the poll.
    mined: Mutex<u64>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            rules: Mutex::new((1, 15)),
            latest_rules: Mutex::new(None),
            window: Mutex::new(30),
            store: Mutex::new(None),
            rules_fail: Mutex::new(false),
            checkpoints: Mutex::new(BTreeMap::new()),
            roots: Mutex::new(BTreeMap::new()),
            prefixes: Mutex::new(BTreeMap::new()),
            latest_prefixes: Mutex::new(BTreeMap::new()),
            open: Mutex::new(BTreeMap::new()),
            decided: Mutex::new(BTreeSet::new()),
            ended: Mutex::new(BTreeMap::new()),
            ids: Mutex::new(0),
            receipts_fail: Mutex::new(false),
            reverts: Mutex::new(false),
            fails_once: Mutex::new(BTreeSet::new()),
            peek: Mutex::new(None),
            peeked: Mutex::new(Vec::new()),
            allowance: Mutex::new(U256::ZERO),
            refuses: Mutex::new(false),
            ignores: Mutex::new(false),
            sent: Mutex::new(Vec::new()),
            mined: Mutex::new(0),
        }
    }
}

impl Fake {
    /// A fake whose store holds a checkpoint at each of `seqs` in epoch 1, each in its window for an hour more.
    fn holding(seqs: &[u64]) -> Self {
        let fake = Self::default();
        for seq in seqs {
            fake.checkpoints.lock().unwrap().insert(*seq, (1, NOW + 3_600));
        }
        *fake.allowance.lock().unwrap() = U256::from(BOND) * U256::from(10);
        fake
    }

    /// A new agreed block, counting every call sent so far.
    fn mine(&self) {
        *self.mined.lock().unwrap() = self.sent.lock().unwrap().len() as u64;
    }

    /// The subject of `quote` in `epoch`.
    fn subject(epoch: u64, quote: &QuoteName) -> B256 {
        keccak256((epoch, quote.clone()).abi_encode())
    }

    /// The subject of `suspect`'s quote in epoch 1.
    fn subject_of(suspect: &Suspect) -> B256 {
        let named = suspect.named();
        let quote = QuoteName {
            seq: named.seq,
            market: named.market,
            source: named.source,
            mid: named.mid,
            ts: named.ts,
            contractCode: named.contract,
        };
        Self::subject(1, &quote)
    }

    /// The challenges sent, by the seq of the quote each names.
    fn challenged(&self) -> Vec<u64> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter_map(|(_, _, input)| challengeCall::abi_decode(input).ok())
            .map(|call| call.quote.seq)
            .collect()
    }

    /// A vote decides the open challenge of `suspect`'s quote.
    fn decide(&self, suspect: &Suspect) {
        let subject = Self::subject_of(suspect);
        assert!(self.open.lock().unwrap().remove(&subject).is_some(), "a challenge open of the quote");
        self.decided.lock().unwrap().insert(subject);
    }

    /// Opens a challenge of `suspect`'s quote from another account; its id.
    fn open_of(&self, suspect: &Suspect) -> u64 {
        let mut ids = self.ids.lock().unwrap();
        *ids += 1;
        self.open.lock().unwrap().insert(Self::subject_of(suspect), *ids);
        *ids
    }

    /// The open challenge of `suspect`'s quote ends without deciding it, with `status`.
    fn end(&self, suspect: &Suspect, status: u8) {
        let subject = Self::subject_of(suspect);
        let id = self.open.lock().unwrap().remove(&subject).expect("a challenge open of the quote");
        self.ended.lock().unwrap().insert(id, (subject, status));
    }

    /// The store's views at `at`.
    fn store_view(&self, at: BlockRef, data: &[u8]) -> anyhow::Result<Bytes> {
        let checkpoints = self.checkpoints.lock().unwrap();
        let out = if let Ok(call) = hasCheckpointAtCall::abi_decode(data) {
            anyhow::ensure!(!self.fails_once.lock().unwrap().remove(&call.seq), "no quorum on the store's checkpoint");
            checkpoints.contains_key(&call.seq).abi_encode()
        } else if let Ok(call) = parentOfCall::abi_decode(data) {
            let parent = checkpoints.range(..call.seq).next_back().map(|(seq, _)| *seq);
            (parent.is_some(), parent.unwrap_or(0), B256::ZERO).abi_encode_params()
        } else if let Ok(call) = payableFromCall::abi_decode(data) {
            U256::from(checkpoints[&call.seq].1).abi_encode()
        } else if let Ok(call) = checkpointAtCall::abi_decode(data) {
            let seq = call.seq;
            let root = self.roots.lock().unwrap().get(&seq).copied().unwrap_or(root(seq));
            let mut prefix = self.prefixes.lock().unwrap().get(&seq).copied().unwrap_or(prefix(seq));
            if at == LATEST {
                prefix = self.latest_prefixes.lock().unwrap().get(&seq).copied().unwrap_or(prefix);
            }
            stored(checkpoints[&seq].0, (root, prefix)).abi_encode()
        } else {
            anyhow::bail!("an unexpected view of the store")
        };
        Ok(out.into())
    }
}

impl AvailabilityChain for Fake {
    fn vault(&self) -> Address {
        VAULT
    }

    async fn view(&self, at: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let (version, crypto) = *self.rules.lock().unwrap();
        let out = if rulesVersionCall::abi_decode(&data).is_ok() {
            anyhow::ensure!(!*self.rules_fail.lock().unwrap(), "no quorum on the rule set");
            let latest = *self.latest_rules.lock().unwrap();
            U256::from(latest.filter(|_| at == LATEST).unwrap_or(version)).abi_encode()
        } else if rulesOfCall::abi_decode(&data).is_ok() {
            let window = *self.window.lock().unwrap();
            RuleSet { window, toleranceBps: [5, 10, 10, 10, 10, 10, 10, crypto] }.abi_encode()
        } else if challengeCountCall::abi_decode(&data).is_ok() {
            U256::from(*self.ids.lock().unwrap()).abi_encode()
        } else if storeCall::abi_decode(&data).is_ok() {
            self.store.lock().unwrap().unwrap_or_else(vault_store).abi_encode()
        } else if escrowCall::abi_decode(&data).is_ok() {
            ESCROW.abi_encode()
        } else if usdcCall::abi_decode(&data).is_ok() {
            USDC.abi_encode()
        } else if bondOfCall::abi_decode(&data).is_ok() {
            U256::from(BOND).abi_encode()
        } else if allowanceCall::abi_decode(&data).is_ok() {
            self.allowance.lock().unwrap().abi_encode()
        } else if balanceOfCall::abi_decode(&data).is_ok() {
            U256::from(7).abi_encode()
        } else if let Ok(call) = subjectOfCall::abi_decode(&data) {
            Self::subject(call.epoch, &call.quote).abi_encode()
        } else if let Ok(call) = openChallengeCall::abi_decode(&data) {
            U256::from(self.open.lock().unwrap().get(&call.subject).copied().unwrap_or(0)).abi_encode()
        } else if let Ok(call) = challengeOfCall::abi_decode(&data) {
            let ended = self.ended.lock().unwrap().get(&call.id.to::<u64>()).copied();
            let (subject, status) = ended.unwrap_or_default();
            challengeOfCall::abi_encode_returns(&Challenge {
                opening: Opening { subject, status, ..Opening::default() },
                ..Challenge::default()
            })
        } else if let Ok(call) = decidedCall::abi_decode(&data) {
            self.decided.lock().unwrap().contains(&call.subject).abi_encode()
        } else {
            assert_eq!(to, vault_store(), "a view of the vault's store");
            return self.store_view(at, &data);
        };
        Ok(out.into())
    }

    async fn published_calls(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        unreachable!("the quote check reads no publications")
    }

    async fn estimate(&self, _: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        let Ok(call) = challengeCall::abi_decode(&data) else { return Ok(Some(50_000)) };
        assert_eq!(to, VOTE);
        let subject = Self::subject(1, &call.quote);
        let taken = self.open.lock().unwrap().contains_key(&subject) || self.decided.lock().unwrap().contains(&subject);
        let unfunded = *self.allowance.lock().unwrap() < U256::from(BOND);
        Ok((!*self.refuses.lock().unwrap() && !taken && !unfunded).then_some(300_000))
    }

    async fn nonce(&self, _: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(*self.mined.lock().unwrap())
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10, 1))
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref())? else { anyhow::bail!("1559") };
        let (to, nonce, input) =
            (signed.tx().to.to().copied().expect("a call"), signed.tx().nonce(), signed.tx().input.clone());
        if let Ok(call) = approveCall::abi_decode(&input) {
            *self.allowance.lock().unwrap() = call.amount;
        } else if challengeCall::abi_decode(&input).is_ok()
            && let Some(file) = self.peek.lock().unwrap().as_ref()
        {
            self.peeked.lock().unwrap().push(std::fs::read_to_string(file).unwrap_or_default());
        }
        if let Ok(call) = challengeCall::abi_decode(&input)
            && !*self.ignores.lock().unwrap()
            && !*self.reverts.lock().unwrap()
        {
            let epoch = self.checkpoints.lock().unwrap()[&call.checkpointSeq].0;
            let mut ids = self.ids.lock().unwrap();
            *ids += 1;
            self.open.lock().unwrap().insert(Self::subject(epoch, &call.quote), *ids);
        }
        self.sent.lock().unwrap().push((to, nonce, input));
        Ok(())
    }

    async fn landed(&self, _: B256) -> anyhow::Result<Option<bool>> {
        anyhow::ensure!(!*self.receipts_fail.lock().unwrap(), "no provider gives the receipt");
        Ok(Some(!*self.reverts.lock().unwrap()))
    }
}

impl VoteChain for Fake {
    async fn agreed(&self) -> anyhow::Result<(BlockRef, u64)> {
        Ok((LATEST, NOW))
    }

    async fn finalized(&self) -> anyhow::Result<Option<BlockRef>> {
        unreachable!("the quote check reads no final block")
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        unreachable!("the quote check reads no ether balance")
    }

    async fn committers(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Committers> {
        unreachable!("the quote check reads no committers")
    }
}

/// The vault's checkpoint store.
fn vault_store() -> Address {
    crate::checkpoints::store::address(AccountId(VAULT.into()))
}

/// A stored checkpoint of `epoch` at `root` and `prefix`.
fn stored(epoch: u64, (root, prefix): (B256, B256)) -> StoredCheckpoint {
    StoredCheckpoint {
        root,
        prefix,
        inputs: B256::ZERO,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer: Address::ZERO,
        epoch,
        position: 0,
        stamp: 0,
        turn: 0,
        generation: 0,
        postedAt: 0,
    }
}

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
        clock: Arc::new(TestClock::at(TS + 40_000)),
        challenger: challenger.then_some(account),
        kept: KeptFile::in_dir(dir),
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
    let dir = checker.copy().parent().expect("the data directory").to_path_buf();
    let mut found = Judged::open(&dir).unwrap();
    for (posting, judgment) in judged {
        found.note(*posting, *judgment, time);
    }
    fake.mine();
    checker.poll(fake, (AT, time), &mut found).await.unwrap();
    found.save().unwrap();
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
