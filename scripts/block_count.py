#!/usr/bin/env python3
"""How many recorded Hyperliquid blocks hold nothing our engine cannot reproduce.

Input: a block file with one JSON block per line (`abci_block`, `resps.Full`,
`height`), streamed line by line. Output: counts, action type names, key names
and folded texts; no address, hash or raw block.

Run with `python3 -I scripts/block_count.py <command> ...`:

  count FILE [--meta M] [--json OUT] [--handled KEYS|none] [--limit N]
      Blocks with no known blocker, blocks per blocker, and how that number
      grows as blockers are handled in the order of STEPS. `--meta M` (the
      folder of `docs/MARGIN_AND_LIMITS.md`, section Commands) also tests the
      minimum-value rule. `--json` writes the blocker keys of every block.
      `--handled` replaces the HANDLED set, to ask "what if".
  types FILE [--handled KEYS|none] [--limit N]
      Census of every action type that is not order flow.
  firings FILE [FILE ...] [--limit N]
      `scheduleCancel` times that pass with no later call of the same user, and
      what later cancels of that user's orders are answered. Files are read in
      the order given and schedules carry over, so give them in height order.

The number is an upper bound: a block can also diverge for a reason that the
block does not show (a liquidation, a TWAP slice, a wrong book before it).

Tests: `python3 -I scripts/test_block_count.py`.
"""

import argparse
import collections
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import margin_scan as ms  # noqa: E402
import vault_scan as vs  # noqa: E402

# The blocker keys the engine handles at this commit. A PR that makes the engine
# handle one more moves its key in here, in the same PR, and quotes `count`
# before and after. What the engine does: header of crates/p2-node/src/hl_exec_engine.rs.
HANDLED = frozenset({"shape:vault"})

FLOW = frozenset({*vs.FLOW, "noop"})
SHAPES = (
    "shape:vault", "shape:user-null", "shape:builder-fee-order", "shape:tpsl-grouping", "shape:reduce-only-leg",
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
# The order in which blockers are planned to be handled. Step 0 holds what the
# first, uncommitted version of this count wrongly took as handled.
STEPS = (
    ("0 price and size refusals, post-only refusal without bbo, modify leg that fills",
     {"ref:tick", "ref:lot", "ref:alo-no-bbo", "shape:modify-fill"}),
    ("1 vault address as the book owner", {"shape:vault"}),
    ("2 minimum value refusal", {"ref:minvalue", "ref:zerosize"}),
    ("3 orders with a builder fee", {"shape:builder-fee-order"}),
    ("4 scheduleCancel", {"act:scheduleCancel"}),
    ("5 reduce-only legs (positions)", {"shape:reduce-only-leg", "ref:reduceonly-refusal"}),
    ("6 margin refusal, updateLeverage, updateIsolatedMargin", {"ref:margin", "act:updateLeverage", "act:updateIsolatedMargin"}),
    ("7 spot balance refusal", {"ref:spotbal"}),
    ("8 trigger legs, TP/SL grouping, other tif", {"shape:trigger-leg", "shape:tpsl-grouping", "shape:other-tif"}),
    ("9 abstraction and open-order limits, OI cap, band",
     {"ref:abstraction", "ref:openorders", "ref:oicap", "ref:band", "act:userSetAbstraction", "act:agentSetAbstraction"}),
    ("10 unknown user, other refusals", {"shape:user-null", "ref:other"}),
    ("11 every other action type", None),
)
# A rule the engine would apply that is known to be wrong on this block. It
# counts only once the refusal it predicts is in the handled set.
MIS, MIS_OF = "mis:minvalue", "ref:minvalue"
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


def action_shapes(sa, r):
    """Blocker keys that the form of one order-flow action gives."""
    act, kind = sa["action"], sa["action"]["type"]
    if r.get("user") is None:
        yield "shape:user-null"
    if sa.get("vaultAddress") is not None:
        yield "shape:vault"
    if kind == "order":
        if act.get("builder") is not None:
            yield "shape:builder-fee-order"
        g = act.get("grouping")
        if not (g == "na" or (isinstance(g, dict) and "p" in g)):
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


class BlockScan:
    """Blocker keys of one block and the facts the report needs about it."""

    __slots__ = ("keys", "other", "minvalue_masked", "unknown_asset")

    def __init__(self):
        self.keys = set()
        self.other = collections.Counter()  # folded `ref:other` text -> legs
        self.minvalue_masked = False  # the value rule refuses a leg native refused for another reason
        self.unknown_asset = False  # a leg on an asset id that is not in the meta answers


def scan_block(b, meta=None, rules=None):
    out = BlockScan()
    for sa, r in vs.actions(b):
        kind = sa["action"].get("type")
        if kind not in FLOW:
            out.keys.add(f"act:{kind}")
            continue
        out.keys.update(action_shapes(sa, r))
        for text, n in errors(sa["action"], r):
            key = refusal_key(text)
            if key:
                out.keys.add(key)
            if key == "ref:other":
                out.other[norm(text)] += n
    if meta is not None:
        check_min_value(b, meta, rules or ms.Scan(), out)
    return out


def check_min_value(b, meta, rules, out):
    """Compare margin_scan.py's minimum-value rule with native on every order leg."""
    for leg in ms.legs(b):
        if leg.order is None:
            continue
        out.unknown_asset |= leg.order["a"] not in meta
        preds = {}
        ms._leg_rules(leg, meta, rules, preds)
        # A leg the rule cannot judge is not refused by it.
        refuse = preds.get("minvalue", False)
        native = leg.err is not None and ms.family_of(leg.err) == "minvalue"
        if refuse and leg.err is not None and not native:
            out.minvalue_masked = True
        elif refuse != native:
            out.keys.add(MIS)


def remaining(keys, handled):
    """The blockers left in a block when `handled` is handled."""
    left = keys - handled
    return left if MIS_OF in handled else left - {MIS}


def cumulative(sets, handled):
    """(blocks clear, the same with MIS counted, name) now and after each step."""
    patterns = collections.Counter(sets)
    done = set(handled)

    def row(name):
        both = [sum(n for s, n in patterns.items() if remaining(s - drop, done) == frozenset()) for drop in ({MIS}, set())]
        return (*both, name)

    rows = [row("now (the handled set)")]
    for name, ks in STEPS:
        done |= ks if ks is not None else {k for s in patterns for k in s if k != MIS}
        rows.append(row(name))
    return rows


def by_count(counter):
    return sorted(counter.items(), key=lambda kv: (-kv[1], str(kv[0])))


def run_count(args):
    meta = ms.load_meta(args.meta) if args.meta else None
    rules = ms.Scan()
    heights, sets, carry = [], [], collections.Counter()
    other_legs, other_blocks = collections.Counter(), collections.Counter()
    interned, masked, unknown, unknown_clear = {}, 0, 0, 0
    for b in ms.blocks(args.files[0], args.limit):
        s = scan_block(b, meta, rules)
        keys = frozenset(s.keys)
        keys = interned.setdefault(keys, keys)
        heights.append(b.get("height"))
        sets.append(keys)
        carry.update(keys)
        other_legs.update(s.other)
        other_blocks.update(s.other.keys())
        masked += s.minvalue_masked
        unknown += s.unknown_asset
        unknown_clear += s.unknown_asset and not remaining(keys, args.handled)
    rows = cumulative(sets, args.handled)
    print(f"blocks read: {len(sets)}")
    print(f"blocks with no known blocker at this commit: {rows[0][1]}")
    print(NOT_MEASURED)
    print(f"handled set: {', '.join(sorted(args.handled)) or 'none'}")
    print("\nblocks that carry each blocker:")
    for k, n in by_count(carry):
        if k != MIS:
            print(f"  {n:6d}  {k}{' (handled)' if k in args.handled else ''}")
    print("\nthe minimum-value rule (scripts/margin_scan.py) against native:")
    if meta is None:
        print(f"  {MIS}: not measured (no --meta)")
    else:
        t = rules.tallies["minvalue"]
        print(f"  {carry[MIS]:6d}  {MIS}: blocks with a leg the rule gets wrong"
              f" ({'counted' if MIS_OF in args.handled else 'not counted: ' + MIS_OF + ' is not handled'})")
        print(f"          legs refused by the rule, accepted by native: {t.wrong_refuse}; the reverse: {t.wrong_accept}"
              " (legs the rule cannot judge are not in these two)")
        print(f"  {masked:6d}  blocks with a leg the rule refuses and native refused for another reason (not counted: order of checks)")
        print(f"  {unknown:6d}  blocks with an order leg on an asset id not in --meta; {unknown_clear} of them are in the headline")
    print("\nblocks with no blocker left, step by step (second number: wrong minimum-value predictions counted):")
    for plain, strict, name in rows:
        print(f"  {plain:6d}  {strict if meta is not None else '-':>6}  {name}")
    print("\nref:other by text, top 25 (legs, blocks):")
    for text, n in by_count(other_legs)[:25]:
        print(f"  {n:6d}  {other_blocks[text]:6d}  {text}")
    if args.json:
        with open(args.json, "w") as f:
            f.write("[" + ",\n".join(json.dumps({"height": h, "blockers": sorted(s)}) for h, s in zip(heights, sets)) + "]\n")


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
    sub.choices["count"].add_argument("--meta")
    sub.choices["count"].add_argument("--json")
    args = p.parse_args(argv[1:])
    args.run(args)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
