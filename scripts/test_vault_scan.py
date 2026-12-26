#!/usr/bin/env python3
"""Tests for scripts/vault_scan.py on made-up blocks (no real data).

Run: python3 -I scripts/test_vault_scan.py
"""

import io
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vault_scan as vs  # noqa: E402

V = "0x" + "11" * 20  # made-up vault
U = "0x" + "22" * 20  # made-up plain user
W = "0x" + "33" * 20  # another made-up user


def block(items):
    """items: (action, status-or-res, response user, extra signed-action fields)."""
    acts, resps = [], []
    for a, res, user, extra in items:
        sa = {"action": a, "nonce": 1}
        sa.update(extra or {})
        acts.append(sa)
        resps.append({"user": user, "res": res})
    return {"abci_block": {"signed_action_bundles": [["0xh", {"signed_actions": acts}]]}, "resps": {"Full": [["0xh", resps]]}}


def leg(tif="Gtc", r=False, cloid=None):
    o = {"a": 1, "b": True, "p": "100", "s": "1", "r": r, "t": {"limit": {"tif": tif}}}
    if cloid:
        o["c"] = cloid
    return o


def place(oid, user, vault=None, **kw):
    a = {"type": "order", "orders": [leg(**kw)], "grouping": "na"}
    res = {"status": "ok", "response": {"type": "order", "data": {"statuses": [{"resting": {"oid": oid}}]}}}
    return (a, res, user, {"vaultAddress": vault} if vault else None)


def cancel(oid, user, vault=None, error=None):
    st = [{"error": error}] if error else ["success"]
    res = {"status": "ok", "response": {"type": "cancel", "data": {"statuses": st}}}
    return ({"type": "cancel", "cancels": [{"a": 1, "o": oid}]}, res, user, {"vaultAddress": vault} if vault else None)


NEVER = "Order was never placed, already canceled, or filled. asset=1"


class OwnerTest(unittest.TestCase):
    def test_vault_cancel_by_the_vault_succeeds_and_other_user_is_refused(self):
        o = vs.owner([block([place(5, V, V)]), block([cancel(5, V, V), cancel(5, U, None, NEVER)])])
        self.assertEqual(o.by_oid[("same user, placed vault, acts vault", "ok")], 1)
        self.assertEqual(o.by_oid[("other user", "never-placed")], 1)
        self.assertEqual(sum(o.by_oid.values()), 2)

    def test_response_user_is_compared_with_the_vault_address(self):
        o = vs.owner([block([place(5, V, V), place(6, W, V), place(7, U)])])
        self.assertEqual(o.user_vs_vault[("order", "user == vaultAddress")], 1)
        self.assertEqual(o.user_vs_vault[("order", "user != vaultAddress")], 1)

    def test_cloid_is_looked_up_per_user(self):
        c = "0x" + "ab" * 16
        place_c = place(5, V, V, cloid=c)
        by_cloid = lambda u, v: ({"type": "cancelByCloid", "cancels": [{"asset": 1, "cloid": c}]},
                                 {"status": "ok", "response": {"type": "cancel", "data": {"statuses": ["success"]}}},
                                 u, {"vaultAddress": v} if v else None)
        o = vs.owner([block([place_c]), block([by_cloid(V, V), by_cloid(U, None)])])
        self.assertEqual(o.by_cloid[("same user, placed vault, acts vault", "ok")], 1)
        self.assertEqual(sum(o.by_cloid.values()), 1)  # U never placed that cloid


class UnevenTest(unittest.TestCase):
    """A list of answers of another length than its actions is damaged input."""

    def test_actions_and_answers_must_pair_up(self):
        b = block([place(5, U), place(6, U)])
        b["resps"]["Full"][0][1].pop()
        with self.assertRaisesRegex(ValueError, "2 actions but 1 answers"):
            list(vs.actions(b))
        b = block([place(5, U)])
        b["resps"]["Full"].append(["0xh", []])
        with self.assertRaisesRegex(ValueError, "1 bundles but 2 answers"):
            list(vs.actions(b))

    def test_legs_and_answers_must_pair_up(self):
        for action in (place(5, U), cancel(5, U)):
            action[1]["response"]["data"]["statuses"].append("success")
            with self.assertRaisesRegex(ValueError, "1 legs but 2 answers"):
                vs.owner([block([action])])

    def test_one_error_for_several_legs_is_judged_once_and_counted_apart(self):
        act, res, user, extra = cancel(5, U, None, NEVER)
        act["cancels"].append({"a": 1, "o": 6})
        o = vs.owner([block([place(5, U), place(6, U)]), block([(act, res, user, extra)])])
        self.assertEqual(o.by_oid, {("same user, placed no vault, acts no vault", "never-placed"): 1})
        out = io.StringIO()
        vs.print_owner(o, out)
        self.assertIn("one error for several legs\tcancel\tactions=1\tlegs without an answer=1\n", out.getvalue())


class CensusTest(unittest.TestCase):
    def test_counts_blocks_and_visible_blockers(self):
        clean = block([place(1, V, V)])
        reduce_only = block([place(2, V, V, r=True)])
        trigger = {"type": "order", "orders": [dict(leg(), t={"trigger": {}})], "grouping": "na"}
        trig = block([(trigger, {"status": "ok", "response": {"type": "order", "data": {"statuses": [{}]}}}, V, {"vaultAddress": V})])
        plain = block([place(3, U)])
        c = vs.census([clean, reduce_only, trig, plain])
        self.assertEqual(c["blocks"], 4)
        self.assertEqual(c["blocks with a vault action"], 3)
        self.assertEqual(c["  of those, no other blocker visible in the vault actions"], 1)
        self.assertEqual(c["  of those, another blocker visible in the block"], 2)
        self.assertEqual(c["vault action blocked by: reduce-only leg"], 1)
        self.assertEqual(c["vault action blocked by: trigger leg"], 1)


if __name__ == "__main__":
    unittest.main()
