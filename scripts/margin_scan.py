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
      expiry) against every leg, then print one table of recorded refusals
      against predicted ones; see `docs/MARGIN_AND_LIMITS.md`.
  detail FILE [--limit N]
      Refusal texts by leg kind, reduce-only flag and time in force.
  oids FILE [--limit N]
      Holes in the order ids of a block, for blocks with and without refusals.
  labels DOC
      Count the label of each rule row; fails if a row has none or two.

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
        self.first = self.last = None  # (height, time) of the first and last block


def census(block_iter):
    c = Census()
    for b in block_iter:
        c.blocks += 1
        c.last = (b.get("height"), b["abci_block"]["time"])
        c.first = c.first or c.last
        for leg in legs(b):
            c.total[leg.kind] += 1
            if leg.err is not None:
                c.refused[leg.kind] += 1
                c.texts[(leg.kind, fold(leg.err))] += 1
    return c


def print_census(c, out=sys.stdout):
    print(f"blocks\t{c.blocks}", file=out)
    print(f"heights\t{c.first[0]} to {c.last[0]}\ttimes\t{c.first[1]} to {c.last[1]}", file=out)
    for kind in KINDS:
        tot = c.total[kind]
        if not tot:
            continue
        ref = c.refused[kind]
        print(f"{kind}\tlegs={tot}\trefused={ref}\tshare={100 * ref / tot:.4f}%", file=out)
        rows = sorted(((n, t) for (k, t), n in c.texts.items() if k == kind), reverse=True)
        for n, t in rows:
            print(f"  n={n}\tshare={100 * n / tot:.4f}%\t{t}", file=out)
    print_groups("order legs", c, ("order",), out)
    print_groups("all legs", c, KINDS, out)
    tot = c.total["order"]
    acc = sum(n for (k, t), n in c.texts.items() if k == "order" and group_of(t) == "account")
    need = max(0, acc - tot // 100)
    if acc:
        print(
            f"order legs right if every account refusal is missed and all else is right: {100 * (tot - acc) / tot:.2f}%; "
            f"for 99% at least {need} of the {acc} ({100 * need / acc:.1f}%) must be predicted",
            file=out,
        )


def print_groups(name, c, kinds, out):
    tot = sum(c.total[k] for k in kinds)
    ref = sum(c.refused[k] for k in kinds)
    g = collections.Counter()
    for (k, t), n in c.texts.items():
        if k in kinds:
            g[group_of(t)] += n
    print(f"group\t{name}\ttotal\tlegs={tot}\trefused={ref}\tshare of legs={100 * ref / max(tot, 1):.2f}%", file=out)
    for group, n in g.most_common():
        print(f"group\t{name}\t{group}\tn={n}\tshare of legs={100 * n / tot:.2f}%\tshare of refusals={100 * n / ref:.2f}%", file=out)


# ---- rules that need only the order itself -------------------------------

def _dec(x):
    try:
        return Decimal(x)
    except (InvalidOperation, TypeError):
        return None


def sig_figs(x):
    """Significant figures of a decimal string, ignoring trailing zeros."""
    d = _dec(x).normalize()
    return len(d.as_tuple().digits) if d != 0 else 0


def decimals(x):
    d = _dec(x).normalize()
    return max(0, -d.as_tuple().exponent)


def px_ok(px, sz_decimals, is_spot):
    """Tick rule from the public docs: integer, or at most 5 significant
    figures and at most MAX_DECIMALS - szDecimals decimals (6 perp, 8 spot)."""
    d = _dec(px)
    if d is None or d <= 0:
        return False
    if decimals(px) > (8 if is_spot else 6) - sz_decimals:
        return False
    if d == d.to_integral_value():
        return True
    return sig_figs(px) <= 5


def sz_ok(sz, sz_decimals, allow_zero=False):
    """Lot rule: at most szDecimals decimals; zero only where allowed (fitted on
    the first file: a trigger order may have size 0, meaning the whole position)."""
    d = _dec(sz)
    return d is not None and (d > 0 or allow_zero) and decimals(sz) <= sz_decimals


def below_min_value(px, sz, minimum=10):
    return _dec(px) * _dec(sz) < minimum


def expired(leg):
    return leg.expires_ms is not None and leg.time_ms > leg.expires_ms


def build_meta(perp_meta, spot_meta, dex_meta):
    """asset id -> (szDecimals, is_spot, quote_is_usdc) from the public info API.

    Perp id = index; builder perp = 100000 + 10000 * dex index + index;
    spot pair = 10000 + pair index (base token's szDecimals)."""
    m = {}
    for i, a in enumerate(perp_meta["universe"]):
        m[i] = (a["szDecimals"], False, True)
    for k, d in dex_meta.items():
        for i, a in enumerate(d["meta"]["universe"]):
            m[100000 + 10000 * int(k) + i] = (a["szDecimals"], False, True)
    toks = {t["index"]: t for t in spot_meta["tokens"]}
    for p in spot_meta["universe"]:
        base, quote = p["tokens"][0], p["tokens"][1]
        m[10000 + p["index"]] = (toks[base]["szDecimals"], True, quote == 0)
    return m


def load_meta(directory):
    def j(n):
        with open(f"{directory}/{n}") as f:
            return json.load(f)

    return build_meta(j("meta.json"), j("spotmeta.json"), j("dexmeta.json"))


class Tally:
    """Right/wrong counts of one rule. `fam` is the refusal texts the rule predicts."""

    def __init__(self):
        self.right_refuse = self.right_accept = self.wrong_accept = self.wrong_refuse = self.masked = 0
        self.diag = collections.Counter()

    def add(self, pred_refuse, err, fam, tag=None):
        hit = err is not None and any(f in err for f in fam)
        if pred_refuse and hit:
            self.right_refuse += 1
        elif pred_refuse and err is None:
            self.wrong_refuse += 1
            self.diag[("wrong_refuse", tag)] += 1
        elif pred_refuse:
            self.masked += 1  # native refused for another reason; this rule cannot be judged
            self.diag[("masked_by", fold(err))] += 1
        elif hit:
            self.wrong_accept += 1
            self.diag[("wrong_accept", tag)] += 1
        else:
            self.right_accept += 1

    @property
    def n(self):
        return self.right_refuse + self.right_accept + self.wrong_accept + self.wrong_refuse + self.masked


SKIP = ("Action already expired", "Too many abstraction operations")
FAMILIES = {
    "tick": ("divisible by tick size", "invalid price"),
    "lot": ("invalid size", "zero size"),
    "minvalue": ("minimum value of",),
    "expiry": ("already expired",),
}
# what a refusal text depends on besides the rules above; first match wins
GROUPS = (
    ("book", ("immediately matched", "immediately match against", "Cannot modify canceled or filled", "never placed, already canceled")),
    ("account", ("Insufficient margin", "Insufficient spot balance", "Too many open orders", "Too many abstraction operations",
                 "Reduce only order would increase", "open interest is at cap", "accept new margin tiers", "Builder fee has not")),
)


def family_of(err):
    """The rule family a refusal text belongs to, or None when no rule covers it."""
    for k, fam in FAMILIES.items():
        if any(f in err for f in fam):
            return k
    return None


def group_of(text):
    """`order alone` (a rule here covers it), `book`, `account` or `other`."""
    if family_of(text):
        return "order alone"
    for name, parts in GROUPS:
        if any(p in text for p in parts):
            return name
    return "other"


def exempt_from_min_value(leg):
    """Exception fitted on the first file (docs/MARGIN_AND_LIMITS.md): a trigger
    order (take profit or stop loss) is never refused for its value."""
    return "trigger" in leg.order["t"]


def tag_of(leg):
    o = leg.order
    t = "trigger" if "trigger" in o["t"] else o["t"]["limit"]["tif"]
    return (leg.kind, "r" if o.get("r") else "-", t)


class Score:
    """All recorded refusals of a file against the combined rules, each leg once.

    Correct: the rule of family F says refuse and native refused with a text of F.
    A refusal native gave for another reason than the rule's is never correct."""

    def __init__(self):
        self.legs = self.refused = self.accepted = self.correct = self.uncovered = 0
        self.wrong_refuse_legs = self.other_reason = 0
        keys = ("recorded", "correct", "missed", "untested", "wrong_refuse")
        self.family = {k: dict.fromkeys(keys, 0) for k in FAMILIES}

    def add(self, err, preds):
        """preds: family -> does the rule say refuse; a family that could not be
        tested on this leg is absent."""
        self.legs += 1
        if err is None:
            self.accepted += 1
            for k, p in preds.items():
                self.family[k]["wrong_refuse"] += p
            self.wrong_refuse_legs += any(preds.values())
            return
        self.refused += 1
        k = family_of(err)
        if k is None:
            self.uncovered += 1
        else:
            f = self.family[k]
            f["recorded"] += 1
            f["untested" if k not in preds else "correct" if preds[k] else "missed"] += 1
            if preds.get(k):
                self.correct += 1
                return
        self.other_reason += any(preds.values())


class Scan:
    def __init__(self):
        names = ("tick", "lot", "lot, no trigger exception", "minvalue", "minvalue, no trigger exception", "expiry")
        self.tallies = {k: Tally() for k in names}
        self.unknown = collections.Counter()
        self.skipped = 0
        self.score = Score()


def rule_scan(block_iter, meta):
    scan = Scan()
    t = scan.tallies
    for b in block_iter:
        for leg in legs(b):
            preds = {"expiry": expired(leg)}
            _leg_rules(leg, meta, scan, preds)
            t["expiry"].add(preds["expiry"], leg.err, FAMILIES["expiry"], (leg.kind, leg.level))
            scan.score.add(leg.err, preds)
    return scan


def _leg_rules(leg, meta, scan, preds):
    """Tick, lot and minimum value on one order leg; fills preds and the tallies."""
    t, o = scan.tallies, leg.order
    if o is None:
        return
    if leg.err is not None and leg.err.startswith(SKIP):
        scan.skipped += 1
        return
    m = meta.get(o["a"])
    if m is None:
        scan.unknown[leg.kind] += 1
        return
    sz_dec, is_spot, usdc = m
    tag = tag_of(leg)
    size_tag = tag + (("size 0",) if _dec(o["s"]) == 0 else ())
    preds["tick"] = not px_ok(o["p"], sz_dec, is_spot)
    preds["lot"] = not sz_ok(o["s"], sz_dec, allow_zero="trigger" in o["t"])
    t["tick"].add(preds["tick"], leg.err, FAMILIES["tick"], tag)
    t["lot"].add(preds["lot"], leg.err, FAMILIES["lot"], size_tag)
    t["lot, no trigger exception"].add(not sz_ok(o["s"], sz_dec), leg.err, FAMILIES["lot"], size_tag)
    if usdc:
        low = below_min_value(o["p"], o["s"])
        preds["minvalue"] = low and not exempt_from_min_value(leg)
        t["minvalue"].add(preds["minvalue"], leg.err, FAMILIES["minvalue"], size_tag)
        t["minvalue, no trigger exception"].add(low, leg.err, FAMILIES["minvalue"], size_tag)


def print_rules(name, scan, out=sys.stdout):
    t = scan.tallies
    print(f"[{name}] order legs with unknown asset id (skipped): {dict(scan.unknown)}", file=out)
    print(f"[{name}] order legs whose whole action expired or hit the abstraction limit (skipped): {scan.skipped}", file=out)
    print(f"[{name}] order legs in another quote token (left out of minvalue): {t['tick'].n - t['minvalue'].n}", file=out)
    for k, x in t.items():
        print(
            f"{name}\t{k}\tn={x.n}\tright_refuse={x.right_refuse}\tright_accept={x.right_accept}"
            f"\twrong_accept={x.wrong_accept}\twrong_refuse={x.wrong_refuse}\tmasked={x.masked}",
            file=out,
        )
        for (cat, tag), n in x.diag.most_common():
            print(f"    {cat}\t{tag}\tn={n}", file=out)


def print_score(named, out=sys.stdout):
    """One Markdown table for all files: recorded refusals against the rules."""

    def row(label, name, recorded, correct, missed, untested, wrong):
        share = f"{100 * correct / recorded:.2f} %" if recorded else "-"
        print(f"| {label} | {name} | {recorded:,} | {correct:,} ({share}) | {missed} | {untested} | {wrong} |", file=out)

    print("| Refusal kind | File | recorded refusals | predicted correctly | missed | not testable | accepted legs wrongly refused |", file=out)
    print("|---|---|---:|---:|---:|---:|---:|", file=out)
    for k, label in (("tick", "tick"), ("lot", "lot and zero size"), ("minvalue", "minimum value"), ("expiry", "expiry")):
        for name, s in named:
            f = s.family[k]
            row(label, name, f["recorded"], f["correct"], f"{f['missed']:,}", f"{f['untested']:,}", f"{f['wrong_refuse']:,}")
    for name, s in named:
        missed, untested = (sum(f[x] for f in s.family.values()) for x in ("missed", "untested"))
        row("covered kinds together", name, s.refused - s.uncovered, s.correct, f"{missed:,}", f"{untested:,}", f"{s.wrong_refuse_legs:,}")
    for name, s in named:
        row("kinds no rule covers", name, s.uncovered, 0, f"{s.uncovered:,}", "-", "-")
    for name, s in named:
        untested = sum(f["untested"] for f in s.family.values())
        row("**all recorded refusals**", name, s.refused, s.correct, f"{s.refused - s.correct - untested:,}", f"{untested:,}", f"{s.wrong_refuse_legs:,}")
    for name, s in named:
        print(f"{name}: legs={s.legs:,} accepted={s.accepted:,} refused={s.refused:,}; refused for another reason than the rule that fired={s.other_reason:,}", file=out)


def oid_gaps(b):
    """Do refused order legs use an order id? Order ids handed out in a block
    form a run; holes in the run, compared with the refused legs, show it."""
    oids = set()
    refused = 0
    bundles = b["abci_block"]["signed_action_bundles"]
    for (_, bd), (_, rs) in zip(bundles, b["resps"]["Full"]):
        for sa, r in zip(bd["signed_actions"], rs):
            if r["res"]["status"] != "ok" or sa["action"].get("type") not in ("order", "batchModify"):
                continue
            data = r["res"]["response"].get("data") or {}
            for s in data.get("statuses", []):
                if isinstance(s, dict) and "error" in s:
                    refused += 1
                elif isinstance(s, dict):
                    for k in ("resting", "filled"):
                        if k in s and "oid" in s[k]:
                            oids.add(s[k]["oid"])
    span = (max(oids) - min(oids) + 1) if oids else 0
    return {"oids": len(oids), "span": span, "missing": span - len(oids), "refused_order_legs": refused}


def labels(text):
    """Count labels of the rule rows (`| R<id> | ...`); a row that does not hold
    exactly one label word is returned as bad."""
    count, bad = collections.Counter(), []
    for line in text.splitlines():
        m = re.match(r"\| (R\d+[a-z]?) \|", line)
        if not m:
            continue
        words = re.findall(r"\b(VERIFIED|OBSERVED|GUESS)\b", line)
        if len(words) == 1 and f"| {words[0]} |" in line:
            count[words[0]] += 1
        else:
            bad.append(m.group(1))
    return count, bad


class Detail:
    """Refusal texts by order kind, reduce-only flag and tif, and the numbers inside them."""

    def __init__(self):
        self.tags = collections.Counter()
        self.numbers = collections.defaultdict(collections.Counter)

    def add_block(self, b):
        for leg in legs(b):
            if leg.err is None or leg.order is None:
                continue
            f = fold(leg.err)
            self.tags[(f, tag_of(leg))] += 1
            if "<n>%" in f or "Max is" in f or "Required" in f:
                self.numbers[f][re.search(r"\d+(\.\d+)?", leg.err).group(0)] += 1


def main(argv):
    if len(argv) < 3 or argv[1] not in ("census", "rules", "detail", "oids", "labels") or (argv[1] == "rules" and "--meta" not in argv):
        print(__doc__)
        return 2
    cmd = argv[1]
    if cmd == "labels":
        with open(argv[2]) as f:
            count, bad = labels(f.read())
        print(f"rules={sum(count.values())}", *(f"{k}={count[k]}" for k in ("VERIFIED", "OBSERVED", "GUESS")), "bad rows:", bad)
        return 1 if bad else 0
    limit = None
    if "--limit" in argv:
        limit = int(argv[argv.index("--limit") + 1])
    if cmd == "oids":
        # split blocks by whether any order leg was refused: if refused legs used
        # no order id, the blocks with none refused and the rest would have the
        # same share of holes
        split = {True: collections.Counter(), False: collections.Counter()}
        for b in blocks(argv[2], limit):
            g = oid_gaps(b)
            s = split[g["refused_order_legs"] > 0]
            s.update(g)
            s["blocks"] += 1
            s["blocks_with_hole"] += g["missing"] > 0
        print("blocks with no refused order leg:", dict(split[False]))
        print("blocks with refused order legs:", dict(split[True]))
        return 0
    if cmd == "detail":
        d = Detail()
        for b in blocks(argv[2], limit):
            d.add_block(b)
        for (f, tag), n in d.tags.most_common():
            print(f"n={n}\t{tag}\t{f}")
        for f, c in d.numbers.items():
            print("numbers", f, dict(c.most_common(12)))
        return 0
    if cmd == "census":
        print_census(census(blocks(argv[2], limit)))
        return 0
    meta = load_meta(argv[argv.index("--meta") + 1])
    named = []
    for flag, name in (("--fit", "fit"), ("--report", "report")):
        path = argv[argv.index(flag) + 1]
        scan = rule_scan(blocks(path, limit), meta)
        print_rules(name, scan)
        named.append(("A (fitted on)" if name == "fit" else "B (held out, partly seen)", scan.score))
    print_score(named)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
