//! The quote check against a fake `PriceVote` and checkpoint store: each suspect's course through a covering checkpoint
//! that is missing, past its window, challenged already or open; the checkpoints the judge agreed, which alone cover a
//! suspect; the bond approved before a challenge and a refusal warned of and resolved; one challenge a poll and one a
//! checkpoint at a time; a challenge that disappears made again; a new rule set judging a suspect again, and a poll
//! that cannot read one checking nothing; the copy read again before a page or a challenge; the histories read in turn;
//! the alerts raised at every poll by market and source, again after a restart that challenges nothing again; a quote
//! stamped far ahead holding back no other; and what the kept file keeps.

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
use crate::vote::chain::{Rules as RuleSet, escrowCall, rulesOfCall, storeCall};
use crate::vote::tests::{BTC, TS, fixed, listing, mark_checked, node_config, prices, write_segment};
use crate::watch::quotes::challenge::{
    QuoteName, allowanceCall, approveCall, balanceOfCall, bondOfCall, challengeCall, decidedCall, hasCheckpointAtCall,
    openChallengeCall, rulesVersionCall, subjectOfCall, usdcCall,
};
use crate::watch::quotes::check::Progress;
use crate::watch::quotes::record::SeriesKey;

mod agreed;
mod alerts;
mod challenges;
mod courses;
mod history;
mod restarts;

const VOTE: Address = Address::repeat_byte(0x7e);
const ESCROW: Address = Address::repeat_byte(0xe5);
const USDC: Address = Address::repeat_byte(0xdc);
const VAULT: Address = Address::repeat_byte(0x11);
const BOND: u64 = 25_000_000_000;
const AT: BlockRef = BlockRef { number: 1, hash: B256::ZERO };
/// The agreed block's time the tests poll at, in seconds: a minute past the publication of the window around `TS`.
const NOW: u64 = (TS as u64 + 330_000) / 1_000 + 60;
/// The challenger's key.
const KEY: [u8; 32] = [0x71; 32];

/// The fake vote, its escrow, USDC and the vault's checkpoint store.
struct Fake {
    /// The rule set in force: its version and crypto's tolerance.
    rules: Mutex<(u64, u16)>,
    /// The store the vote names, the vault's when none.
    store: Mutex<Option<Address>>,
    /// Whether the rule set in force fails to read.
    rules_fail: Mutex<bool>,
    /// The store's checkpoints by seq, each with its epoch and when, in seconds, it is past its window.
    checkpoints: Mutex<BTreeMap<u64, (u64, u64)>>,
    /// The root the store keeps at a seq, `root(seq)` where none is named.
    roots: Mutex<BTreeMap<u64, B256>>,
    /// The subjects a challenge is open of, and those a vote decided.
    open: Mutex<BTreeSet<B256>>,
    decided: Mutex<BTreeSet<B256>>,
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
            store: Mutex::new(None),
            rules_fail: Mutex::new(false),
            checkpoints: Mutex::new(BTreeMap::new()),
            roots: Mutex::new(BTreeMap::new()),
            open: Mutex::new(BTreeSet::new()),
            decided: Mutex::new(BTreeSet::new()),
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
        assert!(self.open.lock().unwrap().remove(&subject), "a challenge open of the quote");
        self.decided.lock().unwrap().insert(subject);
    }

    /// The store's views.
    fn store_view(&self, data: &[u8]) -> anyhow::Result<Bytes> {
        let checkpoints = self.checkpoints.lock().unwrap();
        let out = if let Ok(call) = hasCheckpointAtCall::abi_decode(data) {
            checkpoints.contains_key(&call.seq).abi_encode()
        } else if let Ok(call) = parentOfCall::abi_decode(data) {
            let parent = checkpoints.range(..call.seq).next_back().map(|(seq, _)| *seq);
            (parent.is_some(), parent.unwrap_or(0), B256::ZERO).abi_encode_params()
        } else if let Ok(call) = payableFromCall::abi_decode(data) {
            U256::from(checkpoints[&call.seq].1).abi_encode()
        } else if let Ok(call) = checkpointAtCall::abi_decode(data) {
            let root = self.roots.lock().unwrap().get(&call.seq).copied().unwrap_or(root(call.seq));
            stored(checkpoints[&call.seq].0, root).abi_encode()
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

    async fn view(&self, _: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let (version, crypto) = *self.rules.lock().unwrap();
        let out = if rulesVersionCall::abi_decode(&data).is_ok() {
            anyhow::ensure!(!*self.rules_fail.lock().unwrap(), "no quorum on the rule set");
            U256::from(version).abi_encode()
        } else if rulesOfCall::abi_decode(&data).is_ok() {
            RuleSet { window: 30, toleranceBps: [5, 10, 10, 10, 10, 10, 10, crypto] }.abi_encode()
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
            U256::from(u8::from(self.open.lock().unwrap().contains(&call.subject))).abi_encode()
        } else if let Ok(call) = decidedCall::abi_decode(&data) {
            self.decided.lock().unwrap().contains(&call.subject).abi_encode()
        } else {
            assert_eq!(to, vault_store(), "a view of the vault's store");
            return self.store_view(&data);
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
        let taken = self.open.lock().unwrap().contains(&subject) || self.decided.lock().unwrap().contains(&subject);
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
        } else if let Ok(call) = challengeCall::abi_decode(&input)
            && !*self.ignores.lock().unwrap()
        {
            let epoch = self.checkpoints.lock().unwrap()[&call.checkpointSeq].0;
            self.open.lock().unwrap().insert(Self::subject(epoch, &call.quote));
        }
        self.sent.lock().unwrap().push((to, nonce, input));
        Ok(())
    }

    async fn landed(&self, _: B256) -> anyhow::Result<Option<bool>> {
        Ok(Some(true))
    }
}

/// The vault's checkpoint store.
fn vault_store() -> Address {
    crate::checkpoints::store::address(AccountId(VAULT.into()))
}

/// A stored checkpoint of `epoch` at `root`.
fn stored(epoch: u64, root: B256) -> StoredCheckpoint {
    StoredCheckpoint {
        root,
        prefix: B256::ZERO,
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

/// The root the fake store keeps at `seq` unless a test names another, and the judge agrees.
fn root(seq: u64) -> B256 {
    B256::from(U256::from(seq))
}

/// The check in `dir`, its record holding Coinbase's BTC books from 100 to 102 around `TS`, its clock `TS` plus 40 s,
/// with or without a challenger, reading no venue's published history.
fn checker(dir: &Path, challenger: bool) -> Checker {
    checker_reading(dir, challenger, &SourcesSection::default())
}

/// `checker`, reading the published histories `sources` names.
fn checker_reading(dir: &Path, challenger: bool, sources: &SourcesSection) -> Checker {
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
        sources: Sources::open(sources).unwrap(),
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
/// at their roots since the last.
async fn poll(checker: &mut Checker, fake: &Fake, agreed: &[u64]) {
    poll_at(checker, fake, NOW, agreed).await;
}

/// `poll`, at `time`.
async fn poll_at(checker: &mut Checker, fake: &Fake, time: u64, agreed: &[u64]) {
    let judged = agreed.iter().map(|seq| ((*seq, root(*seq)), Judgment::Agrees)).collect();
    poll_judged(checker, fake, time, &judged).await;
}

/// One poll of `checker` over `fake` at `time`, at a new agreed block, the judge having found `judged` since the last.
async fn poll_judged(checker: &mut Checker, fake: &Fake, time: u64, judged: &BTreeMap<(u64, B256), Judgment>) {
    fake.mine();
    checker.poll(fake, (AT, time), judged).await.unwrap();
}

/// The names of the alerts raised so far.
fn raised(alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>, key: &str) -> Vec<String> {
    std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert[key].clone()).collect()
}
