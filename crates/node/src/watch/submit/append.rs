//! Writes an accepted record to the client's file. A line goes in whole, in one write to a file opened for appending,
//! while a lock is held, so two writes never interleave. The poll that reads the file finds either a whole line or
//! none of it, because it waits for a line's newline (`client::ClientFile`).
//!
//! The route takes the process's own lock and an advisory lock on the file, so a local tool that appends to the file
//! must take the advisory lock too. A write that fails part way, or a crash during one, can leave a line with no
//! newline. The next append then starts with a newline, so the damaged line stays a line of its own. The poll passes
//! over the damaged line, and the new record is not joined to it.
//!
//! A line counts as appended once it is written whole and synced, together with the file's directory entry. A line
//! that was written whole but not synced is remembered apart. When the client sends that line again, the appender
//! syncs the file and appends nothing.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use alloy::primitives::{B256, keccak256};

/// How many appended lines the appender remembers. When it reaches this count, it forgets all of them.
const REMEMBERED: usize = 4_096;
/// How long an append waits for another process that holds the file's advisory lock.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Syncs a file's data to its disk. A test replaces it with one that fails.
type SyncData = dyn Fn(&File) -> std::io::Result<()> + Send + Sync;

/// The client's file, appended to by the route.
#[derive(Clone)]
pub(super) struct Appender {
    path: Arc<PathBuf>,
    lock: Arc<tokio::sync::Mutex<()>>,
    /// The length at which the file counts as full.
    full: u64,
    /// The hashes of the lines appended and synced lately.
    durable: Arc<Mutex<BTreeSet<B256>>>,
    /// The hashes of the lines written whole whose sync failed.
    written: Arc<Mutex<BTreeSet<B256>>>,
    /// Whether the file's directory entry has been synced since the file was created.
    entry_synced: Arc<AtomicBool>,
    sync_data: Arc<SyncData>,
    lock_wait: Duration,
}

impl std::fmt::Debug for Appender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Appender").field("path", &self.path).field("full", &self.full).finish_non_exhaustive()
    }
}

/// What an append did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Appended {
    /// The line went into the file.
    Written,
    /// The appender had appended the line before, so the file holds it.
    Repeated,
}

impl Appender {
    /// Creates an appender of the file at `path`, which the first line creates. The file counts as full at `full`
    /// bytes.
    pub(super) fn new(path: PathBuf, full: u64) -> Self {
        Self {
            path: Arc::new(path),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            full,
            durable: Arc::new(Mutex::new(BTreeSet::new())),
            written: Arc::new(Mutex::new(BTreeSet::new())),
            entry_synced: Arc::new(AtomicBool::new(false)),
            sync_data: Arc::new(|file| file.sync_data()),
            lock_wait: LOCK_WAIT,
        }
    }

    /// Returns whether the appender appended `line` and synced it before.
    pub(super) fn has_appended(&self, line: &[u8]) -> bool {
        self.durable.lock().unwrap_or_else(PoisonError::into_inner).contains(&keccak256(line))
    }

    /// Returns whether the appender wrote `line` whole but has not synced it yet.
    pub(super) fn has_written(&self, line: &[u8]) -> bool {
        self.written.lock().unwrap_or_else(PoisonError::into_inner).contains(&keccak256(line))
    }

    /// Returns whether the file has reached its limit, which an append would refuse.
    pub(super) fn is_full(&self) -> bool {
        std::fs::metadata(&*self.path).is_ok_and(|meta| meta.len() >= self.full)
    }

    /// Appends `line` and its newline, whole and synced, unless the appender appended it before. A line that the route
    /// answered 204 for survives a crash. The write and the note of it finish together on a blocking thread, with the
    /// lock held, even if the caller gives up waiting.
    /// Error cases:
    /// - the file is full, or another process holds its lock for longer than the wait, or it cannot be opened,
    ///   locked, written or synced
    pub(super) async fn append(&self, line: &[u8]) -> std::io::Result<Appended> {
        let this = self.clone();
        self.append_with(line.to_vec(), move |path, line| this.append_on_thread(path, line)).await
    }

    /// Appends `line` to the file at `path`. It runs on a blocking thread, with the lock held.
    fn append_on_thread(&self, path: &Path, line: &[u8]) -> std::io::Result<Appended> {
        let hash = keccak256(line);
        if self.durable.lock().unwrap_or_else(PoisonError::into_inner).contains(&hash) {
            return Ok(Appended::Repeated);
        }
        if self.written.lock().unwrap_or_else(PoisonError::into_inner).contains(&hash) {
            // The line is in the file whole, and its sync failed. Syncing again is all that it needs.
            sync_file_and_entry(path, &self.entry_synced, &*self.sync_data)?;
            self.settle();
            return Ok(Appended::Repeated);
        }
        // Lines whose sync failed wait for one that succeeds. The appender takes no more lines while as many wait as it
        // remembers, so that the set cannot grow without a bound.
        if !self.written.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
            let synced = sync_file_and_entry(path, &self.entry_synced, &*self.sync_data);
            match synced {
                Ok(()) => self.settle(),
                Err(e) if self.written.lock().unwrap_or_else(PoisonError::into_inner).len() >= REMEMBERED => {
                    return Err(e);
                }
                Err(_) => {}
            }
        }
        let note = || {
            self.written.lock().unwrap_or_else(PoisonError::into_inner).insert(hash);
        };
        let setup = Setup {
            full: self.full,
            entry_synced: &self.entry_synced,
            sync_data: &*self.sync_data,
            wait: self.lock_wait,
        };
        append_whole(path, line, &setup, &note)?;
        // A sync of the file covers every line before it, so every line written whole is durable now.
        self.settle();
        Ok(Appended::Written)
    }

    /// Moves the lines written whole into the set of lines appended and synced.
    fn settle(&self) {
        let mut durable = self.durable.lock().unwrap_or_else(PoisonError::into_inner);
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if durable.len() + written.len() >= REMEMBERED {
            durable.clear();
        }
        durable.append(&mut written);
    }

    /// Runs `write` on a blocking thread with the lock held until it returns.
    async fn append_with<W>(&self, line: Vec<u8>, write: W) -> std::io::Result<Appended>
    where
        W: FnOnce(&Path, &[u8]) -> std::io::Result<Appended> + Send + 'static,
    {
        let held = self.lock.clone().lock_owned().await;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _held = held;
            write(&path, &line)
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

/// What `append_whole` needs besides the file and the line.
struct Setup<'a> {
    /// The length at which the file counts as full.
    full: u64,
    entry_synced: &'a AtomicBool,
    sync_data: &'a SyncData,
    /// How long to wait for another process that holds the file's advisory lock.
    wait: Duration,
}

/// Takes the advisory lock of `file`, waiting for another process that holds it for at most `wait`.
/// Error cases:
/// - the lock stays held, or the file cannot be locked
fn lock_for_a_while(file: &File, wait: Duration) -> std::io::Result<()> {
    let began = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if began.elapsed() < wait => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "the client's file is locked"));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Syncs the file at `path`, and its directory entry until a sync of the entry has succeeded, which `entry_synced`
/// records.
/// Error cases:
/// - the file or its directory cannot be opened or synced
fn sync_file_and_entry(path: &Path, entry_synced: &AtomicBool, sync_data: &SyncData) -> std::io::Result<()> {
    sync_data(&std::fs::OpenOptions::new().append(true).open(path)?)?;
    sync_entry(path, entry_synced)
}

/// Syncs the directory entry of the file at `path`, unless a sync of it has succeeded already.
/// Error cases:
/// - the directory cannot be opened or synced
fn sync_entry(path: &Path, entry_synced: &AtomicBool) -> std::io::Result<()> {
    if entry_synced.load(Ordering::Relaxed) {
        return Ok(());
    }
    if let Some(directory) = path.parent() {
        let directory = if directory.as_os_str().is_empty() { Path::new(".") } else { directory };
        File::open(directory)?.sync_all()?;
    }
    entry_synced.store(true, Ordering::Relaxed);
    Ok(())
}

/// Appends `line` and a newline to the file at `path`, after a newline of its own when the file does not end with one.
/// When the write fails, the function cuts the file back to its old length, where that is possible. If the write had
/// added a newline to end a torn line, the cut keeps that newline, because the poll may have read it already. The
/// function syncs the file and then its directory entry. `note` runs once the line is written whole, before the sync.
/// Error cases:
/// - the file is at the full length, or cannot be opened, locked, read, written or synced
fn append_whole(path: &Path, line: &[u8], setup: &Setup<'_>, note: &dyn Fn()) -> std::io::Result<()> {
    let created = !path.exists();
    let mut file = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
    if created {
        setup.entry_synced.store(false, Ordering::Relaxed);
    }
    lock_for_a_while(&file, setup.wait)?;
    let length = file.metadata()?.len();
    if length >= setup.full {
        return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "the client's file is full"));
    }
    let mut bytes = Vec::with_capacity(line.len() + 2);
    let mut lead = false;
    if length > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(length - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            bytes.push(b'\n');
            lead = true;
        }
    }
    bytes.extend_from_slice(line);
    bytes.push(b'\n');
    if let Err(e) = file.write_all(&bytes) {
        // The cut is best effort. If it fails too, the next append starts on a new line.
        let written = file.metadata().map_or(length, |meta| meta.len());
        file.set_len(if lead && written > length { length + 1 } else { length }).ok();
        return Err(e);
    }
    note();
    (setup.sync_data)(&file)?;
    sync_entry(path, setup.entry_synced)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::test_support::scratch_dir;

    fn dir(name: &str) -> PathBuf {
        let dir = scratch_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Returns an appender of the file at `path` whose lock wait is `wait`. Its file syncs fail while `failing` is above
    /// zero, and each failure lowers `failing` by one. Every sync adds one to `syncs`.
    fn appender(path: PathBuf, wait: Duration, failing: &Arc<AtomicUsize>, syncs: &Arc<AtomicUsize>) -> Appender {
        let (failing, syncs) = (failing.clone(), syncs.clone());
        let mut appender = Appender::new(path, u64::MAX);
        appender.lock_wait = wait;
        appender.sync_data = Arc::new(move |file| {
            syncs.fetch_add(1, Ordering::Relaxed);
            if failing.load(Ordering::Relaxed) > 0 {
                failing.fetch_sub(1, Ordering::Relaxed);
                return Err(std::io::Error::other("the sync failed"));
            }
            file.sync_data()
        });
        appender
    }

    fn plain(path: PathBuf) -> Appender {
        appender(path, Duration::from_millis(300), &Arc::default(), &Arc::default())
    }

    #[tokio::test]
    async fn a_line_follows_a_torn_one_on_a_line_of_its_own() {
        let path = dir("watch-submit-torn").join("client.jsonl");
        std::fs::write(&path, "{\"kind\":\"ans").unwrap();
        let appender = plain(path.clone());
        appender.append(br#"{"a":1}"#).await.unwrap();
        appender.append(br#"{"a":2}"#).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"kind\":\"ans\n{\"a\":1}\n{\"a\":2}\n");
    }

    #[tokio::test]
    async fn a_line_sent_again_is_appended_once() {
        let path = dir("watch-submit-repeat").join("client.jsonl");
        let appender = plain(path.clone());
        assert_eq!(appender.append(b"one").await.unwrap(), Appended::Written);
        assert!(appender.has_appended(b"one"));
        assert_eq!(appender.append(b"one").await.unwrap(), Appended::Repeated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
    }

    #[tokio::test]
    async fn a_line_whose_sync_failed_is_not_appended_for_good_until_a_retry_syncs_it() {
        let path = dir("watch-submit-sync").join("client.jsonl");
        let (failing, syncs) = (Arc::new(AtomicUsize::new(1)), Arc::new(AtomicUsize::new(0)));
        let appender = appender(path.clone(), Duration::from_millis(300), &failing, &syncs);
        assert!(appender.append(b"one").await.is_err(), "the first sync fails");
        assert!(
            !appender.has_appended(b"one"),
            "so the line is not appended yet, and the route cannot answer 204 for it"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n", "though it is in the file whole");
        // The retry syncs and appends nothing.
        assert_eq!(appender.append(b"one").await.unwrap(), Appended::Repeated);
        assert_eq!(syncs.load(Ordering::Relaxed), 2, "the retry synced the file");
        assert!(appender.has_appended(b"one"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
    }

    #[tokio::test]
    async fn a_line_waiting_for_its_sync_is_synced_before_the_next_line_is_written() {
        let path = dir("watch-submit-pending").join("client.jsonl");
        let (failing, syncs) = (Arc::new(AtomicUsize::new(1)), Arc::new(AtomicUsize::new(0)));
        let appender = appender(path.clone(), Duration::from_millis(300), &failing, &syncs);
        assert!(appender.append(b"one").await.is_err());
        assert!(appender.has_written(b"one") && !appender.has_appended(b"one"));
        assert_eq!(appender.append(b"two").await.unwrap(), Appended::Written);
        assert!(appender.has_appended(b"one") && appender.has_appended(b"two"), "the next sync covered both");
        assert!(!appender.has_written(b"one"), "nothing waits any more");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
    }

    #[tokio::test]
    async fn a_caller_that_gives_up_while_the_file_is_locked_still_has_its_line_written_once() {
        let path = dir("watch-submit-gave-up").join("client.jsonl");
        std::fs::write(&path, "").unwrap();
        // The wait is long, so that a pause of the test thread cannot end it before the holder lets go.
        let appender = appender(path.clone(), Duration::from_secs(30), &Arc::default(), &Arc::default());
        let holder = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        holder.lock().unwrap();
        // The caller waits for the lock on a blocking thread, and gives up while it waits.
        let first = tokio::spawn({
            let appender = appender.clone();
            async move { appender.append(b"one").await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while appender.lock.try_lock().is_ok() {
                tokio::task::yield_now().await
            }
        })
        .await
        .expect("the first append takes the lock");
        first.abort();
        holder.unlock().unwrap();
        // The retry waits for the abandoned write, which finishes and notes its line, so the retry appends nothing.
        assert_eq!(appender.append(b"one").await.unwrap(), Appended::Repeated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
    }

    #[test]
    fn a_directory_entry_is_synced_again_until_a_sync_succeeds() {
        let dir = dir("watch-submit-entry");
        let (path, synced) = (dir.join("client.jsonl"), AtomicBool::new(false));
        let setup =
            Setup { full: u64::MAX, entry_synced: &synced, sync_data: &|file| file.sync_data(), wait: Duration::ZERO };
        append_whole(&path, b"one", &setup, &|| {}).unwrap();
        assert!(synced.load(Ordering::Relaxed), "the entry is synced with the first line");
        // A sync that failed leaves the flag clear, so the next append syncs the entry too.
        synced.store(false, Ordering::Relaxed);
        append_whole(&path, b"two", &setup, &|| {}).unwrap();
        assert!(synced.load(Ordering::Relaxed));
    }

    #[test]
    fn a_file_another_process_holds_locked_is_waited_for_and_then_rejected() {
        let path = dir("watch-submit-locked").join("client.jsonl");
        std::fs::write(&path, "").unwrap();
        let holder = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        holder.lock().unwrap();
        let (synced, wait) = (AtomicBool::new(true), Duration::from_millis(300));
        let setup = Setup { full: u64::MAX, entry_synced: &synced, sync_data: &|file| file.sync_data(), wait };
        let began = Instant::now();
        let refused = append_whole(&path, b"one", &setup, &|| {}).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock);
        assert!(began.elapsed() >= wait, "it waited for the holder first");
        holder.unlock().unwrap();
        append_whole(&path, b"one", &setup, &|| {}).expect("the lock is free");
    }

    #[tokio::test]
    async fn a_full_file_takes_no_more_and_is_left_as_it_was() {
        let path = dir("watch-submit-full").join("client.jsonl");
        std::fs::write(&path, "0123456789\n").unwrap();
        let appender = Appender::new(path.clone(), 11);
        let error = appender.append(b"more").await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0123456789\n");
    }

    #[tokio::test]
    async fn a_write_the_caller_abandons_holds_the_lock_until_it_finishes() {
        let path = dir("watch-submit-abandoned").join("client.jsonl");
        let appender = plain(path.clone());
        let (started, started_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn({
            let appender = appender.clone();
            async move {
                let write = move |path: &Path, line: &[u8]| {
                    started.send(()).unwrap();
                    release_rx.recv().unwrap();
                    let synced = AtomicBool::new(false);
                    let setup = Setup {
                        full: u64::MAX,
                        entry_synced: &synced,
                        sync_data: &|file| file.sync_data(),
                        wait: Duration::ZERO,
                    };
                    append_whole(path, line, &setup, &|| {}).map(|()| Appended::Written)
                };
                appender.append_with(b"first".to_vec(), write).await
            }
        });
        // The first write is running on its blocking thread, holding the lock. Its caller then gives up.
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap()).await.unwrap();
        first.abort();
        assert!(appender.lock.try_lock().is_err(), "the lock is held by the first write, though its caller is gone");
        let second = tokio::spawn({
            let appender = appender.clone();
            async move { appender.append(b"second").await }
        });
        release.send(()).unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n", "both whole, in order");
    }
}
