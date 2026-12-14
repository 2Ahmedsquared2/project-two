"""Small JSON jobs of host/session1.sh, standard library only.

cut    write blocks, diffs, statuses and block times of exactly H0 < h <= H1
dexs   print the dex names of a saved perpDexs answer, one per line
books  print coins (perps plus spot pairs) times check snapshots
"""

import argparse
import json
import re
import sys
from collections.abc import Iterator
from pathlib import Path

NUMBER = re.compile(rb'"block_number":\s*(\d+)')
HEIGHT = re.compile(rb'"height":\s*(\d+)')
TIME = re.compile(rb'"block_time":\s*"([^"]+)"')
BLOCK = re.compile(rb'"abci_block":\s*\{"time":\s*"([^"]+)"')
DEX = re.compile(r"[A-Za-z0-9_-]+")


class Refused(Exception):
    """The window cannot be cut exactly."""


def millis(text: bytes) -> bytes:
    """A block time cut to milliseconds: the tools compare blocks and diffs at that."""
    head, _, frac = text.partition(b".")
    return head + b"." + frac[:3].ljust(3, b"0")


def lines(names: Path) -> Iterator[bytes]:
    """Complete lines of the files named in a list; native may have been cut off in one."""
    for name in names.read_text().splitlines():
        with open(name, "rb") as f:
            for line in f:
                if line.rstrip().endswith(b"}"):
                    yield line.rstrip() + b"\n"


def by_height(names: Path, key: re.Pattern[bytes], h0: int, h1: int) -> dict[int, bytes]:
    out: dict[int, bytes] = {}
    for line in lines(names):
        m = key.search(line)
        if m and h0 < (h := int(m[1])) <= h1:
            if h in out:
                raise Refused(f"{names.name}: height {h} is there twice")
            out[h] = line
    return out


def cut(h0: int, h1: int, lists: Path, out: Path) -> str:
    diffs = by_height(lists / "diffs.list", NUMBER, h0, h1)
    gone = [h for h in range(h0 + 1, h1 + 1) if h not in diffs]
    if gone or h1 <= h0:
        raise Refused(f"diffs: {len(gone)} heights missing in {h0 + 1}..{h1}, first {gone[:1]}")
    # A replica_cmds line has no height: its block time, the same as in the diffs, gives it.
    height_at: dict[bytes, int] = {}
    for h, line in diffs.items():
        m = TIME.search(line)
        if not m:
            raise Refused(f"diffs: height {h} has no block_time")
        height_at[millis(m[1])] = h
    blocks: dict[int, bytes] = {}
    for line in lines(lists / "blocks.list"):
        m = BLOCK.search(line)
        at = height_at.get(millis(m[1])) if m else None
        if at is not None:
            if at in blocks:
                raise Refused(f"blocks: height {at} is there twice")
            blocks[at] = line
    gone = [h for h in diffs if h not in blocks]
    if gone:
        raise Refused(f"blocks: {len(gone)} heights missing, first {min(gone)}")
    parts = {
        "diffs": diffs,
        "statuses": by_height(lists / "statuses.list", NUMBER, h0, h1),
        "times": by_height(lists / "times.list", HEIGHT, h0, h1),
        "blocks": blocks,
    }
    for name, part in parts.items():
        (out / f"{name}.jsonl").write_bytes(b"".join(part[h] for h in sorted(part)))
    return f"{len(blocks)} blocks, heights {h0 + 1} to {h1}; {len(parts['times'])} block times"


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
