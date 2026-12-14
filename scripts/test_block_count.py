#!/usr/bin/env python3
"""Tests for scripts/block_count.py on made-up blocks (no real data).

Run: python3 -I scripts/test_block_count.py
"""

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import block_count as bc  # noqa: E402

T0 = "2026-12-13T16:10:00.000000000"
T0_MS = 1797178200000
U1, U2 = "0x" + "11" * 20, "0x" + "22" * 20
DEFAULT = {"status": "ok", "response": {"type": "default"}}
META = {1: (2, False, True), 10001: (2, True, False)}  # perp; spot with a quote that is not USDC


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
    return set(bc.scan_block(block(*actions), meta).keys)


class BlockerTest(unittest.TestCase):
    def test_plain_order_has_no_blocker(self):
        self.assertEqual(keys((order(leg()), stat(REST)), ({"type": "noop"}, DEFAULT)), set())

    def test_shapes(self):
        trig = {"trigger": {"isMarket": True, "triggerPx": "1", "tpsl": "tp"}}
        for want, act, extra in (
            ("shape:vault", order(leg()), {"vaultAddress": U2}),
            ("shape:user-null", order(leg()), {"user": None}),
            ("shape:builder-fee-order", order(leg(), builder={"b": U2, "f": 1}), {}),
            ("shape:tpsl-grouping", {**order(leg()), "grouping": "normalTpsl"}, {}),
            ("shape:reduce-only-leg", order(leg(), leg(r=True)), {}),
            ("shape:trigger-leg", order(leg(t=trig)), {}),
            ("shape:other-tif", order(leg(t={"limit": {"tif": "FrontendMarket"}})), {}),
        ):
            self.assertEqual(keys((act, stat(REST), extra)), {want}, want)
        self.assertEqual(keys(({**order(leg()), "grouping": {"p": 3}}, stat(REST))), set())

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


class MinValueTest(unittest.TestCase):
    """mis:minvalue = the rule of margin_scan.py and native disagree."""

    MV = {"error": "Order must have minimum value of $10. asset=1"}

    def test_wrong_both_ways_and_right_both_ways(self):
        small, big = leg(s="0.05"), leg(s="1")
        self.assertIn("mis:minvalue", keys((order(small), stat(REST)), meta=META))
        self.assertIn("mis:minvalue", keys((order(big), stat(self.MV)), meta=META))
        self.assertNotIn("mis:minvalue", keys((order(small), stat(self.MV)), meta=META))
        self.assertNotIn("mis:minvalue", keys((order(big), stat(REST)), meta=META))

    def test_trigger_leg_is_exempt(self):
        t = leg(s="0.05", t={"trigger": {"isMarket": True, "triggerPx": "1", "tpsl": "tp"}})
        self.assertNotIn("mis:minvalue", keys((order(t), stat(REST)), meta=META))

    def test_refused_for_another_reason_is_no_mismatch_but_is_counted(self):
        s = bc.scan_block(block((order(leg(s="0.05")), stat({"error": "Order has invalid price."}))), META)
        self.assertNotIn("mis:minvalue", s.keys)
        self.assertTrue(s.minvalue_masked)

    def test_value_refusal_on_a_leg_the_rule_cannot_judge_is_a_mismatch(self):
        self.assertIn("mis:minvalue", keys((order(leg(a=10001)), stat(self.MV)), meta=META))
        self.assertNotIn("mis:minvalue", keys((order(leg(a=10001, s="0.05")), stat(REST)), meta=META))

    def test_without_meta_nothing_is_said(self):
        self.assertNotIn("mis:minvalue", keys((order(leg(s="0.05")), stat(REST))))

    def test_counts_only_when_the_value_refusal_is_handled(self):
        s = frozenset({"mis:minvalue"})
        self.assertEqual(bc.remaining(s, frozenset()), frozenset())
        self.assertEqual(bc.remaining(s, frozenset({"ref:minvalue"})), s)


class TableTest(unittest.TestCase):
    SETS = [
        frozenset(),
        frozenset({"shape:vault"}),
        frozenset({"shape:vault", "ref:tick"}),
        frozenset({"shape:vault", "ref:minvalue", "mis:minvalue"}),
        frozenset({"shape:vault", "act:scheduleCancel", "act:foo"}),
    ]

    def rows(self, handled):
        return {name.split(" ")[0]: (a, b) for a, b, name in bc.cumulative(self.SETS, frozenset(handled))}

    def test_steps(self):
        r = self.rows(["shape:vault"])
        self.assertEqual(r["now"], (2, 2))
        self.assertEqual(r["0"], (3, 3))
        self.assertEqual(r["1"], (3, 3))
        self.assertEqual(r["2"], (4, 3))  # the wrong value prediction keeps its block
        self.assertEqual(r["4"], (4, 3))
        self.assertEqual(r["11"], (5, 4))

    def test_nothing_handled(self):
        r = self.rows([])
        self.assertEqual((r["now"], r["0"], r["1"]), ((1, 1), (1, 1), (3, 3)))

    def test_every_key_the_scan_can_give_is_in_exactly_one_step(self):
        steps = [k for _, ks in bc.STEPS if ks for k in ks]
        self.assertEqual(len(steps), len(set(steps)))
        fixed = {"ref:" + k for k, _ in bc.REFUSALS} | {"ref:alo-no-bbo", "ref:other"} | set(bc.SHAPES)
        self.assertEqual(fixed, {k for k in steps if not k.startswith("act:")})
        self.assertLessEqual(bc.HANDLED, fixed | {k for k in bc.HANDLED if k.startswith("act:")})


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


class CountCommandTest(FileCase):
    def blocks(self):
        bad = {"error": "Cannot trade token xyz:ABC at 12.5"}
        return [
            block((order(leg()), stat(REST), {"vaultAddress": U2}), height=1),
            block((order(leg(), leg()), stat(bad, bad)), height=2),
            block(({"type": "foo"}, DEFAULT), height=3),
        ]

    def test_output(self):
        code, out = run("count", self.write(self.blocks()))
        self.assertEqual(code, 0)
        self.assertIn("blocks read: 3\n", out)
        self.assertIn("blocks with no known blocker at this commit: 1\n", out)
        self.assertIn(
            "reproduced exactly: not measured (the recorded files hold no book diffs from native "
            "and no starting book; needs host session 1)\n", out)
        self.assertIn("mis:minvalue: not measured (no --meta)", out)
        self.assertRegex(out, r"(?m)^ +2 +1  Cannot trade token <coin> at <n>$")
        self.assertRegex(out, r"(?m)^ +1  shape:vault \(handled\)$")

    def test_same_output_twice_and_json(self):
        path, js = self.write(self.blocks()), os.path.join(self.dir.name, "sets.json")
        first = run("count", path, "--json", js)
        self.assertEqual(first, run("count", path, "--json", js))
        with open(js) as f:
            self.assertEqual(json.load(f), [
                {"height": 1, "blockers": ["shape:vault"]},
                {"height": 2, "blockers": ["ref:other"]},
                {"height": 3, "blockers": ["act:foo"]},
            ])

    def test_handled_option_replaces_the_set(self):
        path = self.write(self.blocks())
        self.assertIn("no known blocker at this commit: 0\n", run("count", path, "--handled", "none")[1])
        self.assertIn("no known blocker at this commit: 2\n", run("count", path, "--handled", "act:foo,shape:vault")[1])

    def test_no_address_in_the_output(self):
        b = block((order(leg()), err(f"User or API Wallet {U1} does not exist."), {"user": None}))
        self.assertNotIn(U1[2:], run("count", self.write([b]))[1])


class TypesCommandTest(FileCase):
    def census(self, blocks):
        c = bc.TypeCensus(bc.HANDLED)
        for b in blocks:
            c.add_block(b)
        return c

    def test_only_blocker_counts(self):
        foo, bar = ({"type": "foo"}, DEFAULT), ({"type": "bar", "x": 1}, DEFAULT)
        reduce = (order(leg(r=True)), stat(REST))
        vault = (order(leg()), stat(REST), {"vaultAddress": U2})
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
