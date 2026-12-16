"""Writes the sample of commands the publication probe publishes, as the trading server commits them.

A log line is `{"entry":"command",` and the fields of the command entry, but the command's identity in the trading
server's prefix is SHA-256 over `engine.log.command.v1` and the serialized `CommandEntry` alone, without that
envelope (`crates/node/src/log/commitment.rs`, `digest_of`; `crates/node/src/log/encoded.rs` builds the line around
the same bytes). This keeps the `count` consecutive command lines of a segment from `first seq` on, each without the
envelope, one to a line, so the probe and its check hash the bytes the engine does. A segment is the node's own, whose
seal is spelt as its writer spells it, which is what the identity commits to.

Usage: python -I fetch/log_sample.py <segment file> <first seq> <count> <out .jsonl.gz>
"""

import gzip
import json
import sys
from pathlib import Path

ENVELOPE = b'{"entry":"command",'


def canonical(line: bytes) -> bytes:
    """A command line's `CommandEntry` bytes: the line without its newline and its envelope."""
    line = line.rstrip(b"\n")
    if not line.startswith(ENVELOPE):
        raise ValueError(f"not a command line: {line[:40]!r}")
    return b"{" + line[len(ENVELOPE):]


def sample(segment: Path, first_seq: int, count: int) -> list[bytes]:
    """The canonical bytes of `count` consecutive commands from `first_seq`, which the segment must hold whole."""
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
    """Writes `entries` a line each, gzipped with no stamp, so the same sample is the same bytes."""
    with out.open("wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, filename="") as fh:
        fh.write(b"".join(e + b"\n" for e in entries))


if __name__ == "__main__":
    write(sample(Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])), Path(sys.argv[4]))
