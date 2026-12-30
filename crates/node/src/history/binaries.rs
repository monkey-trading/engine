//! This module stores the question that each binary strike asks, including after the strike settles.
//!
//! A strike's `binary_filled` and `binary_payout` rows identify only its market id. The engine drops the market when
//! the strike settles. The history therefore serves each row with the terms that the strike's `binary_listed` event
//! logged (`Question`).
//!
//! # The file
//!
//! The store is a file in `history.dir`. It holds one line for each listing, and every so often a marker of how far
//! the log was read. The store is filled from each command that the history index receives (`Deriver::rows`). It fills
//! a gap before that command in one of two ways:
//!
//! - When the store holds no command yet, it is first seeded with the newest daily snapshot's live strikes, then
//!   filled from the log on the host after that snapshot.
//! - When the store stops short of the command, it is filled from the log on the host, from where it stops.
//!
//! The store therefore holds a strike that settled before this start.
//!
//! # Tags
//!
//! The file belongs to the host, but the answers that the node signs vouch for what it serves. Each line therefore
//! carries a tag. The tag is the first half of an HMAC of the line's text and the previous line's tag. The HMAC's key
//! is derived from the enclave's marks key.
//!
//! A line that the host changed, removed, reordered or added fails its tag. `open` then drops that line and every
//! line after it, and rewrites the file to the lines that verify. The rest is read from the log again
//! (`Deriver::observe_terms` reads the log from the last verified command). The host can still roll the file back
//! to an earlier prefix of itself, which only loses the tail in the same way.
//!
//! This module does not settle strikes. `engine_core::binary` settles them and drops their markets.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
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
use tracing::warn;

use crate::log::Offset;

/// The file's name in the history directory.
const FILE: &str = "binaries.jsonl";
/// How many commands may pass between two markers of how far the log was read, 10,000.
const MARK_EVERY: u64 = 10_000;
/// How long a strike's terms are stored after its expiry, beyond the history's retention. The value is a week,
/// which is the longest that a strike is listed before its expiry.
const LISTED_AHEAD_MS: Millis = 7 * 24 * 3_600_000;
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
    /// The seq of the last marker written, as this process holds it in memory. A failed append or rewrite can leave
    /// the file without that marker.
    marked: Option<u64>,
    file: Option<File>,
    /// The tag of the last line written, as this process holds it in memory. The next line's tag binds it. A failed
    /// rewrite can leave the file without that line.
    last: [u8; TAG],
}

/// The question of every live or settled strike that the history can still serve a row of.
pub struct BinaryTerms {
    path: PathBuf,
    retention_ms: Millis,
    mac: Hmac<Sha256>,
    inner: Mutex<Inner>,
}

impl BinaryTerms {
    /// Returns the store in `history_dir`, read from its file under `marks_key`, the enclave's key for the marks
    /// cache. The first line whose tag fails is dropped with every line after it, and the file is rewritten without
    /// them. The terms of a strike that expired more than `retention_ms` plus a listing's lead before the newest
    /// expiry are forgotten.
    pub fn open(history_dir: &Path, retention_ms: Millis, marks_key: &[u8; 32]) -> Self {
        let path = history_dir.join(FILE);
        let mac = file_mac(marks_key);
        let mut inner = Inner { last: genesis(&mac), ..Inner::default() };
        let mut dropped = false;
        if let Ok(text) = fs::read_to_string(&path) {
            for (n, text) in text.lines().enumerate() {
                match verified(&mac, &inner.last, text) {
                    Some((tag, Line::Listed(question))) => {
                        inner.through = inner.through.max(question.listed.map(|at| at.seq));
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

    /// Adds the listings among `events`, the events of the command at `seq`. That command follows the last one folded
    /// in.
    pub(crate) fn fold(&self, seq: u64, events: &[Event]) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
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
        }
        inner.through = Some(seq);
        if inner.marked.is_none_or(|marked| marked.saturating_add(MARK_EVERY) <= seq) {
            self.append(&mut inner, &Line::Through { seq });
            inner.marked = Some(seq);
        }
    }

    /// Drops the questions of strikes that expired before the newest expiry less the retention and the lead. Rewrites
    /// the file when any question was dropped. It also rewrites the file when `rewrite` is set.
    fn forget_old(&self, rewrite: bool) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        let kept = inner.questions.len();
        if let Some(newest) = inner.questions.values().map(|question| question.expiry_ms).max() {
            let before = newest.saturating_sub(self.retention_ms).saturating_sub(LISTED_AHEAD_MS);
            inner.questions.retain(|_, question| question.expiry_ms >= before);
        }
        if inner.questions.len() == kept && !rewrite {
            return;
        }
        let mut text = String::new();
        let mut last = genesis(&self.mac);
        let marker = inner.through.map(|seq| Line::Through { seq });
        let questions = inner.questions.values().cloned().map(Line::Listed);
        for entry in questions.chain(marker) {
            let (tagged, tag) = tagged(&self.mac, &last, &entry);
            text.push_str(&tagged);
            last = tag;
        }
        inner.last = last;
        inner.marked = inner.through;
        let temp = self.path.with_extension("jsonl.new");
        if let Err(e) = fs::write(&temp, text).and_then(|()| fs::rename(&temp, &self.path)) {
            warn!("{} cannot be rewritten: {e}", self.path.display());
        }
        inner.file = None;
    }

    /// Appends `entry` to the file. A failure raises a Warning, and the entry is then held in memory only.
    ///
    /// The next start reads the log again for the commands after the latest seq in the lines that verify. That read
    /// recovers a lost entry in either of these cases:
    /// - No later line with a seq reaches the file.
    /// - The failed write left part of its line in the file. The next line written joins that fragment, and the
    ///   joined line fails its tag. The next start drops that line and every line after it.
    ///
    /// Otherwise the entry is lost from the file. The first later line written whole binds the tag of the last line
    /// that was written whole. The file therefore still verifies. A later line with a seq moves `through` to that
    /// seq, which is at or after the lost entry's. The next start then does not read the lost entry's command again.
    fn append(&self, inner: &mut Inner, entry: &Line) {
        if inner.file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            match OpenOptions::new().create(true).append(true).open(&self.path) {
                Ok(file) => inner.file = Some(file),
                Err(e) => return warn!("{} cannot be opened: {e}", self.path.display()),
            }
        }
        let (text, tag) = tagged(&self.mac, &inner.last, entry);
        if let Some(file) = inner.file.as_mut() {
            match file.write_all(text.as_bytes()) {
                Ok(()) => inner.last = tag,
                Err(e) => {
                    warn!("{} cannot be written: {e}", self.path.display());
                    inner.file = None;
                }
            }
        }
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
