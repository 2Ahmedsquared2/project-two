#!/usr/bin/env python3
"""Tests for scripts/margin_scan.py on made-up blocks (no real data).

Run: python3 -I scripts/test_margin_scan.py
"""

import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import margin_scan as ms  # noqa: E402

T0 = "2026-12-13T16:10:02.523818250"
T0_MS = 1797178202523


def block(actions, time=T0):
    """One made-up block: actions is a list of (action_dict, res_dict, extra_dict)."""
    acts, resps = [], []
    for a, res, extra in actions:
        sa = {"action": a, "nonce": 1}
        sa.update(extra or {})
        acts.append(sa)
        resps.append({"user": "0x" + "ab" * 20, "res": res})
    return {
        "abci_block": {"time": time, "signed_action_bundles": [["0xh", {"signed_actions": acts}]]},
        "resps": {"Full": [["0xh", resps]]},
    }


def order(a=1, p="100", s="1", r=False, tif="Gtc"):
    return {"a": a, "b": True, "p": p, "s": s, "r": r, "t": {"limit": {"tif": tif}}}


def ok_orders(statuses):
    return {"status": "ok", "response": {"type": "order", "data": {"statuses": statuses}}}


class FoldTest(unittest.TestCase):
    def test_numbers_assets_and_hex_become_placeholders(self):
        self.assertEqual(
            ms.fold("Order was never placed, already canceled, or filled. asset=10107"),
            "Order was never placed, already canceled, or filled. asset=<asset>",
        )
        self.assertEqual(ms.fold("Order must have minimum value of $10."), "Order must have minimum value of $<n>.")
        self.assertEqual(
            ms.fold("User or API Wallet 0x" + "ab" * 20 + " does not exist."),
            "User or API Wallet <hex> does not exist.",
        )
        self.assertEqual(
            ms.fold("Post only order would have immediately matched, bbo was 39.767@39.77."),
            "Post only order would have immediately matched, bbo was <n>@<n>.",
        )


class LegsTest(unittest.TestCase):
    def test_order_legs_use_positional_statuses(self):
        b = block(
            [
                (
                    {"type": "order", "orders": [order(), order(a=2)], "grouping": "na"},
                    ok_orders([{"resting": {"oid": 1}}, {"error": "Order must have minimum value of $10. asset=2"}]),
                    None,
                )
            ]
        )
        legs = list(ms.legs(b))
        self.assertEqual([(l.kind, l.err) for l in legs], [("order", None), ("order", "Order must have minimum value of $10. asset=2")])
        self.assertEqual(legs[1].order["a"], 2)
        self.assertEqual(legs[0].time_ms, T0_MS)

    def test_action_level_error_refuses_every_leg(self):
        b = block(
            [
                (
                    {"type": "order", "orders": [order(), order()], "grouping": "na"},
                    {"status": "err", "response": "Action already expired"},
                    {"expiresAfter": T0_MS - 5},
                )
            ]
        )
        legs = list(ms.legs(b))
        self.assertEqual([l.err for l in legs], ["Action already expired"] * 2)
        self.assertEqual(legs[0].expires_ms, T0_MS - 5)

    def test_modify_batchmodify_and_cancel(self):
        b = block(
            [
                ({"type": "modify", "oid": 5, "order": order()}, {"status": "err", "response": "Error placing new order during modify: x"}, None),
                (
                    {"type": "batchModify", "modifies": [{"oid": 1, "order": order()}, {"oid": 2, "order": order()}]},
                    ok_orders([{"resting": {"oid": 1}}, {"error": "bad"}]),
                    None,
                ),
                (
                    {"type": "cancel", "cancels": [{"a": 1, "o": 1}, {"a": 1, "o": 2}]},
                    {"status": "ok", "response": {"type": "cancel", "data": {"statuses": ["success", {"error": "Order was never placed. asset=1"}]}}},
                    None,
                ),
                (
                    {"type": "cancelByCloid", "cancels": [{"asset": 1, "cloid": "0x00"}]},
                    {"status": "err", "response": "Invalid spot"},
                    None,
                ),
                ({"type": "noop"}, {"status": "ok", "response": {"type": "default"}}, None),
            ]
        )
        got = [(l.kind, l.err) for l in ms.legs(b)]
        self.assertEqual(
            got,
            [
                ("modify", "Error placing new order during modify: x"),
                ("batchModify", None),
                ("batchModify", "bad"),
                ("cancel", None),
                ("cancel", "Order was never placed. asset=1"),
                ("cancelByCloid", "Invalid spot"),
            ],
        )


class CensusTest(unittest.TestCase):
    def test_counts_and_shares_per_kind(self):
        b = block(
            [
                ({"type": "order", "orders": [order(), order(), order(), order()], "grouping": "na"},
                 ok_orders([{"resting": {"oid": 1}}, {"error": "Order must have minimum value of $10. asset=1"}, {"error": "Order must have minimum value of $10. asset=7"}, {"filled": {}}]), None),
            ]
        )
        c = ms.census([b])
        self.assertEqual(c.total["order"], 4)
        self.assertEqual(c.refused["order"], 2)
        self.assertEqual(c.texts[("order", "Order must have minimum value of $<n>. asset=<asset>")], 2)

    def test_stream_file_line_by_line(self):
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as f:
            for _ in range(3):
                f.write(json.dumps(block([({"type": "noop"}, {"status": "ok", "response": {"type": "default"}}, None)])) + "\n")
            path = f.name
        try:
            self.assertEqual(sum(1 for _ in ms.blocks(path)), 3)
            self.assertEqual(sum(1 for _ in ms.blocks(path, limit=2)), 2)
        finally:
            os.unlink(path)


class RuleTest(unittest.TestCase):
    def test_price_rule_five_sig_figs_and_decimals(self):
        # perp, szDecimals 5 (BTC-like): max 1 decimal place
        self.assertTrue(ms.px_ok("12345", 5, False))
        self.assertTrue(ms.px_ok("123456", 5, False))  # integers always valid
        self.assertFalse(ms.px_ok("74653.7", 5, False))  # 6 significant figures
        self.assertTrue(ms.px_ok("7465.3", 5, False))
        self.assertFalse(ms.px_ok("7465.35", 5, False))  # 2 decimals > 6 - 5
        self.assertTrue(ms.px_ok("0.05782", 1, False))  # 5 decimals allowed, 4 sig figs
        self.assertFalse(ms.px_ok("0.057821", 1, False))  # 6 decimals > 5
        # spot: max decimals 8 - szDecimals
        self.assertTrue(ms.px_ok("0.001234", 2, True))
        self.assertFalse(ms.px_ok("0.0012345", 2, True))  # 7 decimals > 6

    def test_size_rule(self):
        self.assertTrue(ms.sz_ok("1.001", 3))
        self.assertFalse(ms.sz_ok("1.0001", 3))
        self.assertTrue(ms.sz_ok("25", 0))
        self.assertTrue(ms.sz_ok("0.50", 1))  # trailing zero is not a decimal
        self.assertFalse(ms.sz_ok("0", 3))  # native: "Order has zero size."
        self.assertTrue(ms.sz_ok("0", 3, allow_zero=True))  # trigger order: whole position

    def test_trigger_orders_are_exempt_from_min_value(self):
        trig = {"a": 1, "b": True, "p": "1", "s": "1", "r": True, "t": {"trigger": {"isMarket": True, "triggerPx": "1", "tpsl": "tp"}}}
        self.assertTrue(ms.exempt_from_min_value(ms.Leg("order", trig, None, None, "leg", 0, None, False, "na")))
        self.assertFalse(ms.exempt_from_min_value(ms.Leg("order", order(), None, None, "leg", 0, None, False, "na")))

    def test_min_value(self):
        self.assertTrue(ms.below_min_value("9.99", "1"))
        self.assertFalse(ms.below_min_value("10", "1"))
        self.assertFalse(ms.below_min_value("0.5", "20"))

    def test_expiry(self):
        l = ms.Leg("order", order(), None, None, "leg", 1000, 999, False, "na")
        self.assertTrue(ms.expired(l))
        l.expires_ms = 1000
        self.assertFalse(ms.expired(l))
        l.expires_ms = None
        self.assertFalse(ms.expired(l))

    def test_meta_ids(self):
        meta = ms.build_meta(
            {"universe": [{"name": "BTC", "szDecimals": 5}]},
            {"tokens": [{"index": 0, "szDecimals": 8}, {"index": 1, "szDecimals": 2}], "universe": [{"tokens": [1, 0], "index": 0}]},
            {"1": {"name": "xyz", "meta": {"universe": [{"name": "xyz:A", "szDecimals": 3}]}}},
        )
        self.assertEqual(meta[0], (5, False, True))
        self.assertEqual(meta[10000], (2, True, True))  # (szDecimals, is_spot, quote_is_usdc)
        self.assertEqual(meta[110000], (3, False, True))

    def test_tally_four_outcomes(self):
        t = ms.Tally()
        fam = ("minimum value",)
        t.add(True, "Order must have minimum value of $10.", fam)  # right refuse
        t.add(False, None, fam)  # right accept
        t.add(False, "Order must have minimum value of $10.", fam)  # wrong accept
        t.add(True, None, fam)  # wrong refuse, native accepted
        t.add(True, "Insufficient margin", fam)  # predicted refuse, native refused for another reason
        t.add(False, "Insufficient margin", fam)  # not this rule's family: counts as right accept
        self.assertEqual((t.right_refuse, t.right_accept, t.wrong_accept, t.wrong_refuse, t.masked), (1, 2, 1, 1, 1))


class DetailTest(unittest.TestCase):
    def test_oid_gaps_per_block(self):
        b = block(
            [
                ({"type": "order", "orders": [order(), order(), order(), order()], "grouping": "na"},
                 ok_orders([{"resting": {"oid": 5}}, {"error": "x"}, {"filled": {"oid": 7, "totalSz": "1"}}, {"resting": {"oid": 8}}]), None),
            ]
        )
        g = ms.oid_gaps(b)
        self.assertEqual(g, {"oids": 3, "span": 4, "missing": 1, "refused_order_legs": 1})

    def test_detail_tags_and_numbers(self):
        b = block(
            [
                ({"type": "order", "orders": [order(r=True), order()], "grouping": "na"},
                 ok_orders([{"error": "Order price cannot be more than 80% away from the reference price"}, {"error": "Too many open orders asset=3"}]), None),
            ]
        )
        d = ms.Detail()
        d.add_block(b)
        self.assertEqual(d.numbers["Order price cannot be more than <n>% away from the reference price"]["80"], 1)
        self.assertEqual(d.tags[("Too many open orders asset=<asset>", ("order", "-", "Gtc"))], 1)


if __name__ == "__main__":
    unittest.main()
