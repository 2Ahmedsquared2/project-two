"""Small JSON jobs of host/session1.sh, standard library only.

base   print the state file a replay of the recording starts from
cut    write blocks, diffs, statuses and block times of exactly H0 < h <= H1
dexs   print the dex names of a saved perpDexs answer, one per line
check  list what a recording holds and what is missing, one line per item
books  print coins (perps plus spot pairs) times check snapshots
s3sum  print the size of a file and the SHA256 that S3 shows for its upload
stamp  print the size of a file, its time of change in ns and how many seconds ago that was
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import re
import sys
import time
from collections.abc import Callable, Collection, Iterator
from dataclasses import dataclass, field
from functools import cache
from pathlib import Path

NUMBER = re.compile(rb'"block_number":\s*(\d+)')
HEIGHT = re.compile(rb'"height":\s*(\d+)')
TIME = re.compile(rb'"block_time":\s*"([^"]+)"')
BLOCK = re.compile(rb'"abci_block":\s*\{"time":\s*"([^"]+)"')
WRITTEN = re.compile(rb'"local_time":\s*"[^"]*",?\s*')  # when native wrote the line, not what is in the block
DEX = re.compile(r"[A-Za-z0-9_-]+")
STATE = ("diffs", "blocks")  # two records of a height are equal when these are; the rest cannot refuse a window
TWICE = "measured twice, left out of native's speed figures"
EDGE = 1000  # a file of events may have no line for a height: its first and last may be this far inside
STATE_AGE = 20_000  # native writes a state every 10,000 blocks
USER_ANSWERS = (
    "clearinghouseState",
    "spotClearinghouseState",
    "userAbstraction",
    "userRateLimit",
    "userFees",
)


class Refused(Exception):
    """The window cannot be cut exactly."""


class Differs(Refused):
    """A block or its diffs were written twice and the two are not the same."""


def millis(text: bytes) -> bytes:
    """A block time cut to milliseconds: the tools compare blocks and diffs at that."""
    head, _, frac = text.partition(b".")
    return head + b"." + frac[:3].ljust(3, b"0")


Where = tuple[int, int, int]  # (file number, offset, length) of one line


def lines(names: Path, files: list[str]) -> Iterator[tuple[Where, bytes]]:
    """Complete lines of the files named in a list, with where each is; native may have been cut off in one.

    The window can be 20,000 blocks of some hundred kilobytes: nothing but one line and
    these positions is held at a time (the file names are appended to `files`).
    """
    for name in names.read_text().splitlines():
        files.append(name)
        with open(name, "rb") as f:
            at = 0
            for line in f:
                here = at
                at += len(line)
                if line.rstrip().endswith(b"}"):
                    yield (len(files) - 1, here, len(line)), line.rstrip() + b"\n"


@dataclass
class Seen:
    """The heights of the window in one kind of file. A restarted native may write some again."""

    first: dict[int, Where] = field(default_factory=dict)  # the line written first
    same: set[int] = field(default_factory=set)  # written again, equal but for local_time
    differ: set[int] = field(default_factory=set)  # written again with other content
    late: set[int] = field(default_factory=set)  # first seen after a larger height

    def twice(self) -> set[int]:
        return self.same | self.differ


def line_at(where: Where, files: list[str]) -> bytes:
    n, at, size = where
    with open(files[n], "rb") as f:
        f.seek(at)
        return f.read(size).rstrip() + b"\n"


def collect(names: Path, height: Callable[[bytes], int | None], files: list[str]) -> Seen:
    """Reads every file to its end: a height written again comes after the end of the window."""
    seen, top = Seen(), 0
    for where, line in lines(names, files):
        h = height(line)
        if h is None:
            continue
        if h not in seen.first:
            if h < top:
                seen.late.add(h)
            top = max(top, h)
            seen.first[h] = where
        elif WRITTEN.sub(b"", line, count=1) == WRITTEN.sub(b"", line_at(seen.first[h], files), count=1):
            seen.same.add(h)
        else:
            seen.differ.add(h)
    return seen


def by_height(names: Path, key: re.Pattern[bytes], h0: int, h1: int, files: list[str]) -> Seen:
    def height(line: bytes) -> int | None:
        m = key.search(line)
        return h if m and h0 < (h := int(m[1])) <= h1 else None

    return collect(names, height, files)


def blocks_of(diffs: Seen, diff_files: list[str], names: Path, files: list[str]) -> Seen:
    """A replica_cmds line has no height: its block time, the same as in the diffs, gives it."""
    height_at: dict[bytes, int] = {}
    for h, where in diffs.first.items():
        m = TIME.search(line_at(where, diff_files))
        if not m:
            raise Refused(f"diffs: height {h} has no block_time")
        height_at[millis(m[1])] = h

    def height(line: bytes) -> int | None:
        m = BLOCK.search(line)
        return height_at.get(millis(m[1])) if m else None

    return collect(names, height, files)


def ranges(heights: Collection[int]) -> str:
    """Every height, runs as FIRST-LAST."""
    runs: list[list[int]] = []
    for h in sorted(heights):
        if runs and h == runs[-1][1] + 1:
            runs[-1][1] = h
        else:
            runs.append([h, h])
    return ", ".join(str(a) if a == b else f"{a}-{b}" for a, b in runs)


def judge(name: str, seen: Seen, h0: int, h1: int, every: bool = True) -> str:
    """What is off, each with its heights. Refused when the window cannot be taken from these files.

    A restarted native measures a height again, so another time is expected and is no difference.
    """
    state, times = name in STATE, name == "times"
    gone = [h for h in range(h0 + 1, h1 + 1) if h not in seen.first]
    parts = [f"{len(seen.first)} of {h1 - h0} heights"]
    for title, heights in (
        ("MISSING" if every else "no line for", gone),
        ("WRITTEN TWICE, DIFFERENT, both kept", seen.differ if state else ()),
        ("written twice, different, the first taken", () if state or times else seen.differ),
        ("written twice, equal, taken once", () if times else seen.same - seen.differ),
        (TWICE, seen.twice() if times else ()),
        ("out of order", seen.late),
    ):
        if heights:
            parts.append(f"{title}: {ranges(heights)}")
    text = "; ".join(parts)
    if state and seen.differ:
        raise Differs(text)
    if h1 <= h0 or not seen.first or (every and gone):
        raise Refused(text)
    return text


def write_sorted(path: Path, seen: Seen, files: list[str], heights: Collection[int]) -> None:
    """The lines of these heights in order, each height once, read back one at a time."""
    with path.open("wb") as out:
        for h in sorted(heights):
            out.write(line_at(seen.first[h], files))


def cut(h0: int, h1: int, lists: Path, out: Path) -> str:
    """Write the window to `out`, each height once, as it was written first.

    A height recorded twice, in any of the files, has no native sample: p2-node leaves a height without a
    line in times.jsonl out of both columns (docs/bench/METHOD.md). Its first time is in measured-twice.jsonl.
    """
    names: dict[str, list[str]] = {k: [] for k in ("diffs", "statuses", "times", "blocks")}
    parts = {
        "diffs": by_height(lists / "diffs.list", NUMBER, h0, h1, names["diffs"]),
        "statuses": by_height(lists / "statuses.list", NUMBER, h0, h1, names["statuses"]),
        "times": by_height(lists / "times.list", HEIGHT, h0, h1, names["times"]),
    }
    parts["blocks"] = blocks_of(parts["diffs"], names["diffs"], lists / "blocks.list", names["blocks"])
    said = [f"{len(parts['blocks'].first)} blocks, heights {h0 + 1} to {h1}"]
    for name, seen in parts.items():
        every = name in STATE
        if not every and not seen.first:
            said.append(f"{name}: none")
            continue
        try:
            said.append(f"{name}: {judge(name, seen, h0, h1, every)}")
        except Refused as e:
            raise Refused(f"{name}: {e}") from e
    twice = set().union(*(seen.twice() for seen in parts.values()))
    if twice:
        said.append(f"{TWICE}: {ranges(twice)}")
    times = parts.pop("times")
    for name, seen in parts.items():
        write_sorted(out / f"{name}.jsonl", seen, names[name], seen.first)
    write_sorted(out / "times.jsonl", times, names["times"], times.first.keys() - twice)
    write_sorted(out / "measured-twice.jsonl", times, names["times"], times.first.keys() & twice)
    return "\n".join(said)


def base_state(session: Path) -> tuple[int, Path]:
    """The state a replay starts from: the newest at or before the first snapshot, without one the oldest."""
    found = {int(m[1]): f for f in (session / "abci").iterdir() if (m := re.fullmatch(r"(\d+)(\.rmp)?", f.name))}
    start = session / "l4/START"
    if start.exists():
        h0 = int(start.read_text())
        found = {h: f for h, f in found.items() if h0 - STATE_AGE <= h <= h0}
        if not found:
            raise Refused(f"no state file at or before height {h0}")
        return max(found.items())
    if not found:
        raise Refused("no state file")
    return min(found.items())


def check(session: Path, lists: Path, want: int, most: int, tell: Callable[[str], None]) -> tuple[list[str], int]:
    """What a recording holds, item by item, and how many of the items a later task needs are missing.

    The items: what `session1.sh replay` reads, and section 8 of docs/ACCOUNT_STATE_DESIGN.md.
    """
    rows: list[str] = []

    def row(text: str) -> None:  # told at once: a check that is cut off still says how far it came
        rows.append(text)
        tell(text)

    missing = {"must": 0, "should": 0}
    differ = 0

    def item(level: str, name: str, look: Callable[[], str]) -> None:
        nonlocal differ
        try:
            state, detail = "ok", look()
        except Differs as e:
            state, detail = "DIFFERS", str(e)
            missing[level] += 1
            differ += 1
        except (Refused, OSError, ValueError, KeyError, TypeError, IndexError, AttributeError) as e:
            state, detail = "MISSING", str(e) or type(e).__name__
            missing[level] += 1
        row(f"{state:8}{level:7}{name}: {detail}")

    def pair() -> tuple[int, int]:
        h0, h1 = (session / "l4/PAIR").read_text().split()
        return int(h0), int(h1)

    def full(path: Path) -> str:
        if path.stat().st_size == 0:
            raise Refused(f"{path.name} is empty")
        return f"{path.name}, {path.stat().st_size} bytes"

    def load(name: str, *keys: str) -> str:
        answer = json.loads((session / name).read_text())
        if gone := [k for k in keys if k not in answer]:
            raise Refused(f"{name} has no {', '.join(gone)}")
        if not isinstance(answer, (dict, list)):
            raise Refused(f"{name} holds {answer!r}")
        return name

    def per_dex(name: str, *keys: str) -> str:
        names = [name, *(f"{name}-{d}" for d in dexs(session / "info-perpDexs.json"))]
        return ", ".join(load(f"info-{n}.json", *keys) for n in names)

    def pair_files() -> str:
        h0, h1 = pair()
        return f"{full(session / f'l4/start-{h0}.json')}; {full(session / f'l4/second-{h1}.json')}"

    def length() -> str:
        h0, h1 = pair()
        if h1 - h0 < want:
            raise Refused(f"{h1 - h0} blocks, wanted {want}")
        return f"{h1 - h0} blocks"

    def not_over() -> str:
        h0, h1 = pair()
        if h1 - h0 > most:
            raise Refused(f"{h1 - h0} blocks, the replay refuses over {most}")
        return f"{h1 - h0} blocks"

    diff_files: list[str] = []

    @cache
    def diffs() -> Seen:
        return by_height(lists / "diffs.list", NUMBER, first(), pair()[1], diff_files)

    @cache
    def blocks() -> Seen:
        return blocks_of(diffs(), diff_files, lists / "blocks.list", [])

    def first() -> int:  # the state's height; without a state the window is still looked at
        try:
            return min(base_state(session)[0], pair()[0])
        except (Refused, OSError):
            return pair()[0]

    def window(name: str, seen: Seen, before: bool = False) -> str:
        h0, h1 = pair()
        if before:
            h0, h1 = base_state(session)[0], h0
            if h0 == h1:
                return f"none needed, the state is at height {h0}"
        kept = {h: w for h, w in seen.first.items() if h0 < h <= h1}
        return judge(name, Seen(kept, *({h for h in s if h in kept} for s in (seen.same, seen.differ, seen.late))), h0, h1)

    def times() -> str:
        files: list[str] = []
        seen = by_height(lists / "times.list", HEIGHT, *pair(), files)
        for where in seen.first.values():
            float(json.loads(line_at(where, files))["apply_duration"])
        return judge("times", seen, *pair())

    def events(name: str) -> str:
        h0, h1 = pair()
        seen = by_height(lists / f"{name}.list", NUMBER, h0, h1, [])
        text = judge(name, seen, h0, h1, False)
        if min(seen.first) > h0 + EDGE or (name != "misc" and max(seen.first) <= h1 - EDGE):
            raise Refused(f"only heights {min(seen.first)}..{max(seen.first)} of {h0 + 1}..{h1}; {text}")
        return text

    def state(before: bool) -> str:
        if before:
            return full(base_state(session)[1])
        h0 = int((session / "l4/START").read_text())
        found = {
            int(m[1]): f for f in (session / "abci").iterdir() if (m := re.fullmatch(r"(\d+)(\.rmp)?", f.name))
        }
        heights = [h for h in found if h > h0]
        if not heights:
            raise Refused(f"no state file after height {h0}")
        return full(found[min(heights)])

    def triggers() -> str:
        return full(max((session / "l4").glob("triggers-*.json"), default=session / "l4/triggers"))

    def users() -> str:
        counts = []
        for kind in USER_ANSWERS:
            text = (session / f"users-{kind}.jsonl").read_text()
            n = sum(json.loads(line)["answer"] is not None for line in text.splitlines())
            if n == 0:
                raise Refused(f"no answer to {kind}")
            counts.append(f"{kind} {n}")
        return ", ".join(counts)

    item("must", "snapshots at both ends of the window", pair_files)
    item("should", "window length", length)
    item("must", "window not over the replay's limit", not_over)
    item("must", "diffs of every height of the window", lambda: window("diffs", diffs()))
    item("must", "blocks of every height of the window", lambda: window("blocks", blocks()))
    item("must", "diffs from the state file to the window", lambda: window("diffs", diffs(), True))
    item("must", "blocks from the state file to the window", lambda: window("blocks", blocks(), True))
    item("must", "native's block times (node_fast_block_times)", times)
    item("must", "order statuses", lambda: events("statuses"))
    item("must", "fills", lambda: events("fills"))
    item("should", "misc events", lambda: events("misc"))
    item("must", "state file at or before the window start", lambda: state(True))
    item("must", "state file after the window start", lambda: state(False))
    item("must", "perpDexs", lambda: load("info-perpDexs.json"))
    item("must", "meta of every dex", lambda: per_dex("meta", "universe", "marginTables"))
    item("must", "spotMeta", lambda: load("info-spotMeta.json", "universe", "tokens"))
    item("must", "meta.json for the converter", lambda: load("meta.json", "meta", "spotMeta"))
    item("must", "hash of native", lambda: full(session / "binary-hash.txt"))
    item("must", "flags of native", lambda: full(session / "flags-A.txt"))
    item("should", "native's binary (reads the state files)", lambda: full(session / "hl-node.bin"))
    item("should", "snapshot with trigger orders", triggers)
    item("should", "metaAndAssetCtxs of every dex", lambda: per_dex("metaAndAssetCtxs"))
    item("should", "perpsAtOpenInterestCap of every dex", lambda: per_dex("perpsAtOpenInterestCap"))
    item("should", "answers for users of the window", users)
    word = "INCOMPLETE" if missing["must"] else "COMPLETE"
    row(
        f"RECORDING {word}: missing {missing['must']} must-have and {missing['should']} should-have items"
        + (f"; {differ} with heights written twice and DIFFERENT, look at them before a replay" if differ else "")
    )
    return rows, missing["must"]


def dexs(path: Path) -> list[str]:
    names = [d["name"] for d in json.loads(path.read_text()) if d]
    for name in names:
        if not DEX.fullmatch(name):
            raise Refused(f"dex name {name!r} is not safe in a file name")
    return names


def books(meta: Path, spot: Path, checks: int) -> int:
    return checks * sum(len(json.loads(p.read_text())["universe"]) for p in (meta, spot))


def s3sum(path: Path) -> str:
    """What S3 holds for a file the aws command sent: a file of 8 MiB or more goes in parts (multipart_chunksize
    of the AWS config, 64MB there), and its checksum is the SHA256 of the parts' SHA256s, then -NUMBER OF PARTS."""
    size = path.stat().st_size
    if size < 8 << 20:
        return f"{size} bytes, SHA256 {base64.b64encode(hashlib.sha256(path.read_bytes()).digest()).decode()}"
    parts = []
    with path.open("rb") as f:
        while part := f.read(64 << 20):
            parts.append(hashlib.sha256(part).digest())
    whole = base64.b64encode(hashlib.sha256(b"".join(parts)).digest()).decode()
    return f"{size} bytes, SHA256 {whole}-{len(parts)}"


def stamp(path: Path) -> str:
    """Two of these around a copy show whether the file changed while it was read."""
    s = path.stat()
    return f"{s.st_size} {s.st_mtime_ns} {(time.time_ns() - s.st_mtime_ns) // 10**9}"


def main() -> int:
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="job", required=True)
    c = sub.add_parser("cut")
    c.add_argument("--h0", type=int, required=True)
    c.add_argument("--h1", type=int, required=True)
    c.add_argument("--lists", type=Path, required=True)
    c.add_argument("--out", type=Path, required=True)
    k = sub.add_parser("check")
    k.add_argument("--session", type=Path, required=True)
    k.add_argument("--lists", type=Path, required=True)
    k.add_argument("--want", type=int, required=True)
    k.add_argument("--most", type=int, required=True)
    s = sub.add_parser("base")
    s.add_argument("session", type=Path)
    d = sub.add_parser("dexs")
    d.add_argument("perp_dexs", type=Path)
    b = sub.add_parser("books")
    b.add_argument("meta", type=Path)
    b.add_argument("spot_meta", type=Path)
    b.add_argument("checks", type=int)
    u = sub.add_parser("s3sum")
    u.add_argument("file", type=Path)
    t = sub.add_parser("stamp")
    t.add_argument("file", type=Path)
    a = p.parse_args()
    try:
        if a.job == "cut":
            print(cut(a.h0, a.h1, a.lists, a.out))
        elif a.job == "check":
            _, gone = check(a.session, a.lists, a.want, a.most, lambda row: print(row, flush=True))
            return 1 if gone else 0
        elif a.job == "base":
            print(base_state(a.session)[1])
        elif a.job == "s3sum":
            print(s3sum(a.file))
        elif a.job == "stamp":
            print(stamp(a.file))
        elif a.job == "dexs":
            print("\n".join(dexs(a.perp_dexs)))
        else:
            print(books(a.meta, a.spot_meta, a.checks))
    except (Refused, OSError, ValueError, KeyError, TypeError) as e:
        print(f"refused: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
