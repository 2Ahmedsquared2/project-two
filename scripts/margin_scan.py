#!/usr/bin/env python3
"""Scan recorded Hyperliquid blocks for order refusals and test order-only rules.

Input: block files with one JSON block per line (`abci_block` plus `resps.Full`),
as recorded by the host session. The files are streamed line by line.
Output: only counts and folded texts (numbers, asset ids and hex strings are
replaced by placeholders); no address, hash or raw block is printed.

Run with `python3 -I scripts/margin_scan.py <command> ...`:

  census FILE [--limit N]
      For each leg kind (order, modify, batchModify, cancel, cancelByCloid):
      total legs, refused legs, and every folded refusal text with n and share.
  rules --meta DIR --fit FILE --report FILE [--limit N]
      Test the rules that need only the order itself (tick, lot, minimum value,
      expiry) against every leg; see `docs/MARGIN_AND_LIMITS.md`.

Tests: `python3 -I scripts/test_margin_scan.py`.
"""

import calendar
import collections
import json
import re
import sys
import time
from decimal import Decimal, InvalidOperation

KINDS = ("order", "modify", "batchModify", "cancel", "cancelByCloid")


class Leg:
    """One order, modify or cancel leg and the answer native gave it."""

    __slots__ = ("kind", "order", "cancel", "err", "level", "time_ms", "expires_ms", "vault", "grouping")

    def __init__(self, kind, order, cancel, err, level, time_ms, expires_ms, vault, grouping):
        self.kind = kind
        self.order = order
        self.cancel = cancel
        self.err = err
        self.level = level  # "action" when the whole action failed, else "leg"
        self.time_ms = time_ms
        self.expires_ms = expires_ms
        self.vault = vault
        self.grouping = grouping


def fold(text):
    """Replace asset ids, hex strings and numbers by placeholders."""
    text = re.sub(r"asset=\d+", "asset=<asset>", text)
    text = re.sub(r"0x[0-9a-fA-F]+", "<hex>", text)
    return re.sub(r"\d+(\.\d+)?", "<n>", text)


def block_time_ms(s):
    """'2026-12-13T16:10:02.523818250' (UTC) -> integer milliseconds."""
    whole, _, frac = s.partition(".")
    secs = calendar.timegm(time.strptime(whole, "%Y-%m-%dT%H:%M:%S"))
    return secs * 1000 + int((frac + "000")[:3])


def _status_err(s):
    if isinstance(s, dict) and "error" in s:
        return s["error"]
    return None


def legs(b):
    """Yield every order, modify and cancel leg of one block with native's answer."""
    t_ms = block_time_ms(b["abci_block"]["time"])
    bundles = b["abci_block"]["signed_action_bundles"]
    resps = b["resps"]["Full"]
    for (_, bd), (_, rs) in zip(bundles, resps):
        for sa, r in zip(bd["signed_actions"], rs):
            act = sa["action"]
            kind = act.get("type")
            if kind not in KINDS:
                continue
            res = r["res"]
            expires = sa.get("expiresAfter")
            vault = sa.get("vaultAddress") is not None
            grouping = act.get("grouping")
            if kind == "order":
                items = [(o, None) for o in act["orders"]]
            elif kind == "modify":
                items = [(act["order"], None)]
            elif kind == "batchModify":
                items = [(m["order"], None) for m in act["modifies"]]
            else:
                items = [(None, c) for c in act["cancels"]]
            if res["status"] != "ok":
                for o, c in items:
                    yield Leg(kind, o, c, str(res["response"]), "action", t_ms, expires, vault, grouping)
                continue
            resp = res["response"]
            data = resp.get("data") if isinstance(resp, dict) else None
            statuses = data.get("statuses") if isinstance(data, dict) else None
            if statuses is None:
                # modify answers {"type": "default"}: the single leg was accepted
                statuses = [None] * len(items)
            for (o, c), s in zip(items, statuses):
                yield Leg(kind, o, c, _status_err(s), "leg", t_ms, expires, vault, grouping)


def blocks(path, limit=None):
    """Stream one parsed block per line; never loads the file whole."""
    with open(path, "r") as f:
        for i, line in enumerate(f):
            if limit is not None and i >= limit:
                return
            yield json.loads(line)


class Census:
    def __init__(self):
        self.total = collections.Counter()
        self.refused = collections.Counter()
        self.texts = collections.Counter()
        self.blocks = 0


def census(block_iter):
    c = Census()
    for b in block_iter:
        c.blocks += 1
        for leg in legs(b):
            c.total[leg.kind] += 1
            if leg.err is not None:
                c.refused[leg.kind] += 1
                c.texts[(leg.kind, fold(leg.err))] += 1
    return c


def print_census(c, out=sys.stdout):
    print(f"blocks\t{c.blocks}", file=out)
    for kind in KINDS:
        tot = c.total[kind]
        if not tot:
            continue
        ref = c.refused[kind]
        print(f"{kind}\tlegs={tot}\trefused={ref}\tshare={100 * ref / tot:.4f}%", file=out)
        rows = sorted(((n, t) for (k, t), n in c.texts.items() if k == kind), reverse=True)
        for n, t in rows:
            print(f"  n={n}\tshare={100 * n / tot:.4f}%\t{t}", file=out)


def main(argv):
    if len(argv) < 3 or argv[1] not in ("census", "rules"):
        print(__doc__)
        return 2
    cmd = argv[1]
    limit = None
    if "--limit" in argv:
        limit = int(argv[argv.index("--limit") + 1])
    if cmd == "census":
        print_census(census(blocks(argv[2], limit)))
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
