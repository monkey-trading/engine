//! The watcher's availability part against a fake contract: a published range is read back, kept and held, tried
//! again after a failed read, and dropped once its posting is struck; one whose commands the copy holds otherwise
//! pages; a posting the copy lacks is challenged at the first range it lacks, once the grace has passed since the copy
//! fell short, one challenge at a time, counted only once a voted read shows it open, and not again after an answer
//! until the copy moves; a refusal no open or published range explains pages.

use std::sync::Mutex;

use alloy::consensus::TxEnvelope;
use alloy::eips::Decodable2718;
use alloy::primitives::{Bytes, FixedBytes, U256};

use super::*;
use crate::availability::bounds::bounds;
use crate::availability::chain::{
    Bounds, OPEN, challengeCall, challengeCountCall, challengeOfCall, deadlineCall, publish_call,
};
use crate::availability::pieces::{CALL_PIECES, Place, calls_from};
use crate::availability::range::tests_support::OwnLog;
use crate::checkpoints::store::{
    StoredCheckpoint, challengeWindowCall, checkpointAtCall, latestPastWindowCall, parentOfCall,
};
use crate::test_support::{capture_alerts, scratch_dir};

mod answers;
mod challenges;
mod commands;
mod reads;
mod standing;
mod values;

use values::{challenge_of, record};

const CONTRACT: Address = Address::repeat_byte(0xaa);
const ESCROW: Address = Address::repeat_byte(0xe5);
const USDC: Address = Address::repeat_byte(0xdc);
const VAULT: Address = Address::repeat_byte(0x11);
const WINDOW: u64 = 3_600;
const DEADLINE: u64 = 7_200;
const BOND: u64 = 5_000_000_000;
const AT: BlockRef = BlockRef { number: 1, hash: B256::ZERO };
/// The challenger's key in the tests that challenge.
const CHALLENGER_KEY: [u8; 32] = [0x42; 32];

/// The fake contract and chain: its challenges, each published challenge's calls, the checkpoints the vault holds, the
/// transactions sent to it, and the reads set to fail.
#[derive(Default)]
struct Fake {
    challenges: Mutex<Vec<Challenge>>,
    calls: Mutex<Vec<Vec<Bytes>>>,
    sent: Mutex<Vec<(Address, Bytes)>>,
    /// The vault's records by seq; a seq absent is a checkpoint it does not hold.
    records: Mutex<BTreeMap<u64, StoredCheckpoint>>,
    /// Challenge ids whose next read fails once, and publish-call reads that fail.
    fail_challenge: Mutex<BTreeSet<u64>>,
    fail_calls: Mutex<u32>,
    /// Whether the chain refuses a challenge.
    refuses: Mutex<bool>,
    /// The challenger's allowance, set by an approval.
    allowance: Mutex<U256>,
    /// The availability bond that views read at the agreed block. It is `BOND` unless a test sets it.
    bond: Mutex<Option<U256>>,
    /// The availability bond at the chain's head. The fake rejects a challenge whose `maxBond` is below this bond, both
    /// when it estimates the challenge and when the challenge is sent. A test sets it to model a lost challenge that
    /// raised the bond after the agreed block. While it is unset, it equals the bond that views read.
    head_bond: Mutex<Option<U256>>,
    /// Whether a challenge sent lands without taking effect, as a receipt the providers' views contradict would show it.
    ignores: Mutex<bool>,
    /// Whether the agreed receipt reports every transaction reverted.
    reverts: Mutex<bool>,
    /// The latest checkpoint the vault has settled, if any.
    settled_through: Mutex<Option<u64>>,
    /// How long each read of a challenge's publish calls takes, and how many record reads fail next.
    slow: Mutex<Duration>,
    fail_records: Mutex<u32>,
    /// How many of the next sends no provider answers. Such a transaction waits in `mempool`, untaken and with no
    /// receipt, until `mine` takes it.
    unanswered: Mutex<u32>,
    mempool: Mutex<Vec<Bytes>>,
}

impl AvailabilityChain for Fake {
    fn vault(&self) -> Address {
        VAULT
    }

    async fn view(&self, _: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let challenges = self.challenges.lock().unwrap();
        let out = if let Ok(call) = challengeOfCall::abi_decode(&data) {
            let id = call.id.to::<u64>();
            if self.fail_challenge.lock().unwrap().remove(&id) {
                anyhow::bail!("challenge {id}'s read fails");
            }
            // The contract answers an id it holds no challenge at with an empty one.
            challenges
                .get(id as usize - 1)
                .cloned()
                .unwrap_or_else(|| Challenge { epoch: 0, bond: U256::ZERO, ..challenge_of(0) })
                .abi_encode()
        } else if challengeCountCall::abi_decode(&data).is_ok() {
            U256::from(challenges.len()).abi_encode()
        } else if deadlineCall::abi_decode(&data).is_ok() {
            DEADLINE.abi_encode()
        } else if escrowCall::abi_decode(&data).is_ok() {
            ESCROW.abi_encode()
        } else if usdcCall::abi_decode(&data).is_ok() {
            USDC.abi_encode()
        } else if bondOfCall::abi_decode(&data).is_ok() {
            self.bond().abi_encode()
        } else if allowanceCall::abi_decode(&data).is_ok() {
            self.allowance.lock().unwrap().abi_encode()
        } else if balanceOfCall::abi_decode(&data).is_ok() {
            U256::from(7).abi_encode()
        } else if let Ok(call) = openChallengeCall::abi_decode(&data) {
            let open = challenges.iter().position(|c| c.status == OPEN && subject(c) == call.subject);
            U256::from(open.map_or(0, |at| at + 1)).abi_encode()
        } else if let Ok(call) = publishedCall::abi_decode(&data) {
            challenges.iter().any(|c| c.status == PUBLISHED && subject(c) == call.subject).abi_encode()
        } else {
            drop(challenges);
            return self.store_view(to, &data);
        };
        Ok(out.into())
    }

    async fn published_calls(&self, _: Address, id: u64, times: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        assert_eq!(times, (1_007_200 - DEADLINE, 1_007_200, AT.number), "read from the opening to the deadline");
        let slow = *self.slow.lock().unwrap();
        tokio::time::sleep(slow).await;
        let mut fail = self.fail_calls.lock().unwrap();
        if *fail > 0 {
            *fail -= 1;
            anyhow::bail!("no provider read the calls");
        }
        Ok(vec![self.calls.lock().unwrap()[id as usize - 1].clone()])
    }

    async fn estimate(&self, _: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        let refused = to == CONTRACT
            && challengeCall::abi_decode(&data).is_ok_and(|call| *self.refuses.lock().unwrap() || !self.pays(&call));
        Ok((!refused).then_some(100_000))
    }

    async fn nonce(&self, _: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(self.sent.lock().unwrap().len() as u64)
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10, 1))
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        if self.mempool.lock().unwrap().contains(raw) {
            return Ok(());
        }
        let mut unanswered = self.unanswered.lock().unwrap();
        if *unanswered > 0 {
            *unanswered -= 1;
            self.mempool.lock().unwrap().push(raw.clone());
            anyhow::bail!("no provider answered the broadcast");
        }
        drop(unanswered);
        self.take(raw)
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<Option<(bool, u64)>> {
        let pending = self.mempool.lock().unwrap().iter().any(|raw| alloy::primitives::keccak256(raw) == hash);
        Ok((!pending).then(|| (!*self.reverts.lock().unwrap(), 1)))
    }
}

impl Fake {
    /// Takes the transactions that wait in the mempool, as a block that mines them does.
    fn mine(&self) {
        for raw in std::mem::take(&mut *self.mempool.lock().unwrap()) {
            self.take(&raw).unwrap();
        }
    }

    /// Takes the transaction `raw`: it takes the account's next nonce and has its effect.
    /// Error cases:
    /// - `raw` is not an EIP-1559 transaction
    fn take(&self, raw: &Bytes) -> anyhow::Result<()> {
        let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref())? else { anyhow::bail!("1559") };
        let to = signed.tx().to.to().copied().expect("a call");
        let input = signed.tx().input.clone();
        if let Ok(call) = approveCall::abi_decode(&input) {
            *self.allowance.lock().unwrap() = call.amount;
        } else if let Ok(call) = strikeCall::abi_decode(&input) {
            self.challenges.lock().unwrap()[call.id.to::<usize>() - 1].status = 4;
        } else if let Ok(call) = closeCall::abi_decode(&input) {
            self.challenges.lock().unwrap()[call.id.to::<usize>() - 1].status = 5;
        } else if let Ok(call) = challengeCall::abi_decode(&input)
            && !*self.ignores.lock().unwrap()
            && self.pays(&call)
        {
            let record = self.records.lock().unwrap()[&call.seq].clone();
            let mut challenges = self.challenges.lock().unwrap();
            challenges.push(Challenge {
                challenger: challenger(),
                index: call.index,
                dueAt: 1_007_200,
                postedAt: record.postedAt,
                epoch: record.epoch,
                status: OPEN,
                points: record.points,
                ..challenge_of(call.seq)
            });
            self.calls.lock().unwrap().push(Vec::new());
        }
        self.sent.lock().unwrap().push((to, input));
        Ok(())
    }
}

impl Fake {
    /// A fake whose vault holds `own`'s two checkpoints as its challenges name them.
    fn holding(own: &OwnLog) -> Self {
        let fake = Self::default();
        let points = own.challenge(0).points;
        for (seq, points) in [(1199, FixedBytes::from([1; 32])), (2499, points)] {
            let record =
                StoredCheckpoint { signer: Address::repeat_byte(9), epoch: 1, postedAt: 999_000, points, ..record() };
            fake.records.lock().unwrap().insert(seq, record);
        }
        fake
    }

    /// Returns the availability bond that views read.
    fn bond(&self) -> U256 {
        self.bond.lock().unwrap().unwrap_or(U256::from(BOND))
    }

    /// Returns whether `call` sets `maxBond` to at least the bond at the chain's head, which the contract requires.
    fn pays(&self, call: &challengeCall) -> bool {
        call.maxBond >= self.head_bond.lock().unwrap().unwrap_or_else(|| self.bond())
    }

    /// The checkpoint store's reads: a record, the latest settled checkpoint, a parent and the window.
    fn store_view(&self, to: Address, data: &[u8]) -> anyhow::Result<Bytes> {
        assert_eq!(to, crate::checkpoints::store::address(engine_core::types::AccountId(VAULT.into())));
        let records = self.records.lock().unwrap();
        let out = if let Ok(call) = checkpointAtCall::abi_decode(data) {
            let mut failing = self.fail_records.lock().unwrap();
            if *failing > 0 {
                *failing -= 1;
                anyhow::bail!("the record read fails");
            }
            records.get(&call.seq).cloned().unwrap_or_else(record).abi_encode()
        } else if latestPastWindowCall::abi_decode(data).is_ok() {
            let through = *self.settled_through.lock().unwrap();
            (through.is_some(), through.unwrap_or(0), B256::ZERO, 0u64).abi_encode_params()
        } else if let Ok(call) = parentOfCall::abi_decode(data) {
            let parent = records.range(..call.seq).next_back().map(|(seq, _)| *seq);
            (parent.is_some(), parent.unwrap_or(0), B256::ZERO).abi_encode_params()
        } else if challengeWindowCall::abi_decode(data).is_ok() {
            WINDOW.abi_encode()
        } else {
            anyhow::bail!("an unexpected view of {to}")
        };
        Ok(out.into())
    }
}

#[tokio::test]
async fn a_published_range_is_read_back_kept_and_held() {
    let own = OwnLog::write("watch-availability-read-back");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let (ranges, dir) = (Ranges::default(), scratch_dir("watch-availability-kept"));
    let mut watch = Watch::open(&section(None), &dir, 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let range = own.range(1);
    let first: crate::log::CommandEntry = serde_json::from_slice(&range[0].bytes).unwrap();
    assert_eq!(ranges.at(range[0].seq), Some(first), "the copy is held to the published range");
    assert!(ranges.hold(2200, 2499));
    assert!(!ranges.hold(2199, 2499));
    let kept = crate::availability::published::read_dir(&dir.join("published")).unwrap();
    assert_eq!(kept.len(), 1, "the range is kept");
    // A restart keeps the range, binding the copy once the vault is read to hold its posting, and reads nothing back.
    let restarted = Ranges::default();
    let mut again = Watch::open(&section(None), &dir, 31_337, restarted.clone()).unwrap();
    assert!(!restarted.hold(2200, 2499), "not before its posting is read");
    *fake.fail_calls.lock().unwrap() = 1;
    again.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(restarted.hold(2200, 2499), "bound once its posting is read");
    assert!(again.unread.is_empty(), "a kept range is not read back again");
}

#[tokio::test]
async fn a_failed_read_is_made_again_and_no_later_id_is_skipped() {
    let own = OwnLog::write("watch-availability-retry");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 0);
    publish(&fake, &own, 1);
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &scratch_dir("watch-retry-kept"), 31_337, ranges.clone()).unwrap();
    fake.fail_challenge.lock().unwrap().insert(2);
    *fake.fail_calls.lock().unwrap() = 1;
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert_eq!(watch.next, 2, "the cursor stops at the id whose read failed");
    assert!(!ranges.hold(1200, 2199), "the first read-back failed");
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert_eq!(watch.next, 3);
    assert!(ranges.hold(1200, 2199) && ranges.hold(2200, 2499), "both ranges are read back on the next poll");
}

#[tokio::test]
async fn a_range_whose_posting_the_vault_no_longer_holds_binds_nothing_and_goes() {
    let own = OwnLog::write("watch-availability-retire");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let ranges = Ranges::default();
    let dir = scratch_dir("watch-retire-kept");
    let mut watch = Watch::open(&section(None), &dir, 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(ranges.hold(2200, 2499));
    // Struck, and posted again at the same seq with other points.
    fake.records.lock().unwrap().get_mut(&2499).unwrap().points = FixedBytes::from([8; 32]);
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(ranges.at(2300).is_none(), "the copy is no longer held to the range");
    assert!(crate::availability::published::read_dir(&dir.join("published")).unwrap().is_empty(), "nor kept");
}

/// A posting counts as settled, and is no longer read, only once the vault has kept it settled for two hours, past any
/// reorganisation of the block that first showed it settled.
#[tokio::test]
async fn a_posting_counts_as_settled_only_once_it_has_stayed_settled() {
    let own = OwnLog::write("watch-availability-settled");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let mut watch = Watch::open(&section(None), &scratch_dir("watch-settled-kept"), 31_337, Ranges::default()).unwrap();
    *fake.settled_through.lock().unwrap() = Some(2499);
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    watch.step(&fake, (AT, 1_000_000 + SETTLED_FOR - 1), &[], Some(&copy(&own, None))).await;
    assert!(watch.settled.is_empty(), "not yet two hours");
    watch.step(&fake, (AT, 1_000_000 + SETTLED_FOR), &[], Some(&copy(&own, None))).await;
    assert_eq!(watch.settled.len(), 1);
}

/// A publication that stands on chain with an entry that is not its command pages Critical once and is not read
/// again: the checkpoint commits to a log that cannot replay.
#[tokio::test]
async fn a_standing_publication_whose_entry_is_not_its_command_pages() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-availability-unparsable");
    let fake = Fake::holding(&own);
    let mut range = own.range(1);
    range[3].bytes = format!(r#"{{"seq":{},"ts":1,"cmd":{{"type":"nothing"}}}}"#, range[3].seq).into_bytes();
    let mut challenge = own.challenge(1);
    apply(&mut challenge, &bounds(&own.interval.points, 1).unwrap());
    let mut prefix = B256::from(challenge.startPrefix.0);
    for entry in &range {
        let identity = crate::log::identity_of_bytes(&entry.bytes, entry.chunked);
        prefix = B256::from(crate::log::extend_command_prefix(prefix.0, identity.digest));
    }
    challenge.endPrefix = FixedBytes::from(prefix.0);
    challenge.status = PUBLISHED;
    let calls = calls_from(&range, Place { seq: 2200, chunks: 0 }, CALL_PIECES).unwrap();
    fake.challenges.lock().unwrap().push(challenge);
    fake.calls.lock().unwrap().push(calls.into_iter().map(|call| publish_call(1, call).into()).collect());
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-unparsable-kept"), 31_337, Ranges::default()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("watch_published_unparsable", "ERROR"));
    assert!(watch.unread.is_empty(), "not read again");
}

/// A range kept before a restart is compared with the copy at the first poll, so a command the copy holds otherwise
/// pages though the range is not read back again.
#[tokio::test]
async fn a_range_kept_before_a_restart_is_compared_with_the_copy() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-availability-recovered");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-recovered-kept");
    let challenge = fake.challenges.lock().unwrap()[0].clone();
    let mut kept = crate::availability::published::read_back(1, &challenge, &fake.calls.lock().unwrap()[0]).unwrap();
    kept.entries[10].sequenced.ts += 1;
    kept.write(&dir.join("published")).unwrap();
    let mut watch = Watch::open(&section(None), &dir, 31_337, Ranges::default()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["seq"].as_str()), ("watch_published_mismatch", "2210"));
    assert!(watch.unchecked.is_empty());
}

/// A publication that cannot be read back pages after three polls, is then tried at longer spaces, and is let go once
/// its checkpoint is settled.
#[tokio::test]
async fn an_unreadable_publication_is_let_go_once_its_checkpoint_is_settled() {
    let (_guard, mut alerts, mut resolutions) = crate::test_support::capture_alerts_and_resolutions();
    let own = OwnLog::write("watch-availability-unreadable");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    fake.calls.lock().unwrap()[0].clear();
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-unreadable-kept"), 31_337, Ranges::default()).unwrap();
    for _ in 0..3 {
        watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    }
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!(paged["alert"], "watch_published_unread");
    assert_eq!(watch.unread[&1].2, watch.polls + 1, "tried again after a space");
    *fake.settled_through.lock().unwrap() = Some(2499);
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let resolved = resolutions.try_recv().expect("a resolve logged during the step");
    assert!(crate::alerts::resolution::ends_episode(&paged, &resolved));
    assert!(watch.unread.is_empty(), "let go once settled");
}

/// A range kept before a restart whose posting the vault no longer holds is not compared with the copy: it binds
/// nothing.
#[tokio::test]
async fn a_kept_range_whose_posting_is_gone_is_not_compared() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-availability-kept-gone");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-kept-gone");
    let challenge = fake.challenges.lock().unwrap()[0].clone();
    let mut kept = crate::availability::published::read_back(1, &challenge, &fake.calls.lock().unwrap()[0]).unwrap();
    kept.entries[10].sequenced.ts += 1;
    kept.write(&dir.join("published")).unwrap();
    fake.records.lock().unwrap().get_mut(&2499).unwrap().points = FixedBytes::from([8; 32]);
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &dir, 31_337, ranges.clone()).unwrap();
    assert!(ranges.at(2300).is_none(), "it never binds the copy");
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(alerts.try_recv().is_err(), "no mismatch with a range that binds nothing");
    assert!(watch.unchecked.is_empty() && ranges.at(2300).is_none());
    assert!(crate::availability::published::read_dir(&dir.join("published")).unwrap().is_empty(), "nor is it kept");
}

#[tokio::test]
async fn a_copy_that_holds_a_published_seq_otherwise_pages() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-availability-mismatch");
    let fake = Fake::holding(&own);
    // A range published on chain whose commitment covers other commands than the copy's: the copy's own range 1 with
    // one command replaced, as an operator that signed another history would publish it.
    let mut range = own.range(1);
    let mut other: crate::log::CommandEntry = serde_json::from_slice(&range[10].bytes).unwrap();
    other.sequenced.ts += 1;
    range[10].bytes = crate::log::canonical_entry(&other).unwrap().0;
    let mut challenge = own.challenge(1);
    apply(&mut challenge, &bounds(&own.interval.points, 1).unwrap());
    let mut prefix = B256::from(challenge.startPrefix.0);
    for entry in &range {
        let identity = crate::log::identity_of_bytes(&entry.bytes, entry.chunked);
        prefix = B256::from(crate::log::extend_command_prefix(prefix.0, identity.digest));
    }
    challenge.endPrefix = FixedBytes::from(prefix.0);
    challenge.status = PUBLISHED;
    let calls = calls_from(&range, Place { seq: 2200, chunks: 0 }, CALL_PIECES).unwrap();
    fake.challenges.lock().unwrap().push(challenge);
    fake.calls.lock().unwrap().push(calls.into_iter().map(|call| publish_call(1, call).into()).collect());
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-mismatch-kept"), 31_337, Ranges::default()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!(paged["alert"], "watch_published_mismatch");
    assert_eq!(paged["seq"], "2210");
    assert_eq!(paged["level"], "ERROR");
}

// ── Helpers ──

fn section(key_file: Option<PathBuf>) -> AvailabilityWatch {
    AvailabilityWatch {
        contract: CONTRACT,
        grace: Duration::from_secs(300),
        challenger: key_file.map(|key_file| ChallengerSection { key_file }),
    }
}

/// `own`'s copy, its head `head` or its last command.
fn copy(own: &OwnLog, head: Option<u64>) -> CopyView {
    CopyView { head: head.or(Some(2509)), dir: own.dir.clone(), manifest: own.manifest.clone() }
}

/// Publishes `own`'s range `index` as the fake contract's next challenge.
fn publish(fake: &Fake, own: &OwnLog, index: usize) {
    let range = own.range(index);
    let mut challenge = own.challenge(index as u32);
    apply(&mut challenge, &bounds(&own.interval.points, index).unwrap());
    challenge.status = PUBLISHED;
    let id = fake.challenges.lock().unwrap().len() as u64 + 1;
    let calls = calls_from(&range, Place { seq: range[0].seq, chunks: 0 }, CALL_PIECES).unwrap();
    fake.challenges.lock().unwrap().push(challenge);
    fake.calls.lock().unwrap().push(calls.into_iter().map(|call| publish_call(id, call).into()).collect());
}

fn apply(challenge: &mut Challenge, bounds: &Bounds) {
    let start = &bounds.start;
    challenge.firstSeq = if start.seq == 0 && start.prefix == FixedBytes::ZERO { 0 } else { start.seq + 1 };
    (challenge.endSeq, challenge.startPrefix, challenge.endPrefix, challenge.bounded) =
        (bounds.end.seq, start.prefix, bounds.end.prefix, true);
}

/// The challenger's address.
fn challenger() -> Address {
    Account::from_key(k256::ecdsa::SigningKey::from_slice(&CHALLENGER_KEY).unwrap(), 31_337).address
}

/// A challenge's subject.
fn subject(c: &Challenge) -> B256 {
    let range = subject_of(c.seq, (c.epoch, c.postedAt), B256::from(c.points.0), c.index);
    // A command request is keyed by its command's subject, which names no range.
    if c.command { alloy::primitives::keccak256(range) } else { range }
}
