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


if __name__ == "__main__":
    unittest.main()
