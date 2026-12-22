#!/usr/bin/env python3
"""Follow a node data file and stamp every line with the time we read it.

Output, one line per input line, tab separated:

    <monotonic_ns> <wall_ns> <the input line, byte for byte>

The stamp is taken right after read() returns, before anything looks at the
bytes, so it is the arrival of the bytes in this process. A line that arrives
split across two reads carries the stamp of the read that delivered its
newline (same rule as hl-capture, docs/LATENCY_PROBE.md). The line itself is
never parsed: a torn or odd line goes through as it is.

Cheap on purpose: raw os.read, no json, one buffered write per chunk, no
fsync (the output is a measurement, a crash may lose its last second). Read
only: it opens the node's files for reading and never writes to them.

    tail_stamp.py --dir ~/hl/data/mempool_txs --out mempool.stamped
    tail_stamp.py --dir ~/hl/data/node_order_statuses/hourly --out committed.stamped

Both stamps come from the same host, so a difference of two monotonic stamps
(join_mempool.py) does not depend on any clock sync. Wall time is there to
line a stamp up with block times, and it is only as good as chrony.
"""
import argparse
import os
import re
import signal
import sys
import time

READ_SIZE = 1 << 20
_DIGITS = re.compile(r"(\d+)")


def natural_key(path):
    """Sort key where 20261219/10 is newer than 20261219/9."""
    # (0, n) for a number and (1, s) for text, so a stray name never compares int to str
    return [(0, int(p)) if p.isdigit() else (1, p) for p in _DIGITS.split(path) if p]


def ignored(name):
    """Editor leftovers and hidden files are not node data."""
    return name.startswith(".") or name.endswith(".tmp")


class LineStamper:
    """Cut a byte stream into lines and prefix each with its stamp."""

    def __init__(self, max_line_bytes):
        self.max = max_line_bytes
        self.carry = b""
        self.dropping = False  # inside an oversized line, skipping to its newline
        self.oversized = 0
        self.torn = 0  # partial lines dropped at a file switch or truncation
        self.lines = 0

    def reset(self):
        """The stream changed under us: a pending partial line will never finish."""
        if self.carry or self.dropping:
            self.torn += 1
        self.carry = b""
        self.dropping = False

    def feed(self, chunk, mono_ns, wall_ns):
        prefix = b"%d\t%d\t" % (mono_ns, wall_ns)
        parts = chunk.split(b"\n")
        out = []
        for i, part in enumerate(parts):
            last = i == len(parts) - 1
            if self.dropping:
                if not last:
                    self.dropping = False
                continue
            line = self.carry + part
            if last:
                if len(line) > self.max:
                    self.oversized += 1
                    self.dropping = True
                    self.carry = b""
                else:
                    self.carry = line
                continue
            self.carry = b""
            if len(line) > self.max:
                self.oversized += 1
            elif line:
                out.append(prefix + line + b"\n")
                self.lines += 1
        return b"".join(out)


def newest_file(root, skipped=None):
    """Newest numeric-named file under root.

    Only a file whose name, and every directory between it and root, is all
    digits is a candidate (hourly/{date}/{hour}, mempool_txs/{date}). Any other
    name would sort above the real data, so it is left out and, when `skipped`
    is a set, recorded there.
    """
    best = None
    for base, dirs, files in os.walk(root):
        if skipped is not None:
            skipped.update(os.path.join(base, d) for d in dirs if not d.isdigit() and not ignored(d))
        dirs[:] = [d for d in dirs if d.isdigit()]
        for name in files:
            if ignored(name):
                continue
            full = os.path.join(base, name)
            if not name.isdigit():
                if skipped is not None:
                    skipped.add(full)
                continue
            key = natural_key(os.path.relpath(full, root))
            if best is None or key > best[0]:
                best = (key, full)
    return best[1] if best else None


def check_out(file, dir, out):
    """Return a refusal message when --out could be read back as input, else None.

    Appending to the file being followed makes the tail read its own output;
    an output under --dir can become the newest file and be followed instead
    of the node's data.
    """
    real_out = os.path.realpath(out)
    if file:
        if real_out == os.path.realpath(file):
            return "--out is the same path as --file"
        if os.path.exists(out) and os.path.exists(file) and os.path.samefile(out, file):
            return "--out is the same file as --file"
    if dir:
        real_dir = os.path.realpath(dir)
        if os.path.commonpath([real_out, real_dir]) == real_dir:
            return "--out lies under --dir"
        # the same directory under another spelling (case-insensitive
        # filesystem, bind mount): the text test above cannot see it
        parent = os.path.dirname(real_out)
        while True:
            try:
                if os.path.exists(parent) and os.path.samefile(parent, real_dir):
                    return "--out lies under --dir (same directory by another name)"
            except OSError:
                pass
            up = os.path.dirname(parent)
            if up == parent:
                break
            parent = up
        if os.path.exists(out):
            for base, _dirs, files in os.walk(dir):
                for name in files:
                    try:
                        if os.path.samefile(out, os.path.join(base, name)):
                            return "--out is the same file as one under --dir"
                    except OSError:
                        continue  # removed during the walk, or a dangling link
    return None


def run(file, dir, out, from_start, duration_s, poll_us, rescan_ms, max_line_bytes, flush_ms):
    stop = {"flag": False}

    def on_signal(_signum, _frame):
        stop["flag"] = True

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    stamper = LineStamper(max_line_bytes)
    sink = open(out, "ab", buffering=1 << 16)
    deadline = time.monotonic() + duration_s if duration_s else None
    sleep_s = poll_us / 1e6
    rescan_s = rescan_ms / 1e3
    flush_s = flush_ms / 1e3
    stats = {"files": 0, "bytes": 0, "truncations": 0}

    fd = None
    pos = 0
    path = None
    next_rescan = 0.0
    next_flush = time.monotonic() + flush_s
    # Only a file that already exists at start is read from its end; one that
    # appears later is new, and its first line is wanted.
    skipped = set()  # names under --dir that are not all digits, never followed
    skip_existing = not from_start and (newest_file(dir, skipped) if dir else file and os.path.exists(file))

    def open_file(p, at_end):
        nonlocal fd, pos, path
        if fd is not None:
            os.close(fd)
        fd = os.open(p, os.O_RDONLY)
        stamper.reset()
        path = p
        pos = os.lseek(fd, 0, os.SEEK_END) if at_end else 0
        stats["files"] += 1

    def drain():
        """Read until EOF; returns True if anything came back."""
        nonlocal pos
        got = False
        while True:
            chunk = os.read(fd, READ_SIZE)
            mono = time.monotonic_ns()
            wall = time.time_ns()
            if not chunk:
                return got
            got = True
            pos += len(chunk)
            stats["bytes"] += len(chunk)
            data = stamper.feed(chunk, mono, wall)
            if data:
                sink.write(data)

    try:
        while not stop["flag"]:
            now = time.monotonic()
            if deadline is not None and now >= deadline:
                break
            if dir and now >= next_rescan:
                next_rescan = now + rescan_s
                newest = newest_file(dir, skipped)
                if newest and newest != path:
                    if fd is not None:
                        drain()  # nothing already written to the old file is lost
                    open_file(newest, at_end=bool(skip_existing))
                    skip_existing = False
            elif file and fd is None:
                if os.path.exists(file):
                    open_file(file, at_end=bool(skip_existing))
                    skip_existing = False
            if fd is not None:
                if os.fstat(fd).st_size < pos:  # truncated in place
                    pos = os.lseek(fd, 0, os.SEEK_SET)
                    stamper.reset()
                    stats["truncations"] += 1
                got = drain()
            else:
                got = False
            if now >= next_flush:
                sink.flush()
                next_flush = now + flush_s
            if not got and sleep_s > 0:
                time.sleep(sleep_s)
        if fd is not None:
            drain()
    finally:
        sink.flush()
        sink.close()
    stats.update(skipped_names=len(skipped), lines=stamper.lines, oversized_lines=stamper.oversized, torn_lines=stamper.torn)
    return stats


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--file", help="one file to follow")
    src.add_argument("--dir", help="follow the newest file under this directory (numeric order)")
    ap.add_argument("--out", required=True, help="stamped lines are appended here")
    ap.add_argument("--from-start", action="store_true",
                    help="read the file that exists at start from byte 0 (default: from its end)")
    ap.add_argument("--duration-s", type=float, default=0, help="stop after this long (0: until a signal)")
    ap.add_argument("--poll-us", type=int, default=500, help="sleep between empty reads; 0 busy-polls")
    ap.add_argument("--rescan-ms", type=int, default=100, help="how often --dir looks for a newer file")
    ap.add_argument("--max-line-bytes", type=int, default=4 << 20, help="longer lines are dropped and counted")
    ap.add_argument("--flush-ms", type=int, default=200, help="how often the output buffer is flushed")
    a = ap.parse_args(argv)
    problem = check_out(a.file, a.dir, a.out)
    if problem:
        print("tail_stamp: refusing to start: %s (%s)" % (problem, a.out), file=sys.stderr)
        return 2
    stats = run(a.file, a.dir, a.out, a.from_start, a.duration_s, a.poll_us, a.rescan_ms,
                a.max_line_bytes, a.flush_ms)
    print(stats, file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
