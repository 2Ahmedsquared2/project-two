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
    names: Path, key: re.Pattern[bytes], h0: int, h1: int, files: list[str]
) -> dict[int, Where]:
    out: dict[int, Where] = {}
    for where, line in lines(names, files):
        m = key.search(line)
        if m and h0 < (h := int(m[1])) <= h1:
            if h in out:
                raise Refused(f"{names.name}: height {h} is there twice")
            out[h] = where
    return out


def write_sorted(path: Path, part: dict[int, Where], files: list[str]) -> None:
    """The lines of `part` in height order, read back one at a time."""
    with path.open("wb") as out:
        for h in sorted(part):
            n, at, size = part[h]
            with open(files[n], "rb") as f:
                f.seek(at)
                out.write(f.read(size).rstrip() + b"\n")


def cut(h0: int, h1: int, lists: Path, out: Path) -> str:
    names: dict[str, list[str]] = {k: [] for k in ("diffs", "statuses", "times", "blocks")}
    diffs = by_height(lists / "diffs.list", NUMBER, h0, h1, names["diffs"])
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
    gone = [h for h in diffs if h not in blocks]
    if gone:
        raise Refused(f"blocks: {len(gone)} heights missing, first {min(gone)}")
    parts = {
        "diffs": diffs,
        "statuses": by_height(lists / "statuses.list", NUMBER, h0, h1, names["statuses"]),
        "times": by_height(lists / "times.list", HEIGHT, h0, h1, names["times"]),
        "blocks": blocks,
    }
    for name, part in parts.items():
        write_sorted(out / f"{name}.jsonl", part, names[name])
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
