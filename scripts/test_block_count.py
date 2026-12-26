#!/usr/bin/env python3
"""Tests for scripts/block_count.py on made-up blocks (no real data).

Run: python3 -I scripts/test_block_count.py
"""

import contextlib
import io
import json
import os
import re
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import block_count as bc  # noqa: E402

T0 = "2026-12-13T16:10:00.000000000"
T0_MS = 1797178200000
U1, U2 = "0x" + "11" * 20, "0x" + "22" * 20
DEFAULT = {"status": "ok", "response": {"type": "default"}}
# perp; spot quoted in USDC; spot with another quote; perp of a builder dex
META = {1: (2, False, True), 10000: (2, True, True), 10001: (2, True, False), 100000: (2, False, True)}


def err(text):
    return {"status": "err", "response": text}


def stat(*statuses):
    return {"status": "ok", "response": {"type": "order", "data": {"statuses": list(statuses)}}}


def leg(a=1, p="100", s="1", r=False, t=None):
    return {"a": a, "b": True, "p": p, "s": s, "r": r, "t": t or {"limit": {"tif": "Gtc"}}}


def order(*legs, **extra):
    return {"type": "order", "orders": list(legs), "grouping": "na", **extra}


REST = {"resting": {"oid": 7}}


def block(*actions, sec=0, height=1):
    """actions: (action, result) or (action, result, {"user":.., "vaultAddress":.., ...})."""
    sas, rs = [], []
    for a, res, *more in actions:
        extra = dict(more[0]) if more else {}
        user = extra.pop("user", U1)
        sas.append({"action": a, "nonce": 1, **extra})
        rs.append({"user": user, "res": res})
    time = T0.replace(":00.", f":{sec:02d}.")
    return {
        "height": height,
        "abci_block": {"time": time, "signed_action_bundles": [["h", {"signed_actions": sas}]]},
        "resps": {"Full": [["h", rs]]},
    }


def keys(*actions, meta=None):
    return set(bc.scan_block(block(*actions), bc.rs.ValueRule(meta) if meta else None).keys)


class BlockerTest(unittest.TestCase):
    def test_plain_order_has_no_blocker(self):
        self.assertEqual(keys((order(leg()), stat(REST)), ({"type": "noop"}, DEFAULT)), set())

    def test_shapes(self):
        trig = {"trigger": {"isMarket": True, "triggerPx": "1", "tpsl": "tp"}}
        for want, act, extra in (
            ("shape:vault", order(leg()), {"vaultAddress": U2, "user": U2}),
            ("shape:user-null", order(leg()), {"user": None}),
            ("builder-approval-unknown", order(leg(), builder={"b": U2, "f": 1}), {}),
            ("shape:tpsl-grouping", {**order(leg()), "grouping": "normalTpsl"}, {}),
            ("shape:reduce-only-leg", order(leg(), leg(r=True)), {}),
            ("shape:trigger-leg", order(leg(t=trig)), {}),
            ("shape:other-tif", order(leg(t={"limit": {"tif": "FrontendMarket"}})), {}),
        ):
            self.assertEqual(keys((act, stat(REST), extra)), {want}, want)
        self.assertEqual(keys(({**order(leg()), "grouping": {"p": 3}}, stat(REST))), set())

    def test_forms_the_engine_has_no_answer_for(self):
        self.assertEqual(keys((order(leg()), stat(REST), {"vaultAddress": U2, "user": U1})), {"shape:vault", "shape:vault-user"})
        self.assertEqual(keys((order(leg()), stat(REST), {"vaultAddress": "0xAB", "user": "0xab"})), {"shape:vault"})
        for grouping in ({"p": 3, "q": 1}, {"p": "3"}, {"p": -1}, {"p": True}, {"p": 2**64}):
            self.assertEqual(keys(({**order(leg()), "grouping": grouping}, stat(REST))), {"shape:tpsl-grouping"}, grouping)
        text = "Error placing new order during modify: Order could not immediately match against any resting orders."
        self.assertEqual(keys((modify(leg()), err(text))), {"modify:no-match"})
        self.assertEqual(keys((batch(leg()), stat({"error": text}))), {"modify:no-match"})

    def test_legs_of_modify_and_batch_modify_are_read(self):
        m = {"oid": 1, "order": leg(r=True)}
        self.assertEqual(keys(({"type": "modify", **m}, DEFAULT)), {"shape:reduce-only-leg"})
        self.assertEqual(keys(({"type": "batchModify", "modifies": [m]}, stat(REST))), {"shape:reduce-only-leg"})

    def test_refusals(self):
        for text, want in (
            ("Post only order would have immediately matched, bbo was 1@2. asset=1", None),
            ("Post only order would have immediately matched. asset=1", "ref:alo-no-bbo"),
            ("Order could not immediately match against any resting orders. asset=1", None),
            ("Order must have minimum value of $10. asset=1", "ref:minvalue"),
            ("Error placing new order during modify: Insufficient margin to place order.", "ref:margin"),
            ("Price must be divisible by tick size. asset=1", "ref:tick"),
            ("Order has invalid price.", "ref:tick"),
            ("Order has invalid size.", "ref:lot"),
            ("Order has zero size.", "ref:zerosize"),
            ("Builder fee has not been approved.", "ref:other"),
        ):
            self.assertEqual(keys((order(leg()), stat({"error": text}))), {want} - {None}, text)
        self.assertEqual(keys((order(leg()), err("Action already expired"))), set())

    def test_batch_modify_leg_that_fills_is_a_blocker(self):
        act = {"type": "batchModify", "modifies": [{"oid": 1, "order": leg()}]}
        self.assertEqual(keys((act, stat({"filled": {"oid": 2}}))), {"shape:modify-fill"})
        self.assertEqual(keys((order(leg()), stat({"filled": {"oid": 2}}))), set())

    def test_other_action_types(self):
        self.assertEqual(keys(({"type": "scheduleCancel"}, DEFAULT)), {"act:scheduleCancel"})


MV = {"error": "Order must have minimum value of $10. asset=1"}
MV_SPOT = {"error": "Order must have minimum value of 10 USDC. asset=10000"}
MV_MODIFY = {"error": "Error placing new order during modify: Order must have minimum value of $10."}
FILLED = {"filled": {"oid": 2, "totalSz": "1", "avgPx": "100"}}
IOC, GTC, ALO = ({"limit": {"tif": x}} for x in ("Ioc", "Gtc", "Alo"))


def modify(o):
    return {"type": "modify", "oid": 1, "order": o}


def batch(o):
    return {"type": "batchModify", "modifies": [{"oid": 1, "order": o}]}


def prices(*second):
    return {"type": "SetGlobalAction", "pxs": [["1", x] for x in second]}


class LegCase(unittest.TestCase):
    def check(self, act, answer, want, before=()):
        """`want`: the blockers the rules of a leg add, without those of `before`."""
        got = keys(*before, (act, answer), meta=META) - {"act:SetGlobalAction"}
        self.assertEqual({k for k in got if k not in bc.HANDLED}, want, (act, answer))


class GridTest(LegCase):
    """Price and size: what the engine answers, against native's recorded text."""

    PRICE, SIZE = {"error": "Order has invalid price."}, {"error": "Order has invalid size."}
    TICK, ZERO = {"error": "Price must be divisible by tick size. asset=1"}, {"error": "Order has zero size."}

    def test_refused_with_native_text_is_no_blocker(self):
        for o, text in ((leg(p="0"), self.PRICE), (leg(p="1.23456", s="0.001"), self.PRICE), (leg(s="1.001"), self.SIZE),
                        (leg(p="1234.56"), self.TICK), (leg(s="0"), self.ZERO)):
            self.check(order(o), stat(text), set())

    def test_another_answer_than_native_is_a_blocker(self):
        self.check(order(leg(p="1234.56")), stat(REST), {"mis:grid"})
        self.check(order(leg()), stat(self.PRICE), {"mis:grid"})
        self.check(order(leg(p="1234.56")), stat(self.SIZE), {"mis:grid"})

    def test_faults_the_engine_leaves_unsupported(self):
        self.check(order(leg(p="1234.56", s="0")), stat(self.TICK), {"grid-unrecorded"})
        self.check(modify(leg(p="1234.56")), err(self.TICK["error"]), {"modify:grid"})
        self.check(modify(leg(s="0")), err(self.ZERO["error"]), {"modify:grid"})
        self.check(batch(leg(s="1.001")), stat(self.SIZE), {"modify:grid"})
        self.check(batch(leg(s="0")), stat(self.ZERO), set())


class MinValueTest(LegCase):
    """The minimum value as the engine applies it. Native's answer shows whether
    the order crossed, because the files hold no book."""

    def test_resting_orders(self):
        small = leg(s="0.05")
        self.check(order(small), stat(MV), set())
        self.check(order(leg()), stat(REST), set())
        self.check(order(small), stat(REST), {"mis:minvalue"})
        self.check(order(leg(t=ALO)), stat(MV), {"mis:minvalue"})

    def test_value_exactly_ten_is_enough(self):
        self.check(order(leg(s="0.1")), stat(REST), set())
        self.check(order(leg(p="99.99", s="0.1")), stat(MV), set())

    def test_native_text_must_be_the_engines(self):
        self.check(order(leg(a=10000, s="0.05")), stat(MV_SPOT), set())
        self.check(order(leg(a=100000, s="0.05")), stat(MV_SPOT), {"mis:minvalue"})

    def test_spot(self):
        sell = {**leg(a=10000, s="0.05"), "b": False}
        for answer in (REST, MV_SPOT):
            self.check(order(sell), stat(answer), {"minvalue-spot-sell"})
            self.check(order(leg(a=10001, s="0.05")), stat(answer), {"minvalue-spot-quote"})

    def test_taker_with_a_reference_price(self):
        ref = [(prices("1", "100"), DEFAULT)]
        for size, answer, want in (("0.1", FILLED, {"minvalue-taker"}), ("0.1", MV, {"minvalue-taker"}),
                                   ("0.11", FILLED, set()), ("0.11", MV, {"mis:minvalue"})):
            self.check(order(leg(s=size, t=IOC)), stat(answer), want, ref)
        self.check(order(leg(p="50", s="0.11", t=GTC)), stat(FILLED), {"minvalue-taker-limit"}, ref)
        self.check(order(leg(p="50", s="0.11", t=IOC)), stat(FILLED), set(), ref)
        # Refused although the limit value is enough: it crossed.
        self.check(order(leg(p="200", s="0.06", t=GTC)), stat(MV), {"minvalue-taker"}, ref)

    def test_taker_without_a_reference_price(self):
        for a in (1, 10000, 100000):
            self.check(order(leg(a=a, s="0.19", t=IOC)), stat(FILLED), {"minvalue-taker-no-ref"})
            self.check(order(leg(a=a, s="0.2", t=IOC)), stat(FILLED), set())

    def test_reference_prices_carry_over_to_later_blocks(self):
        rule = bc.rs.ValueRule(META)
        bc.scan_block(block((prices("1", "100"), DEFAULT)), rule)
        s = bc.scan_block(block((order(leg(s="0.1", t=IOC)), stat(FILLED))), rule)
        self.assertEqual(s.keys, {"minvalue-taker"})

    def test_modify(self):
        self.check(modify(leg(s="0.05")), DEFAULT, {"modify:minvalue"})
        self.check(batch(leg(s="0.05")), stat(MV_MODIFY), set())
        self.check(batch(leg(a=10000, s="0.05")), stat(MV_MODIFY), {"modify:minvalue"})

    def test_other_refusals_and_expired_actions_are_not_judged(self):
        for text in ("Order could not immediately match against any resting orders. asset=1",
                     "Post only order would have immediately matched, bbo was 1@2. asset=1"):
            self.check(order(leg(s="0.05")), stat({"error": text}), set())
        self.check(order(leg(s="0.05"), builder={"b": U2, "f": 1}), err("Action already expired"), set())


class UnsettledTest(unittest.TestCase):
    """What the recorded answer cannot settle is named, apart from the blockers."""

    def check(self, act, answer, want, before=()):
        s = bc.scan_block(block(*before, (act, answer)), bc.rs.ValueRule(META))
        self.assertEqual(s.unsettled, want, act)

    def test_an_asset_that_is_not_in_the_meta_answers(self):
        self.check(order(leg(a=9)), stat(REST), {"unknown-asset"})
        self.check({"type": "cancel", "cancels": [{"a": 1, "o": 5}, {"a": 9, "o": 5}]}, stat("success", "success"), {"unknown-asset"})
        self.check({"type": "cancelByCloid", "cancels": [{"asset": 9, "cloid": "0x1"}]}, stat("success"), {"unknown-asset"})
        self.check({"type": "cancel", "cancels": [{"a": 1, "o": 5}]}, stat("success"), set())

    def test_a_refused_gtc_may_have_crossed(self):
        for tif, want in ((GTC, {"gtc-refused-value"}), (ALO, set())):
            self.check(order(leg(s="0.05", t=tif)), stat(MV), want)

    def test_the_answer_to_a_single_modify_hides_whether_it_crossed(self):
        ref = [(prices("1", "100"), DEFAULT)]
        # Worth 12 at its limit; at the reference price 6: undecided if it crossed.
        self.check(modify(leg(p="200", s="0.06")), DEFAULT, {"modify-may-cross"}, ref)
        self.check(modify(leg(s="0.15")), DEFAULT, {"modify-may-cross"})
        self.check(modify(leg(s="0.15")), DEFAULT, set(), ref)
        self.check(modify(leg(p="200", s="0.06", t=ALO)), DEFAULT, set(), ref)
        self.check(batch(leg(p="200", s="0.06")), stat(REST), set(), ref)
        self.check(modify(leg(p="200", s="0.06")), err("Cannot modify canceled or filled order"), set(), ref)


class EngineNamesTest(unittest.TestCase):
    def test_names_are_the_engines_own(self):
        crates = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates")
        with open(os.path.join(crates, "hl-exec", "src", "types.rs")) as f:
            names = set(re.findall(r'Self::\w+ => "([a-z-]+)"', f.read()))
        with open(os.path.join(crates, "p2-node", "src", "hl_exec_engine.rs")) as f:
            names |= set(re.findall(r'const BUILDER_UNKNOWN: &str = "([a-z-]+)"', f.read()))
        self.assertEqual(len(names), 6)
        self.assertEqual(names, {bc.BUILDER, *bc.UNDECIDED})


class TableTest(unittest.TestCase):
    SETS = [
        frozenset(),
        frozenset({"shape:vault"}),
        frozenset({"shape:vault", "builder-approval-unknown"}),
        frozenset({"minvalue-taker", "builder-approval-unknown"}),
        frozenset({"shape:vault", "act:scheduleCancel", "mis:minvalue"}),
    ]

    def test_steps(self):
        r = {name.split(" ")[0]: n for n, name in bc.cumulative(self.SETS, frozenset({"shape:vault"}))}
        self.assertEqual((r["now"], r["1"], r["2"], r["3"], r["4"]), (2, 3, 4, 4, 5))

    def test_top_open_blockers(self):
        self.assertEqual(bc.open_blockers(self.SETS, frozenset({"shape:vault"}))[0], ("builder-approval-unknown", 2, 1))

    def test_every_key_the_scan_can_give_is_in_exactly_one_step_or_handled(self):
        steps = [k for _, ks in bc.STEPS if ks for k in ks]
        self.assertEqual(len(steps), len(set(steps)))
        fixed = {"ref:" + k for k, _ in bc.REFUSALS} | {"ref:other"} | set(bc.SHAPES) | {bc.BUILDER, *bc.UNDECIDED, *bc.LEFT_OUT}
        self.assertEqual(fixed, {k for k in steps if not k.startswith("act:")} | bc.HANDLED)
        self.assertFalse(bc.HANDLED & set(steps))


def run(*argv):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = bc.main(["block_count.py", *argv])
    return code, out.getvalue()


class FileCase(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def write(self, blocks, name="f"):
        path = os.path.join(self.dir.name, name)
        with open(path, "w") as f:
            for b in blocks:
                f.write(json.dumps(b) + "\n")
        return path

    def meta(self):
        for name, content in (("meta.json", {"universe": [{"szDecimals": 2}] * 2}), ("dexmeta.json", {}),
                              ("spotmeta.json", {"tokens": [], "universe": []})):
            with open(os.path.join(self.dir.name, name), "w") as f:
                json.dump(content, f)
        return self.dir.name


class CountCommandTest(FileCase):
    def count(self, path, *more):
        return run("count", path, "--meta", self.meta(), *more)

    def blocks(self):
        bad = {"error": "Cannot trade token xyz:ABC at 12.5"}
        return [
            block((order(leg()), stat(REST), {"vaultAddress": U2, "user": U2}), height=1),
            block((order(leg(), leg()), stat(bad, bad)), height=2),
            block(({"type": "foo"}, DEFAULT), height=3),
        ]

    def test_output(self):
        code, out = self.count(self.write(self.blocks()))
        self.assertEqual(code, 0)
        self.assertIn("blocks read: 3\n", out)
        self.assertIn("blocks with no known blocker at this commit: 1\n", out)
        self.assertIn(
            "reproduced exactly: not measured (the recorded files hold no book diffs from native "
            "and no starting book; needs host session 1)\n", out)
        self.assertRegex(out, r"(?m)^ +2 +1  Cannot trade token <coin> at <n>$")
        self.assertRegex(out, r"(?m)^ +1  shape:vault \(handled\)$")

    def test_same_output_twice_and_json(self):
        path, js = self.write(self.blocks()), os.path.join(self.dir.name, "sets.json")
        first = self.count(path, "--json", js)
        self.assertEqual(first, self.count(path, "--json", js))
        with open(js) as f:
            self.assertEqual(json.load(f), [
                {"height": 1, "blockers": ["shape:vault"], "unsettled": []},
                {"height": 2, "blockers": ["ref:other"], "unsettled": []},
                {"height": 3, "blockers": ["act:foo"], "unsettled": []},
            ])

    def test_json_and_report_have_the_cases_that_cannot_be_settled(self):
        js = os.path.join(self.dir.name, "sets.json")
        path = self.write([block((order(leg(s="0.05"), leg(a=9)), stat(MV, REST)), height=5),
                           block((modify(leg(s="0.15")), DEFAULT), height=6)])
        out = self.count(path, "--json", js)[1]
        with open(js) as f:
            self.assertEqual([b["unsettled"] for b in json.load(f)], [["gtc-refused-value", "unknown-asset"], ["modify-may-cross"]])
        self.assertRegex(out, r"(?m)^ +1  a single modify")

    def test_handled_option_replaces_the_set(self):
        path = self.write(self.blocks())
        self.assertIn("no known blocker at this commit: 0\n", self.count(path, "--handled", "none")[1])
        self.assertIn("no known blocker at this commit: 2\n", self.count(path, "--handled", "act:foo,shape:vault")[1])

    def test_no_address_in_the_output(self):
        b = block((order(leg()), err(f"User or API Wallet {U1} does not exist."), {"user": None}))
        self.assertNotIn(U1[2:], self.count(self.write([b]))[1])


    def test_what_if_line_and_open_blockers(self):
        fee = order(leg(), builder={"b": U2, "f": 1})
        no = {"error": "Builder fee has not been approved."}
        path = self.write([block((fee, stat(REST))), block((fee, stat(no))), block((order(leg()), stat(REST)))])
        out = self.count(path)[1]
        self.assertIn("no known blocker at this commit: 1\n", out)
        self.assertIn("WHAT IF all builder approvals were known (they are not): 2\n", out)
        self.assertRegex(out, r"(?m)^ +2 +1  builder-approval-unknown$")

    def test_blockers_are_also_ranked_by_blocks_held_back_alone(self):
        foo, bar = ({"type": "foo"}, DEFAULT), ({"type": "bar"}, DEFAULT)
        sch = ({"type": "scheduleCancel"}, DEFAULT)
        out = self.count(self.write([block(foo, sch), block(foo, sch), block(bar)]))[1]
        first = out.split("alone hold back")[1].splitlines()[1]
        self.assertEqual(first.split(), ["1", "1", "act:bar"])

    def test_meta_is_required(self):
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            run("count", self.write(self.blocks()))


class TypesCommandTest(FileCase):
    def census(self, blocks):
        c = bc.TypeCensus(bc.HANDLED)
        for b in blocks:
            c.add_block(b)
        return c

    def test_only_blocker_counts(self):
        foo, bar = ({"type": "foo"}, DEFAULT), ({"type": "bar", "x": 1}, DEFAULT)
        reduce = (order(leg(r=True)), stat(REST))
        vault = (order(leg()), stat(REST), {"vaultAddress": U2, "user": U2})
        c = self.census([block(foo, foo, vault), block(foo, reduce), block(foo, bar)])
        t = c.types["foo"]
        self.assertEqual((t.actions, t.blocks, t.only_type, t.only_today), (4, 3, 2, 1))
        self.assertEqual((c.types["bar"].blocks, c.types["bar"].only_type), (1, 0))

    def test_constant_answers(self):
        c = self.census([
            block(({"type": "same"}, DEFAULT), ({"type": "mixed"}, DEFAULT)),
            block(({"type": "same"}, DEFAULT), ({"type": "mixed"}, err("No 5"))),
        ])
        self.assertEqual(c.types["same"].constant(), "always the same")
        self.assertEqual(c.types["mixed"].constant(), "same when ok, errors differ")
        c = self.census([block(({"type": "id"}, stat(REST)), ({"type": "id"}, stat({"resting": {"oid": 8}})))])
        self.assertEqual(c.types["id"].constant(), "differs")

    def test_inner_types_of_multisig(self):
        act = {"type": "multiSig", "payload": {"action": {"type": "order"}}}
        self.assertEqual(dict(self.census([block((act, DEFAULT))]).inner), {("order", "ok"): 1})

    def test_printed(self):
        code, out = run("types", self.write([block(
            ({"type": "perpDeploy", "setOracle": {"dex": "a", "px": 1}}, DEFAULT),
            ({"type": "perpDeploy", "haltTrading": True}, err("Bad 7")))]))
        self.assertEqual(code, 0)
        self.assertIn("keys n=1: setOracle{dex,px}, type", out)
        self.assertIn("err n=1: Bad <n>", out)
        self.assertIn("ok default n=1", out)


def sched(sec=None):
    return {"type": "scheduleCancel"} if sec is None else {"type": "scheduleCancel", "time": T0_MS + 1000 * sec}


class ScheduleTest(unittest.TestCase):
    def fired(self, *blocks):
        s = bc.Schedules()
        for b in blocks:
            s.add_block(b)
        return s

    NOP = ({"type": "noop"}, DEFAULT)

    def test_a_time_that_passes_fires_once(self):
        s = self.fired(block((sched(5), DEFAULT)), block(self.NOP, sec=4), block(self.NOP, sec=5), block(self.NOP, sec=9))
        self.assertEqual([(u, t) for u, t, *_ in s.fired], [(U1, T0_MS + 5000)])
        self.assertEqual((s.with_time, s.without_time, len(s.pending)), (1, 0, 0))

    def test_later_call_moves_or_clears_it(self):
        self.assertFalse(self.fired(block((sched(5), DEFAULT)), block((sched(20), DEFAULT), sec=4), block(self.NOP, sec=9)).fired)
        self.assertFalse(self.fired(block((sched(5), DEFAULT)), block((sched(), DEFAULT), sec=4), block(self.NOP, sec=9)).fired)

    def test_refused_call_and_other_user_change_nothing(self):
        s = self.fired(block((sched(5), DEFAULT)), block((sched(), err("no")), (sched(30), DEFAULT, {"user": U2}), sec=4), block(self.NOP, sec=9))
        self.assertEqual([u for u, *_ in s.fired], [U1])

    def test_a_renewal_in_the_firing_block_is_marked(self):
        s = self.fired(block((sched(5), DEFAULT)), block((sched(20), DEFAULT), sec=6))
        self.assertEqual([renewed for *_, renewed in s.fired], [True])
        self.assertEqual(len(s.pending), 1)


class FiringEvidenceTest(FileCase):
    def test_orders_placed_before_are_gone_after(self):
        place = {**order({**leg(), "c": "0xa"}, leg())}
        c1 = {"type": "cancelByCloid", "cancels": [{"asset": 1, "cloid": "0xa"}]}
        c2 = {"type": "cancel", "cancels": [{"a": 1, "o": 8}]}
        gone = stat({"error": "Order was never placed, already canceled, or filled. asset=1"})
        path = self.write([
            block((place, stat({"resting": {"oid": 7, "cloid": "0xa"}}, {"resting": {"oid": 8}})), (sched(5), DEFAULT)),
            block(({"type": "noop"}, DEFAULT), sec=6),
            block((c1, gone), (c2, stat("success")), sec=7),
        ])
        code, out = run("firings", path)
        self.assertEqual(code, 0)
        self.assertIn("firings: 1 ", out)
        self.assertIn("first cancel after the firing, order placed before it: already gone 1, success 1", out)
        self.assertNotIn(U1[2:], out)


if __name__ == "__main__":
    unittest.main()
