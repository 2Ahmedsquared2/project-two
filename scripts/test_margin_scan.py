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

    def test_lists_of_another_length_are_an_error(self):
        act = {"type": "order", "orders": [order(), order(a=2)], "grouping": "na"}
        three = [{"error": "x"}] * 3
        for statuses in ([{"resting": {"oid": 1}}], [], three):
            with self.assertRaisesRegex(ValueError, f"2 legs but {len(statuses)} answers"):
                list(ms.legs(block([(act, ok_orders(statuses), None)])))
        b = block([(act, ok_orders(["x", "x"]), None)])
        b["resps"]["Full"][0][1].append({"user": None, "res": None})
        with self.assertRaisesRegex(ValueError, "1 actions but 2 answers"):
            list(ms.legs(b))

    def test_one_error_for_several_legs_is_one_leg_and_is_counted_apart(self):
        act = {"type": "order", "orders": [order(a=n) for n in (1, 2, 3)], "grouping": "na"}
        b = block([(act, ok_orders([{"error": "Order has zero size."}]), None)])
        self.assertEqual([(l.order["a"], l.err, l.unanswered) for l in ms.legs(b)], [(1, "Order has zero size.", 2)])
        c = ms.census([b])
        self.assertEqual((c.total["order"], c.refused["order"]), (1, 1))
        self.assertEqual((c.one_error["order"], c.unanswered["order"]), (1, 2))
        b["height"], out = 1, io.StringIO()
        ms.print_census(c, out)
        self.assertIn("order\tone error for several legs: actions=1\tlegs without an answer, not in legs=2\n", out.getvalue())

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


class ScoreTest(unittest.TestCase):
    META = {1: (0, False, True), 2: (0, True, False)}  # 2 is a spot pair with another quote token

    def scan(self):
        val = {"error": "Order must have minimum value of $10. asset=1"}
        b = block(
            [
                (
                    {"type": "order", "grouping": "na", "orders": [
                        order(s="0.5"),  # bad size and value 50: native says invalid size
                        order(p="1"),  # value 1: refused for value, predicted
                        order(),  # value 100: refused for value, not predicted
                        order(a=2, p="1"),  # value rule does not cover this quote token
                        order(a=9, p="1"),  # asset id not in the public lists
                        order(p="1"),  # value 1 but native accepted
                        order(s="0"),  # size 0, value 0, native accepted: wrong in two rules, one leg
                        order(p="1"),  # value 1, native names another reason
                        order(),  # refused for margin, no rule covers it
                        order(),  # accepted
                    ]},
                    ok_orders([{"error": "Order has invalid size."}, val, val, val, val, {"resting": {"oid": 1}},
                               {"resting": {"oid": 2}}, {"error": "Insufficient margin to place order. asset=1"},
                               {"error": "Insufficient margin to place order. asset=1"}, {"resting": {"oid": 3}}]),
                    None,
                ),
                ({"type": "cancel", "cancels": [{"a": 1, "o": 1}]}, {"status": "err", "response": "Action already expired"}, {"expiresAfter": T0_MS - 5}),
            ]
        )
        return ms.rule_scan([b], self.META)

    def test_every_recorded_refusal_is_counted_once(self):
        s = self.scan().score
        self.assertEqual((s.legs, s.refused, s.accepted), (11, 8, 3))
        self.assertEqual(s.family["minvalue"], {"recorded": 4, "correct": 1, "missed": 1, "untested": 2, "wrong_refuse": 2})
        self.assertEqual(s.family["lot"], {"recorded": 1, "correct": 1, "missed": 0, "untested": 0, "wrong_refuse": 1})
        self.assertEqual(s.family["expiry"], {"recorded": 1, "correct": 1, "missed": 0, "untested": 0, "wrong_refuse": 0})
        self.assertEqual(s.correct, 3)
        self.assertEqual(s.uncovered, 2)
        self.assertEqual(s.wrong_refuse_legs, 2)  # the size 0 leg counts once
        self.assertEqual(s.other_reason, 1)

    def test_table_has_all_refusals_row(self):
        out = io.StringIO()
        ms.print_score([("A", self.scan().score)], out)
        self.assertIn("| minimum value | A | 4 | 1 (25.00 %) | 1 | 2 | 2 |", out.getvalue())
        self.assertIn("| covered kinds together | A | 6 | 3 (50.00 %) | 1 | 2 | 2 |", out.getvalue())
        self.assertIn("| kinds no rule covers | A | 2 | 0 (0.00 %) | 2 | - | - |", out.getvalue())
        self.assertIn("| **all recorded refusals** | A | 8 | 3 (37.50 %) | 3 | 2 | 2 |", out.getvalue())

    def test_variants_without_the_fitted_exceptions(self):
        trig = {"a": 1, "b": True, "p": "1", "s": "0", "r": True, "t": {"trigger": {"isMarket": True, "triggerPx": "1", "tpsl": "tp"}}}
        b = block([({"type": "order", "orders": [trig], "grouping": "na"}, ok_orders([{"resting": {"oid": 1}}]), None)])
        t = ms.rule_scan([b], self.META).tallies
        self.assertEqual((t["minvalue"].wrong_refuse, t["lot"].wrong_refuse), (0, 0))
        self.assertEqual((t["minvalue, no trigger exception"].wrong_refuse, t["lot, no trigger exception"].wrong_refuse), (1, 1))

    def test_skipped_legs_are_counted(self):
        b = block([({"type": "order", "orders": [order(), order()], "grouping": "na"}, {"status": "err", "response": "Action already expired"}, None)])
        self.assertEqual(ms.rule_scan([b], self.META).skipped, 2)


class GroupTest(unittest.TestCase):
    def test_groups(self):
        for text, want in (
            ("Post only order would have immediately matched, bbo was 1@2. asset=1", "book"),
            ("Order could not immediately match against any resting orders. asset=1", "book"),
            ("Cannot modify canceled or filled order", "book"),
            ("Order was never placed, already canceled, or filled. asset=1", "book"),
            ("Error placing new order during modify: Insufficient spot balance", "account"),
            ("Too many open orders asset=1", "account"),
            ("Order must have minimum value of $10. asset=1", "order alone"),
            ("Action already expired", "order alone"),
            ("Cannot trade fallback token", "other"),
        ):
            self.assertEqual(ms.group_of(text), want, text)

    def test_census_prints_groups_and_the_99_percent_line(self):
        st = [{"resting": {"oid": 1}}] * 96 + [{"error": "Insufficient margin to place order. asset=1"}] * 3 + [{"error": "Cannot trade fallback token"}]
        b = block([({"type": "order", "orders": [order()] * 100, "grouping": "na"}, ok_orders(st), None)])
        b["height"] = 7
        c = ms.census([b])
        out = io.StringIO()
        ms.print_census(c, out)
        self.assertIn("heights\t7 to 7\ttimes\t" + T0, out.getvalue())
        self.assertIn("group\torder legs\taccount\tn=3\tshare of legs=3.00%\tshare of refusals=75.00%", out.getvalue())
        self.assertIn("order legs right if every account refusal is missed and all else is right: 97.00%; for 99% at least 2 of the 3 (66.7%) must be predicted", out.getvalue())


class LabelTest(unittest.TestCase):
    def test_counts_and_rejects_a_row_with_two_labels(self):
        good = "| R1 | a | VERIFIED | x |\n| R2 | b | GUESS | y |\n| R2b | b | GUESS | y |\nVERIFIED in prose\n"
        self.assertEqual(ms.labels(good), ({"VERIFIED": 1, "GUESS": 2}, []))
        self.assertEqual(ms.labels("| R3 | a | VERIFIED | but GUESS |\n| R4 | a | b | c |\n")[1], ["R3", "R4"])


U1, U2, U3 = "0x" + "11" * 20, "0x" + "22" * 20, "0x" + "33" * 20
ABS = {"error": "Too many abstraction operations. Automated users should manually manage collateral."}
BAND = {"error": "Order price cannot be more than 95% away from the reference price"}
OPEN = {"error": "Too many open orders asset=1"}
DAY2 = "2026-12-14T00:00:01.000000000"


def user_block(actions, time=T0):
    """One made-up block: actions is a list of (user, action_dict, res_dict)."""
    b = block([(a, res, None) for _, a, res in actions], time)
    for r, (user, _, _) in zip(b["resps"]["Full"][0][1], actions):
        r["user"] = user
    return b


def orders(*os_):
    return {"type": "order", "orders": list(os_), "grouping": "na"}


def rest(oid):
    return {"resting": {"oid": oid}}


def cancels(kind, statuses, *cs):
    return ({"type": kind, "cancels": list(cs)}, {"status": "ok", "response": {"type": "cancel", "data": {"statuses": list(statuses)}}})


class RuleCountTest(unittest.TestCase):
    def test_abstraction_sticky(self):
        bs = [
            user_block([
                (U2, orders(order()), ok_orders([rest(1)])),  # before any refusal: not a later leg
                (U1, orders(order(), order()), ok_orders([ABS, rest(2)])),  # the second leg is an exception
            ]),
            user_block([
                (U1, orders(order()), ok_orders([ABS])),
                (U1, {"type": "batchModify", "modifies": [{"oid": 2, "order": order()}]}, ok_orders([OPEN])),  # another refusal
                (U1, *cancels("cancel", ["success"], {"a": 1, "o": 2})),  # cancels are not counted
                (U2, orders(order()), ok_orders([ABS])),
                (U2, orders(order()), ok_orders([ABS])),
            ]),
            user_block([(U2, orders(order()), ok_orders([rest(3)]))], DAY2),  # a new day starts clean
        ]
        r = ms.abstraction_sticky(bs)
        self.assertEqual((r["users"], r["refusals"], r["later_legs"]), (2, 4, 4))
        self.assertEqual((r["exceptions"], r["accepted"], r["other_refusal"], r["users_with_exception"]), (2, 1, 1, 1))

    def test_band_direction(self):
        sell = dict(order(a=1, p="250"), b=False)
        bs = [
            user_block([(U1, orders(order(a=2, p="10")), ok_orders([rest(1)]))]),
            user_block([
                (U1, orders(order(a=1, p="2"), sell, order(a=1, p="98")), ok_orders([BAND, BAND, rest(2)])),
                (U2, orders(order(a=1, p="100"), order(a=1, p="102")), ok_orders([rest(3), {"filled": {"oid": 4, "totalSz": "1"}}])),
                (U2, orders(dict(order(a=2, p="0.4"), b=False), order(a=3, p="7")), ok_orders([BAND, BAND])),
            ]),
        ]
        r = ms.band_direction(bs)
        self.assertEqual((r["refusals"], r["buy"], r["sell"]), (4, 2, 2))
        self.assertEqual((r["above"], r["below"], r["no_reference"]), (1, 2, 1))
        self.assertEqual((r["same_block"], r["earlier_block"]), (2, 1))
        self.assertEqual(r["ratios_above"], [2.5])  # 250 against the block's median 100
        self.assertEqual(r["ratios_below"], [0.02, 0.04])

    def test_oi_cap_set(self):
        inc = {"error": "Cannot increase position when open interest is at cap. asset=5"}
        flip = {"error": "Cannot flip position when open interest is at cap. asset=5"}
        bs = [
            user_block([
                (U1, orders(order(a=5), order(a=5)), ok_orders([rest(1), inc])),  # accepted before the first refusal
                (U2, orders(order(a=5), order(a=5, r=True), order(a=1)), ok_orders([rest(2), rest(3), rest(4)])),
                (U1, orders(order(a=5), order(a=5)), ok_orders([flip, rest(5)])),  # accepted after the last refusal
                (U1, orders(order(a=7)), ok_orders([{"error": "Cannot increase position when open interest is at cap. asset=7"}])),
            ]),
        ]
        self.assertEqual(
            ms.oi_cap_set(bs),
            {5: {"increase": 1, "flip": 1, "accepted_between": 1}, 7: {"increase": 1, "flip": 0, "accepted_between": 0}},
        )

    def test_open_orders_from_below(self):
        ca, cb = "0x" + "0a" * 16, "0x" + "0b" * 16
        bs = [
            user_block([
                (U1, orders(order(), dict(order(), c=ca), order()), ok_orders([rest(10), rest(11), rest(12)])),
                (U2, orders(order()), ok_orders([rest(13)])),
            ]),
            user_block([
                (U1, orders(order()), ok_orders([OPEN])),
                (U1, orders(dict(order(), c=cb)), ok_orders([rest(14)])),  # placed after the refusal: proves nothing
                (U3, orders(order()), ok_orders([OPEN])),
            ]),
            user_block([
                (U1, *cancels("cancel", ["success", "success", {"error": "Order was never placed. asset=1"}],
                              {"a": 1, "o": 10}, {"a": 1, "o": 14}, {"a": 1, "o": 9})),
                (U1, *cancels("cancelByCloid", ["success", "success"], {"asset": 1, "cloid": ca}, {"asset": 1, "cloid": cb})),
                (U1, {"type": "modify", "oid": 12, "order": order()}, {"status": "ok", "response": {"type": "default"}}),
                (U2, *cancels("cancel", ["success"], {"a": 1, "o": 13})),  # never refused: not counted
            ]),
        ]
        r = ms.open_orders_from_below(bs)
        self.assertEqual((r["users"], r["refusals"]), (2, 2))
        self.assertEqual(r["proved"], [0, 3])  # one number per refused user, sorted
        self.assertEqual((r["smallest"], r["largest"], r["users_at_1000"]), (0, 3, 0))
        self.assertEqual(r["oids_out_of_order"], 0)

    def test_counts_table_has_one_row_per_rule_and_no_address(self):
        b = user_block([(U1, orders(order(), order(a=5), order()), ok_orders([ABS, OPEN, rest(1)]))])
        out = io.StringIO()
        ms.print_counts([("A", ms.run_counts([b], ms.all_counts()))], out)
        text = out.getvalue()
        self.assertIn("| abstraction limit | A | 1 | 50.00 % |", text)
        self.assertIn("| open-order limit | A | 1 | 50.00 % |", text)
        self.assertIn("| price band | A | 0 | 0.00 % |", text)
        self.assertIn("| open-interest cap | A | 0 | 0.00 % |", text)
        self.assertIn("| the four together | A | 2 | 100.00 % |", text)
        self.assertNotIn(U1[:8], text)


if __name__ == "__main__":
    unittest.main()
