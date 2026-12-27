//! How large a frame of the operator's stream a follower takes.
//!
//! A stream message is one log entry's JSON, with its offset: a command, the events it logged and its seal. A signed frame carries that
//! text as a JSON string of its own, so each quote and backslash in it is escaped again, and the frame is at most twice
//! the message plus the fields round it. The server writes a message as one frame whatever its size: the limits it sets
//! on its socket bound what a client sends it, not what it sends.

use engine_core::bounds::MAX_COMMAND_BYTES;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::standby::MAX_ARCHIVE_BYTES;

/// The most bytes a stream message holds: the most an archive or a handover takes of a segment (`MAX_ARCHIVE_BYTES`),
/// since a log line, however long, sits in one segment. A command is at most `MAX_COMMAND_BYTES`; its events and seal
/// share the rest, and no rule caps them, so a line past this is refused by the archive and the handover as it is here.
pub(crate) const MAX_MESSAGE_JSON_BYTES: usize = MAX_ARCHIVE_BYTES as usize;
/// The bytes of a signed frame outside its message: the version, place, time and the two signatures, the ML-DSA-65 one
/// 4.4 KB in base64, and the JSON round them. `api::stream` measures it against a real frame.
pub(crate) const FRAME_ENVELOPE_BYTES: usize = 64 * 1024;
/// The most bytes a stream frame holds: its message escaped again, at worst a quote or a backslash in every byte, so
/// twice its length, and the envelope.
pub(crate) const MAX_STREAM_FRAME_BYTES: usize = 2 * MAX_MESSAGE_JSON_BYTES + FRAME_ENVELOPE_BYTES;

// A command at its cap and the events and seal it logs fit one message, as much again as the command.
const _: () = assert!(MAX_MESSAGE_JSON_BYTES >= 2 * MAX_COMMAND_BYTES);

/// The WebSocket limits a follower opens the stream with: a frame, and a message, of `MAX_STREAM_FRAME_BYTES`. A
/// message is never fragmented by the server, so the two limits are one.
pub(crate) fn stream_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(MAX_STREAM_FRAME_BYTES))
        .max_message_size(Some(MAX_STREAM_FRAME_BYTES))
}

#[cfg(test)]
mod tests;
