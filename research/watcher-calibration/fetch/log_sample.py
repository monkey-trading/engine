"""Writes the sample of commands that the publication probe publishes, in the form in which the trading server commits
them.

A log line is `{"entry":"command",` followed by the fields of the command entry. A command's identity in the trading
server's prefix differs from the line. For a command without a v2 seal, the identity is SHA-256 over
`engine.log.command.v1` and the serialized `CommandEntry` alone, without that envelope
(`crates/node/src/log/commitment.rs`, `command_digest`). `crates/node/src/log/encoded.rs` builds the line around the
same bytes. The script does not compute the identity of a command with a v2 seal, which is hashed in chunks under
`engine.log.command.v2`.

The publication probe must hash the bytes that the engine hashes for a command's identity, and the log line carries an
envelope that the identity does not cover. The script selects `count` consecutive command lines of a segment, starting
at `first seq`. It writes each line without the envelope, one to a line, so that the probe and its check hash the same
bytes as the engine. The segment must be the node's own. The identity commits to the seal as its writer wrote it.

Usage: python -I fetch/log_sample.py <segment file> <first seq> <count> <out .jsonl.gz>

The script does not hash the commands. `chain/measure.py` hashes them for the probe's check, and
`crates/node/src/log/commitment.rs` hashes them in the engine.
"""

import gzip
import json
import sys
from pathlib import Path

ENVELOPE = b'{"entry":"command",'


def canonical(line: bytes) -> bytes:
    """Returns a command line's `CommandEntry` bytes, which are the line without its trailing newline and its envelope.

    Raises ValueError for a line that does not start with the envelope.
    """
    line = line.rstrip(b"\n")
    if not line.startswith(ENVELOPE):
        raise ValueError(f"not a command line: {line[:40]!r}")
    return b"{" + line[len(ENVELOPE):]


def sample(segment: Path, first_seq: int, count: int) -> list[bytes]:
    """Returns the canonical bytes of `count` consecutive commands from `first_seq`, which the segment must hold whole.

    Raises ValueError when a sequence number is missing, or when the segment holds fewer than `count` commands from
    `first_seq`.
    """
    out = []
    with segment.open("rb") as fh:
        for line in fh:
            if not line.startswith(ENVELOPE):
                continue
            seq = json.loads(line)["seq"]
            if seq < first_seq:
                continue
            if seq != first_seq + len(out):
                raise ValueError(f"{segment}: seq {first_seq + len(out)} is missing")
            out.append(canonical(line))
            if len(out) == count:
                return out
    raise ValueError(f"{segment}: holds {len(out)} commands from seq {first_seq}, not {count}")


def write(entries: list[bytes], out: Path):
    """Writes `entries` to `out`, one to a line, compressed with gzip.

    The archive has a zero modification time and no file name, so the same sample always gives the same bytes.
    """
    with out.open("wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, filename="") as fh:
        fh.write(b"".join(e + b"\n" for e in entries))


if __name__ == "__main__":
    write(sample(Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])), Path(sys.argv[4]))
