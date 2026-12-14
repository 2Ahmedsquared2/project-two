#!/usr/bin/env python3
"""Test the rules behind native's tick, lot and minimum-value refusals, and
whether a builder fee changes an answer, on recorded Hyperliquid blocks.

Input: a block file with one JSON block per line, streamed. Output: counts and
folded texts; no address, hash or raw block.

  python3 -I scripts/refusal_scan.py FILE --meta DIR [--limit N]

Sections of the output:
  value    the rule of `ValueRule` against native, per asset class and group,
           on legs native accepted or refused for value ("not judged": the rule
           gives no answer). "wrong refuse": the rule refuses, native accepted.
  grid     every leg whose price or size the grid rule faults, or that native
           refused with a tick or lot text: where the answer sits (leg or whole
           action), what the rule found, native's answer.
  under    legs the value rule refuses and native refused for another reason.
  builder  answer shapes of `order` legs with and without `builder`, texts that
           name a builder, values of the fee `f`.

Tests: `python3 -I scripts/test_refusal_scan.py`.
"""

import argparse
import collections
import os
import sys
from decimal import Decimal, InvalidOperation

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import margin_scan as ms  # noqa: E402
import vault_scan as vs  # noqa: E402

MIN_VALUE = 10
TAKING = ("Ioc", "FrontendMarket")  # orders that must fill at once


def px_fault(px, sz_decimals, is_spot):
    """Why the grid refuses a price: `zero`, `decimals`, `sigfigs` or None."""
    d = ms._dec(px)
    if d is None or d <= 0:
        return "zero"
    if ms.decimals(px) > (8 if is_spot else 6) - sz_decimals:
        return "decimals"
    if d != d.to_integral_value() and ms.sig_figs(px) > 5:
        return "sigfigs"
    return None


def sz_fault(sz, sz_decimals):
    """Why the grid refuses a size: `zero`, `lot` or None."""
    d = ms._dec(sz)
    if d is None or d <= 0:
        return "zero"
    return "lot" if ms.decimals(sz) > sz_decimals else None


def asset_class(a):
    return "perp" if a < 10000 else "spot" if a < 100000 else "dex"


def is_taking(o):
    return o["t"].get("limit", {}).get("tif") in TAKING


class ValueRule:
    """Is a leg refused for a value under 10? An order that rests (Alo, a Gtc
    that does not cross) is valued at its limit price; an order that must fill at
    once at the second price of its asset's pair in the last `SetGlobalAction`
    (OBSERVED; which price that is has no public source here).

    No answer (None) where the recorded files do not bear a rule out: a Gtc that
    crosses when the two prices disagree, and a spot sell under the value (native
    accepts a few; likely a sale of the whole balance, GUESS)."""

    def __init__(self, meta):
        self.meta = meta
        self.pxs = []

    def see(self, act):
        if act.get("type") == "SetGlobalAction" and act.get("pxs"):
            self.pxs = act["pxs"]

    def reference(self, a):
        pair = self.pxs[a] if a < min(len(self.pxs), 10000) else None
        return Decimal(pair[1]) if pair and pair[1] is not None else None

    def refuses(self, o, crosses=False):
        """True, False, or None where the rule gives no answer: also trigger,
        reduce-only, unknown asset, quote other than USDC, no reference price.
        `crosses`: a Gtc that would fill at once."""
        m = self.meta.get(o["a"])
        if "trigger" in o["t"] or o.get("r") or m is None or not m[2]:
            return None
        sz, ref = Decimal(o["s"]), self.reference(o["a"])
        at_ref = None if ref is None else ref * sz < MIN_VALUE
        if is_taking(o):
            return at_ref
        at_limit = Decimal(o["p"]) * sz < MIN_VALUE
        if at_limit and m[1] and not o["b"]:
            return None
        if crosses and at_limit != at_ref and (at_limit or at_ref is not None):
            return None
        return at_limit


def shape(s):
    """`resting:oid`, `filled:avgPx,oid,totalSz`, `error`, ... without values."""
    if not isinstance(s, dict):
        return str(s) if isinstance(s, str) else "none"
    k = next(iter(s))
    return k if k == "error" or not isinstance(s[k], dict) else f"{k}:{','.join(sorted(x for x in s[k] if x != 'cloid'))}"


class Scan:
    def __init__(self, meta):
        self.meta = meta
        self.rule = ValueRule(meta)
        self.value, self.blocks_wrong = collections.Counter(), collections.Counter()
        self.grid, self.under = collections.Counter(), collections.Counter()
        self.builder, self.fees, self.builder_texts = (collections.Counter() for _ in range(3))
        self.unexplained = []  # grid refusals the rule does not predict
        self.texts = collections.Counter()
        self.wrong = []

    def add_block(self, b):
        bad = set()
        for sa, r in vs.actions(b):
            act = sa["action"]
            self.rule.see(act)
            legs = vs.order_legs(act) if act.get("type") in vs.FLOW else []
            if not legs:
                continue
            ok = r["res"]["status"] == "ok"
            sts = vs.statuses(r) or [None] * len(legs)
            if act["type"] == "order":
                self._builder(act, r, ok, sts)
            for i, o in enumerate(legs):
                err = vs.err_of(r, i)
                if err is not None and err.startswith(ms.SKIP):
                    continue
                if o["a"] in self.meta:
                    self._grid(act["type"], "leg" if ok else f"action of {min(len(legs), 2)}{'+' if len(legs) > 1 else ''}", o, err)
                group = self._value(act["type"], o, err, sts[i] if i < len(sts) else None)
                if group:
                    bad.add(group)
        self.blocks_wrong.update(bad)

    def _builder(self, act, r, ok, sts):
        who = "builder" if act.get("builder") is not None else "none"
        if who == "builder":
            self.fees[act["builder"].get("f")] += 1
        for s in sts if ok else ["action error"]:
            self.builder[(who, shape(s))] += 1
        for text in [str(r["res"]["response"])] if not ok else [s["error"] for s in sts if isinstance(s, dict) and "error" in s]:
            if "uilder" in text:
                self.builder_texts[(who, ms.fold(text))] += 1

    def _grid(self, kind, level, o, err):
        sz_dec, spot, _ = self.meta[o["a"]]
        p, s = px_fault(o["p"], sz_dec, spot), sz_fault(o["s"], sz_dec)
        fam = ms.family_of(err) if err else None
        if not (p or s or fam in ("tick", "lot")):
            return
        if not (p or s):
            self.unexplained.append(f"{kind} szDecimals={sz_dec} spot={spot} px={o['p']} sz={o['s']}: {ms.fold(err)}")
        what = " ".join(x for x in (p and "px-" + p, s and "sz-" + s) if x) or "none"
        flag = "trigger" if "trigger" in o["t"] else "reduce-only" if o.get("r") else "open"
        self.grid[(level, kind, flag, what, ms.fold(err) if err else "accepted")] += 1

    def _value(self, kind, o, err, status):
        """Counts one leg; returns its group when the rule is wrong on it."""
        if "trigger" in o["t"]:
            return None
        native = err is not None and ms.family_of(err) == "minvalue"
        try:
            pred = self.rule.refuses(o, crosses=isinstance(status, dict) and "filled" in status)
        except InvalidOperation:
            return None
        group = "ioc" if is_taking(o) else "rest"
        if native:
            self.texts[(kind, asset_class(o["a"]), ms.fold(err))] += 1
        cls = asset_class(o["a"]) if o["a"] in self.meta else "unknown"
        if err is not None and not native:
            if pred:
                self.under[(group, kind, ms.fold(err))] += 1
            return None
        answer = "refused" if native else "accepted"
        if pred is None:
            why = "reduce-only" if o.get("r") else "no rule"
            side = "limit under 10" if Decimal(o["p"]) * Decimal(o["s"]) < MIN_VALUE else "limit 10 or more"
            self.value[(cls, group, f"not judged ({why}), {side}, native {answer}")] += 1
            return None
        word = "right" if pred == native else "wrong"
        self.value[(cls, group, f"{word} {'refuse' if pred else 'accept'}")] += 1
        if pred == native:
            return None
        ref = self.rule.reference(o["a"])
        sz = Decimal(o["s"])
        self.wrong.append((cls, group, kind, o["t"]["limit"]["tif"], "buy" if o["b"] else "sell", "native " + answer, shape(status),
                           f"limit x size {Decimal(o['p']) * sz}", f"reference x size {ref and ref * sz}"))
        return group

    def report(self):
        for name, c in (("value", self.value), ("value, blocks with a wrong leg", self.blocks_wrong), ("value texts", self.texts), ("grid", self.grid),
                        ("under", self.under), ("builder", self.builder), ("builder texts", self.builder_texts),
                        ("builder fee f, top 8", collections.Counter(dict(self.fees.most_common(8))))):
            print(f"[{name}]")
            for k, n in sorted(c.items(), key=lambda kv: (str(kv[0][0]) if isinstance(kv[0], tuple) else "", -kv[1], str(kv[0]))):
                print(f"{n}\t{' | '.join(map(str, k)) if isinstance(k, tuple) else k}")
        print(f"[grid refusals with no fault found: {len(self.unexplained)}]")
        for w in self.unexplained[:10]:
            print(w)
        print(f"[wrong value legs: {len(self.wrong)}, first 30]")
        for w in self.wrong[:30]:
            print(" | ".join(w))


def main(argv):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("file")
    p.add_argument("--meta", required=True)
    p.add_argument("--limit", type=int)
    a = p.parse_args(argv[1:])
    s = Scan(ms.load_meta(a.meta))
    for b in ms.blocks(a.file, a.limit):
        s.add_block(b)
    s.report()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
