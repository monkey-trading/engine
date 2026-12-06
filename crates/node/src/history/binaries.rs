//! The question each binary strike asks, kept past its settlement. A strike's `binary_filled` and `binary_payout`
//! rows name only its market id, and the engine drops the market when it settles, so the history serves each row
//! with the terms its `binary_listed` event logged (`Question`). The store is a file in `history.dir`, one line a
//! listing and a marker every so often of how far the log was read; it is filled from each command the history index
//! takes (`Deriver::rows`) and, where it lacks the commands before, from the log on the host after the newest daily
//! snapshot's live strikes, so it holds a strike that settled before this start.
//!
//! TODO: the file is the host's, so a rewritten one changes the question a row names; each listing names its place in
//! the log, `listed`, where anyone can check it, as every event the history serves does.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use engine_core::binary::{BinaryListed, ExpiryKind};
use engine_core::event::Event;
use engine_core::types::{MarketId, Millis};
use engine_core::{Engine, Fixed};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::log::Offset;

/// The file's name in the history directory.
const FILE: &str = "binaries.jsonl";
/// How many commands may pass between two markers of how far the log was read.
const MARK_EVERY: u64 = 10_000;
/// How long after its expiry a strike's terms are kept beyond the history's retention: a week, the longest a strike
/// is listed before its expiry.
const LISTED_AHEAD_MS: Millis = 7 * 24 * 3_600_000;

/// A strike's question: the underlying's index at its expiry, at or above the strike for yes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub market: MarketId,
    pub underlying: MarketId,
    pub kind: ExpiryKind,
    pub strike: Fixed,
    pub expiry_ms: Millis,
    /// Where the strike's `binary_listed` sits in the log; none for a strike taken from a snapshot's state.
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
    /// The last command folded in, if any.
    through: Option<u64>,
    /// The seq of the last marker the file holds.
    marked: Option<u64>,
    file: Option<File>,
}

/// Every live or settled strike's question the history can still name a row of.
pub struct BinaryTerms {
    path: PathBuf,
    retention_ms: Millis,
    inner: Mutex<Inner>,
}

impl BinaryTerms {
    /// The store in `history_dir`, read from its file; a line that does not parse is dropped, and the terms of a
    /// strike that expired more than `retention_ms` and a listing's lead before the newest are forgotten.
    pub fn open(history_dir: &Path, retention_ms: Millis) -> Self {
        let path = history_dir.join(FILE);
        let mut inner = Inner::default();
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines() {
                match serde_json::from_str(line) {
                    Ok(Line::Listed(question)) => {
                        inner.through = inner.through.max(question.listed.map(|at| at.seq));
                        inner.questions.insert(question.market, question);
                    }
                    Ok(Line::Through { seq }) => {
                        inner.through = inner.through.max(Some(seq));
                        inner.marked = inner.marked.max(Some(seq));
                    }
                    Err(e) => warn!("a line of {} is dropped: {e}", path.display()),
                }
            }
        }
        let this = Self { path, retention_ms, inner: Mutex::new(inner) };
        this.forget_old();
        this
    }

    /// The last command folded in, which the next must follow.
    pub(crate) fn through(&self) -> Option<u64> {
        self.inner.lock().expect("the terms are never poisoned").through
    }

    /// The question of `market`, if the store holds it.
    pub fn get(&self, market: MarketId) -> Option<Question> {
        self.inner.lock().expect("the terms are never poisoned").questions.get(&market).cloned()
    }

    /// Takes the strikes `engine` lists, those the store lacks.
    pub(crate) fn seed(&self, engine: &Engine) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        for market in engine.markets().values() {
            let Some(binary) = &market.spec.binary else { continue };
            let question = Question {
                market: market.spec.id,
                underlying: binary.underlying,
                kind: binary.kind,
                strike: binary.strike,
                expiry_ms: binary.expiry_ms,
                listed: None,
            };
            if !inner.questions.contains_key(&question.market) {
                self.append(&mut inner, &Line::Listed(question.clone()));
                inner.questions.insert(question.market, question);
            }
        }
    }

    /// Takes the listings among `events`, those of the command at `seq`, which follows the last folded in.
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

    /// Drops the questions of strikes that expired before the newest one's expiry less the retention and the lead,
    /// and rewrites the file when any went.
    fn forget_old(&self) {
        let mut inner = self.inner.lock().expect("the terms are never poisoned");
        let Some(newest) = inner.questions.values().map(|question| question.expiry_ms).max() else { return };
        let before = newest.saturating_sub(self.retention_ms).saturating_sub(LISTED_AHEAD_MS);
        let kept = inner.questions.len();
        inner.questions.retain(|_, question| question.expiry_ms >= before);
        if inner.questions.len() == kept {
            return;
        }
        let mut text = String::new();
        for question in inner.questions.values() {
            text.push_str(&line(&Line::Listed(question.clone())));
        }
        if let Some(seq) = inner.through {
            text.push_str(&line(&Line::Through { seq }));
        }
        let temp = self.path.with_extension("jsonl.new");
        if let Err(e) = fs::write(&temp, text).and_then(|()| fs::rename(&temp, &self.path)) {
            warn!("{} cannot be rewritten: {e}", self.path.display());
        }
        inner.file = None;
    }

    /// Appends `entry` to the file; a failure is a Warning and leaves the terms in memory, which the next
    /// start reads the log again for.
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
        if let Some(file) = inner.file.as_mut()
            && let Err(e) = file.write_all(line(entry).as_bytes())
        {
            warn!("{} cannot be written: {e}", self.path.display());
            inner.file = None;
        }
    }
}

/// `entry` as a line of the file.
fn line(entry: &Line) -> String {
    let mut text = serde_json::to_string(entry).expect("a line is plain data");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests;
