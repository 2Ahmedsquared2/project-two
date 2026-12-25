#!/usr/bin/env python3
"""Offline: how old is a block when our node writes it?

Reads a recorded node file (node_order_statuses, node_raw_book_diffs or
anything with the same first two fields: `{"local_time":...,"block_time":...,
"block_number":N,...}`) and prints the distribution of
local_time minus block_time, one value per block (the first line of a block
wins, since streaming files repeat the block on many lines), with a bucket
per 10 minutes of block time.

local_time is the node's own clock when it wrote the line, block_time is the
chain's. The gap therefore includes clock offset between the two. With
--batch-by-block it is an upper bound on what streaming gives.

Reads the file only. Percentiles are nearest-rank, as in hl-latency.

    local_lag.py recording/node_order_statuses/hourly/20261219/8 [more files]
"""
import argparse
import calendar
import datetime
import json
import math
import re
import sys

# The two timestamps and the block number sit at the front of every line; a
# regex on the head avoids parsing the (large) events array.
_HEAD = re.compile(
    rb'^\{"local_time":"([^"]+)","block_time":"([^"]+)","block_number":(\d{1,18})(?!\d)'
)
_TS = re.compile(rb"^(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)(?:\.(\d{1,9}))?Z?$")
BUCKET_NS = 600 * 1_000_000_000


def parse_iso_ns(text):
    """ISO time without zone (UTC) to integer nanoseconds since the epoch; None
    if it is not one, or not a date that exists."""
    m = _TS.match(text)
    if not m:
        return None
    try:
        t = datetime.datetime(*(int(x) for x in m.groups()[:6]))
    except ValueError:
        return None
    frac = (m.group(7) or b"0").ljust(9, b"0")
    return calendar.timegm(t.timetuple()) * 1_000_000_000 + int(frac)


def nearest_rank(sorted_vals, p):
    if not sorted_vals:
        return None
    k = max(1, math.ceil(p / 100 * len(sorted_vals)))
    return sorted_vals[k - 1]


def _dist(vals):
    vals = sorted(vals)
    return {
        "n": len(vals),
        "min_ns": vals[0] if vals else None,
        "p50_ns": nearest_rank(vals, 50),
        "p90_ns": nearest_rank(vals, 90),
        "p99_ns": nearest_rank(vals, 99),
        "max_ns": vals[-1] if vals else None,
    }


def summarize(lines):
    seen = set()
    lags = []
    buckets = {}
    dup = bad = 0
    for raw in lines:
        raw = raw.rstrip(b"\r\n")
        if not raw:
            continue
        m = _HEAD.match(raw)
        local = block = None
        if m:
            local, block = parse_iso_ns(m.group(1)), parse_iso_ns(m.group(2))
        if local is None or block is None:
            bad += 1
            continue
        number = int(m.group(3))
        if number in seen:
            dup += 1
            continue
        seen.add(number)
        lag = local - block
        lags.append(lag)
        buckets.setdefault(block // BUCKET_NS, []).append(lag)
    out = _dist(lags)
    out["blocks"] = out.pop("n")
    out["duplicate_blocks"] = dup
    out["bad_lines"] = bad
    out["buckets"] = []
    for b in sorted(buckets):
        d = _dist(buckets[b])
        d["bucket_utc"] = _fmt_bucket(b * BUCKET_NS)
        out["buckets"].append(d)
    return out


def _fmt_bucket(ns):
    import time

    return time.strftime("%Y-%m-%dT%H:%M", time.gmtime(ns // 1_000_000_000))


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("files", nargs="+")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)

    def all_lines():
        for p in a.files:
            with open(p, "rb") as f:
                yield from f

    r = summarize(all_lines())
    if a.json:
        print(json.dumps(r, sort_keys=True))
        return 0
    ms = lambda v: "-" if v is None else "%.1f" % (v / 1e6)  # noqa: E731
    print("local_time - block_time, ms (n=%d blocks, %d duplicate, %d bad lines)"
          % (r["blocks"], r["duplicate_blocks"], r["bad_lines"]))
    print("min %s  p50 %s  p90 %s  p99 %s  max %s"
          % tuple(ms(r[k]) for k in ("min_ns", "p50_ns", "p90_ns", "p99_ns", "max_ns")))
    for b in r["buckets"]:
        print("%s  n=%-7d p50 %s  p90 %s  p99 %s  max %s"
              % ((b["bucket_utc"], b["n"]) + tuple(ms(b[k]) for k in ("p50_ns", "p90_ns", "p99_ns", "max_ns"))))
    return 0


if __name__ == "__main__":
    sys.exit(main())
