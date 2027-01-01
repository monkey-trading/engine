//! This module stores the questions that binary strikes ask, including after a strike settles.
//!
//! A strike's `binary_filled` and `binary_payout` rows identify only its market id. The engine drops the market when
//! the strike settles. `Question` holds the terms that a strike's `binary_listed` event logged.
//!
//! # The file
//!
//! The store is a file in `history.dir`. It holds one line for each listing, and every so often a marker of how far
//! the log was read. The store is filled from each command that the history index receives (`Deriver::rows`). It fills
//! a gap before that command in one of two ways:
//!
//! - When the store holds no command yet, it is first seeded with the live strikes of a daily snapshot, which
//!   `terms_start` in `derived/start.rs` chooses. It is then filled from the log on the host after that snapshot.
//!   When no snapshot is used, it is filled from the log's start.
//! - When the store stops short of the command, it is filled from the log on the host, from where it stops.
//!
//! # Tags
//!
//! The file belongs to the host, but the answers that the node signs vouch for what it serves. Each line therefore
//! carries a tag. The tag is the first half of an HMAC of the line's text and the previous line's tag. The HMAC's key
//! is derived from the enclave's marks key.
//!
//! A line that the host changed, removed, reordered or added fails its tag. `open` then drops that line and every
//! line after it. The host can still roll the file back to an earlier prefix of itself, because every prefix of the
//! file verifies.
//!
//! This module does not settle strikes. `engine_core::binary` settles them and drops their markets.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use engine_core::binary::{BinaryListed, BinarySpec, ExpiryKind};
use engine_core::event::Event;
use engine_core::types::{MarketId, Millis};
use engine_core::{Engine, Fixed};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::log::Offset;

/// The file's name in the history directory.
const FILE: &str = "binaries.jsonl";
/// How many commands may pass between two markers of how far the log was read, 10,000. A start reads the log again
/// from the file's last marker or listing. While that marker verifies, a start therefore reads at most 10,000 commands
/// again. That is about two minutes of the projected launch flow of 87 commands a second
/// (`ops/runbooks/sev-snp-host.md`). A marker is a line of about 70 bytes. At that flow the markers add about 50 KB to
/// the file a day.
const MARK_EVERY: u64 = 10_000;
/// The time `forget_old` adds to the history's retention before it drops a strike's question, three weeks. The
/// history's retention counts back from the newest command. `forget_old` counts back from the newest expiry the store
/// holds instead. `tradable_expiry` in `crates/core/src/binary/list.rs` returns the first expiry whose cut-off is
/// still ahead. `list_binaries` lists each weekly ladder at that expiry. The newest expiry can therefore be up to a
/// week plus its cut-off after the newest command. `BinaryExpiry::validate` rejects a cut-off of two weeks or more.
/// The margin left over also covers the time from a strike's expiry to its payout. At the launch cut-off of 45
/// minutes, that margin is almost two weeks.
const LISTED_AHEAD_MS: Millis = 3 * 7 * 24 * 3_600_000;
/// A tag's length in bytes, 16. The file writes each tag as hex, so a tag's text is 32 characters long.
const TAG: usize = 16;
/// The domain tag used to derive the file's key from the enclave's marks key.
const KEY_DOMAIN: &[u8] = b"engine.history.binaries.v1";

/// The question that a strike asks, which is whether the underlying's index settles at or above the strike. The
/// engine settles an expiry at the time-weighted mean of the index over its settlement window, and the answer is yes
/// when that mean is at or above the strike. When an expiry is void, every holder is refunded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub market: MarketId,
    pub underlying: MarketId,
    pub kind: ExpiryKind,
    pub strike: Fixed,
    pub expiry_ms: Millis,
    /// The place of the strike's `binary_listed` event in the log. It is `None` for a strike read from a snapshot's
    /// state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed: Option<Offset>,
}

/// One line of the file.
#[derive(Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
enum Line {
    Listed(Question),
    Through { seq: u64 },
}

#[derive(Default)]
struct Inner {
    questions: BTreeMap<MarketId, Question>,
    /// The seq of the last command folded in, if any.
    through: Option<u64>,
    /// The seq of the last marker or rewrite that the store tried. The next one falls due `MARK_EVERY` commands later.
    marked: Option<u64>,
    file: Option<File>,
    /// The tag of the last line the file holds, which the next line binds.
    last: [u8; TAG],
    /// Whether the file could not be read or written since the last write that succeeded. The store then appends
    /// nothing until a rewrite succeeds, so no later line binds the line before the lost one. Warning
    /// `binary_terms_unwritten` stays open while this holds.
    failed: bool,
    /// Whether a read of the log for the store failed in this run. The store then writes nothing to the file until the
    /// next start, so the file never counts as read the commands that the store skipped. The next start reads them
    /// again.
    held: bool,
    /// Whether this start has yet to fold in a command with every read and write succeeding. The first such command
    /// resolves Warning `binary_terms_unwritten` if an earlier run left it open.
    unsettled: bool,
}

/// The questions of live and settled strikes, by market.
pub struct BinaryTerms {
    path: PathBuf,
    retention_ms: Millis,
    mac: Hmac<Sha256>,
    inner: Mutex<Inner>,
}

impl BinaryTerms {
    /// The store in `history_dir`, read from its file under `marks_key`, the enclave's key for the marks cache: the
    /// first line whose tag fails, and every line after it, is dropped and the file rewritten without them. When the
    /// file cannot be read, the store raises Warning `binary_terms_unwritten` and rewrites the file empty. The terms of
    /// a strike that expired more than `retention_ms` and a listing's lead before the newest are forgotten.
    pub fn open(history_dir: &Path, retention_ms: Millis, marks_key: &[u8; 32]) -> Self {
        let path = history_dir.join(FILE);
        let mac = file_mac(marks_key);
        let mut inner = Inner { last: genesis(&mac), unsettled: true, ..Inner::default() };
        let text = read_text(&path);
        let mut dropped = text.is_none();
        inner.failed = text.is_none();
        if let Some(text) = text {
            for (n, text) in text.lines().enumerate() {
                match verified(&mac, &inner.last, text) {
                    Some((tag, Line::Listed(question))) => {
                        // The file may lack this command's later listings, so only earlier commands count as read.
                        inner.through = inner.through.max(question.listed.and_then(|at| at.seq.checked_sub(1)));
                        inner.questions.insert(question.market, question);
                        inner.last = tag;
                    }
                    Some((tag, Line::Through { seq })) => {
                        inner.through = inner.through.max(Some(seq));
                        inner.marked = inner.marked.max(Some(seq));
                        inner.last = tag;
                    }
                    None => {
                        warn!(
                            "line {} of {} fails its tag, so it and the lines after it are read from the log",
                            n + 1,
                            path.display()
                        );
                        dropped = true;
                        break;
                    }
                }
            }
        }
        let this = Self { path, retention_ms, mac, inner: Mutex::new(inner) };
        this.forget_old(dropped);
        this
    }

    /// Returns the seq of the last command folded in. The next command folded in must follow it. Returns `None` when
    /// no command has been folded in.
    pub(crate) fn through(&self) -> Option<u64> {
        self.inner.lock().expect("the terms are never poisoned").through
    }

    /// Returns the history's retention, in milliseconds.
    pub(crate) fn retention_ms(&self) -> Millis {
        self.retention_ms
    }

    /// Returns the question of `market`, if the store holds it.
    pub fn get(&self, market: MarketId) -> Option<Question> {
        self.inner.lock().expect("the terms are never poisoned").questions.get(&market).cloned()
    }

    /// Adds the strikes that `engine` lists and the store lacks.
    pub(crate) fn seed(&self, engine: &Engine) {
        self.seed_from(
            engine.markets().values().filter_map(|market| Some((market.spec.id, market.spec.binary.as_ref()?))),
        );
    }

    /// Adds those of `strikes` that the store lacks, each a market and its terms. The strikes are the live strikes of
    /// a state, and the log before that state is not read for them.
    fn seed_from<'a>(&self, strikes: impl Iterator<Item = (MarketId, &'a BinarySpec)>) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        for (market, binary) in strikes {
            let question = Question {
                market,
                underlying: binary.underlying,
                kind: binary.kind,
                strike: binary.strike,
                expiry_ms: binary.expiry_ms,
                listed: None,
            };
            if !inner.questions.contains_key(&market) {
                self.append(&mut inner, &Line::Listed(question.clone()));
                inner.questions.insert(market, question);
            }
        }
    }

    /// Takes the listings among `events`, those of the command at `seq`, which follows the last folded in. The store
    /// writes a marker after the listing lines of a command that lists strikes. A start therefore reads the command
    /// again only when one of its lines is missing. While appends are stopped, the store rewrites the whole file
    /// instead of writing each marker that falls due.
    pub(crate) fn fold(&self, seq: u64, events: &[Event]) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        let mut lists = false;
        for (index, event) in events.iter().enumerate() {
            let Event::BinaryListed(BinaryListed { market, underlying, kind, strike, expiry_ms }) = event else {
                continue;
            };
            let question = Question {
                market: *market,
                underlying: *underlying,
                kind: *kind,
                strike: *strike,
                expiry_ms: *expiry_ms,
                listed: u32::try_from(index).ok().map(|index| Offset { seq, index }),
            };
            self.append(&mut inner, &Line::Listed(question.clone()));
            inner.questions.insert(*market, question);
            lists = true;
        }
        inner.through = Some(seq);
        if inner.held {
            return;
        }
        let due = inner.marked.is_none_or(|marked| marked.saturating_add(MARK_EVERY) <= seq);
        if inner.failed {
            if due {
                self.rewrite(&mut inner);
            }
        } else if lists || due {
            self.append(&mut inner, &Line::Through { seq });
            inner.marked = Some(seq);
        }
    }

    /// Stops every write to the file until the next start, after a read of the log for the store failed.
    pub(crate) fn hold(&self) {
        self.inner.lock().expect("the terms are never poisoned").held = true;
    }

    /// Resolves Warning `binary_terms_unwritten` once this start has taken a command with every read and write
    /// succeeding. The Warning is open only if an earlier run left it open. The alert router drops a resolution with no
    /// open episode.
    pub(crate) fn settle(&self) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        if inner.unsettled && !inner.failed && !inner.held {
            inner.unsettled = false;
            info!(alert_resolved = "binary_terms_unwritten", "the binary questions file is written again");
        }
    }

    /// Drops the questions of strikes that expired before the newest one's expiry less the retention and the lead,
    /// and rewrites the file when any went.
    fn forget_old(&self, rewrite: bool) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        let kept = inner.questions.len();
        if let Some(newest) = inner.questions.values().map(|question| question.expiry_ms).max() {
            let before = newest.saturating_sub(self.retention_ms).saturating_sub(LISTED_AHEAD_MS);
            inner.questions.retain(|_, question| question.expiry_ms >= before);
        }
        if inner.questions.len() != kept || rewrite {
            self.rewrite(&mut inner);
        }
    }

    /// Writes every question the store holds, and a marker of the last command folded in, as the whole file. A
    /// failure raises Warning `binary_terms_unwritten`, and the store then appends nothing until a later rewrite
    /// succeeds.
    fn rewrite(&self, inner: &mut Inner) {
        let mut text = String::new();
        let mut last = genesis(&self.mac);
        let marker = inner.through.map(|seq| Line::Through { seq });
        let questions = inner.questions.values().cloned().map(Line::Listed);
        for entry in questions.chain(marker) {
            let (tagged, tag) = tagged(&self.mac, &last, &entry);
            text.push_str(&tagged);
            last = tag;
        }
        inner.marked = inner.through;
        inner.file = None;
        let temp = self.path.with_extension("jsonl.new");
        match fs::write(&temp, text).and_then(|()| fs::rename(&temp, &self.path)) {
            Ok(()) => {
                inner.last = last;
                resolve_unwritten(inner);
            }
            Err(e) => {
                warn!(
                    alert = "binary_terms_unwritten",
                    "{} cannot be rewritten, so nothing is written to it until a rewrite succeeds: {e}",
                    self.path.display()
                );
                inner.failed = true;
            }
        }
    }

    /// Appends `entry` to the file. A failure raises Warning `binary_terms_unwritten` and stops every later append
    /// until a rewrite succeeds.
    /// The terms stay in memory. A start reads the log again after the file's last marker, or from the command of the
    /// file's last listing when that listing comes later.
    fn append(&self, inner: &mut Inner, entry: &Line) {
        if inner.failed || inner.held {
            return;
        }
        if inner.file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            match OpenOptions::new().create(true).append(true).open(&self.path) {
                Ok(file) => inner.file = Some(file),
                Err(e) => {
                    warn!(
                        alert = "binary_terms_unwritten",
                        "{} cannot be opened, so nothing is written to it until a rewrite succeeds: {e}",
                        self.path.display()
                    );
                    inner.failed = true;
                    return;
                }
            }
        }
        let (text, tag) = tagged(&self.mac, &inner.last, entry);
        if let Some(file) = inner.file.as_mut() {
            match file.write_all(text.as_bytes()) {
                Ok(()) => inner.last = tag,
                Err(e) => {
                    warn!(
                        alert = "binary_terms_unwritten",
                        "{} cannot be written, so nothing is written to it until a rewrite succeeds: {e}",
                        self.path.display()
                    );
                    inner.file = None;
                    inner.failed = true;
                }
            }
        }
    }
}

/// Reads the text of the file at `path`. Returns an empty string when there is no file. For a file that exists but
/// cannot be read, raises Warning `binary_terms_unwritten` and returns `None`. Each sequence of bytes that is not
/// UTF-8 becomes a replacement character. That changes the text of its line, so the line fails its tag.
fn read_text(path: &Path) -> Option<String> {
    match fs::read(path) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(String::new()),
        Err(e) => {
            warn!(
                alert = "binary_terms_unwritten",
                "{} cannot be read, so it is rewritten and its lines are read from the log: {e}",
                path.display()
            );
            None
        }
    }
}

/// Clears `failed`, and resolves Warning `binary_terms_unwritten` if `failed` was set. Each caller calls it after a
/// rewrite of the file succeeds.
fn resolve_unwritten(inner: &mut Inner) {
    if std::mem::take(&mut inner.failed) {
        info!(alert_resolved = "binary_terms_unwritten", "the binary questions file is written again");
    }
}

/// Returns the HMAC that every line's tag is made with.
fn file_mac(marks_key: &[u8; 32]) -> Hmac<Sha256> {
    let mut derive = Hmac::<Sha256>::new_from_slice(marks_key).expect("HMAC takes a key of any length");
    derive.update(KEY_DOMAIN);
    let key: [u8; 32] = derive.finalize().into_bytes().into();
    Hmac::<Sha256>::new_from_slice(&key).expect("HMAC takes a key of any length")
}

/// Returns the tag that the first line binds, which stands for no line before it.
fn genesis(mac: &Hmac<Sha256>) -> [u8; TAG] {
    tag_of(mac, &[0; TAG], "")
}

/// Returns the tag of `text` when it follows the line tagged `last`.
fn tag_of(mac: &Hmac<Sha256>, last: &[u8; TAG], text: &str) -> [u8; TAG] {
    let mut mac = mac.clone();
    mac.update(last);
    mac.update(text.as_bytes());
    mac.finalize().into_bytes()[..TAG].try_into().expect("16 bytes from a 32-byte digest")
}

/// Returns `entry` as a line of the file, and the line's tag. The line is `<tag in hex> <json>` followed by a line
/// break.
fn tagged(mac: &Hmac<Sha256>, last: &[u8; TAG], entry: &Line) -> (String, [u8; TAG]) {
    let json = serde_json::to_string(entry).expect("a line is plain data");
    let tag = tag_of(mac, last, &json);
    (format!("{} {json}\n", hex::encode(tag)), tag)
}

/// Returns the line that `text` holds and its tag, when the tag is the one that the line after `last` must carry.
fn verified(mac: &Hmac<Sha256>, last: &[u8; TAG], text: &str) -> Option<([u8; TAG], Line)> {
    let (tag, json) = text.split_once(' ')?;
    let tag: [u8; TAG] = hex::decode(tag).ok()?.try_into().ok()?;
    let mut expected = mac.clone();
    expected.update(last);
    expected.update(json.as_bytes());
    expected.verify_truncated_left(&tag).ok()?;
    Some((tag, serde_json::from_str(json).ok()?))
}

#[cfg(test)]
mod tests;
