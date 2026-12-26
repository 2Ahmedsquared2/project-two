#!/usr/bin/env python3
"""Tests of scripts/refusal_scan.py. Run: python3 -I scripts/test_refusal_scan.py"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import refusal_scan as rs  # noqa: E402

META = {0: (5, False, True), 7: (0, False, True), 10001: (2, True, True), 10002: (2, True, False), 100000: (1, False, True)}


def leg(a, p, s, tif="Alo", b=True, r=False):
    return {"a": a, "b": b, "p": p, "s": s, "r": r, "t": {"limit": {"tif": tif}}}


def prices(*pairs):
    return {"type": "SetGlobalAction", "pxs": [list(x) for x in pairs]}


class Grid(unittest.TestCase):
    def test_price(self):
        self.assertIsNone(rs.px_fault("61234", 5, False))
        self.assertIsNone(rs.px_fault("6123.5", 5, False))
        self.assertIsNone(rs.px_fault("123456", 5, False))  # an integer is always allowed
        self.assertEqual(rs.px_fault("61234.5", 5, False), "sigfigs")
        self.assertEqual(rs.px_fault("1.25", 5, False), "decimals")  # at most 6 - 5 decimals
        self.assertIsNone(rs.px_fault("1.25000", 4, False))  # trailing zeros do not count
        self.assertIsNone(rs.px_fault("0.012345", 2, True))  # spot: at most 8 - 2 decimals
        self.assertEqual(rs.px_fault("0.123456", 2, True), "sigfigs")
        self.assertEqual(rs.px_fault("0", 5, False), "zero")

    def test_size(self):
        self.assertIsNone(rs.sz_fault("0.00001", 5))
        self.assertEqual(rs.sz_fault("0.000001", 5), "lot")
        self.assertEqual(rs.sz_fault("0", 5), "zero")


class Value(unittest.TestCase):
    def setUp(self):
        self.r = rs.ValueRule(META)

    def test_resting_uses_the_limit_price(self):
        self.r.see(prices(("100", "100")))
        self.assertTrue(self.r.refuses(leg(0, "9.9", "1")))
        self.assertFalse(self.r.refuses(leg(0, "10", "1", "Gtc")))

    def test_ioc_uses_the_second_price_of_the_pair(self):
        self.assertIsNone(self.r.refuses(leg(0, "12", "1", "Ioc")))  # no price seen yet
        self.r.see(prices(("11", "9")))
        self.assertTrue(self.r.refuses(leg(0, "12", "1", "Ioc")))
        self.assertTrue(self.r.refuses(leg(0, "12", "1", "FrontendMarket")))
        self.r.see(prices(("9", "11")))
        self.assertFalse(self.r.refuses(leg(0, "8", "1", "Ioc", b=False)))

    def test_not_judged(self):
        self.r.see(prices(("1", "1")))
        self.assertIsNone(self.r.refuses(leg(0, "1", "1", r=True)))  # reduce-only
        self.assertIsNone(self.r.refuses(leg(10002, "1", "1")))  # another quote token
        self.assertIsNone(self.r.refuses(leg(5, "1", "1")))  # unknown asset
        self.assertIsNone(self.r.refuses(leg(7, "1", "1", "Ioc")))  # no pair for the asset
        self.assertIsNone(self.r.refuses(leg(100000, "1", "1", "Ioc")))  # builder perp
        t = leg(0, "1", "1")
        t["t"] = {"trigger": {}}
        self.assertIsNone(self.r.refuses(t))
        self.assertTrue(self.r.refuses(leg(10001, "1", "1")))
        self.assertIsNone(self.r.refuses(leg(10001, "1", "1", b=False)))  # spot sell

    def test_gtc_that_crosses(self):
        self.r.see(prices(("10", "10.01")))
        self.assertIsNone(self.r.refuses(leg(0, "9.9", "1", "Gtc", b=False), crosses=True))
        self.assertTrue(self.r.refuses(leg(0, "9.9", "1", "Gtc", b=False)))
        self.assertTrue(self.r.refuses(leg(0, "9", "0.9", "Gtc"), crosses=True))
        self.assertFalse(self.r.refuses(leg(100000, "11", "1", "Gtc"), crosses=True))
        self.assertIsNone(self.r.refuses(leg(100000, "9", "1", "Gtc"), crosses=True))


class OneScan(unittest.TestCase):
    def test_counts(self):
        acts = [
            (prices(("11", "9")), {"status": "ok", "response": {"type": "default"}}),
            ({"type": "order", "grouping": "na", "builder": {"b": "0x0", "f": 10},
              "orders": [leg(0, "12", "1", "Ioc"), leg(0, "9", "1"), leg(0, "1.25", "100")]},
             {"status": "ok", "response": {"type": "order", "data": {"statuses": [
                 {"error": "Order must have minimum value of $10. asset=0"}, {"resting": {"oid": 1}},
                 {"error": "Order has invalid price."}]}}}),
        ]
        b = {"abci_block": {"signed_action_bundles": [["x", {"signed_actions": [{"action": a} for a, _ in acts]}]]},
             "resps": {"Full": [["x", [{"user": "u", "res": r} for _, r in acts]]]}}
        s = rs.Scan(META)
        s.add_block(b)
        self.assertEqual(s.value[("perp", "ioc", "right refuse")], 1)
        self.assertEqual(s.value[("perp", "rest", "wrong refuse")], 1)
        self.assertEqual(s.blocks_wrong["rest"], 1)
        self.assertEqual(s.blocks_wrong["ioc"], 0)
        self.assertEqual(s.grid[("leg", "order", "open", "px-decimals", "Order has invalid price.")], 1)
        self.assertEqual(s.builder[("builder", "error")], 2)
        self.assertEqual(s.builder[("builder", "resting:oid")], 1)
        self.assertEqual(s.fees[10], 1)


if __name__ == "__main__":
    unittest.main()
