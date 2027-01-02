//! Checks the watcher's dispute follower's start from a daily snapshot. The tests check that the start pins the newest
//! snapshot at or before the vault's settled checkpoint that passes every check. They check that a follower from the
//! pinned state reaches a whole replay's claims. They check that each snapshot failing a check is rejected, paged and
//! removed, and that an older one is pinned within the budget of offsets. They check that a failed read defers the
//! start, and that the watcher's config sets where the snapshots come from. The tests of the sources' budgets, of a
//! deferred start's progress and of a restart are in `sources`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use engine_core::Engine;
use engine_core::types::Millis;

use super::*;
use crate::daily_snapshots::{Job, Listed, MANIFEST, Pending, Signing, publish_now, read_manifest, serve_snapshots};
use crate::dispute::claims::LogClaims;
use crate::dispute::states::Follower;
use crate::log::{Checkpoint, LogEntry, Offset, offset_of};
use crate::sequencer::replay::{Carried, LiveReplay};
use crate::snapshot::sealing::Encoding;
use crate::tee::EnclaveKey;
use crate::test_support::{capture_alerts, log_entries, scratch_dir};

/// The deployment the test sequencer seals and signs for.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

/// The start pins the newest snapshot at or before the vault's settled checkpoint, and not a newer one past it. A
/// follower from the pinned state stores no state before it, and reaches the claims of a whole replay. The directory
/// keeps that snapshot alone, and nothing is paged.
#[tokio::test]
async fn the_follower_starts_from_the_newest_snapshot_the_vault_vouches_for() {
    let (log, origin) = fixture("dispute-snapshot-newest");
    let [older, taken, past] = publish(&log, &origin, |_, _| {});
    let vault = Vault::of(&log, Some(taken));
    let (_guard, mut alerts) = capture_alerts();
    let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
    let started = snapshots.start(Some(&vault), (&log, DOMAIN), &states).await;
    assert_eq!(started, Start::Pinned(taken + 1), "the snapshot at {past}, past the settled one, is not taken");
    assert_eq!(states.pinned(), Some(taken + 1));
    assert_eq!(listed(&snapshots.dir), [taken], "the directory keeps the snapshot taken alone");

    let commands = Follower::new(LogClaims::new(&log).with_states(states.clone()), states.clone()).pass().unwrap();
    let (held, _) = states.held();
    assert!(held.iter().all(|&position| position > taken + 1), "no state before the snapshot: {held:?}");
    assert!(!held.contains(&(older + 1)), "the older snapshot's checkpoint not replayed");
    let from_snapshot = LogClaims::new(&log).with_states(states).command_claims(&[commands]).unwrap();
    assert_eq!(from_snapshot, LogClaims::new(&log).command_claims(&[commands]).unwrap(), "a whole replay's claims");
    assert!(refusal(&mut alerts).is_none(), "a snapshot taken pages nothing");
}

/// A snapshot that the vault does not vouch for is rejected, paged, and the older one pinned. The directory then keeps
/// the older snapshot alone. The search rejects the first four cases, before or as it opens the snapshot:
/// - the vault holds another root at the snapshot's seq;
/// - the vault holds no checkpoint there;
/// - the vault's checkpoint there has another signer;
/// - the vault's checkpoint there is of an epoch with another ML-DSA key.
///
/// The last case is a snapshot whose command prefix the vault records otherwise. The watcher rejects it once the
/// search has opened it.
#[tokio::test]
async fn a_snapshot_the_vault_does_not_vouch_for_gives_way_to_an_older_one() {
    let (log, origin) = fixture("dispute-snapshot-vault");
    let [_, older, newest] = publish(&log, &origin, |_, _| {});
    type Alter = fn(&mut Record);
    let cases: [(&str, Option<Alter>, &str); 5] = [
        ("another root", Some(|record| record.root = B256::repeat_byte(0xee)), "the vault accepted root"),
        ("no checkpoint", None, "holds no checkpoint at seq"),
        ("another signer", Some(|record| record.signer = AccountId([0x5e; 20])), "signed by"),
        ("another epoch's key", Some(|record| record.epoch = 2), "is not signed by"),
        ("another prefix", Some(|record| record.prefix = B256::repeat_byte(0xee)), "command prefix"),
    ];
    for (case, alter, said) in cases {
        let vault = Vault::of(&log, None);
        vault.alter(newest, alter);
        let (_guard, mut alerts) = capture_alerts();
        let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
        let started = snapshots.start(Some(&vault), (&log, DOMAIN), &states).await;
        assert_eq!(started, Start::Pinned(older + 1), "{case}");
        let alert = refusal(&mut alerts).unwrap_or_else(|| panic!("{case}: nothing paged"));
        assert_eq!((alert["alert"].as_str(), alert["level"].as_str()), ("snapshot_start_refused", "WARN"), "{case}");
        assert!(alert["message"].contains(said), "{case}: {alert:?}");
        assert_eq!(listed(&snapshots.dir), [older], "{case}: the directory keeps the snapshot taken alone");
    }
}

/// A snapshot that does not stand for its checkpoint is rejected, paged, and the older one pinned. The first three
/// cases are signed as they are:
/// - the snapshot's engine misses its checkpoint's root;
/// - its carried links end before its checkpoint;
/// - its carried count of commands is off by one.
///
/// The fourth case is signed by another key. The last is a snapshot whose bytes differ from what its signature
/// covers. Its listing names the altered bytes, so the fetch accepts it.
#[tokio::test]
async fn a_snapshot_that_does_not_stand_for_its_checkpoint_gives_way_to_an_older_one() {
    type Alter = fn(&mut serde_json::Value, &mut Carried);
    let cases: [(&str, Alter, Option<EnclaveKey>, &str); 4] = [
        (
            "an engine past its root",
            |engine, _| {
                let next = engine["next_order_id"].as_u64().expect("the engine's next order id");
                engine["next_order_id"] = serde_json::json!(next + 1_000_000);
            },
            None,
            "reaches root",
        ),
        ("links short of the checkpoint", |_, carried| _ = carried.links.pop(), None, "do not end at the checkpoint"),
        ("a count of commands off by one", |_, carried| carried.commands += 1, None, "counts"),
        ("another key", |_, _| {}, Some(EnclaveKey::generate()), "is not signed by"),
    ];
    let (_guard, mut alerts) = capture_alerts();
    for (case, alter, key, said) in cases {
        let name = format!("dispute-snapshot-stand-{}", case.replace(' ', "-"));
        let (log, origin) = fixture(&name);
        let [_, older, _] = publish_signed(&log, &origin, alter, key.unwrap_or_else(EnclaveKey::test_key));
        let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
        let started = snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await;
        assert_eq!(started, Start::Pinned(older + 1), "{case}");
        let alert = refusal(&mut alerts).unwrap_or_else(|| panic!("{case}: nothing paged"));
        assert!(alert["message"].contains(said), "{case}: {alert:?}");
    }

    let (log, origin) = fixture("dispute-snapshot-altered");
    let [_, older, newest] = publish(&log, &origin, |_, _| {});
    alter_served(&origin, newest);
    let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
    let started = snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await;
    assert_eq!(started, Start::Pinned(older + 1));
    let alert = refusal(&mut alerts).expect("the rejection is paged");
    assert!(alert["message"].contains("not the state its signature covers"), "{alert:?}");
}

/// The vault's own record is read again before a snapshot is pinned: a root or signer that differs at that read
/// rejects the snapshot, and the older one is pinned.
#[tokio::test]
async fn the_vaults_record_is_read_again_before_a_snapshot_is_pinned() {
    let (log, origin) = fixture("dispute-snapshot-reread");
    let [_, older, newest] = publish(&log, &origin, |_, _| {});
    type Alter = fn(&mut Record);
    let cases: [(&str, Alter, &str); 2] = [
        ("another root", |record| record.root = B256::repeat_byte(0xee), "the vault holds root"),
        ("another signer", |record| record.signer = AccountId([0x5e; 20]), "is signed by"),
    ];
    let (_guard, mut alerts) = capture_alerts();
    for (case, alter, said) in cases {
        let vault = Vault::of(&log, None);
        // The start's first reads at the seq, the root and the signer pair, see the true record. The next one does not.
        vault.alter_after(newest, 2, alter);
        let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
        assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Pinned(older + 1), "{case}");
        let alert = refusal(&mut alerts).unwrap_or_else(|| panic!("{case}: nothing paged"));
        assert!(alert["message"].contains(said), "{case}: {alert:?}");
    }
}

/// With no settled checkpoint, nothing is pinned and nothing is paged. A failed read of the vault, or a poll with no
/// final block, defers the start without a page, until the start's wait for its reads has passed. The next failure
/// pages, and the follower replays the whole copy.
#[tokio::test]
async fn an_unsettled_vault_pins_nothing_and_a_failed_read_defers_the_start() {
    let (log, origin) = fixture("dispute-snapshot-unsettled");
    publish(&log, &origin, |_, _| {});
    let (_guard, mut alerts) = capture_alerts();
    let mut snapshots = Snapshots::served(&origin).await.waiting(SOURCE_WAIT, READ_WAIT_IN_TESTS);
    let states = Arc::new(States::new(usize::MAX));
    let mut unsettled = Vault::of(&log, None);
    unsettled.settled = None;
    assert_eq!(snapshots.start(Some(&unsettled), (&log, DOMAIN), &states).await, Start::Whole);
    assert!(refusal(&mut alerts).is_none(), "no settled checkpoint pages nothing");

    let mut unread = Vault::of(&log, None);
    unread.unread = true;
    let mut snapshots = Snapshots::served(&origin).await.waiting(SOURCE_WAIT, READ_WAIT_IN_TESTS);
    assert_eq!(snapshots.start(Some(&unread), (&log, DOMAIN), &states).await, Start::Later);
    assert_eq!(snapshots.start(None::<&Vault>, (&log, DOMAIN), &states).await, Start::Later);
    assert!(refusal(&mut alerts).is_none(), "a deferral pages nothing");
    tokio::time::sleep(READ_WAIT_IN_TESTS).await;
    assert_eq!(snapshots.start(Some(&unread), (&log, DOMAIN), &states).await, Start::Whole);
    assert_eq!(states.pinned(), None);
    let alert = refusal(&mut alerts).expect("the last failed read is paged");
    assert!(alert["message"].contains("settled checkpoint"), "{alert:?}");
}

/// A failed read of a snapshot's record defers the start and pages nothing, rather than let an older snapshot be
/// pinned. Once the start may wait no more, the failure is paged, and the follower replays the whole copy.
#[tokio::test]
async fn a_failed_read_of_a_snapshots_record_defers_rather_than_pin_an_older_one() {
    let (log, origin) = fixture("dispute-snapshot-record-unread");
    let [_, _, newest] = publish(&log, &origin, |_, _| {});
    let vault = Vault::of(&log, None);
    vault.unread_at.lock().unwrap().insert(newest);
    let (_guard, mut alerts) = capture_alerts();
    let mut snapshots = Snapshots::served(&origin).await.waiting(SOURCE_WAIT, READ_WAIT_IN_TESTS);
    let states = Arc::new(States::new(usize::MAX));
    for _ in 0..2 {
        assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Later);
    }
    assert!(refusal(&mut alerts).is_none(), "a deferral pages nothing");
    tokio::time::sleep(READ_WAIT_IN_TESTS).await;
    assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Whole);
    let alert = refusal(&mut alerts).expect("the last failed read is paged");
    assert!(alert["message"].contains("the vault's record of the checkpoint"), "{alert:?}");
    assert_eq!(states.pinned(), None);
}

/// The search of a source tries at most its budget of offsets. It counts each offset that the search rejects itself,
/// and each snapshot that the later checks reject. With two offsets, the budget is used by the newest snapshot, at a
/// seq where the vault holds another root, and by the middle one, with another prefix. The older one is not tried.
#[tokio::test]
async fn a_start_tries_no_more_offsets_than_its_budget() {
    let (log, origin) = fixture("dispute-snapshot-budget");
    let [older, middle, newest] = publish(&log, &origin, |_, _| {});
    let vault = Vault::of(&log, None);
    vault.alter(newest, Some(|record| record.root = B256::repeat_byte(0xee)));
    vault.alter(middle, Some(|record| record.prefix = B256::repeat_byte(0xee)));
    let (_guard, mut alerts) = capture_alerts();
    let states = Arc::new(States::new(usize::MAX));
    let mut snapshots = Snapshots::served(&origin).await.trying(2);
    assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Whole, "{older} not tried");
    let paged: Vec<_> = std::iter::from_fn(|| refusal(&mut alerts)).collect();
    assert_eq!(paged.len(), 2, "each rejection paged: {paged:?}");
    assert!(listed(&snapshots.dir).is_empty(), "the rejected middle snapshot is removed");
    let mut snapshots = Snapshots::served(&origin).await.trying(3);
    assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Pinned(older + 1));
}

/// With no snapshot that passes, or none published, nothing is pinned and the follower replays the whole copy. Each
/// rejected snapshot is paged, and none published pages nothing.
#[tokio::test]
async fn with_no_snapshot_that_passes_nothing_is_pinned() {
    let (log, origin) = fixture("dispute-snapshot-none-pass");
    let seqs = publish(&log, &origin, |_, _| {});
    seqs.iter().for_each(|&seq| alter_served(&origin, seq));
    let (_guard, mut alerts) = capture_alerts();
    let (mut snapshots, states) = (Snapshots::served(&origin).await, Arc::new(States::new(usize::MAX)));
    assert_eq!(snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await, Start::Whole);
    assert_eq!(std::iter::from_fn(|| refusal(&mut alerts)).count(), 3, "each rejection paged");
    assert_eq!(states.pinned(), None);

    let empty = scratch_dir("dispute-snapshot-none-published");
    std::fs::create_dir_all(&empty).unwrap();
    let (mut snapshots, states) = (Snapshots::served(&empty).await, Arc::new(States::new(usize::MAX)));
    assert_eq!(snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await, Start::Whole);
    assert!(refusal(&mut alerts).is_none(), "none published pages nothing");
    assert_eq!(states.pinned(), None);
}

/// A start whose reads fail leaves the follower unstarted and the snapshots set, so the next poll tries again. The
/// custody quorum here admits no provider. A poll then plays nothing and reads nothing, so it does not fail on the
/// providers that no one answers on. Once the start's wait for its reads has passed, the follower starts from the
/// copy's first command, and the snapshots are let go.
#[tokio::test]
async fn a_deferred_start_leaves_the_follower_unstarted_until_it_gives_up() {
    let (cfg, section, dir) = watch_setup("dispute-snapshot-deferred");
    let copy = dir.join("copy");
    let mut disputes = crate::watch::dispute::Disputes::for_watch(&section, &cfg, copy.clone(), Default::default())
        .expect("the disputes open");
    let snapshots = disputes.snapshots.take().expect("the disputes start from a snapshot");
    disputes.snapshots = Some(snapshots.waiting(SOURCE_WAIT, READ_WAIT_IN_TESTS));
    let reader = WatchReader::connect(&cfg.custody, cfg.log_heads).expect("a reader");
    let at = BlockRef { number: 1, hash: B256::ZERO };
    for poll in 0..2 {
        disputes.follow(&copy, (&reader, None)).await.unwrap();
        assert!(disputes.follower.is_none() && disputes.snapshots.is_some(), "poll {poll} defers");
        let played = disputes.poll(&reader, (at, 0, None), &[], Some(copy.clone())).await;
        assert!(played.is_ok(), "poll {poll} reads nothing while the start defers: {played:?}");
    }
    tokio::time::sleep(READ_WAIT_IN_TESTS).await;
    disputes.follow(&copy, (&reader, None)).await.unwrap();
    assert!(disputes.follower.is_some() && disputes.snapshots.is_none(), "the follower starts at last");
}

/// The watcher's disputes, opened as `engine watch` opens them, fetch their snapshots from `[follow]`'s mirrors and
/// then its operators. They follow a redirect only to `[follow]`'s bucket, under the vault's prefix. They store the
/// snapshots in `snapshots` under the data directory.
#[test]
fn the_watchers_config_sets_where_its_snapshots_come_from() {
    let (cfg, section, dir) = watch_setup("dispute-snapshot-config");
    let copy = dir.join("copy");
    let disputes = crate::watch::dispute::Disputes::for_watch(&section, &cfg, copy, Default::default()).unwrap();
    let snapshots = disputes.snapshots.expect("the disputes start from a snapshot");
    let operators = cfg.follow.operators.clone();
    assert_eq!(snapshots.origins, [vec!["https://mirror.example".to_owned()], operators].concat());
    assert_eq!(snapshots.dir, dir.join(SNAPSHOTS_DIR));
    let file = "00000000000000000009-0000000001.json";
    let object = snapshots.bucket.expect("the bucket").object(file).unwrap();
    let vault: AccountId = cfg.custody.vault.parse().unwrap();
    let prefix = snapshots_prefix(cfg.custody.chain_id, vault);
    assert_eq!(object.as_str(), format!("https://bucket.example/{prefix}{file}"));
}

mod sources;

// ── Helpers ──

/// How long a test's start waits for failed reads.
const READ_WAIT_IN_TESTS: Duration = Duration::from_millis(300);

/// Returns the dev watcher config, its data directory a scratch directory named after `name`, its custody providers
/// on loopback ports that nothing listens on, a mirror and a bucket. Returns a `[dispute]` section with a key file in
/// that directory, and the directory.
fn watch_setup(name: &str) -> (WatchConfig, crate::watch::dispute::DisputeWatch, PathBuf) {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    // No test reads the providers the dev config names.
    let text = std::fs::read_to_string(path).unwrap().replace("http://127.0.0.1:854", "http://127.0.0.1:1");
    let edited = dir.join("watch.toml");
    std::fs::write(&edited, text).unwrap();
    let mut cfg = WatchConfig::load(&edited, true).expect("the dev config loads");
    cfg.data_dir = dir.clone();
    cfg.follow.mirrors = vec!["https://mirror.example".into()];
    cfg.follow.bucket = Some("https://bucket.example".into());
    let key = k256::ecdsa::SigningKey::from_slice(&[7; 32]).unwrap();
    let key_file = dir.join("dispute.key");
    std::fs::write(&key_file, hex::encode(key.to_bytes())).unwrap();
    let section = crate::watch::dispute::DisputeWatch {
        contract: Address::repeat_byte(0x0a),
        key_file,
        defend: false,
        prover: None,
        stand_in_prover_key_file: None,
    };
    (cfg, section, dir)
}

/// Returns a funded log of the test sequencer in a scratch directory named after `name`, and an origin's empty
/// snapshot directory beside it.
fn fixture(name: &str) -> (PathBuf, PathBuf) {
    let (log, origin) = (scratch_dir(name), scratch_dir(&format!("{name}-origin")));
    crate::sequencer::fixture_tests::write_funded_log(&log, 4);
    (log, origin)
}

/// Returns the next `snapshot_start_refused` alert that `alerts` captured, passing over any other, or none.
fn refusal(alerts: &mut Alerts) -> Option<crate::test_support::Alert> {
    std::iter::from_fn(|| alerts.try_recv().ok()).find(|alert| alert["alert"] == "snapshot_start_refused")
}

/// The alerts that `capture_alerts` captures.
type Alerts = tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>;

/// Returns the seqs that the manifest in `dir` lists.
fn listed(dir: &Path) -> Vec<u64> {
    read_manifest(dir).unwrap().iter().map(|listing| listing.seq).collect()
}

/// Publishes into `origin` signed daily snapshots of the log in `log`, as `publish_signed` does, the newest signed by
/// the test sequencer's key.
fn publish(log: &Path, origin: &Path, alter: impl FnOnce(&mut serde_json::Value, &mut Carried)) -> [u64; 3] {
    publish_signed(log, origin, alter, EnclaveKey::test_key())
}

/// Publishes into `origin` daily snapshots of the log in `log` at three of its checkpoints whose state has custody
/// finality: the first, the middle and the one before the last. The last checkpoint stays without a snapshot, so the
/// vault's settled checkpoint can stand past the newest. The test sequencer's key signs the older two. The newest has
/// `alter` applied to its engine and replay state before `key` signs it. Returns their seqs, oldest first.
fn publish_signed(
    log: &Path,
    origin: &Path,
    alter: impl FnOnce(&mut serde_json::Value, &mut Carried),
    key: EnclaveKey,
) -> [u64; 3] {
    let mut replica = LiveReplay::new(DOMAIN, [signer()].into());
    let (mut at, mut offsets) = (None, Vec::new());
    for entry in &log_entries(log) {
        at = offset_of(at, entry).ok();
        if let LogEntry::Checkpoint(checkpoint) = entry
            && replica.engine().deposit_finality_enabled()
        {
            let engine = serde_json::to_value(replica.engine()).unwrap();
            offsets.push((at.unwrap(), checkpoint.clone(), replica.engine().now(), engine));
        }
        replica.apply(entry).unwrap();
    }
    assert!(offsets.len() >= 4, "the log holds four checkpoints to snapshot");
    let picked = [0, offsets.len() / 2, offsets.len() - 2];
    let (mut alter, mut key) = (Some(alter), Some(key));
    picked.map(|i| {
        let (offset, checkpoint, ts, mut engine) = offsets[i].clone();
        let carried = crate::sequencer::replay::carried_at(log, offset, (DOMAIN, [signer()].into())).unwrap();
        let mut carried: Carried = serde_json::from_str(&carried).expect("the carried state decodes");
        let signing = match i == offsets.len() - 2 {
            true => {
                alter.take().expect("one alteration")(&mut engine, &mut carried);
                key.take().expect("one key")
            }
            false => EnclaveKey::test_key(),
        };
        let engine: Engine = serde_json::from_value(engine).unwrap();
        publish_at(origin, (offset, checkpoint, ts), (&engine, &carried), signing);
        offset.seq
    })
}

/// Publishes into `origin` the daily snapshot of `engine` at the checkpoint at `offset`, carrying `carried`, signed
/// by `key` in the test deployment.
fn publish_at(
    origin: &Path,
    (offset, checkpoint, ts): (Offset, Checkpoint, Millis),
    (engine, carried): (&Engine, &Carried),
    key: EnclaveKey,
) {
    let engine = Encoding::Encoded(serde_json::to_string(engine).unwrap());
    let carried = Encoding::Encoded(serde_json::to_string(carried).unwrap());
    let signing = Signing { key: Arc::new(key), domain: DOMAIN };
    let job = Job { offset, checkpoint, ts, engine, carried, history: Pending::none(), signing };
    publish_now(origin, job).unwrap();
}

/// Alters the engine's next order id in the snapshot at `seq` that `origin` lists, and lists the file's new length
/// and SHA-256. A fetch then accepts the file, and the check of the state that its signature covers rejects it.
fn alter_served(origin: &Path, seq: u64) {
    let mut listed = read_manifest(origin).unwrap();
    let listing: &mut Listed = listed.iter_mut().find(|listing| listing.seq == seq).expect("the snapshot's listing");
    let path = origin.join(&listing.file);
    let text = std::fs::read_to_string(&path).unwrap();
    let altered = text.replacen("\"next_order_id\":", "\"next_order_id\":9", 1);
    assert_ne!(altered, text, "the engine's next order id to alter");
    std::fs::write(&path, &altered).unwrap();
    listing.bytes = altered.len() as u64;
    listing.sha256 = hex::encode(crate::daily_snapshots::sha256(altered.as_bytes()));
    let lines: String = listed.iter().map(|listing| serde_json::to_string(listing).unwrap() + "\n").collect();
    std::fs::write(origin.join(MANIFEST), lines).unwrap();
}

/// Returns the test sequencer's enclave address, which seals and signs its log.
fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

impl Snapshots {
    /// Returns snapshots fetched over plain HTTP on loopback from an origin that serves `origin`, into a scratch
    /// directory named after it.
    async fn served(origin: &Path) -> Self {
        let served = serve_snapshots(origin, None).await;
        Self::from_origins(origin, vec![served])
    }

    /// Returns snapshots fetched over plain HTTP from `origins`, in that order, into a scratch directory named after
    /// the directory `named`.
    fn from_origins(named: &Path, origins: Vec<String>) -> Self {
        let client = crate::standby::archive::archive_client(false).unwrap();
        let name = named.file_name().and_then(|name| name.to_str()).expect("the origin's name");
        Self::new(scratch_dir(&format!("{name}-fetched")), client, origins, None)
    }
}

/// A vault that holds each checkpoint of a log as the log's entry signs it, at the command prefix the log holds
/// there, signed by the test sequencer's pair in epoch 1.
struct Vault {
    records: Mutex<BTreeMap<u64, Record>>,
    /// The seq of the latest settled checkpoint, or none while none is settled.
    settled: Option<u64>,
    /// Whether every read fails.
    unread: bool,
    /// The seqs whose record reads fail.
    unread_at: Mutex<std::collections::BTreeSet<u64>>,
    /// A record that replaces the one at a seq after that many reads of it, and the reads so far.
    swaps: Mutex<BTreeMap<u64, (u32, Record)>>,
    reads: Mutex<BTreeMap<u64, u32>>,
}

impl Vault {
    /// Returns the vault of the log in `log`. Its latest settled checkpoint is the log's last one at or before
    /// `settled`, or the log's last one with none given.
    fn of(log: &Path, settled: Option<u64>) -> Self {
        let checkpoints: BTreeMap<u64, Checkpoint> = log_entries(log)
            .into_iter()
            .filter_map(|entry| match entry {
                LogEntry::Checkpoint(checkpoint) => Some((checkpoint.seq, checkpoint)),
                _ => None,
            })
            .collect();
        // One replay gives the prefix after every checkpoint's command.
        let positions: Vec<u64> = checkpoints.keys().map(|seq| seq + 1).collect();
        let claims = LogClaims::new(log).command_claims(&positions).unwrap();
        let records: BTreeMap<u64, Record> = checkpoints
            .into_values()
            .zip(claims)
            .map(|(checkpoint, claim)| {
                let root = checkpoint.root.parse().unwrap();
                (checkpoint.seq, Record { root, prefix: claim.logged, signer: signer(), epoch: 1 })
            })
            .collect();
        let settled = records.range(..=settled.unwrap_or(u64::MAX)).next_back().map(|(seq, _)| *seq);
        Self {
            records: Mutex::new(records),
            settled,
            unread: false,
            unread_at: Mutex::default(),
            swaps: Mutex::default(),
            reads: Mutex::default(),
        }
    }

    /// Applies `alter` to the record at `seq`, or with none removes it, as a strike does.
    fn alter(&self, seq: u64, alter: Option<fn(&mut Record)>) {
        let mut records = self.records.lock().unwrap();
        match alter {
            Some(alter) => alter(records.get_mut(&seq).unwrap()),
            None => _ = records.remove(&seq),
        }
    }

    /// Has every read of the record at `seq` after the first `after` reads return it with `alter` applied.
    fn alter_after(&self, seq: u64, after: u32, alter: fn(&mut Record)) {
        let mut record = self.records.lock().unwrap()[&seq];
        alter(&mut record);
        self.swaps.lock().unwrap().insert(seq, (after, record));
    }

    /// Fails when every read fails.
    fn read(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.unread, "the custody quorum has no quorum on the read");
        Ok(())
    }
}

impl SettledVault for Vault {
    async fn settled(&self) -> anyhow::Result<Option<u64>> {
        self.read()?;
        Ok(self.settled)
    }

    async fn record(&self, seq: u64) -> anyhow::Result<Option<Record>> {
        self.read()?;
        anyhow::ensure!(!self.unread_at.lock().unwrap().contains(&seq), "no quorum on the record at seq {seq}");
        let reads = {
            let mut reads = self.reads.lock().unwrap();
            let count = reads.entry(seq).or_default();
            *count += 1;
            *count
        };
        match self.swaps.lock().unwrap().get(&seq) {
            Some((after, record)) if reads > *after => Ok(Some(*record)),
            _ => Ok(self.records.lock().unwrap().get(&seq).copied()),
        }
    }

    /// Returns the test sequencer's PQ key id for epoch 1, and another id for any other epoch.
    async fn pq_key_id(&self, epoch: u64) -> anyhow::Result<B256> {
        self.read()?;
        Ok(if epoch == 1 { EnclaveKey::test_key().pair().pq_key_id } else { B256::repeat_byte(0x77) })
    }

    async fn signers(&self, _epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.read()?;
        Ok([signer()].into())
    }
}
