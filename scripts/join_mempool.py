#!/usr/bin/env python3
"""Join mempool records with the node's committed lines and print the lead.

Inputs are the files tail_stamp.py wrote (`<mono_ns> <wall_ns> <line>`):

    --mempool   stamped lines of ~/hl/data/mempool_txs/{date}
    --committed stamped lines of node_order_statuses (or any file whose events
                carry order.cloid, and optionally a transaction hash)

Both were stamped on one host, so lead = committed_mono - mempool_mono needs
no clock sync. Positive: the mempool had it first.

Join keys, in this order:
  1. client order id (cloid). A mempool record can carry several orders;
     each is its own item with the record's stamp.
  2. transaction hash, for records with no cloid (cancels, modifies by oid)
     and committed events that carry no cloid. If the record has no hash the
     signature (r, s, v) stands in for it.

A cloid used by two different transactions in the window, or by two different
oids on the committed side, cannot be joined; it is excluded and counted
(Dwellir found 0.6 % reused). Items in the first --skip-first-s of the
mempool file are skipped (the node is still catching up). A mempool item that
never reached a committed line is "never landed" only if it is older than the
last committed stamp by --grace-s; younger ones are "unresolved_at_end".

The mempool record layout is not documented by Hyperliquid (the node README
gives a path only). The extractor therefore takes cloids only from the orders an action places
(`action.orders[*].c`, and the order inside `modify` and `batchModify`), so a
cancel by cloid joins its own committed line by hash and is not mistaken for
the order. It reads a top-level `hash`, `tx_hash` or `signature`. A committed
line with no `events` list is counted as `committed_unrecognised`, so a node
run without the block-info stream shows up as that and not as lost orders. If
session 1b's raw sample differs, fix `mempool_keys`, and add the sample to the
tests.

Reads files only. It never signs or sends anything.
"""
import argparse
import hashlib
import json
import math
import sys

REPORT_KEYS = (
    "items", "reused_ids", "skipped_start", "unresolved_at_end", "unkeyed_records", "bad_rows",
    "committed_unrecognised", "matched", "matched_by_cloid", "matched_by_hash", "never_landed", "never_landed_share",
    "committed_first", "committed_first_share",
    "p10_ms", "p50_ms", "p90_ms", "p99_ms", "min_ms", "max_ms",
    "coverage_n", "coverage_share",
)


def nearest_rank(sorted_vals, p):
    if not sorted_vals:
        return None
    k = max(1, math.ceil(p / 100 * len(sorted_vals)))
    return sorted_vals[k - 1]


def _order_cloid(order, out):
    if isinstance(order, dict) and isinstance(order.get("c"), str):
        out.append(order["c"])


def _order_cloids(action, out):
    """Cloids of the orders an action places: orders[*].c, and the order of a
    modify or batchModify. Cancels and every other action carry none: they
    join their own committed line by hash."""
    if not isinstance(action, dict):
        return
    orders = action.get("orders")
    if isinstance(orders, list):
        for o in orders:
            _order_cloid(o, out)
    _order_cloid(action.get("order"), out)
    modifies = action.get("modifies")
    if isinstance(modifies, list):
        for m in modifies:
            if isinstance(m, dict):
                _order_cloid(m.get("order"), out)


def mempool_keys(line):
    """(cloids, hash_or_signature_key) of one mempool line, or None if it is not JSON."""
    try:
        rec = json.loads(line)
    except ValueError:
        return None
    if not isinstance(rec, dict):
        return None
    cloids = []
    _order_cloids(rec.get("action"), cloids)
    h = rec.get("hash") or rec.get("tx_hash")
    if not h:
        sig = rec.get("signature")
        if isinstance(sig, dict) and "r" in sig and "s" in sig:
            h = "sig:%s:%s:%s" % (sig["r"], sig["s"], sig.get("v"))
    return cloids, h


def committed_events(line):
    """Return [(cloid, oid, hash)] for the events of one committed line, or
    None when the line has no `events` list (not the layout we expect)."""
    try:
        rec = json.loads(line)
    except ValueError:
        return None
    events = rec.get("events") if isinstance(rec, dict) else None
    if not isinstance(events, list):
        return None
    out = []
    for ev in events:
        if not isinstance(ev, dict):
            continue
        order = ev.get("order") if isinstance(ev.get("order"), dict) else {}
        out.append((order.get("cloid"), order.get("oid"), ev.get("hash")))
    return out


def stamped_rows(paths, counters):
    for path in paths:
        with open(path, "rb") as f:
            for raw in f:
                parts = raw.rstrip(b"\n").split(b"\t", 2)
                if len(parts) != 3 or not parts[0].isdigit():
                    counters["bad_rows"] += 1
                    continue
                yield int(parts[0]), parts[2]


def join_files(mempool_paths, committed_paths, skip_first_s=5.0, grace_s=10.0):
    counters = {"bad_rows": 0, "unkeyed_records": 0, "committed_unrecognised": 0}

    # mempool side: one item per (record, cloid), or per record when it has no cloid
    items = []  # [key, hash, mono_ns]
    rec_ids = {}  # cloid -> set of distinct transaction identities
    t0 = None
    for mono, line in stamped_rows(mempool_paths, counters):
        t0 = mono if t0 is None else min(t0, mono)
        keys = mempool_keys(line)
        if keys is None:
            counters["bad_rows"] += 1
            continue
        cloids, h = keys
        if not cloids and not h:
            counters["unkeyed_records"] += 1
            continue
        ident = h or hashlib.sha1(line).hexdigest()
        if cloids:
            for c in cloids:
                rec_ids.setdefault(c, set()).add(ident)
                items.append((("c", c), h, mono, ident))
        else:
            items.append((("h", h), h, mono, ident))
    reused = {c for c, ids in rec_ids.items() if len(ids) > 1}

    # committed side: first stamp per cloid and per hash
    c_by_cloid, c_by_hash, oids = {}, {}, {}
    last_committed = None
    for mono, line in stamped_rows(committed_paths, counters):
        last_committed = mono if last_committed is None else max(last_committed, mono)
        events = committed_events(line)
        if events is None:
            counters["committed_unrecognised"] += 1
            continue
        for cloid, oid, h in events:
            if cloid:
                if cloid not in c_by_cloid or mono < c_by_cloid[cloid]:
                    c_by_cloid[cloid] = mono
                oids.setdefault(cloid, set()).add(oid)
            if h and (h not in c_by_hash or mono < c_by_hash[h]):
                c_by_hash[h] = mono
    reused |= {c for c, o in oids.items() if len(o) > 1}

    skip_until = None if t0 is None else t0 + int(skip_first_s * 1e9)
    cutoff = None if last_committed is None else last_committed - int(grace_s * 1e9)

    # dedupe an item repeated by gossip (same key, same transaction): earliest stamp wins
    first = {}
    for key, h, mono, ident in items:
        k = (key, ident)
        if k not in first or mono < first[k][1]:
            first[k] = (h, mono)

    leads = []
    stat = dict.fromkeys(("considered", "skipped_start", "unresolved_at_end", "never_landed",
                          "by_cloid", "by_hash"), 0)
    mempool_first_by_cloid = {}
    for (key, _ident), (h, mono) in first.items():
        if key[0] == "c":
            mempool_first_by_cloid[key[1]] = min(mono, mempool_first_by_cloid.get(key[1], mono))
        if key[0] == "c" and key[1] in reused:
            continue
        if mono < skip_until:
            stat["skipped_start"] += 1
            continue
        landed = None
        if key[0] == "c" and key[1] in c_by_cloid:
            landed, via = c_by_cloid[key[1]], "by_cloid"
        elif h and h in c_by_hash:
            landed, via = c_by_hash[h], "by_hash"
        if landed is not None:
            stat[via] += 1
            leads.append((landed - mono) / 1e6)
        elif cutoff is not None and mono > cutoff:
            stat["unresolved_at_end"] += 1
            continue
        else:
            stat["never_landed"] += 1
        stat["considered"] += 1

    leads.sort()
    cov_n = cov_hit = 0
    for cloid, c_mono in c_by_cloid.items():
        if cloid in reused or (skip_until is not None and c_mono < skip_until):
            continue
        cov_n += 1
        if mempool_first_by_cloid.get(cloid, c_mono) < c_mono:
            cov_hit += 1

    def share(a, b):
        return round(a / b, 4) if b else None

    neg = sum(1 for x in leads if x < 0)
    return {
        "items": stat["considered"],
        "reused_ids": len(reused),
        "skipped_start": stat["skipped_start"],
        "unresolved_at_end": stat["unresolved_at_end"],
        "unkeyed_records": counters["unkeyed_records"],
        "bad_rows": counters["bad_rows"],
        "committed_unrecognised": counters["committed_unrecognised"],
        "matched": len(leads),
        "matched_by_cloid": stat["by_cloid"],
        "matched_by_hash": stat["by_hash"],
        "never_landed": stat["never_landed"],
        "never_landed_share": share(stat["never_landed"], stat["considered"]),
        "committed_first": neg,
        "committed_first_share": share(neg, len(leads)),
        "p10_ms": nearest_rank(leads, 10),
        "p50_ms": nearest_rank(leads, 50),
        "p90_ms": nearest_rank(leads, 90),
        "p99_ms": nearest_rank(leads, 99),
        "min_ms": leads[0] if leads else None,
        "max_ms": leads[-1] if leads else None,
        "coverage_n": cov_n,
        "coverage_share": share(cov_hit, cov_n),
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--mempool", nargs="+", required=True, help="stamped mempool file(s)")
    ap.add_argument("--committed", nargs="+", required=True, help="stamped committed file(s)")
    ap.add_argument("--skip-first-s", type=float, default=5.0)
    ap.add_argument("--grace-s", type=float, default=10.0)
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)
    r = join_files(a.mempool, a.committed, a.skip_first_s, a.grace_s)
    if a.json:
        print(json.dumps(r, sort_keys=True))
    else:
        print("lead = committed minus mempool, ms; positive = mempool first")
        for k in REPORT_KEYS:
            print("%-22s %s" % (k, r[k]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
