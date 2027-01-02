"""Prints the summed memory of the given processes in KiB.

    python -I scripts/footprint.py <pid> ...

On macOS, the memory of a process is its physical footprint, which counts compressed pages that `ps -o rss`
leaves out. On other systems it is the resident set size that `ps -o rss=` reports. A process that cannot be
read, such as one that has exited, counts as 0.

`capped.sh` runs this script to sample memory, and `measure.py` imports `footprint_kib` from it. The script does not stop a process or
apply a limit.
"""

import ctypes
import subprocess
import sys

RUSAGE_INFO_V0 = 0
# The `rusage_info_v0` structure starts with a 16-byte uuid, followed by 64-bit fields. The eighth of those
# fields is `ri_phys_footprint`, so seven fields come before it.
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
