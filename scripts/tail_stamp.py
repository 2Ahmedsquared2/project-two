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

--dir is the directory that holds the date names; with --batch-by-block the
node writes node_order_statuses_by_block/hourly instead. Warnings, the path of
each file it opens and the final counters go to stderr. Exit codes: 0 ok, 1
nothing was followed or the disk got too full, 2 refused. The options and
counters are listed in docs/LATENCY_PROBE.md.

Both stamps come from the same host, so a difference of two monotonic stamps
(join_mempool.py) does not depend on any clock sync. Wall time is there to
line a stamp up with block times, and it is only as good as chrony.
"""
import argparse
import os
import re
import shutil
import signal
import stat
import sys
import time

READ_SIZE = 1 << 20
WARN_S = 5  # between warnings while there is no file to follow
_DIGITS = re.compile(r"([0-9]+)")


def say(text):
    """One line on stderr. A dead terminal or pipe must not end the recording."""
    try:
        print("tail_stamp: %s" % text, file=sys.stderr, flush=True)
    except OSError:
        pass


def numeric(name):
    """All ASCII digits; str.isdigit alone also takes names int() cannot read."""
    return name.isascii() and name.isdigit()


def natural_key(path):
    """Sort key where 20261219/10 is newer than 20261219/9."""
    # (0, n) for a number and (1, s) for text, so a stray name never compares int to str
    return [(0, int(p)) if numeric(p) else (1, p) for p in _DIGITS.split(path) if p]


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


def numeric_files(root, skipped=None):
    """Paths of the numeric-named files under root, oldest first.

    Only a file whose name, and every directory between it and root, is all
    digits is a candidate (hourly/{date}/{hour}, mempool_txs/{date}). Any other
    name would sort above the real data, so it is left out and, when `skipped`
    is a set, recorded there, like a directory that is a link (not entered) or
    that cannot be listed.
    """
    skipped = set() if skipped is None else skipped

    def unlisted(e):
        if isinstance(e, PermissionError):
            skipped.add(e.filename)

    found = []
    for base, dirs, files in os.walk(root, onerror=unlisted):
        for name in dirs:
            full = os.path.join(base, name)
            if not ignored(name) and (not numeric(name) or os.path.islink(full)):
                skipped.add(full)
        dirs[:] = [d for d in dirs if numeric(d)]
        for name in files:
            if ignored(name):
                continue
            full = os.path.join(base, name)
            if numeric(name):
                found.append((natural_key(os.path.relpath(full, root)), full))
            else:
                skipped.add(full)
    return [full for _key, full in sorted(found)]


def newest_file(root, skipped=None):
    files = numeric_files(root, skipped)
    return files[-1] if files else None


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


def check_dir(dir):
    """Return a refusal message when --dir can never give a file, else None.

    A --dir that is missing, empty or holds an empty date is fine: mempool_txs
    may appear after the start."""
    try:
        names = sorted(n for n in os.listdir(dir) if not ignored(n))
    except FileNotFoundError:
        return None
    except OSError as e:
        return "cannot list --dir %s: %s" % (dir, e.strerror)
    if names and not any(numeric(n) for n in names):
        return "--dir must hold all-digit names (dates or hours), found only %s" % first_names(
            os.path.join(dir, n) for n in names)
    return None


def first_names(paths):
    paths = sorted(paths)
    return ", ".join(paths[:3]) + (" and %d more" % (len(paths) - 3) if len(paths) > 3 else "")


def ends_inside_a_row(out):
    """True if a killed run left --out without a final newline."""
    try:
        with open(out, "rb") as f:
            f.seek(-1, os.SEEK_END)
            return f.read(1) != b"\n"
    except OSError:  # missing or empty
        return False


def run(file, dir, out, from_start, duration_s, poll_us, rescan_ms, max_line_bytes, flush_ms, min_free_gb):
    stop = {"flag": False}

    def on_signal(_signum, _frame):
        stop["flag"] = True

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)
    if signal.getsignal(signal.SIGHUP) != signal.SIG_IGN:  # ignored under nohup: leave it so
        signal.signal(signal.SIGHUP, on_signal)

    stamper = LineStamper(max_line_bytes)
    cut = os.path.isfile(out) and ends_inside_a_row(out)
    sink = open(out, "ab", buffering=1 << 16)
    if cut:
        say("%s ended in a partial row, starting a new one" % out)
        sink.write(b"\n")
    deadline = time.monotonic() + duration_s if duration_s else None
    sleep_s = poll_us / 1e6
    rescan_s = rescan_ms / 1e3
    flush_s = flush_ms / 1e3
    stats = {"files": 0, "bytes": 0, "truncations": 0, "replaced": 0, "low_disk": 0, "own_output": 0}

    fd = None
    pos = 0
    path = None
    left = []  # (path, stat, position) of each file at the switch away from it
    unopened = set()  # numeric names that could not be opened as a regular file
    next_rescan = next_flush = next_warn = 0.0
    skipped = set()  # names under --dir that are not all digits, never followed
    # Of the files that exist at start only the newest is followed, by default
    # from its end. One that appears later is new, and its first line is wanted.
    at_start = numeric_files(dir, skipped) if dir else [file] if os.path.exists(file) else []

    def over():
        """Flush and look at the free disk when due; True once the run has to end."""
        nonlocal next_flush
        now = time.monotonic()
        if now >= next_flush:
            next_flush = now + flush_s
            sink.flush()
            if shutil.disk_usage(sink.fileno()).free < min_free_gb * 1e9:
                stats["low_disk"] = 1
                stop["flag"] = True
        return stop["flag"] or (deadline is not None and now >= deadline)

    def open_file(p, at_end=False):
        """Follow p from now on; False if that is not possible."""
        nonlocal fd, pos, path
        try:
            if not stat.S_ISREG(os.stat(p).st_mode):  # opening a FIFO would block
                raise OSError(0, "not a regular file")
            new = os.open(p, os.O_RDONLY)
        except OSError as e:  # gone again, a dangling link, not readable
            if p not in unopened:
                unopened.add(p)
                say("cannot follow %s: %s" % (p, e.strerror))
            return False
        unopened.discard(p)
        # check_out ran before --out existed and before later links were made
        if os.path.sameopenfile(new, sink.fileno()):
            os.close(new)
            say("stopping: %s is the --out file" % p)
            stats["own_output"] = 1
            stop["flag"] = True
            return False
        if fd is not None:
            left.append((path, os.fstat(fd), pos))
            os.close(fd)
        fd = new
        stamper.reset()
        path = p
        pos = os.lseek(fd, 0, os.SEEK_END) if at_end else 0
        stats["files"] += 1
        say("following %s" % p)
        return True

    def newer():
        """The files after the current one, in order: none is passed over because
        a still newer one is there. An older one was read already or not wanted."""
        files = numeric_files(dir, skipped)
        if path is None:
            return files
        at, n = natural_key(path), len(files)
        while n and natural_key(files[n - 1]) > at:
            n -= 1
        return files[n:]

    def open_next():
        """Move to the next file that can be opened; True if there was one."""
        if path is None:
            for p in reversed(at_start):
                if open_file(p, at_end=not from_start):
                    return True
                if stop["flag"]:
                    return False
        for p in newer():
            if p in at_start and path is None:
                continue
            if fd is not None:
                drain()  # nothing already written to the old file is lost
                if over():
                    return False
            if open_file(p):
                return True
            if stop["flag"]:
                return False
        return False

    def was_replaced():
        """True if the path now names another file than the one we hold open."""
        try:
            return not os.path.samestat(os.stat(path), os.fstat(fd))
        except OSError:  # removed: the open one can still be read
            return False

    def drain():
        """Read until EOF or the end of the run, but at least one chunk; returns
        True if anything came back."""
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
            if over():
                return got

    try:
        while not over():
            now = time.monotonic()
            if now >= next_rescan:
                next_rescan = now + rescan_s
                if fd is not None and was_replaced():
                    drain()
                    if not over():
                        stats["replaced"] += open_file(path)
                if dir and open_next():
                    next_rescan = 0.0  # there may be one more
            if file and fd is None and os.path.exists(file):
                open_file(file, at_end=not from_start and bool(at_start))
            if fd is None and not stop["flag"] and now >= next_warn:
                next_warn = now + WARN_S
                say("waiting: no file to follow at %s%s" % (
                    dir or file, "; not followed: " + first_names(skipped) if skipped else ""))
            if fd is not None:
                if os.fstat(fd).st_size < pos:  # truncated in place
                    pos = os.lseek(fd, 0, os.SEEK_SET)
                    stamper.reset()
                    stats["truncations"] += 1
                got = drain()
            else:
                got = False
            if not got and sleep_s > 0:
                time.sleep(sleep_s)
        if fd is not None:
            drain()  # what was written just before the end
    finally:
        sink.flush()
        sink.close()
    stats["unread_bytes"] = max(0, os.fstat(fd).st_size - pos) if fd is not None else 0
    stats["post_switch_bytes"] = 0
    for p, was, at in left:
        try:
            now_there = os.stat(p)
        except OSError:
            continue  # removed since
        if os.path.samestat(now_there, was):
            stats["post_switch_bytes"] += max(0, now_there.st_size - at)
    stats["unread_files"] = len(set(newer()) - unopened) if dir else 0
    stats["unopened_files"] = len(unopened)
    stats.update(skipped_names=len(skipped), lines=stamper.lines, oversized_lines=stamper.oversized, torn_lines=stamper.torn)
    return stats


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--file", help="one file to follow")
    src.add_argument("--dir", help="follow the newest file under this directory (numeric order); "
                     "its own entries must be the all-digit dates or hours")
    ap.add_argument("--out", required=True, help="stamped lines are appended here")
    ap.add_argument("--from-start", action="store_true",
                    help="read the file that exists at start from byte 0 (default: from its end)")
    ap.add_argument("--duration-s", type=float, default=0, help="stop after this long (0: until a signal)")
    ap.add_argument("--poll-us", type=int, default=500, help="sleep between empty reads; 0 busy-polls")
    ap.add_argument("--rescan-ms", type=int, default=100, help="how often to look for a newer or replaced file")
    ap.add_argument("--max-line-bytes", type=int, default=4 << 20, help="longer lines are dropped and counted")
    ap.add_argument("--flush-ms", type=int, default=200, help="how often the output buffer is flushed")
    ap.add_argument("--min-free-gb", type=float, default=10,
                    help="stop when the disk of --out has less free than this (looked at on each flush)")
    a = ap.parse_args(argv)
    problem = check_out(a.file, a.dir, a.out)
    problem = "%s (%s)" % (problem, a.out) if problem else a.dir and check_dir(a.dir)
    if problem:
        say("refusing to start: %s" % problem)
        return 2
    stats = run(a.file, a.dir, a.out, a.from_start, a.duration_s, a.poll_us, a.rescan_ms,
                a.max_line_bytes, a.flush_ms, a.min_free_gb)
    if stats["low_disk"]:
        say("stopped early: less than --min-free-gb %g left for %s" % (a.min_free_gb, a.out))
    if not stats["files"]:
        say("nothing was recorded: no file to follow at %s" % (a.dir or a.file))
    say(stats)
    if stats["own_output"]:
        return 2
    return 1 if stats["low_disk"] or not stats["files"] else 0


if __name__ == "__main__":
    sys.exit(main())
