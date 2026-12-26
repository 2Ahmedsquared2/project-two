#!/usr/bin/env python3
"""How many recorded Hyperliquid blocks hold nothing our engine cannot reproduce.

Input: a block file with one JSON block per line (`abci_block`, `resps.Full`,
`height`), streamed line by line. Output: counts, action type names, key names
and folded texts; no address, hash or raw block.

Run with `python3 -I scripts/block_count.py <command> ...`:

  count FILE --meta M [--json OUT] [--handled KEYS|none] [--limit N]
      Blocks with no known blocker, the same if all builder approvals were
      known, blocks per blocker, and how the number grows as blockers are
      handled in the order of STEPS. `--meta M` (the folder of
      `docs/MARGIN_AND_LIMITS.md`, section Commands) holds the price and size
      grids. `--json` writes the blocker keys of every block and, as `unsettled`,
      what the files cannot settle about it (UNSETTLED). `--handled`
      replaces the HANDLED set, to ask "what if".
  types FILE [--handled KEYS|none] [--limit N]
      Census of every action type that is not order flow. It has no grids, so
      it does not see blockers from tick, lot or minimum value.
  firings FILE [FILE ...] [--limit N]
      `scheduleCancel` times that pass with no later call of the same user, and
      what later cancels of that user's orders are answered. Files are read in
      the order given and schedules carry over, so give them in height order.

The number is an upper bound: a block can also diverge for a reason that the
block does not show (a liquidation, a TWAP slice, a wrong book before it).

The engine is not run: the files hold no starting book. Each leg gets the
engine's rule, and native's answer shows whether it crossed. Where the engine
counts an undecided leg by name (`HlExecEngine::undecided_legs`), the blocker has
that name; a test reads the names from the Rust source.

Tests: `python3 -I scripts/test_block_count.py`.
"""

import argparse
import collections
import json
import os
import re
import sys
from decimal import Decimal

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import margin_scan as ms  # noqa: E402
import refusal_scan as rs  # noqa: E402
import vault_scan as vs  # noqa: E402

# The blocker keys the engine handles at this commit. A PR that makes the engine
# handle one more moves its key in here, in the same PR, and quotes `count`
# before and after. What the engine does: header of crates/p2-node/src/hl_exec_engine.rs.
# A refusal in here is given with native's text; where the engine's answer differs
# or is left out, the block carries a `mis:`, `modify:` or UNDECIDED key instead.
HANDLED = frozenset({"shape:vault", "ref:tick", "ref:lot", "ref:zerosize", "ref:minvalue"})
# The engine's own names for orders it leaves undecided.
BUILDER = "builder-approval-unknown"
UNDECIDED = ("minvalue-taker", "minvalue-taker-no-ref", "minvalue-taker-limit", "minvalue-spot-sell", "minvalue-spot-quote")
# Unsupported in the engine without a name of their own, and wrong answers.
MIS_GRID, MIS_VALUE = "mis:grid", "mis:minvalue"
LEFT_OUT = ("modify:grid", "modify:minvalue", "modify:no-match", "grid-unrecorded", MIS_GRID, MIS_VALUE)
# Not a blocker, but the recorded answer does not show that there is none.
UNKNOWN_ASSET, GTC_REFUSED, MODIFY_CROSS = "unknown-asset", "gtc-refused-value", "modify-may-cross"
UNSETTLED = (
    (GTC_REFUSED, "a Gtc refused for its value is taken as resting; had it crossed, the engine would leave it undecided"),
    (MODIFY_CROSS, "a single modify, whose answer hides if it crossed; had it crossed, the engine would leave it undecided"),
    (UNKNOWN_ASSET, "an order or cancel leg on an asset id not in --meta"),
)

FLOW = frozenset({*vs.FLOW, "noop"})
SHAPES = (
    "shape:vault", "shape:vault-user", "shape:user-null", "shape:tpsl-grouping", "shape:reduce-only-leg",
    "shape:trigger-leg", "shape:other-tif", "shape:modify-fill",
)
# Refusals the engine gives itself, with native's text: not a blocker.
BOOK_TEXTS = ("immediately matched, bbo was", "could not immediately match", "never placed, already canceled",
              "Cannot modify canceled or filled", "already expired")
# blocker key -> what the text holds; the first match wins, no match is `ref:other`
REFUSALS = (
    ("alo-no-bbo", "would have immediately matched"),
    ("tick", "divisible by tick size"), ("tick", "invalid price"), ("lot", "invalid size"),
    ("minvalue", "minimum value of"), ("margin", "Insufficient margin"), ("spotbal", "Insufficient spot balance"),
    ("openorders", "Too many open orders"), ("abstraction", "Too many abstraction"),
    ("reduceonly-refusal", "Reduce only order would increase"), ("oicap", "open interest is at cap"),
    ("band", "away from the reference price"), ("zerosize", "zero size"),
)
# The order in which blockers are planned to be handled.
STEPS = (
    ("1 builder approvals", {BUILDER}),
    ("2 minimum value of orders that fill at once, and on spot", set(UNDECIDED)),
    ("3 modify legs that fill or are refused, post-only refusal without bbo, wrong predictions",
     {"shape:modify-fill", "ref:alo-no-bbo", *LEFT_OUT}),
    ("4 scheduleCancel", {"act:scheduleCancel"}),
    ("5 reduce-only legs (positions)", {"shape:reduce-only-leg", "ref:reduceonly-refusal"}),
    ("6 margin refusal, updateLeverage, updateIsolatedMargin", {"ref:margin", "act:updateLeverage", "act:updateIsolatedMargin"}),
    ("7 spot balance refusal", {"ref:spotbal"}),
    ("8 trigger legs, TP/SL grouping, other tif", {"shape:trigger-leg", "shape:tpsl-grouping", "shape:other-tif"}),
    ("9 abstraction and open-order limits, OI cap, band",
     {"ref:abstraction", "ref:openorders", "ref:oicap", "ref:band", "act:userSetAbstraction", "act:agentSetAbstraction"}),
    ("10 unknown user, other refusals", {"shape:user-null", "shape:vault-user", "ref:other"}),
    ("11 every other action type", None),
)
NOT_MEASURED = ("reproduced exactly: not measured (the recorded files hold no book diffs from native "
                "and no starting book; needs host session 1)")


def norm(text):
    """One line; coin names of builder dexes, asset ids, hex and numbers folded."""
    text = re.sub(r"\b[A-Za-z]\w*:[A-Za-z0-9]\w*", "<coin>", " ".join(text.split()))
    return ms.fold(text)


def refusal_key(text):
    """The blocker key of a refusal text, or None when the engine gives it itself."""
    if any(x in text for x in BOOK_TEXTS):
        return None
    return "ref:" + next((k for k, x in REFUSALS if x in text), "other")


def items(act):
    """Number of legs of an order-flow action."""
    return len(act["cancels"]) if "cancels" in act else len(vs.order_legs(act)) or 1


def errors(act, r):
    """Yield (text, legs refused with it) for one order-flow action."""
    if r["res"]["status"] != "ok":
        yield str(r["res"]["response"]), items(act)
        return
    for s in vs.statuses(r) or ():
        if isinstance(s, dict) and "error" in s:
            yield s["error"], 1


def grouping_ok(g):
    """`priority_of` in hl_exec_engine.rs: "na", or {"p": N} and nothing else."""
    if isinstance(g, dict) and len(g) == 1:
        p = g.get("p")
        return type(p) is int and 0 <= p < 2**64
    return g == "na"


def action_shapes(sa, r):
    """Blocker keys that the form of one order-flow action gives."""
    act, kind = sa["action"], sa["action"]["type"]
    if r.get("user") is None:
        yield "shape:user-null"
    vault, user = sa.get("vaultAddress"), r.get("user")
    if vault is not None:
        yield "shape:vault"
        if user is not None and user.lower() != vault.lower():
            yield "shape:vault-user"
    expired = r["res"]["status"] != "ok" and "already expired" in str(r["res"]["response"])
    if kind == "order":
        if not expired and act.get("builder") is not None:
            yield BUILDER
        if not grouping_ok(act.get("grouping")):
            yield "shape:tpsl-grouping"
    for o in vs.order_legs(act):
        if o.get("r"):
            yield "shape:reduce-only-leg"
        t = o.get("t", {})
        if "trigger" in t:
            yield "shape:trigger-leg"
        elif t.get("limit", {}).get("tif") not in vs.OK_TIF:
            yield "shape:other-tif"
    if kind == "batchModify" and any(isinstance(s, dict) and "filled" in s for s in vs.statuses(r) or ()):
        yield "shape:modify-fill"


def grid_text(px, sz):
    """The engine's refusal of an order with these faults (`grid_fault` in
    hl_exec_engine.rs), or None where it has no answer."""
    if px in ("zero", "decimals"):
        return "Order has invalid price."
    if sz == "lot":
        return "Order has invalid size."
    if px and sz:
        return None
    return "Price must be divisible by tick size." if px else "Order has zero size."


def taker_key(o, value, ref):
    """`too_small_to_take` in crates/hl-exec/src/engine.rs, for an order that crosses."""
    if ref is None or ref <= 0:
        return "minvalue-taker-no-ref" if value < 20 else None
    if ref * Decimal(o["s"]) < Decimal("10.01"):
        return "minvalue-taker"
    return "minvalue-taker-limit" if o["t"]["limit"]["tif"] == "Gtc" and value < rs.MIN_VALUE else None


def leg_key(kind, o, err, status, rule):
    """The blocker that the grid or the minimum value gives one order leg, or None.
    Legs that another key already blocks (reduce-only, trigger) are not judged."""
    m, tif = rule.meta.get(o["a"]), o.get("t", {}).get("limit", {}).get("tif")
    if m is None or o.get("r") or tif not in vs.OK_TIF or (err is not None and err.startswith(ms.SKIP)):
        return None
    sz_decimals, spot, usdc = m
    family = ms.family_of(err) if err is not None else None
    px, sz = rs.px_fault(o["p"], sz_decimals, spot), rs.sz_fault(o["s"], sz_decimals)
    if px or sz:
        text = grid_text(px, sz)
        if text is None:
            return "grid-unrecorded"
        if kind == "modify" or (kind == "batchModify" and "zero size" not in text):
            return "modify:grid"
        return None if err is not None and text in err else MIS_GRID
    if family in ("tick", "lot"):
        return MIS_GRID
    refused = family == "minvalue"
    if err is not None and not refused:
        return None
    value = Decimal(o["p"]) * Decimal(o["s"])
    # Refused for a value that is enough at its limit price: a Gtc that crossed.
    crossed = tif == "Ioc" or (isinstance(status, dict) and "filled" in status) or (refused and tif == "Gtc" and value >= rs.MIN_VALUE)
    if crossed:
        return taker_key(o, value, rule.reference(o["a"])) or (MIS_VALUE if refused else None)
    if value >= rs.MIN_VALUE:
        return MIS_VALUE if refused else None
    if spot and not usdc:
        return "minvalue-spot-quote"
    if spot and not o["b"]:
        return "minvalue-spot-sell"
    if kind == "modify" or (spot and kind == "batchModify"):
        return "modify:minvalue"
    return None if refused and f"minimum value of {'10 USDC' if spot else '$10'}" in err else MIS_VALUE


def modify_may_cross(o, rule):
    """A single `modify` that worked answers `default`, whether its order rests or
    fills. True when the engine would leave the order undecided if it filled."""
    if o["a"] not in rule.meta or o.get("r") or o.get("t", {}).get("limit", {}).get("tif") != "Gtc":
        return False
    return taker_key(o, Decimal(o["p"]) * Decimal(o["s"]), rule.reference(o["a"])) is not None


class BlockScan:
    """Blocker keys of one block and the facts the report needs about it."""

    __slots__ = ("keys", "other", "unsettled")

    def __init__(self):
        self.keys = set()
        self.other = collections.Counter()  # folded `ref:other` text -> legs
        self.unsettled = set()  # names of UNSETTLED


def scan_block(b, rule=None):
    """`rule`: a `refusal_scan.ValueRule`, which keeps the reference prices from
    block to block; without it tick, lot and minimum value are not judged."""
    out = BlockScan()
    for sa, r in vs.actions(b):
        act = sa["action"]
        kind = act.get("type")
        if rule is not None:
            rule.see(act)
        if kind not in FLOW:
            out.keys.add(f"act:{kind}")
            continue
        out.keys.update(action_shapes(sa, r))
        for text, n in errors(act, r):
            key = refusal_key(text)
            if kind in ("modify", "batchModify") and "could not immediately match" in text:
                key = "modify:no-match"  # the engine has this text for an `order` only
            if key:
                out.keys.add(key)
            if key == "ref:other":
                out.other[norm(text)] += n
        if rule is not None:
            judge_legs(act, r, rule, out)
    return out


def judge_legs(act, r, rule, out):
    statuses = vs.statuses(r) or ()
    assets = [c.get("a", c.get("asset")) for c in act.get("cancels", ())]
    assets += [o["a"] for o in vs.order_legs(act)]
    if any(a not in rule.meta for a in assets):
        out.unsettled.add(UNKNOWN_ASSET)
    for i, o in enumerate(vs.order_legs(act)):
        err = vs.err_of(r, i)
        key = leg_key(act["type"], o, err, statuses[i] if i < len(statuses) else None, rule)
        if key:
            out.keys.add(key)
        elif err is not None and ms.family_of(err) == "minvalue":
            if o.get("t", {}).get("limit", {}).get("tif") == "Gtc":
                out.unsettled.add(GTC_REFUSED)
        elif err is None and act["type"] == "modify" and modify_may_cross(o, rule):
            out.unsettled.add(MODIFY_CROSS)


def remaining(keys, handled):
    """The blockers left in a block when `handled` is handled."""
    return keys - handled


def cumulative(sets, handled):
    """(blocks clear, name) now and after each step."""
    patterns = collections.Counter(sets)
    done = set(handled)

    def row(name):
        return sum(n for s, n in patterns.items() if not remaining(s, done)), name

    rows = [row("now (the handled set)")]
    for name, ks in STEPS:
        done |= ks if ks is not None else {k for s in patterns for k in s}
        rows.append(row(name))
    return rows


def open_blockers(sets, handled):
    """(key, blocks that carry it, blocks where it is the only one left), most blocks first."""
    carry, alone = collections.Counter(), collections.Counter()
    for s in sets:
        left = remaining(s, handled)
        carry.update(left)
        alone.update(left if len(left) == 1 else ())
    return [(k, n, alone[k]) for k, n in by_count(carry)]


def by_count(counter):
    return sorted(counter.items(), key=lambda kv: (-kv[1], str(kv[0])))


def run_count(args):
    rule = rs.ValueRule(ms.load_meta(args.meta))
    heights, sets, unsettled, carry = [], [], [], collections.Counter()
    other_legs, other_blocks = collections.Counter(), collections.Counter()
    interned = {}
    for b in ms.blocks(args.files[0], args.limit):
        s = scan_block(b, rule)
        keys = frozenset(s.keys)
        keys = interned.setdefault(keys, keys)
        heights.append(b.get("height"))
        sets.append(keys)
        carry.update(keys)
        other_legs.update(s.other)
        other_blocks.update(s.other.keys())
        unsettled.append(frozenset(s.unsettled))
    rows = cumulative(sets, args.handled)
    known = sum(not remaining(s, args.handled | {BUILDER}) for s in sets)
    print(f"blocks read: {len(sets)}")
    print(f"blocks with no known blocker at this commit: {rows[0][0]}")
    print(f"WHAT IF all builder approvals were known (they are not): {known}")
    print(NOT_MEASURED)
    print(f"handled set: {', '.join(sorted(args.handled)) or 'none'}")
    print("\nblocks that carry each blocker:")
    for k, n in by_count(carry):
        print(f"  {n:6d}  {k}{' (handled)' if k in args.handled else ''}")
    blockers = open_blockers(sets, args.handled)
    for name, top in (("the ten open blockers on the most blocks", blockers),
                      ("the ten that alone hold back the most blocks", sorted(blockers, key=lambda x: -x[2]))):
        print(f"\n{name} (blocks, blocks where it is the only one left):")
        for k, n, alone in top[:10]:
            print(f"  {n:6d}  {alone:6d}  {k}")
    print("\nblocks in the count above that these files cannot settle:")
    for name, what in UNSETTLED:
        clear = sum(name in u and not remaining(s, args.handled) for s, u in zip(sets, unsettled))
        print(f"  {clear:6d}  {what} ({sum(name in u for u in unsettled)} blocks in all)")
    print("\nblocks with no blocker left, step by step:")
    for n, name in rows:
        print(f"  {n:6d}  {name}")
    print("\nref:other by text, top 25 (legs, blocks):")
    for text, n in by_count(other_legs)[:25]:
        print(f"  {n:6d}  {other_blocks[text]:6d}  {text}")
    if args.json:
        with open(args.json, "w") as f:
            rows = ({"height": h, "blockers": sorted(s), "unsettled": sorted(u)} for h, s, u in zip(heights, sets, unsettled))
            f.write("[" + ",\n".join(map(json.dumps, rows)) + "]\n")


# ---- action types ---------------------------------------------------------

class TypeRow:
    def __init__(self):
        self.actions = self.blocks = self.only_type = self.only_today = 0
        self.answers = collections.Counter()  # ("ok", response type) or ("err", folded text) -> n
        self.keys = collections.Counter()
        self.raw = {"ok": set(), "err": set()}  # at most two distinct raw answers each

    def constant(self):
        n_ok, n_err = len(self.raw["ok"]), len(self.raw["err"])
        if n_ok + n_err == 1:
            return "always the same"
        return "same when ok, errors differ" if n_ok == 1 else "differs"


def key_names(act):
    """Key names of an action; one level deeper for a key that holds an object."""
    return ", ".join(sorted(f"{k}{{{','.join(sorted(v))}}}" if isinstance(v, dict) else k for k, v in act.items()))


class TypeCensus:
    def __init__(self, handled):
        self.handled = handled
        self.blocks = 0
        self.types = collections.defaultdict(TypeRow)
        self.inner = collections.Counter()  # multiSig: (inner type, status) -> n
        self.schedules = Schedules()

    def add_block(self, b):
        self.blocks += 1
        self.schedules.add_block(b)
        for sa, r in vs.actions(b):
            act, res = sa["action"], r["res"]
            kind = str(act.get("type"))
            if kind in FLOW:
                continue
            t, resp, status = self.types[kind], res["response"], res["status"]
            t.actions += 1
            t.keys[key_names(act)] += 1
            ok = status == "ok"
            t.answers[("ok", resp.get("type") if isinstance(resp, dict) else norm(str(resp))) if ok else ("err", norm(str(resp)))] += 1
            raw = t.raw["ok" if ok else "err"]
            if len(raw) < 2:
                raw.add(json.dumps(resp, sort_keys=True))
            if kind == "multiSig":
                self.inner[(str(act["payload"]["action"].get("type")), status)] += 1
        keys = scan_block(b).keys
        acts = {k for k in keys if k.startswith("act:")}
        left = remaining(keys, self.handled)
        for k in acts:
            t = self.types[k[4:]]
            t.blocks += 1
            t.only_type += acts == {k}
            t.only_today += left == {k}


def run_types(args):
    c = TypeCensus(args.handled)
    for b in ms.blocks(args.files[0], args.limit):
        c.add_block(b)
    print(f"blocks read: {c.blocks}")
    print(f"handled set: {', '.join(sorted(args.handled)) or 'none'}")
    print("only_type: blocks where it is the only blocker left once all blockers that are not action types are cleared")
    print("only_today: blocks where it is the only blocker left with the handled set cleared")
    rows = sorted(c.types.items(), key=lambda kv: (-kv[1].actions, kv[0]))
    print("\ntype\tactions\tblocks\tonly_type\tonly_today\tanswer")
    for name, t in rows:
        print(f"{name}\t{t.actions}\t{t.blocks}\t{t.only_type}\t{t.only_today}\t{t.constant()}")
    for name, t in rows:
        print(f"\n[{name}]")
        errs = [(a, n) for a, n in by_count(t.answers) if a[0] == "err"]
        for (_, what), n in (x for x in by_count(t.answers) if x[0][0] == "ok"):
            print(f"  ok {what} n={n}")
        print(f"  err total n={sum(n for _, n in errs)}, texts {len(errs)}")
        for (_, what), n in errs[:3]:
            print(f"  err n={n}: {what}")
        for ks, n in by_count(t.keys)[:12]:
            print(f"  keys n={n}: {ks}")
        if len(t.keys) > 12:
            print(f"  keys: {len(t.keys) - 12} more key sets")
    print("\nmultiSig, inner action types:")
    for (kind, status), n in by_count(c.inner):
        print(f"  {kind} {status} n={n}")
    print("\nscheduleCancel:")
    c.schedules.report()


class Schedules:
    """Pending `scheduleCancel` times per user (the response `user`) and those that
    pass. Clock: `abci_block.time` cut to milliseconds. Schedules set before the
    first block read are not known."""

    def __init__(self):
        self.pending = {}
        self.with_time = self.without_time = self.no_user = self.blocks = 0
        self.texts = collections.Counter()  # (has a time?, folded answer) -> n
        self.fired = []  # (user, scheduled ms, ms of the first block at or after it, renewed in that block?)

    def add_block(self, b):
        self.blocks += 1
        now = ms.block_time_ms(b["abci_block"]["time"])
        calls = [(sa["action"].get("time"), r) for sa, r in vs.actions(b) if sa["action"].get("type") == "scheduleCancel"]
        called = {r.get("user") for _, r in calls if r["res"]["status"] == "ok"}
        for u in sorted(u for u, t in self.pending.items() if t <= now):
            self.fired.append((u, self.pending.pop(u), now, u in called))
        for t, r in calls:
            ok = r["res"]["status"] == "ok"
            self.with_time += t is not None
            self.without_time += t is None
            self.texts[(t is not None, "ok" if ok else norm(str(r["res"]["response"])))] += 1
            user = r.get("user")
            self.no_user += user is None
            if not ok or user is None:
                continue
            if t is None:
                self.pending.pop(user, None)
            else:
                self.pending[user] = t

    def report(self):
        print(f"  with a time: {self.with_time}; without: {self.without_time}; answer names no user: {self.no_user}")
        for (has, text), n in by_count(self.texts):
            print(f"  {'time' if has else 'no time'} n={n}: {text}")
        renewed = sum(x[3] for x in self.fired)
        print(f"  firings: {len(self.fired)} (a scheduled time passed with no later call in an earlier block), "
              f"by {len({x[0] for x in self.fired})} users; {renewed} of them with a new call in the very block")
        print(f"  blocks with a firing: {len({x[2] for x in self.fired})}; still pending after the last block: {len(self.pending)}")


class FiringEvidence:
    """For users with a firing: how is the first cancel of each known order answered?
    Known = placed in the files with the answer `resting`, by oid or cloid."""

    def __init__(self, fired):
        self.times = collections.defaultdict(list)
        for u, t, block_ms, _ in fired:
            self.times[u].append((t, block_ms))
        self.orders = {}  # (user, oid or cloid) -> [placed ms, judged?]
        self.seen = collections.Counter()  # ("after" | "control", answer) -> n
        self.users_after = set()

    def add_block(self, b):
        now = ms.block_time_ms(b["abci_block"]["time"])
        for sa, r in vs.actions(b):
            act, user = sa["action"], r.get("user")
            kind = act.get("type")
            if user not in self.times or kind not in vs.FLOW:
                continue
            if kind in ("cancel", "cancelByCloid"):
                for i, c in enumerate(act["cancels"]):
                    self._judge(user, c.get("o", c.get("cloid")), vs.fold_kind(vs.err_of(r, i)), now)
                continue
            for m in act.get("modifies", [act] if kind == "modify" else []):
                self.orders.pop((user, m["oid"]), None)
            for s in vs.statuses(r) or ():
                if isinstance(s, dict) and "resting" in s:
                    entry = [now, False]
                    for ref in (s["resting"]["oid"], s["resting"].get("cloid")):
                        if ref is not None:
                            self.orders[(user, ref)] = entry

    def _judge(self, user, ref, answer, now):
        entry = self.orders.pop((user, ref), None)
        if entry is None or entry[1]:
            return
        entry[1] = True
        after = any(entry[0] < t and block_ms < now for t, block_ms in self.times[user])
        self.seen[("after" if after else "control", answer)] += 1
        if after:
            self.users_after.add(user)

    def report(self):
        for which, name in (("after", "first cancel after the firing, order placed before it"),
                            ("control", "first cancel with no firing in between, same users")):
            n = self.seen
            print(f"  {name}: already gone {n[(which, 'never-placed')]}, success {n[(which, 'ok')]}, "
                  f"other {n[(which, 'other')]}" + (f"; users {len(self.users_after)}" if which == "after" else ""))


def run_firings(args):
    s, per_file = Schedules(), []
    for path in args.files:
        start = len(s.fired)
        for b in ms.blocks(path, args.limit):
            s.add_block(b)
        per_file.append((path, start, len(s.fired)))
    print("all files together:")
    s.report()
    for path, lo, hi in per_file:
        fired = s.fired[lo:hi]
        print(f"\n[{os.path.basename(path)}] firings: {len(fired)} by {len({x[0] for x in fired})} users, "
              f"in {len({x[2] for x in fired})} blocks, {sum(x[3] for x in fired)} with a new call in the very block")
    e = FiringEvidence(s.fired)
    for path in args.files:
        for b in ms.blocks(path, args.limit):
            e.add_block(b)
    print("\nwhat the users with a firing saw, all files together:")
    e.report()


def handled_arg(text):
    return frozenset() if text == "none" else frozenset(text.split(","))


def main(argv):
    p = argparse.ArgumentParser(prog="block_count.py", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    for name, fn in (("count", run_count), ("types", run_types), ("firings", run_firings)):
        c = sub.add_parser(name)
        c.set_defaults(run=fn)
        c.add_argument("files", nargs="+" if name == "firings" else 1)
        c.add_argument("--limit", type=int)
        if name != "firings":
            c.add_argument("--handled", type=handled_arg, default=HANDLED)
    sub.choices["count"].add_argument("--meta", required=True)
    sub.choices["count"].add_argument("--json")
    args = p.parse_args(argv[1:])
    args.run(args)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
