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
      Actions of several legs that got one error are one leg in every command;
      census prints how many there are and how many legs that leaves out.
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
  counts FILE [FILE ...] [--limit N]
      Four counts for the rules that need account state, one pass per file and
      one table: how many refusals each rule owns and what the file shows of it.
  sticky | band | oicap | openorders FILE [FILE ...] [--limit N]
      One of the four counts alone: the abstraction limit (does it stick for
      the day), the price band (above or below the reference), the assets at
      the open-interest cap, the open-order limit (resting orders proved).

Tests: `python3 -I scripts/test_margin_scan.py`.
"""

import calendar
import collections
import json
import re
import statistics
import sys
import time
from decimal import Decimal, InvalidOperation

KINDS = ("order", "modify", "batchModify", "cancel", "cancelByCloid")


class Leg:
    """One order, modify or cancel leg and the answer native gave it."""

    __slots__ = ("kind", "order", "cancel", "err", "level", "time_ms", "expires_ms", "vault", "grouping", "user", "target", "status", "unanswered")

    def __init__(self, kind, order, cancel, err, level, time_ms, expires_ms, vault, grouping, user=None, target=None, status=None, unanswered=0):
        self.unanswered = unanswered  # further legs of the action that got no answer of their own
        self.user = user  # the account native answered for (the vault when one is named)
        self.target = target  # oid or cloid a modify leg replaces
        self.status = status  # native's raw status of the leg, None for a whole-action answer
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


def paired(items, answers, what):
    """`zip` for lists that must have one entry each: a cut or damaged file is an
    error here, not a few legs fewer in every count."""
    if len(items) != len(answers):
        raise ValueError(f"{len(items)} {what} but {len(answers)} answers")
    return zip(items, answers)


def _status_err(s):
    if isinstance(s, dict) and "error" in s:
        return s["error"]
    return None


def answered(items, statuses):
    """The legs with their answers, and the number of legs left without one.

    Native answers some actions of several legs with one error. Which legs it
    looked at is not in the answer, so the error counts for the first leg only.
    Any other difference in length is an error."""
    if len(items) > 1 and len(statuses) == 1 and _status_err(statuses[0]) is not None:
        return [(items[0], statuses[0])], len(items) - 1
    return list(paired(items, statuses, "legs")), 0


def legs(b):
    """Yield every order, modify and cancel leg of one block with native's answer."""
    t_ms = block_time_ms(b["abci_block"]["time"])
    bundles = b["abci_block"]["signed_action_bundles"]
    resps = b["resps"]["Full"]
    for (_, bd), (_, rs) in paired(bundles, resps, "bundles"):
        for sa, r in paired(bd["signed_actions"], rs, "actions"):
            act = sa["action"]
            kind = act.get("type")
            if kind not in KINDS:
                continue
            res = r["res"]
            expires = sa.get("expiresAfter")
            vault = sa.get("vaultAddress") is not None
            grouping = act.get("grouping")
            user = r.get("user")
            targets = None
            if kind == "order":
                items = [(o, None) for o in act["orders"]]
            elif kind == "modify":
                items, targets = [(act["order"], None)], [act.get("oid")]
            elif kind == "batchModify":
                items, targets = [(m["order"], None) for m in act["modifies"]], [m.get("oid") for m in act["modifies"]]
            else:
                items = [(None, c) for c in act["cancels"]]
            targets = targets or [None] * len(items)
            if res["status"] != "ok":
                for (o, c), tg in zip(items, targets):
                    yield Leg(kind, o, c, str(res["response"]), "action", t_ms, expires, vault, grouping, user, tg)
                continue
            resp = res["response"]
            data = resp.get("data") if isinstance(resp, dict) else None
            statuses = data.get("statuses") if isinstance(data, dict) else None
            if statuses is None:
                # modify answers {"type": "default"}: the single leg was accepted
                statuses = [None] * len(items)
            pairs, unanswered = answered(items, statuses)
            for ((o, c), s), tg in zip(pairs, targets):
                yield Leg(kind, o, c, _status_err(s), "leg", t_ms, expires, vault, grouping, user, tg, s, unanswered)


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
        self.one_error = collections.Counter()  # actions of several legs with one error
        self.unanswered = collections.Counter()  # their legs after the first, not in total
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
            if leg.unanswered:
                c.one_error[leg.kind] += 1
                c.unanswered[leg.kind] += leg.unanswered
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
        print(f"{kind}\tone error for several legs: actions={c.one_error[kind]}\tlegs without an answer, not in legs={c.unanswered[kind]}", file=out)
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
    for (_, bd), (_, rs) in paired(bundles, b["resps"]["Full"], "bundles"):
        for sa, r in paired(bd["signed_actions"], rs, "actions"):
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


# ---- four counts for rules that need account state ------------------------
# Each count sees every leg once, in block order, and owns one refusal text.
# None of them prints a user address.

def _spread(xs, fmt="{:.4g}"):
    """'min/median/max' of a list of numbers, or '-' when it is empty."""
    if not xs:
        return "-"
    return "/".join(fmt.format(x) for x in (min(xs), statistics.median(xs), max(xs)))


class Sticky:
    """Abstraction limit: once a user is refused for it, does every later
    order and batchModify leg of that user get the same answer that UTC day?"""

    name, text = "abstraction limit", "Too many abstraction operations"

    def __init__(self):
        self.first = set()  # (user, UTC day) with at least one refusal
        self.with_exception = set()
        self.refusals = self.later = 0
        self.answers = collections.Counter()

    def leg(self, leg):
        if leg.kind not in ("order", "batchModify"):
            return
        hit = leg.err is not None and self.text in leg.err
        key = (leg.user, leg.time_ms // 86_400_000)
        self.refusals += hit
        if key not in self.first:
            if hit:
                self.first.add(key)
            return
        self.later += 1
        if not hit:
            self.with_exception.add(key)
            answer = "accepted" if leg.err is None else "refused: " + fold(leg.err)
            self.answers[(answer, "reduce-only" if leg.order.get("r") else "not reduce-only")] += 1

    def block_end(self):
        pass

    def result(self):
        accepted = sum(n for (a, _), n in self.answers.items() if a == "accepted")
        exceptions = sum(self.answers.values())
        return {"users": len(self.first), "refusals": self.refusals, "later_legs": self.later, "exceptions": exceptions,
                "accepted": accepted, "other_refusal": exceptions - accepted, "users_with_exception": len(self.with_exception)}

    def row(self):
        r = self.result()
        return (r["refusals"], f"{r['users']:,} users",
                f"{r['later_legs']:,} later order and batchModify legs of those users that day; {r['exceptions']:,} got another answer "
                f"({r['accepted']:,} accepted, {r['other_refusal']:,} refused otherwise), from {r['users_with_exception']:,} users")

    def detail(self):
        return [f"another answer n={n}\t{flag}\t{answer}" for (answer, flag), n in self.answers.most_common(8)]


class Band:
    """Price band: is a refused price above or below the reference, and by how
    much? The reference is not in the blocks. It is estimated as the median
    price of the limit legs native accepted for the asset in the same block,
    else the last such price in an earlier block."""

    name, text = "price band", "away from the reference price"

    def __init__(self):
        self.last, self.block_px, self.pending = {}, {}, []
        self.buy = self.sell = self.no_reference = self.same_block = self.earlier_block = 0
        self.above, self.below = [], []

    def leg(self, leg):
        o = leg.order
        if o is None:
            return
        if leg.err is None:
            px = _dec(o["p"])
            if px and "limit" in o["t"]:
                self.block_px.setdefault(o["a"], []).append(px)
        elif self.text in leg.err:
            self.pending.append((o["a"], bool(o["b"]), _dec(o["p"])))

    def block_end(self):
        for asset, buy, px in self.pending:
            self.buy += buy
            self.sell += not buy
            here = self.block_px.get(asset)
            ref = statistics.median(here) if here else self.last.get(asset)
            if ref is None or px is None:
                self.no_reference += 1
                continue
            self.same_block += bool(here)
            self.earlier_block += not here
            ratio = float(px / ref)
            (self.above if ratio > 1 else self.below).append(ratio)
        for asset, pxs in self.block_px.items():
            self.last[asset] = pxs[-1]
        self.pending.clear()
        self.block_px.clear()

    def result(self):
        return {"refusals": self.buy + self.sell, "buy": self.buy, "sell": self.sell, "above": len(self.above), "below": len(self.below),
                "no_reference": self.no_reference, "same_block": self.same_block, "earlier_block": self.earlier_block,
                "ratios_above": sorted(self.above), "ratios_below": sorted(self.below)}

    def row(self):
        return (self.buy + self.sell, f"{self.buy:,} buys, {self.sell:,} sells",
                f"{len(self.below):,} below the reference (price/reference min/median/max {_spread(self.below)}), "
                f"{len(self.above):,} above ({_spread(self.above)}), {self.no_reference:,} with no reference")

    def detail(self):
        return [f"reference from the same block n={self.same_block}, from an earlier block n={self.earlier_block}"]


class OiCap:
    """Open-interest cap: which assets show the refusal, and does native accept
    an order that is not reduce-only on the asset between two refusals?"""

    name, text = "open-interest cap", "open interest is at cap"

    def __init__(self):
        self.assets = {}
        self.waiting = collections.Counter()  # accepted legs since the asset's last refusal

    def leg(self, leg):
        o = leg.order
        if o is None:
            return
        asset = o["a"]
        if leg.err is None:
            if asset in self.assets and not o.get("r"):
                self.waiting[asset] += 1
        elif self.text in leg.err:
            row = self.assets.setdefault(asset, {"increase": 0, "flip": 0, "accepted_between": 0})
            row["flip" if "flip position" in leg.err else "increase"] += 1
            row["accepted_between"] += self.waiting.pop(asset, 0)

    def block_end(self):
        pass

    def result(self):
        return self.assets

    def row(self):
        rows = self.assets.values()
        inc, flip = sum(r["increase"] for r in rows), sum(r["flip"] for r in rows)
        moving = sum(1 for r in rows if r["accepted_between"])
        return (inc + flip, f"{len(self.assets)} assets",
                f"increase {inc:,}, flip {flip:,}; assets where an order that is not reduce-only was accepted between two refusals: {moving}")

    def detail(self):
        rows = sorted(self.assets.items(), key=lambda kv: (-kv[1]["increase"] - kv[1]["flip"], kv[0]))
        return [f"asset={a}\tincrease={r['increase']}\tflip={r['flip']}\taccepted_between={r['accepted_between']}" for a, r in rows]


class OpenOrders:
    """Open-order limit: how many resting orders did a refused user provably
    have at the first refusal? Proof of one order: after the refusal the user
    cancels or modifies it with success, and it was placed before the refusal
    (its oid is not above the highest oid native had answered with by then, or
    its cloid is on no leg the user sent after the refusal). Orders that were
    filled, or never touched again in the file, are not seen: the number is a
    lower bound."""

    name, text = "open-order limit", "Too many open orders"

    def __init__(self):
        self.max_oid = self.out_of_order = self.refusals = 0
        self.users = {}  # user -> [oid floor, proved orders, cloids sent after the refusal]

    def leg(self, leg):
        u = self.users.get(leg.user)
        if u is not None:
            self._proof(u, leg)
        if leg.err is not None and self.text in leg.err:
            self.refusals += 1
            if u is None:
                self.users[leg.user] = [self.max_oid, set(), set()]
        s = leg.status
        for k in ("resting", "filled") if isinstance(s, dict) else ():
            oid = s[k].get("oid") if isinstance(s.get(k), dict) else None
            if oid is not None:
                self.out_of_order += oid < self.max_oid
                self.max_oid = max(self.max_oid, oid)

    @staticmethod
    def _proof(u, leg):
        floor, proved, after = u
        if leg.err is None:
            ref = leg.target if leg.cancel is None else leg.cancel.get("o", leg.cancel.get("cloid"))
            if isinstance(ref, int):
                if ref <= floor:
                    proved.add(ref)
            elif isinstance(ref, str) and ref not in after:
                proved.add(ref)
        if leg.order is not None and leg.order.get("c"):
            after.add(leg.order["c"])

    def block_end(self):
        pass

    def result(self):
        proved = sorted(len(u[1]) for u in self.users.values())
        return {"users": len(proved), "refusals": self.refusals, "proved": proved, "smallest": min(proved, default=None),
                "largest": max(proved, default=None), "users_at_1000": sum(1 for n in proved if n >= 1000),
                "oids_out_of_order": self.out_of_order}

    def row(self):
        r = self.result()
        return (r["refusals"], f"{r['users']:,} users",
                f"resting orders proved per user at the first refusal, min/median/max {_spread(r['proved'], '{:,.0f}')}; "
                f"users proved at 1,000 or more: {r['users_at_1000']:,}")

    def detail(self):
        p = self.result()["proved"]
        cuts = (("0", 0, 0), ("1 to 99", 1, 99), ("100 to 999", 100, 999), ("1,000 or more", 1000, float("inf")))
        split = ", ".join(f"{label}: {sum(1 for n in p if lo <= n <= hi)}" for label, lo, hi in cuts)
        return [f"users by proved orders: {split}", f"answers with an order id below an earlier one (the oid test assumes ids only rise): {self.out_of_order}"]


def all_counts():
    return [Sticky(), Band(), OiCap(), OpenOrders()]


def run_counts(block_iter, counts):
    """One pass over the blocks. Returns (counts, legs, refused legs)."""
    n = refused = 0
    for b in block_iter:
        for leg in legs(b):
            n += 1
            refused += leg.err is not None
            for c in counts:
                c.leg(leg)
        for c in counts:
            c.block_end()
    return counts, n, refused


def abstraction_sticky(block_iter):
    return run_counts(block_iter, [Sticky()])[0][0].result()


def band_direction(block_iter):
    return run_counts(block_iter, [Band()])[0][0].result()


def oi_cap_set(block_iter):
    return run_counts(block_iter, [OiCap()])[0][0].result()


def open_orders_from_below(block_iter):
    return run_counts(block_iter, [OpenOrders()])[0][0].result()


def print_counts(named, out=sys.stdout):
    """One Markdown table for all files, then the detail lines of each count."""

    def share(n, refused):
        return f"{100 * n / refused:.2f} %" if refused else "0.00 %"

    print("| Rule | File | refusal legs | share of refused legs | owners | finding |", file=out)
    print("|---|---|---:|---:|---|---|", file=out)
    for i in range(len(named[0][1][0])):
        for name, (counts, _, refused) in named:
            n, owners, finding = counts[i].row()
            print(f"| {counts[i].name} | {name} | {n:,} | {share(n, refused)} | {owners} | {finding} |", file=out)
    for name, (counts, n_legs, refused) in named:
        n = sum(c.row()[0] for c in counts)
        print(f"| the four together | {name} | {n:,} | {share(n, refused)} | - | all legs {n_legs:,}, refused legs {refused:,} |", file=out)
    for name, (counts, _, _) in named:
        for c in counts:
            for line in c.detail():
                print(f"[{name}] {c.name}: {line}", file=out)


COUNTS = {"sticky": Sticky, "band": Band, "oicap": OiCap, "openorders": OpenOrders}


def main(argv):
    known = ("census", "rules", "detail", "oids", "labels", "counts", *COUNTS)
    if len(argv) < 3 or argv[1] not in known or (argv[1] == "rules" and "--meta" not in argv):
        print(__doc__)
        return 2
    cmd = argv[1]
    if cmd == "counts" or cmd in COUNTS:
        limit = int(argv[argv.index("--limit") + 1]) if "--limit" in argv else None
        paths = argv[2:argv.index("--limit")] if "--limit" in argv else argv[2:]
        make = all_counts if cmd == "counts" else (lambda: [COUNTS[cmd]()])
        print_counts([(p.rsplit("/", 1)[-1], run_counts(blocks(p, limit), make())) for p in paths])
        return 0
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
