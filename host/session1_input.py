"""Small JSON jobs of host/session1.sh, standard library only.

cut    write blocks, diffs, statuses and block times of exactly H0 < h <= H1
dexs   print the dex names of a saved perpDexs answer, one per line
check  list what a recording holds and what is missing, one line per item
books  print coins (perps plus spot pairs) times check snapshots
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections.abc import Callable, Iterator
from pathlib import Path

NUMBER = re.compile(rb'"block_number":\s*(\d+)')
HEIGHT = re.compile(rb'"height":\s*(\d+)')
TIME = re.compile(rb'"block_time":\s*"([^"]+)"')
BLOCK = re.compile(rb'"abci_block":\s*\{"time":\s*"([^"]+)"')
DEX = re.compile(r"[A-Za-z0-9_-]+")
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


def by_height(
    names: Path, key: re.Pattern[bytes], h0: int, h1: int, files: list[str], stop: bool = False
) -> dict[int, Where]:
    """Where each height of the window is; with `stop`, read no further than the first height past it."""
    out: dict[int, Where] = {}
    for where, line in lines(names, files):
        m = key.search(line)
        if m and h0 < (h := int(m[1])) <= h1:
            if h in out:
                raise Refused(f"{names.name}: height {h} is there twice")
            out[h] = where
        elif stop and m and h > h1:
            break
    return out


def write_sorted(path: Path, part: dict[int, Where], files: list[str]) -> None:
    """The lines of `part` in height order, read back one at a time."""
    with path.open("wb") as out:
        for h in sorted(part):
            n, at, size = part[h]
            with open(files[n], "rb") as f:
                f.seek(at)
                out.write(f.read(size).rstrip() + b"\n")


def cut(h0: int, h1: int, lists: Path, out: Path | None) -> str:
    """Write the window to `out`; with None only look whether it could be written."""
    stop = out is None
    names: dict[str, list[str]] = {k: [] for k in ("diffs", "statuses", "times", "blocks")}
    diffs = by_height(lists / "diffs.list", NUMBER, h0, h1, names["diffs"], stop)
    gone = [h for h in range(h0 + 1, h1 + 1) if h not in diffs]
    if gone or h1 <= h0:
        raise Refused(f"diffs: {len(gone)} heights missing in {h0 + 1}..{h1}, first {gone[:1]}")
    # A replica_cmds line has no height: its block time, the same as in the diffs, gives it.
    height_at: dict[bytes, int] = {}
    for h, (n, at, size) in diffs.items():
        with open(names["diffs"][n], "rb") as f:
            f.seek(at)
            line = f.read(size)
        m = TIME.search(line)
        if not m:
            raise Refused(f"diffs: height {h} has no block_time")
        height_at[millis(m[1])] = h
    blocks: dict[int, Where] = {}
    for where, line in lines(lists / "blocks.list", names["blocks"]):
        m = BLOCK.search(line)
        height = height_at.get(millis(m[1])) if m else None
        if height is not None:
            if height in blocks:
                raise Refused(f"blocks: height {height} is there twice")
            blocks[height] = where
        if stop and len(blocks) == len(diffs):
            break
    gone = [h for h in diffs if h not in blocks]
    if gone:
        raise Refused(f"blocks: {len(gone)} heights missing, first {min(gone)}")
    parts = {
        "diffs": diffs,
        "statuses": by_height(lists / "statuses.list", NUMBER, h0, h1, names["statuses"], stop),
        "times": by_height(lists / "times.list", HEIGHT, h0, h1, names["times"], stop),
        "blocks": blocks,
    }
    for name, part in parts.items():
        if out is None:
            continue
        write_sorted(out / f"{name}.jsonl", part, names[name])
    return f"{len(blocks)} blocks, heights {h0 + 1} to {h1}; {len(parts['times'])} block times"


def check(session: Path, lists: Path, want: int, most: int) -> tuple[list[str], int]:
    """What a recording holds, item by item, and how many of the items a later task needs are missing.

    The items: what `session1.sh replay` reads, and section 8 of docs/ACCOUNT_STATE_DESIGN.md.
    """
    rows: list[str] = []
    missing = {"must": 0, "should": 0}

    def item(level: str, name: str, look: Callable[[], str]) -> None:
        try:
            state, detail = "ok", look()
        except (Refused, OSError, ValueError, KeyError, TypeError, IndexError, AttributeError) as e:
            state, detail = "MISSING", str(e) or type(e).__name__
            missing[level] += 1
        rows.append(f"{state:8}{level:7}{name}: {detail}")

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
        if not want <= h1 - h0 <= most:
            raise Refused(f"{h1 - h0} blocks, wanted {want} and not over {most}")
        return f"{h1 - h0} blocks"

    def times() -> str:
        h0, h1 = pair()
        files: list[str] = []
        n = 0
        for where in by_height(lists / "times.list", HEIGHT, h0, h1, files, True).values():
            with open(files[where[0]], "rb") as f:
                f.seek(where[1])
                line = json.loads(f.read(where[2]))
            float(line["apply_duration"])
            n += 1
        if n != h1 - h0:
            raise Refused(f"{h1 - h0 - n} of {h1 - h0} heights missing")
        return f"{n} heights, each with apply_duration"

    def events(name: str) -> str:
        h0, h1 = pair()
        seen = by_height(lists / f"{name}.list", NUMBER, h0, h1, [], True)
        if not seen:
            raise Refused(f"no line in {h0 + 1}..{h1}")
        if min(seen) > h0 + EDGE or (name != "misc" and max(seen) <= h1 - EDGE):
            raise Refused(f"only heights {min(seen)}..{max(seen)} of {h0 + 1}..{h1}")
        return f"{len(seen)} heights in {min(seen)}..{max(seen)}"

    def state(before: bool) -> str:
        h0 = int((session / "l4/START").read_text())
        found = {
            int(m[1]): f for f in (session / "abci").iterdir() if (m := re.fullmatch(r"(\d+)(\.rmp)?", f.name))
        }
        heights = [h for h in found if (h0 - STATE_AGE <= h <= h0 if before else h > h0)]
        if not heights:
            raise Refused(f"no state file {'at or before' if before else 'after'} height {h0}")
        return full(found[max(heights) if before else min(heights)])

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
    item("must", "blocks and diffs of every height of the window", lambda: cut(*pair(), lists, None))
    item("must", "native's block times (node_fast_block_times)", times)
    item("must", "node_order_statuses", lambda: events("statuses"))
    item("must", "node_fills", lambda: events("fills"))
    item("should", "misc_events", lambda: events("misc"))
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
    rows.append(f"RECORDING {word}: missing {missing['must']} must-have and {missing['should']} should-have items")
    return rows, missing["must"]


def dexs(path: Path) -> list[str]:
    names = [d["name"] for d in json.loads(path.read_text()) if d]
    for name in names:
        if not DEX.fullmatch(name):
            raise Refused(f"dex name {name!r} is not safe in a file name")
    return names


def books(meta: Path, spot: Path, checks: int) -> int:
    return checks * sum(len(json.loads(p.read_text())["universe"]) for p in (meta, spot))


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
    d = sub.add_parser("dexs")
    d.add_argument("perp_dexs", type=Path)
    b = sub.add_parser("books")
    b.add_argument("meta", type=Path)
    b.add_argument("spot_meta", type=Path)
    b.add_argument("checks", type=int)
    a = p.parse_args()
    try:
        if a.job == "cut":
            print(cut(a.h0, a.h1, a.lists, a.out))
        elif a.job == "check":
            rows, gone = check(a.session, a.lists, a.want, a.most)
            print("\n".join(rows))
            return 1 if gone else 0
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
