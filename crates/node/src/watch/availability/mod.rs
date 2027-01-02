//! The watcher's part in availability challenges (`contracts/src/Availability.sol`). At each poll it reads every
//! challenge opened since the last, and each one whose range was published it reads back from its publish calls
//! (`availability::published`), trying again at each poll until it has: a range that rehashes to the checkpoint's
//! commitment is the log's canonical copy of those commands, kept in `<data_dir>/published/` with the posting it was
//! published for, and the copy is held to it, so a command the stream or the archive serves at a published seq that
//! differs from it is refused, and one the copy already holds pages Critical `watch_published_mismatch`. A range whose
//! posting the vault no longer holds, as after a strike, binds nothing and is dropped.
//!
//! With `[availability.challenger]`, it also challenges, one challenge at a time. A checkpoint posted inside its
//! challenge window can have commands that the copy lacks and that no published range holds. The watcher's judgment
//! finds those commands missing in two cases (`check`). Either the copy has stopped short of them, or it receives them
//! too slowly to hold them in time.
//!
//! The watcher then waits `[availability] grace`, from both the posting and the poll that first found the copy short.
//! The wait ends no later than `CHALLENGE_MARGIN`, a poll interval and the longer of a poll interval and the last
//! measured poll cycle before the window closes. The checkpoint is
//! then challenged at the first range the copy lacks, counted as the sequencer places the points after the parent the
//! vault records. A range the copy holds is never challenged.
//!
//! The challenger account approves the bond in force, and opens the challenge at the nonce the custody providers vote.
//! The challenge counts as opened only once a voted read shows it open. After one of its challenges is answered, the
//! watcher challenges nothing more until its copy moves, unless its copy holds the answered range. It strikes its own
//! challenge once the deadline passes unanswered, and closes it once another dispute strikes the checkpoint.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};
use anyhow::Context;
use serde::Deserialize;
use tracing::warn;

use crate::availability::chain::Challenge;
use crate::availability::published::{Origin, Ranges};
use crate::custody::BlockRef;
use crate::log::LogEntry;
use crate::standby::Follower;
use crate::watch::check::Judged;
use crate::watch::judge::Open;

mod account;
pub(crate) mod chain;
mod challenge;
mod read;
pub(crate) mod respond;
mod standing;
#[cfg(test)]
mod tests;

pub(crate) use crate::availability::Feed;
pub(crate) use crate::watch::prove::account::Account;
pub(crate) use account::{Failed, apart, call_counted};
use chain::AvailabilityChain;
pub(crate) use respond::ResponderSection;
pub(crate) use standing::standing_ranges;

// The bond's and the challenges' reads and the approval, as `contracts/src/Availability.sol`, `BondEscrow.sol` and
// ERC-20 declare them.
sol! {
    function escrow() external view returns (address);
    function usdc() external view returns (address);
    function bondOf(uint8 kind) external view returns (uint256);
    function openChallenge(bytes32 subject) external view returns (uint256);
    function published(bytes32 subject) external view returns (bool);
    function approve(address spender, uint256 amount) external returns (bool);
    function allowance(address owner, address spender) external view returns (uint256);
    function balanceOf(address account) external view returns (uint256);
    function strike(uint256 id) external;
    function close(uint256 id) external;
}

/// The status of a challenge whose range was published.
const PUBLISHED: u8 = 2;
/// The status of a challenge lost to an answer that its range was published already or challenged by another.
const ANSWERED: u8 = 3;
/// The most challenges one poll reads.
const READS_PER_POLL: u64 = 64;
/// How long a challenge's transaction is waited for.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The time the watcher keeps in hand before a checkpoint's challenge window closes, for its own challenge to land. It
/// is three minutes. An approval of the bond can go first, and the watcher waits up to `LAND_WAIT` for each
/// transaction. The third minute leaves room for slow chain reads and gas estimates, and for a retry at a later poll
/// after a send that fails.
pub(crate) const CHALLENGE_MARGIN: Duration = Duration::from_secs(180);
/// How long a posting must stay settled before the watcher stops reading it, past any reorganisation: two hours.
const SETTLED_FOR: u64 = 7_200;

/// `[availability]` in the watcher's config: the `Availability` contract, how long a posted checkpoint's commands may
/// be missing from the copy before the watcher challenges, and, to challenge at all, the account that bonds.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvailabilityWatch {
    pub contract: Address,
    /// How long the copy may lack a posted checkpoint's commands, from its posting and from the poll that first found
    /// the copy short, before a challenge; shorter than the vault's challenge window. The wait ends no later than
    /// `CHALLENGE_MARGIN`, a poll interval and the longer of a poll interval and the last measured poll cycle before
    /// the window closes.
    #[serde(with = "humantime_serde", default = "default_grace")]
    pub grace: Duration,
    pub challenger: Option<ChallengerSection>,
    /// The account that publishes challenged ranges from the watcher's copy, if the watcher answers challenges.
    pub responder: Option<ResponderSection>,
}

/// The account that bonds the watcher's challenges: funded with USDC for the bonds and ether for gas.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChallengerSection {
    /// A file holding the account's secp256k1 private key in hex, read once at the start and never logged. The account
    /// is apart from every other account the watcher sends from, which the start checks (`apart`).
    pub key_file: PathBuf,
}

/// Five minutes: the operator's stream serves a range in seconds, and the archive within minutes.
pub(crate) fn default_grace() -> Duration {
    Duration::from_secs(300)
}

/// A checkpoint the vault holds, as the watcher judges it: its seq and root, and whether the watcher's check finds its
/// commands missing (`check::Verdict::Missing`). Either the copy's tip has stopped short of the checkpoint for
/// `log_grace`, or the copy receives the checkpoint's commands too slowly to hold them in time for a challenge. The
/// time of the posting is read from the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Posting {
    pub seq: u64,
    pub root: B256,
    pub missing: bool,
}

/// The copy as the availability part reads it: the seq of its last command, and its directory and the manifest its
/// writer publishes.
#[derive(Clone, Debug)]
pub(crate) struct CopyView {
    pub head: Option<u64>,
    pub dir: PathBuf,
    pub manifest: tokio::sync::watch::Receiver<crate::log::Manifest>,
}

impl CopyView {
    /// `follower`'s copy.
    pub(super) fn of(follower: &Follower) -> Self {
        let (dir, manifest) = follower.log_source();
        Self { head: follower.replica().last_seq(), dir, manifest }
    }
}

/// The watcher's own challenge, sent and not yet over: its range, the challenge count before it was sent, its id once
/// a voted read shows it, and the polls that have not shown it yet. It is found by id, since an answer may move an
/// index past the last range to the last.
#[derive(Clone, Debug)]
struct Own {
    seq: u64,
    index: u32,
    after: u64,
    id: Option<u64>,
    polls: u32,
    /// Whether the index was counted one past where the copy ends, which an answer follows with the range before it;
    /// not known for one a start rebuilt from the chain, whose answer counts the copy again.
    unsure: Option<bool>,
}

/// What the watcher holds of the availability challenges.
pub(crate) struct Watch {
    contract: Address,
    grace: Duration,
    account: Option<Account>,
    ranges: Ranges,
    dir: PathBuf,
    /// The next challenge id not yet read, and whether every challenge opened by the last read has been read, which
    /// the watcher waits for before it challenges, so it knows its own.
    next: u64,
    caught_up: bool,
    /// The challenges read again at each poll: those open at the last read, whose ranges may yet be published, and
    /// those over for less than `SETTLED_FOR` past their deadline, which a reorganisation could open again.
    open: BTreeMap<u64, Challenge>,
    /// The published challenges whose ranges are not yet kept, the polls whose read-back failed and the poll it is next
    /// tried at, and the polls made.
    unread: BTreeMap<u64, (Challenge, u32, u64)>,
    polls: u64,
    /// The subject of each challenge the last read showed open or published, by id, which the watcher never challenges;
    /// one a reorganisation undid leaves it.
    challenged: BTreeMap<u64, B256>,
    /// The seqs `watch_published_mismatch` paged.
    mismatched: BTreeMap<u64, u64>,
    /// The subjects that `watch_challenge_refused` paged, each with the bond that the rejected challenge specified as its
    /// maximum. A rejection at another bond pages again, so a challenger that cannot pay a raised bond is paged.
    refused: BTreeSet<(B256, U256)>,
    /// The kept ranges not yet compared with the copy.
    unchecked: Vec<crate::availability::published::Published>,
    /// The ranges kept before the start, which bind the copy only once the vault is read to hold their postings, and
    /// the dropped ranges whose files are still to be removed.
    unadmitted: Vec<crate::availability::published::Published>,
    doomed: Vec<crate::availability::published::Published>,
    /// The vault's challenge window and the contract's deadline, read once.
    window: Option<u64>,
    deadline: Option<u64>,
    /// The postings of kept ranges the vault has settled, which no strike can refuse, and when each poll first found a
    /// posting settled, which counts only once it has held for `SETTLED_FOR`, past any reorganisation.
    settled: BTreeSet<Origin>,
    settling: BTreeMap<Origin, u64>,
    own: Option<Own>,
    /// The copy's head when one of the watcher's challenges was last answered: nothing more is challenged until it moves.
    answered_at: Option<Option<u64>>,
    /// Each of the watcher's own challenges that is over, by id, as last read; and whether the stop the latest one set has
    /// been restored since the start.
    outcomes: BTreeMap<u64, Challenge>,
    restored: bool,
    /// The subjects of the watcher's uncertain challenges that were answered, whose range before is challenged once
    /// before the stop applies.
    lower_due: BTreeSet<B256>,
    /// When a poll first found the copy short of a posting inside its window, while it still is.
    short_since: Option<u64>,
    /// The watcher's poll interval. It is zero until `paced` sets it. The challenger keeps a poll interval in hand
    /// for the time between the poll's chain read and its act, and the longer of a poll interval and the last measured
    /// cycle for the next poll. The grace therefore ends two poll intervals earlier than `CHALLENGE_MARGIN` alone asks,
    /// or more when polls run long.
    poll: Duration,
    /// The instant on the watcher's monotonic clock at which the last poll's chain read returned, and how long the
    /// poll before it took from its read to this one's (`note_read`). A poll acts on its agreed block's chain time
    /// plus the time since the read, and the next poll acts a measured cycle later, whichever is longer than `poll`.
    read_at: Option<Instant>,
    cycle: Duration,
    /// Whether the last poll read the posting of every kept range the vault has not settled, so each range it keeps
    /// stood at its block (`standing`).
    standing: bool,
}

impl AvailabilityWatch {
    /// Refuses a zero grace.
    /// Error cases:
    /// - the grace is zero
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.grace.is_zero(), "availability.grace must be positive");
        Ok(())
    }
}

impl Watch {
    /// The watch `cfg` configures, keeping published ranges in `dir`, signing for chain `chain_id`, the ranges it reads
    /// back held in `ranges`.
    /// Error cases:
    /// - the challenger's key file cannot be read, or the directory cannot be created or a kept range read
    pub(crate) fn open(cfg: &AvailabilityWatch, dir: &Path, chain_id: u64, ranges: Ranges) -> anyhow::Result<Self> {
        let account = cfg.challenger.as_ref().map(|c| Account::load(&c.key_file, chain_id)).transpose()?;
        let dir = dir.join("published");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let kept = crate::availability::published::read_dir(&dir)?;
        Ok(Self {
            contract: cfg.contract,
            grace: cfg.grace,
            account,
            ranges,
            dir,
            next: 1,
            caught_up: false,
            open: BTreeMap::new(),
            unread: BTreeMap::new(),
            challenged: BTreeMap::new(),
            mismatched: BTreeMap::new(),
            refused: BTreeSet::new(),
            unchecked: Vec::new(),
            unadmitted: kept,
            doomed: Vec::new(),
            window: None,
            deadline: None,
            settled: BTreeSet::new(),
            settling: BTreeMap::new(),
            own: None,
            answered_at: None,
            outcomes: BTreeMap::new(),
            restored: false,
            lower_due: BTreeSet::new(),
            polls: 0,
            short_since: None,
            poll: Duration::ZERO,
            read_at: None,
            cycle: Duration::ZERO,
            standing: false,
        })
    }

    /// One poll at the agreed block `at`, of time `time`: binds the ranges kept before the start whose postings the vault
    /// holds, reads the challenges opened since the last and the published ranges, drops the ranges whose postings the
    /// vault no longer holds, then follows its own challenge and challenges what the copy lacks.
    /// Error cases:
    /// - none: a failed read or send is logged and tried at the next poll
    pub(crate) async fn step(
        &mut self,
        chain: &impl AvailabilityChain,
        (at, time): (BlockRef, u64),
        postings: &[Posting],
        copy: Option<&CopyView>,
    ) {
        if let Err(e) = self.admit(chain, at).await {
            warn!("the postings of the ranges kept before the start could not be read: {e:#}");
        }
        if let Err(e) = self.read(chain, (at, time), copy).await {
            warn!("the availability challenges could not be read: {e:#}");
        }
        let retired = self.retire(chain, (at, time)).await;
        self.standing = retired.is_ok();
        if let Err(e) = retired {
            warn!("the postings of the kept ranges could not be read: {e:#}");
        }
        if let Some(copy) = copy {
            self.compare_kept(copy).await;
        }
        if self.account.is_none() {
            return;
        }
        if let Err(e) = self.follow_own(chain, (at, time), copy).await {
            warn!("the watcher's own challenge could not be read: {e:#}");
        }
        if let Err(e) = self.challenge(chain, (at, time), postings, copy).await {
            warn!("the watcher's challenge failed: {e:#}");
        }
    }

    /// Whether the last poll read every kept range's posting standing, as a range fills the copy only then.
    pub(in crate::watch) fn standing(&self) -> bool {
        self.standing
    }

    /// The vault's checkpoint store.
    fn store(chain: &impl AvailabilityChain) -> Address {
        crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault().into()))
    }
}

impl Watch {
    /// Returns this watch with the watcher's poll interval `poll`, which the challenger keeps in hand twice before the
    /// window closes.
    pub(in crate::watch) fn paced(self, poll: Duration) -> Self {
        Self { poll, ..self }
    }

    /// The poll interval the challenger keeps in hand, for the test that the watcher's start sets it.
    #[cfg(test)]
    pub(in crate::watch) fn kept_poll(&self) -> Duration {
        self.poll
    }

    /// Notes that a poll's chain read returned at `at`. The time from the last poll's read is the cycle the next poll
    /// may take, which the challenger keeps in hand when it is longer than the poll interval.
    pub(in crate::watch) fn note_read(&mut self, at: Instant) {
        if let Some(last) = self.read_at {
            self.cycle = at.saturating_duration_since(last);
        }
        self.read_at = Some(at);
    }

    /// Whether a challenge the last read showed open or published names `subject`.
    fn is_challenged(&self, subject: &B256) -> bool {
        self.challenged.values().any(|held| held == subject)
    }
}

/// A challenge's subject, as `Availability.subjectOf` computes it: the posting of checkpoint `seq` under signer epoch
/// `epoch` at `posted_at`, with points root `points`, and the range from point `index`.
fn subject_of(seq: u64, (epoch, posted_at): (u64, u64), points: B256, index: u32) -> B256 {
    keccak256((seq, epoch, posted_at, points, index).abi_encode_params())
}

/// The view call `call` to `to` at `at`.
/// Error cases:
/// - no quorum, or the answer does not decode
async fn view<C: SolCall>(
    chain: &impl AvailabilityChain,
    at: BlockRef,
    to: Address,
    call: C,
) -> anyhow::Result<C::Return> {
    let out = chain.view(at, "availability", to, call.abi_encode().into()).await?;
    C::abi_decode_returns(&out).context("decoding an availability read")
}

/// The commands the copy in `dir` holds from `first` through `last`.
/// Error cases:
/// - the copy cannot be read
fn copy_commands(
    dir: &Path,
    manifest: &tokio::sync::watch::Receiver<crate::log::Manifest>,
    first: u64,
    last: u64,
) -> anyhow::Result<Vec<crate::log::CommandEntry>> {
    let mut reader = crate::log::LogReader::open(dir, crate::log::Offset::start_of(first), manifest.clone())?;
    let mut commands = Vec::new();
    while let Some((offset, entry)) = reader.next_entry()? {
        if offset.seq > last {
            break;
        }
        if let LogEntry::Command(command) = entry {
            commands.push(command);
        }
    }
    Ok(commands)
}

impl<C: crate::watch::chain::WatchChain + AvailabilityChain> crate::watch::Watcher<'_, C> {
    /// The availability part of a poll: the challenges and their published ranges at the agreed block the poll read,
    /// and the watcher's own challenges of the postings not yet matched.
    pub(in crate::watch) async fn availability(&mut self) {
        let (Some(watch), Some(observed)) = (self.availability.as_mut(), self.observed) else { return };
        let open = &self.open;
        // The postings in the scan, and those the judge keeps open once the scan has passed their final blocks.
        let mut seen: BTreeSet<(u64, B256)> = self.scan.events().iter().map(|event| (event.seq, event.root)).collect();
        seen.extend(self.open_postings.keys().copied());
        let postings: Vec<Posting> = seen
            .into_iter()
            .map(|(seq, root)| Posting {
                seq,
                root,
                missing: open.contains(&Open::Missing(Judged::Checkpoint(seq, root))),
            })
            .collect();
        let copy = self.following.follower().map(|follower| CopyView::of(follower));
        watch.step(&self.chain, (observed.0, observed.1), &postings, copy.as_ref()).await;
        if let Some(missing) = fillable(watch, &postings) {
            self.following.fill(&watch.ranges, &missing);
        }
    }
}

/// The seqs of the postings whose ranges may fill the copy after `watch`'s poll, where the operator served nothing:
/// those of `postings` the copy is held short of (`Open::Missing`), and none unless the poll read every kept range's
/// posting standing (`Watch::standing`).
fn fillable(watch: &Watch, postings: &[Posting]) -> Option<BTreeSet<u64>> {
    let missing = postings.iter().filter(|posting| posting.missing).map(|posting| posting.seq);
    watch.standing().then(|| missing.collect())
}
