//! Reading a file of JSON lines one line at a time, each bounded, so no line the host or a client wrote, nor the
//! file's length, sets how much memory a read takes.

use std::io::BufRead;

/// The longest line read whole: a v2 answer or a signed head, with its ML-DSA half in hex or base64, is under 10 KiB.
pub(super) const MAX_LINE: usize = 64 * 1024;

/// What one read of a line found.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Read {
    /// The bytes it consumed, its newline included.
    pub consumed: u64,
    /// Whether it reached the line's newline, rather than the end of what `reader` gives.
    pub ended: bool,
    /// Whether the line ran past `MAX_LINE`: its bytes are then dropped, not kept in `line`.
    pub long: bool,
}

/// Reads the next line of `reader` into `line`, without its newline, keeping at most `MAX_LINE` bytes of it. A longer
/// line is consumed to its newline, or the end of what `reader` gives, and dropped.
/// Error cases:
/// - `reader` fails
pub(super) fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> std::io::Result<Read> {
    line.clear();
    let (mut consumed, mut long) = (0u64, false);
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(Read { consumed, ended: false, long });
        }
        let newline = buf.iter().position(|byte| *byte == b'\n');
        let (body, take) = newline.map_or((buf.len(), buf.len()), |at| (at, at + 1));
        if !long && line.len() + body > MAX_LINE {
            long = true;
            line.clear();
        }
        if !long {
            line.extend_from_slice(&buf[..body]);
        }
        reader.consume(take);
        consumed += take as u64;
        if newline.is_some() {
            return Ok(Read { consumed, ended: true, long });
        }
    }
}
