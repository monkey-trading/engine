//! The v2 answers and frames a client hands the watcher (`[prove.client]`): a file of JSON lines that the client
//! appends to, each the fields `FaultProof` reads of one answer or frame and its signature's halves. At each poll the
//! watcher reads the lines added since its last read, at most `MAX_LINES` that parse, `MAX_READ` in all and `MAX_SCAN`
//! bytes, each line as bytes and at most `lines::MAX_LINE` long, and takes only one whose halves verify under the
//! vault's signing key of its epoch (`Prover::verifies`). A line that does not parse, or is longer, is passed over with
//! a warning. How far the file is read is kept in `client.json` beside the progress, so a restart reads on from there:
//! up to the first line whose check could not finish, or whose answer is not written yet, which is read again later,
//! and never past a line that memory alone holds (`hold`), which a restart would otherwise lose.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read as _, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use alloy::primitives::{B256, Bytes};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::watch::evidence::Evidence as _;
use crate::watch::lines::{MAX_LINE, read_line};
use crate::watch::prove::artefact::{Kind, Signed, Source};

/// How many of the client's lines are read, and so checked, at most a poll, which bounds what a large file or one
/// full of lines that do not verify holds up a poll's proving for.
pub(super) const MAX_LINES: usize = 16;
/// How many of the client's lines are read at most a poll, those passed over included.
pub(super) const MAX_READ: usize = 1_024;
/// How many bytes of the client's file are read at most a poll.
pub(super) const MAX_SCAN: u64 = 4 * 1024 * 1024;
/// Where how far the client's file is read is kept.
const PROGRESS: &str = "client.json";

/// The client's file and how far it has been read.
pub(super) struct ClientFile {
    path: PathBuf,
    progress: PathBuf,
    /// The bytes read: every line before it is done with, or held in memory alone.
    read: u64,
    /// Whether `read` is inside a line longer than `MAX_LINE`, the rest of which is passed over.
    skipping: bool,
    /// The lines this run read that memory alone holds, by where each starts, which the place kept stays before.
    held: BTreeMap<u64, Held>,
    /// The lines held from the file before it was cut short, which hold no place in it: each the copy had not agreed
    /// with is written, and let go once it is; the others are let go at once.
    orphans: Vec<Held>,
    /// How far this run or an earlier one has read, and where each line an earlier run held before it starts that the
    /// copy had not agreed with: any other line before it that is not written, the copy agreed with.
    judged: u64,
    unjudged: BTreeSet<u64>,
    /// What `client.json` holds.
    kept: Progress,
}

/// A line that memory alone holds: the checked form of its history, which a line naming it again shares, and whether
/// the copy has agreed with it at its seq.
#[derive(Clone, Debug)]
pub(super) struct Held {
    pub line: Signed,
    pub agreed: bool,
}

/// How far the client's file is read, as kept between runs: where a restart reads from, before any line memory alone
/// holds, how far a run has read, and where each line held starts that the copy had not agreed with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    path: PathBuf,
    read: u64,
    skipping: bool,
    #[serde(default)]
    judged: u64,
    #[serde(default)]
    unjudged: Vec<u64>,
}

/// The lines one read gives: each artefact with where its line starts, and where the read ended.
pub(super) struct Batch {
    pub lines: Vec<(u64, Signed)>,
    end: (u64, bool),
}

/// One line of the file: a v2 answer's or frame's fields, as `FaultProof` reads them, and the halves of its signature,
/// `pq_signature` empty for a frame no chain point signs.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientRecord {
    pub kind: ClientKind,
    pub epoch: u64,
    pub turn: u64,
    pub position: u16,
    pub seq: u64,
    pub prefix: B256,
    /// `engine_wire::response_inner` or `frame_inner` of the answer or frame.
    pub inner: B256,
    pub signature: Bytes,
    #[serde(default)]
    pub pq_signature: Bytes,
}

/// Whether a line is an answer or a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClientKind {
    Answer,
    Frame,
}

impl ClientFile {
    /// The client's file at `path`, read from where the progress in `dir` says a run before this one got to, or from
    /// its start.
    pub(super) fn open(path: PathBuf, dir: &Path) -> Self {
        let progress = dir.join(PROGRESS);
        let kept = std::fs::read(&progress).ok().and_then(|bytes| serde_json::from_slice::<Progress>(&bytes).ok());
        let empty = Progress { path: path.clone(), read: 0, skipping: false, judged: 0, unjudged: Vec::new() };
        let kept = kept.filter(|kept| kept.path == path).unwrap_or(empty);
        info!(path = %path.display(), from = kept.read, "the watcher reads clients' answers");
        let length = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if length < kept.judged && !kept.unjudged.is_empty() {
            warn!(
                "the client's answers at {} were cut short while the watcher was stopped: the {} lines it held from \
                 them that its copy had not compared are lost",
                path.display(),
                kept.unjudged.len()
            );
        }
        Self {
            path,
            progress,
            read: kept.read,
            skipping: kept.skipping,
            held: BTreeMap::new(),
            orphans: Vec::new(),
            judged: kept.judged.max(kept.read),
            unjudged: kept.unjudged.iter().copied().collect(),
            kept,
        }
    }

    /// The whole lines added since the last read, at most `MAX_LINES` that parse, `MAX_READ` in all and `MAX_SCAN` bytes,
    /// each as the artefact it names; none while the file is missing or cannot be read, which is warned of. A file
    /// shorter than what was read is read again from its start, and the lines held from it no longer hold its place
    /// (`orphans`).
    /// Nothing is done with until `done` says so.
    pub(super) fn read_new(&mut self) -> Batch {
        let mut batch = Batch { lines: Vec::new(), end: (self.read, self.skipping) };
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return batch,
            Err(e) => {
                warn!("the client's answers at {} could not be read: {e}", self.path.display());
                return batch;
            }
        };
        let (mut at, mut skipping) = batch.end;
        let opened = file.metadata().and_then(|meta| {
            if meta.len() < at {
                (at, skipping) = (0, false);
                (self.read, self.skipping, self.judged) = (0, false, 0);
                self.unjudged.clear();
                let held = std::mem::take(&mut self.held);
                self.orphans.extend(held.into_values());
            }
            (&file).seek(SeekFrom::Start(at))
        });
        if let Err(e) = opened {
            warn!("the client's answers at {} could not be read: {e}", self.path.display());
            return batch;
        }
        let mut reader = BufReader::new((&file).take(MAX_SCAN));
        let (mut line, mut passed) = (Vec::new(), None::<(usize, String)>);
        let mut pass = |why: String| passed = Some(passed.take().map_or((1, why), |(count, first)| (count + 1, first)));
        let mut read_lines = 0;
        while batch.lines.len() < MAX_LINES && read_lines < MAX_READ {
            let read = match read_line(&mut reader, &mut line) {
                Ok(read) if read.consumed > 0 => {
                    read_lines += 1;
                    read
                }
                Ok(_) => break,
                Err(e) => {
                    warn!("the client's answers at {} could not be read: {e}", self.path.display());
                    break;
                }
            };
            // A line longer than `MAX_LINE`, and the rest of one, is passed over, however much of it is written yet.
            if skipping || read.long {
                if !skipping {
                    pass(format!("a line is longer than {MAX_LINE} bytes"));
                }
                (at, skipping) = (at + read.consumed, !read.ended);
                continue;
            }
            // A line not whole yet waits for its newline.
            if !read.ended {
                break;
            }
            let start = at;
            at += read.consumed;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<ClientRecord>(&line) {
                Ok(record) => batch.lines.push((start, record.signed())),
                Err(e) => pass(e.to_string()),
            }
        }
        if let Some((count, first)) = passed {
            let path = self.path.display();
            warn!(
                "{count} lines of the client's answers at {path} do not parse or are too long, and are passed over: {first}"
            );
        }
        batch.end = (at, skipping);
        batch
    }

    /// Marks `batch` done with up to the line starting at `stop`, or all of it with `None`, and keeps how far the file
    /// is read, before the oldest line held; a failure to keep it is warned of, and a restart then reads more of the
    /// file again.
    pub(super) fn done(&mut self, batch: &Batch, stop: Option<u64>) {
        (self.read, self.skipping) = stop.map_or(batch.end, |stop| (stop, false));
        self.judged = self.judged.max(self.read);
        // The lines an earlier run held that this one has read again are held as it judged them.
        let read = self.read;
        self.unjudged.retain(|start| *start >= read);
        let (place, skipping) = match self.held.first_key_value() {
            Some((start, _)) if *start < self.read => (*start, false),
            _ => (self.read, self.skipping),
        };
        let unjudged = self.held.iter().filter(|(_, held)| !held.agreed).map(|(start, _)| *start);
        let progress = Progress {
            path: self.path.clone(),
            read: place,
            skipping,
            judged: self.judged,
            unjudged: unjudged.chain(self.unjudged.iter().copied()).collect(),
        };
        if progress == self.kept {
            return;
        }
        match save(&self.progress, &progress) {
            Ok(()) => self.kept = progress,
            Err(e) => warn!("how far the client's answers are read could not be kept: {e:#}"),
        }
    }

    /// Whether the line starting at `start` is one an earlier run read and held as the copy agreed with it, or wrote:
    /// read before how far a run has read, and not held as one the copy had not agreed with.
    pub(super) fn agreed_earlier(&self, start: u64) -> bool {
        start < self.judged && !self.unjudged.contains(&start)
    }

    /// Notes that memory alone holds the line starting at `start`, as `line`, the checked form of its history, so the
    /// place kept stays before it, unless a line held already names that history with both halves wherever it has
    /// them: the two leave memory together, and the earlier holds the place.
    pub(super) fn hold(&mut self, start: u64, line: Signed, agreed: bool) {
        if !self.held.values().any(|held| held.line.covers(&line)) {
            self.held.insert(start, Held { line, agreed });
        }
    }

    /// The lines memory alone holds, oldest first, to judge again.
    pub(super) fn held_mut(&mut self) -> impl Iterator<Item = &mut Held> {
        self.held.values_mut()
    }

    /// The lines held from the file before it was cut short.
    pub(super) fn orphans_mut(&mut self) -> &mut [Held] {
        &mut self.orphans
    }

    /// Lets go each line held that `keep` lets go: one written, or one the copy agreed with that memory let go; and each
    /// line of a file cut short that the copy had agreed with, or that `keep` lets go.
    pub(super) fn release(&mut self, keep: impl Fn(&Held) -> bool) {
        self.held.retain(|_, held| keep(held));
        self.orphans.retain(|held| !held.agreed && keep(held));
    }
}

/// Writes `progress` to `path`, whole or not at all.
/// Error cases:
/// - the file cannot be written or renamed into place
fn save(path: &Path, progress: &Progress) -> anyhow::Result<()> {
    let temporary = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
    file.write_all(&serde_json::to_vec(progress)?).and_then(|()| file.sync_all()).context("writing it")?;
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))
}

impl ClientRecord {
    /// Encodes the line that holds the record in the client's file. The line is the record's fields as compact JSON,
    /// with no newline in it. Encoding cannot fail, because every field is a number, a name or a hex string.
    pub(crate) fn line(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a record's fields encode")
    }

    /// The artefact it names, from a client.
    pub(crate) fn signed(&self) -> Signed {
        let kind = match self.kind {
            ClientKind::Answer => Kind::Answer,
            ClientKind::Frame => Kind::Frame,
        };
        let head = engine_wire::Head {
            epoch: self.epoch,
            turn: self.turn,
            position: self.position,
            seq: self.seq,
            prefix: self.prefix.0,
        };
        Signed::v2(kind, (&head, self.inner), (self.signature.clone(), self.pq_signature.clone()), Source::Client)
    }
}
