//! This module writes, reads and deletes the payload chunks that hold each event's JSON in the authenticated
//! index.
//!
//! Each chunk is at most `PAYLOAD_CHUNK_BYTES` long. `read_event` proves every chunk that it reads, and returns an
//! event only after it has rebuilt and checked the complete payload. A partial event therefore never reaches the API.
//!
//! This module does not decide which events the index holds. `ingest` appends and expires them.

use std::io::{self, Write};

use anyhow::{Context, Result, ensure};
use engine_core::event::Event;

use crate::authenticated::{Root, Store};
use crate::history::account_of;
use crate::history::authenticated::model::{PAYLOAD_CHUNK_BYTES, Payload, Row, event_kind};
use crate::history::authenticated::staging::{StageInfo, Staged};

/// Writes `event`'s JSON as payload chunks of the event that `row` locates, and returns the payload's length and
/// chunk count. The event serializes straight into the chunks, so no second copy of the whole event is held.
/// Error cases:
/// - the serialization fails
/// - a length or count overflows
/// - a chunk's key is already occupied
/// - the storage, a proof or a private commit fails
pub(super) fn write_event(
    stage: &mut Staged,
    row: &Row,
    event: &Event,
    observe: &mut impl FnMut(&Root, StageInfo) -> Result<()>,
) -> Result<Payload> {
    let mut writer =
        ChunkWriter { stage, row, observe, buffer: Vec::with_capacity(PAYLOAD_CHUNK_BYTES), length: 0, chunks: 0 };
    serde_json::to_writer(&mut writer, event).context("streaming history event")?;
    writer.finish()
}

/// Returns the event that `row` locates, read at `root`. Every expected chunk is proved under that one root before
/// the complete event is parsed.
/// Error cases:
/// - the payload is invalid
/// - the payload's length does not fit memory or a `usize`
/// - the storage or a chunk's proof fails
/// - a chunk is missing
/// - a chunk has the wrong length
/// - the event is invalid
/// - the event is not an account-history kind
/// - the event's account or kind differs from `row`'s
pub(super) fn read_event(store: &Store, root: &Root, row: &Row) -> Result<Event> {
    row.payload.validate()?;
    let length = usize::try_from(row.payload.length).context("history event exceeds local representation")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).context("allocating returned history event")?;
    for ordinal in 0..row.payload.chunks {
        let chunk = store.read(root, &row.chunk_key(ordinal))?.context("missing history payload chunk")?;
        ensure!(chunk.len() == row.payload.chunk_len(ordinal)?, "wrong history payload chunk length");
        bytes.extend_from_slice(&chunk);
    }
    ensure!(bytes.len() == length, "history payload total length mismatch");
    let event: Event = serde_json::from_slice(&bytes).context("decoding complete history event")?;
    ensure!(account_of(&event) == Some(row.account), "history payload account mismatch");
    ensure!(event_kind(&event)? == row.kind, "history payload kind mismatch");
    Ok(event)
}

/// Deletes every payload chunk of the event that `row` locates. The function reads each chunk through the stage's
/// overlay and checks its length before deleting it. Expiry calls this before it removes the event's list and queue
/// headers. The stage commits whenever it is full.
/// Error cases:
/// - the payload is invalid
/// - a chunk is missing
/// - a chunk has the wrong length
/// - the storage, a proof or a stage's commit fails
pub(super) fn delete_event(
    stage: &mut Staged,
    row: &Row,
    observe: &mut impl FnMut(&Root, StageInfo) -> Result<()>,
) -> Result<()> {
    row.payload.validate()?;
    for ordinal in 0..row.payload.chunks {
        let key = row.chunk_key(ordinal);
        let bytes = stage.overlay.read_bytes(&key)?.context("missing expiring history payload chunk")?;
        ensure!(bytes.len() == row.payload.chunk_len(ordinal)?, "wrong expiring payload chunk length");
        stage.overlay.delete(key)?;
        stage.flush_if_full(observe)?;
    }
    Ok(())
}

struct ChunkWriter<'a, F> {
    stage: &'a mut Staged,
    row: &'a Row,
    observe: &'a mut F,
    buffer: Vec<u8>,
    length: u64,
    chunks: u64,
}

impl<F: FnMut(&Root, StageInfo) -> Result<()>> Write for ChunkWriter<'_, F> {
    /// Accepts a slice of any size from the serializer, and stages each chunk as soon as it is full. The writer
    /// holds at most one chunk in memory.
    /// Error cases:
    /// - the payload's length overflows
    /// - staging a full chunk fails, as for `emit`
    /// - an allocation fails
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let size = bytes.len();
        let extra = u64::try_from(size).map_err(io::Error::other)?;
        self.length = self.length.checked_add(extra).ok_or_else(|| io::Error::other("payload length overflow"))?;
        while !bytes.is_empty() {
            let take = bytes.len().min(PAYLOAD_CHUNK_BYTES - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == PAYLOAD_CHUNK_BYTES {
                self.emit().map_err(io::Error::other)?;
            }
        }
        Ok(size)
    }

    /// Leaves a partial chunk in the buffer. Only `finish` may write a short final chunk.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<F: FnMut(&Root, StageInfo) -> Result<()>> ChunkWriter<'_, F> {
    /// Writes the last chunk, if any bytes remain, and returns the payload's length and chunk count.
    /// Error cases:
    /// - staging the final chunk fails, as for `emit`
    /// - the resulting length and count are invalid
    fn finish(mut self) -> Result<Payload> {
        if !self.buffer.is_empty() {
            self.emit()?;
        }
        let payload = Payload { length: self.length, chunks: self.chunks };
        payload.validate()?;
        Ok(payload)
    }

    /// Stages the buffered bytes as the next chunk, under a key no other event shares, and commits the stage when
    /// it is full.
    /// Error cases:
    /// - the storage, or the proof that the key is absent, fails
    /// - the key is occupied
    /// - the chunk counter overflows
    /// - the staged write fails
    /// - the stage's commit fails, as for `Staged::flush_if_full`
    fn emit(&mut self) -> Result<()> {
        let key = self.row.chunk_key(self.chunks);
        ensure!(self.stage.overlay.read_bytes(&key)?.is_none(), "new history payload chunk is occupied");
        let bytes = std::mem::replace(&mut self.buffer, Vec::with_capacity(PAYLOAD_CHUNK_BYTES));
        self.stage.overlay.put_bytes(key, bytes)?;
        self.chunks = self.chunks.checked_add(1).context("history chunk ordinal overflow")?;
        self.stage.flush_if_full(self.observe)
    }
}
