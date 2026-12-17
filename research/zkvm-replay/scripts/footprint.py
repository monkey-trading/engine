"""Prints the summed memory of the given processes in KiB: on macOS each one's physical footprint, which
counts its compressed pages as `ps -o rss` does not, and elsewhere its resident set.

    python -I scripts/footprint.py <pid> ...
"""

import ctypes
import subprocess
import sys

RUSAGE_INFO_V0 = 0
# rusage_info_v0: a 16-byte uuid, then uint64 fields, the eighth of which is ri_phys_footprint.
PHYS_FOOTPRINT_OFFSET = 16 + 7 * 8


def footprint_kib(pid):
    if sys.platform == "darwin":
        libc = ctypes.CDLL("/usr/lib/libSystem.dylib")
        info = ctypes.create_string_buffer(256)
        if libc.proc_pid_rusage(pid, RUSAGE_INFO_V0, info) != 0:
            return 0
        return int.from_bytes(info.raw[PHYS_FOOTPRINT_OFFSET:PHYS_FOOTPRINT_OFFSET + 8], "little") // 1024
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) if out else 0


def main():
    print(sum(footprint_kib(int(pid)) for pid in sys.argv[1:]))


if __name__ == "__main__":
    main()
