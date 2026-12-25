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
     each is its own item with the record's stamp. The committed side is timed
     by the event that shows the order being placed: `open`, or `filled` or
     `rejected` when order.timestamp equals the event time. `canceled` and
     `triggered` are later events. Any other status is listed in
     committed_unknown_status and is not used to time a cloid.
  2. transaction hash, for records with no cloid (cancels, modifies by oid)
     and committed events that carry no cloid. A record with neither cloid nor
     hash cannot be joined and is counted in unkeyed_records.

A cloid used by two different transactions in the window, or by two different
oids on the committed side, cannot be joined; it is excluded and counted
(Dwellir found 0.6 % reused). A committed stamp more than --max-behind-s older
than the mempool stamp of the same cloid belongs to an earlier order whose
transaction we did not see: the pair is joined by hash if it can be, else
counted in stale_match. The limit is a guess; a pair that far apart the other
way is kept and shows in max_ms. The window starts --skip-first-s after the later
of the two files' first stamps (the node is still catching up); earlier items
are skipped. Coverage counts orders placed between that start and the last
mempool stamp; committed_only are those of them the mempool never showed (the
others that miss were in the mempool later).

"Never landed" is about orders with a cloid only, and only if they are older
than the last committed stamp by --grace-s; younger items are
"unresolved_at_end". An order whose cloid shows up only in later or unknown
events is seen_not_timed. A record joined by hash that finds no event is
hash_unmatched: many actions never produce an order status.

The mempool record layout is not documented by Hyperliquid (the node README
gives a path only). The extractor therefore takes cloids only from the orders an action places
(`action.orders[*].c`, and the order inside `modify` and `batchModify`), so a
cancel by cloid joins its own committed line by hash and is not mistaken for
the order. It reads a top-level `hash`, `tx_hash` or `signature`. A mempool
record or a committed event whose hash, cloid or oid has the wrong type is
counted in bad_rows and left out. A committed
line with no `events` list is counted as `committed_unrecognised`; when no line
has one, never_landed is None. The status rules above are not confirmed on a
real node file either, and the list of statuses is known to be incomplete: the
report counts each unknown one, and says so on stderr. If the first real sample differs, fix `mempool_keys` or
`is_placement`, and add the sample to the tests.

Reads files only. It never signs or sends anything.
"""
import argparse
import hashlib
import json
import math
import sys

from local_lag import parse_iso_ns

REPORT_KEYS = (
    "items", "reused_ids", "stale_match", "skipped_start", "unresolved_at_end", "unkeyed_records", "bad_rows",
    "committed_unrecognised", "committed_unknown_status", "matched", "matched_by_cloid", "matched_by_hash",
    "hash_unmatched", "seen_not_timed", "never_landed", "never_landed_share",
    "committed_first", "committed_first_share",
    "p10_ms", "p25_ms", "p50_ms", "p75_ms", "p90_ms", "p99_ms", "min_ms", "max_ms",
    "coverage_n", "coverage_share", "committed_only",
)


def nearest_rank(sorted_vals, p):
    if not sorted_vals:
        return None
    k = max(1, math.ceil(p / 100 * len(sorted_vals)))
    return sorted_vals[k - 1]


def _text(value):
    """A join key as it is: text, or None. Anything else raises ValueError."""
    if value is not None and not isinstance(value, str):
        raise ValueError("a join key is not text")
    return value


def _order_cloid(order, out):
    if isinstance(order, dict) and _text(order.get("c")):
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
    """(cloids, hash, identity) of one mempool line, or None if it is not JSON
    or a key in it is not text.

    The identity (hash, else signature) tells two transactions apart; only the
    hash can be looked up on the committed side."""
    try:
        rec = json.loads(line)
        if not isinstance(rec, dict):
            return None
        cloids = []
        _order_cloids(rec.get("action"), cloids)
        h = ident = _text(rec.get("hash") or rec.get("tx_hash"))
    except (ValueError, RecursionError):
        return None
    if not h:
        sig = rec.get("signature")
        if isinstance(sig, dict) and "r" in sig and "s" in sig:
            ident = "sig:%s:%s:%s" % (sig["r"], sig["s"], sig.get("v"))
    return cloids, h, ident


def is_placement(ev, order):
    """True if this event shows the order being placed, False if it is a later
    event, None if the status is not one we know."""
    status = ev.get("status")
    if status == "open":
        return True
    if status in ("canceled", "triggered"):
        return False
    if status in ("filled", "rejected"):
        time, placed_ms = ev.get("time"), order.get("timestamp")
        ns = parse_iso_ns(time.encode(errors="replace")) if isinstance(time, str) else None
        return ns is not None and ns // 1_000_000 == placed_ms
    return None


def committed_events(line):
    """Return [(cloid, oid, hash, placement, status)] for the events of one
    committed line, with None for a malformed event, or None when the line has
    no `events` list (not the layout we expect)."""
    try:
        rec = json.loads(line)
    except (ValueError, RecursionError):
        return None
    events = rec.get("events") if isinstance(rec, dict) else None
    if not isinstance(events, list):
        return None
    out = []
    for ev in events:
        order = ev.get("order") if isinstance(ev, dict) else None
        order = order if isinstance(order, dict) else {}
        try:
            if not isinstance(ev, dict) or isinstance(order.get("oid"), (dict, list)):
                raise ValueError("not an event we can use")
            out.append((_text(order.get("cloid")), order.get("oid"), _text(ev.get("hash")),
                        is_placement(ev, order), ev.get("status")))
        except ValueError:
            out.append(None)
    return out


def stamped_rows(paths, counters):
    for path in paths:
        with open(path, "rb") as f:
            for raw in f:
                parts = raw.rstrip(b"\n").split(b"\t", 2)
                if len(parts) != 3 or not parts[0].isdigit() or len(parts[0]) > 19:
                    counters["bad_rows"] += 1
                    continue
                yield int(parts[0]), parts[2]


def join_files(mempool_paths, committed_paths, skip_first_s=5.0, grace_s=10.0, max_behind_s=5.0):
    counters = {"bad_rows": 0, "unkeyed_records": 0, "committed_unrecognised": 0}

    # mempool side: one item per (record, cloid), or per record when it has no cloid
    items = []  # [key, hash, mono_ns]
    rec_ids = {}  # cloid -> set of distinct transaction identities
    t0 = t_last = None
    for mono, line in stamped_rows(mempool_paths, counters):
        t0 = mono if t0 is None else min(t0, mono)
        t_last = mono if t_last is None else max(t_last, mono)
        keys = mempool_keys(line)
        if keys is None:
            counters["bad_rows"] += 1
            continue
        cloids, h, ident = keys
        if not cloids and not h:
            counters["unkeyed_records"] += 1
            continue
        ident = ident or hashlib.sha1(line).hexdigest()
        if cloids:
            for c in cloids:
                rec_ids.setdefault(c, set()).add(ident)
                items.append((("c", c), h, mono, ident))
        else:
            items.append((("h", h), h, mono, ident))
    reused = {c for c, ids in rec_ids.items() if len(ids) > 1}

    # committed side: stamp of the placement per cloid, first stamp per hash
    c_by_cloid, c_by_hash = {}, {}
    oids = {}  # cloid -> oids it was placed with, or had in an event we do not know
    not_timed = set()  # cloids seen in an event that is not a placement
    unknown_status = {}
    recognised = False
    c0 = last_committed = None
    for mono, line in stamped_rows(committed_paths, counters):
        c0 = mono if c0 is None else min(c0, mono)
        last_committed = mono if last_committed is None else max(last_committed, mono)
        events = committed_events(line)
        if events is None:
            counters["committed_unrecognised"] += 1
            continue
        recognised = True
        for event in events:
            if event is None:
                counters["bad_rows"] += 1
                continue
            cloid, oid, h, placement, status = event
            if placement is None:
                unknown_status[str(status)] = unknown_status.get(str(status), 0) + 1
            if cloid and placement is not False:
                oids.setdefault(cloid, set()).add(oid)
            if cloid and not placement:
                not_timed.add(cloid)
            elif cloid:
                if cloid not in c_by_cloid or mono < c_by_cloid[cloid]:
                    c_by_cloid[cloid] = mono
            if h and (h not in c_by_hash or mono < c_by_hash[h]):
                c_by_hash[h] = mono
    reused |= {c for c, o in oids.items() if len(o) > 1}

    skip_until = None if t0 is None else max(t0, t0 if c0 is None else c0) + int(skip_first_s * 1e9)
    cutoff = None if last_committed is None else last_committed - int(grace_s * 1e9)

    # dedupe an item repeated by gossip (same key, same transaction): earliest stamp wins
    first = {}
    for key, h, mono, ident in items:
        k = (key, ident)
        if k not in first or mono < first[k][1]:
            first[k] = (h, mono)

    max_behind_ns = int(max_behind_s * 1e9)
    leads = []
    stat = dict.fromkeys(("considered", "stale_match", "skipped_start", "unresolved_at_end", "never_landed",
                          "seen_not_timed", "hash_unmatched", "orders", "by_cloid", "by_hash"), 0)
    mempool_first_by_cloid = {}
    for (key, _ident), (h, mono) in first.items():
        if key[0] == "c":
            mempool_first_by_cloid[key[1]] = min(mono, mempool_first_by_cloid.get(key[1], mono))
        if key[0] == "c" and key[1] in reused:
            continue
        if mono < skip_until:
            stat["skipped_start"] += 1
            continue
        landed = c_by_cloid.get(key[1]) if key[0] == "c" else None
        via = "by_cloid"
        stale = landed is not None and mono - landed > max_behind_ns
        if (landed is None or stale) and h and h in c_by_hash:
            landed, via, stale = c_by_hash[h], "by_hash", False
        if stale:
            stat["stale_match"] += 1
            continue
        if landed is not None:
            stat[via] += 1
            leads.append((landed - mono) / 1e6)
        elif cutoff is not None and mono > cutoff:
            stat["unresolved_at_end"] += 1
            continue
        elif key[0] == "h":
            stat["hash_unmatched"] += 1
            continue
        else:
            stat["seen_not_timed" if key[1] in not_timed else "never_landed"] += 1
        stat["considered"] += 1
        stat["orders"] += key[0] == "c"

    leads.sort()
    cov_n = cov_hit = committed_only = 0
    for cloid, c_mono in c_by_cloid.items():
        if cloid in reused or (skip_until is not None and not skip_until <= c_mono <= t_last):
            continue
        cov_n += 1
        m_mono = mempool_first_by_cloid.get(cloid)
        if m_mono is None or m_mono - c_mono > max_behind_ns:
            committed_only += 1
        elif m_mono < c_mono:
            cov_hit += 1

    def share(a, b):
        return round(a / b, 4) if b else None

    neg = sum(1 for x in leads if x < 0)
    return {
        "items": stat["considered"],
        "reused_ids": len(reused),
        "stale_match": stat["stale_match"],
        "skipped_start": stat["skipped_start"],
        "unresolved_at_end": stat["unresolved_at_end"],
        "unkeyed_records": counters["unkeyed_records"],
        "bad_rows": counters["bad_rows"],
        "committed_unrecognised": counters["committed_unrecognised"],
        "committed_unknown_status": unknown_status,
        "matched": len(leads),
        "matched_by_cloid": stat["by_cloid"],
        "matched_by_hash": stat["by_hash"],
        "hash_unmatched": stat["hash_unmatched"],
        "seen_not_timed": stat["seen_not_timed"],
        "never_landed": stat["never_landed"] if recognised else None,
        "never_landed_share": share(stat["never_landed"], stat["orders"]) if recognised else None,
        "committed_first": neg,
        "committed_first_share": share(neg, len(leads)),
        "p10_ms": nearest_rank(leads, 10),
        "p25_ms": nearest_rank(leads, 25),
        "p50_ms": nearest_rank(leads, 50),
        "p75_ms": nearest_rank(leads, 75),
        "p90_ms": nearest_rank(leads, 90),
        "p99_ms": nearest_rank(leads, 99),
        "min_ms": leads[0] if leads else None,
        "max_ms": leads[-1] if leads else None,
        "coverage_n": cov_n,
        "coverage_share": share(cov_hit, cov_n),
        "committed_only": committed_only,
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--mempool", nargs="+", required=True, help="stamped mempool file(s)")
    ap.add_argument("--committed", nargs="+", required=True, help="stamped committed file(s)")
    ap.add_argument("--skip-first-s", type=float, default=5.0)
    ap.add_argument("--grace-s", type=float, default=10.0)
    ap.add_argument("--max-behind-s", type=float, default=5.0,
                    help="a committed line this much older than the mempool record is another order")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)
    r = join_files(a.mempool, a.committed, a.skip_first_s, a.grace_s, a.max_behind_s)
    unknown = r["committed_unknown_status"]
    if unknown:
        print("join_mempool: %d committed events have a status outside the known list and time no order: %s"
              % (sum(unknown.values()), unknown), file=sys.stderr)
    if a.json:
        print(json.dumps(r, sort_keys=True))
    else:
        print("lead = committed minus mempool, ms; positive = mempool first")
        for k in REPORT_KEYS:
            print("%-22s %s" % (k, r[k]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
