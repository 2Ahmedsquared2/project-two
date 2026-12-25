import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import join_mempool  # noqa: E402

FX = os.path.join(HERE, "fixtures")
MEMPOOL = os.path.join(FX, "mempool.stamped")
COMMITTED = os.path.join(FX, "committed.stamped")


def run(**kw):
    return join_mempool.join_files([MEMPOOL], [COMMITTED], **kw)


class Join(unittest.TestCase):
    def test_hand_computed_numbers(self):
        # Leads in ms by hand: c1 250, c2 50, hash h3 500, c5 500, c6 500, c8 -10.
        # c4 and c10 never land. c7 is used by two different transactions: excluded.
        r = run(skip_first_s=0, grace_s=0)
        self.assertEqual(r["items"], 8)
        self.assertEqual(r["reused_ids"], 1)
        self.assertEqual(r["matched"], 6)
        self.assertEqual(r["matched_by_cloid"], 5)
        self.assertEqual(r["matched_by_hash"], 1)
        self.assertEqual(r["never_landed"], 2)
        # 2 of the 7 orders with a usable cloid; the cancel (h3) is not an order
        self.assertEqual(r["never_landed_share"], 0.2857)
        self.assertEqual(r["committed_first"], 1)
        self.assertEqual(r["committed_first_share"], 0.1667)
        self.assertEqual([r[k] for k in ("p10_ms", "p25_ms", "p50_ms", "p75_ms", "p90_ms", "p99_ms")],
                         [-10, 50, 250, 500, 500, 500])
        # of the 6 committed ids with a cloid (c1 c2 c5 c6 c8 c9), 4 were in the mempool first,
        # c8 later and c9 never
        self.assertEqual(r["coverage_n"], 6)
        self.assertEqual(r["coverage_share"], 0.6667)
        self.assertEqual(r["committed_only"], 1)

    def test_grace_leaves_late_unmatched_unresolved(self):
        # last committed stamp is 1.99 s; with 0.5 s grace c10 (1.9 s) is too new to call lost
        r = run(skip_first_s=0, grace_s=0.5)
        self.assertEqual(r["unresolved_at_end"], 1)
        self.assertEqual(r["items"], 7)
        self.assertEqual(r["never_landed"], 1)
        self.assertEqual(r["never_landed_share"], 0.1667)

    def test_skip_first_seconds(self):
        # first mempool stamp is 1.0 s; skipping 0.15 s drops c1 (1.0) and c2 (1.1)
        r = run(skip_first_s=0.15, grace_s=0)
        self.assertEqual(r["skipped_start"], 2)
        self.assertEqual(r["matched"], 4)
        self.assertEqual(r["never_landed"], 2)
        self.assertEqual(r["never_landed_share"], 0.4)
        self.assertEqual([r[k] for k in ("p10_ms", "p50_ms", "p90_ms")], [-10, 500, 500])

    def test_no_mempool_lines(self):
        empty = os.path.join(FX, "empty.stamped")
        r = join_mempool.join_files([empty], [COMMITTED], skip_first_s=0, grace_s=0)
        self.assertEqual(r["items"], 0)
        self.assertIsNone(r["p50_ms"])
        self.assertIsNone(r["never_landed_share"])

    def test_cli_json(self):
        out = subprocess.run(
            [sys.executable, os.path.join(os.path.dirname(HERE), "join_mempool.py"),
             "--mempool", MEMPOOL, "--committed", COMMITTED, "--skip-first-s", "0", "--grace-s", "0", "--json"],
            check=True, capture_output=True, text=True,
        ).stdout
        self.assertEqual(json.loads(out)["matched"], 6)


def stamped(tmp, name, rows):
    path = os.path.join(tmp, name)
    with open(path, "wb") as f:
        for mono_s, rec in rows:
            f.write(b"%d\t0\t%s\n" % (int(mono_s * 1e9), json.dumps(rec).encode()))
    return path


def order(cloid, h):
    return {"hash": h, "action": {"type": "order", "orders": [{"a": 0, "c": cloid}]}}


def cancel_by_cloid(cloid, h):
    return {"hash": h, "action": {"type": "cancelByCloid", "cancels": [{"asset": 0, "cloid": cloid}]}}


def committed(status, cloid, h, oid=7, time="2026-11-19T12:00:00.100", placed_ms=1795089600100):
    ev = {"time": time, "status": status, "order": {"cloid": cloid, "oid": oid, "timestamp": placed_ms}}
    if h:
        ev["hash"] = h
    return {"events": [ev]}


IDLE = {"events": []}  # a committed line that only shows the tail was running


class CancelByCloid(unittest.TestCase):
    def join(self, mempool_rows, **kw):
        with tempfile.TemporaryDirectory() as tmp:
            m = stamped(tmp, "m", mempool_rows)
            c = stamped(tmp, "c", [(0.50, IDLE), (1.25, committed("open", "0xA", "0xp")),
                                   (1.85, committed("canceled", "0xA", "0xq"))])
            return join_mempool.join_files([m], [c], skip_first_s=0, grace_s=0, **kw)

    def test_order_then_cancel_in_the_window_join_their_own_lines(self):
        r = self.join([(1.00, order("0xA", "0xp")), (1.60, cancel_by_cloid("0xA", "0xq"))])
        self.assertEqual(r["reused_ids"], 0)
        self.assertEqual(r["matched"], 2)
        self.assertEqual(r["matched_by_cloid"], 1)
        self.assertEqual(r["matched_by_hash"], 1)
        self.assertEqual((r["min_ms"], r["max_ms"]), (250, 250))
        self.assertEqual(r["committed_first"], 0)
        self.assertEqual(r["coverage_n"], 1)

    def test_cancel_of_an_order_placed_before_the_window(self):
        r = self.join([(1.60, cancel_by_cloid("0xA", "0xq"))])
        self.assertEqual(r["matched"], 1)
        self.assertEqual(r["matched_by_hash"], 1)
        self.assertEqual(r["p50_ms"], 250)
        self.assertEqual(r["committed_first"], 0)


def join_rows(mempool_rows, committed_rows, skip_first_s=0, grace_s=0, **kw):
    with tempfile.TemporaryDirectory() as tmp:
        return join_mempool.join_files([stamped(tmp, "m", mempool_rows)], [stamped(tmp, "c", committed_rows)],
                                       skip_first_s=skip_first_s, grace_s=grace_s, **kw)


class Placement(unittest.TestCase):
    """Only the committed event that shows an order being placed times it."""

    def test_later_events_of_an_older_order_do_not_lower_coverage(self):
        r = join_rows([(1.0, order("0xN", "0xp")), (9.0, order("0xZ", "0xz"))],
                      [(0.5, IDLE), (1.25, committed("open", "0xN", "0xp")),
                       (2.0, committed("canceled", "0xOLD1", "0xq", oid=1)),
                       (3.0, committed("filled", "0xOLD2", "0xr", oid=2, placed_ms=1795089000000)),
                       (4.0, committed("triggered", "0xOLD3", "0xs", oid=3))])
        self.assertEqual((r["coverage_n"], r["coverage_share"]), (1, 1.0))

    def test_filled_or_rejected_at_its_own_placement_time_is_a_placement(self):
        r = join_rows([(1.0, order("0xF", None)), (1.0, order("0xR", None)), (9.0, order("0xZ", None))],
                      [(0.5, IDLE), (1.25, committed("filled", "0xF", None, oid=1)),
                       (1.30, committed("rejected", "0xR", None, oid=2))])
        self.assertEqual((r["matched_by_cloid"], r["min_ms"], r["max_ms"]), (2, 250, 300))
        self.assertEqual(r["coverage_n"], 2)

    def test_an_order_seen_only_by_a_later_event_has_no_lead_and_is_not_lost(self):
        r = join_rows([(1.0, order("0xA", None))],
                      [(0.5, IDLE), (60.0, committed("canceled", "0xA", None))])
        self.assertEqual((r["matched"], r["never_landed"], r["seen_not_timed"]), (0, 0, 1))

    def test_window_starts_at_the_later_of_the_two_files(self):
        r = join_rows([(0.0, order("0xX", None)), (6.0, order("0xA", None)), (80.0, order("0xB", None))],
                      [(66.0, committed("canceled", "0xA", None)), (80.25, committed("open", "0xB", None, oid=8))],
                      skip_first_s=5)
        self.assertEqual((r["skipped_start"], r["matched"], r["p50_ms"]), (2, 1, 250))

    def test_modify_that_keeps_its_cloid_is_joined(self):
        modify = {"hash": "0xm", "action": {"type": "modify", "oid": 1, "order": {"a": 0, "c": "0xA"}}}
        both = {"events": committed("canceled", "0xA", "0xm", oid=1)["events"]
                + committed("open", "0xA", "0xm", oid=2)["events"]}
        r = join_rows([(1.0, modify)], [(0.5, IDLE), (1.25, both)])
        self.assertEqual((r["reused_ids"], r["matched_by_cloid"], r["p50_ms"]), (0, 1, 250))

    def test_coverage_stops_at_the_last_mempool_stamp(self):
        r = join_rows([(1.0, order("0xA", None)), (2.0, {"action": {"type": "noop"}})],
                      [(0.5, IDLE), (1.25, committed("open", "0xA", None, oid=2)),
                       (5.0, committed("open", "0xC", None, oid=3))])
        self.assertEqual((r["coverage_n"], r["coverage_share"]), (1, 1.0))

    def test_unknown_status_is_reported_and_never_times_an_order(self):
        r = join_rows([(1.0, order("0xA", None))],
                      [(0.5, IDLE), (1.25, committed("somethingNew", "0xA", None))])
        self.assertEqual(r["committed_unknown_status"], {"somethingNew": 1})
        self.assertEqual((r["matched"], r["never_landed"], r["seen_not_timed"], r["coverage_n"]), (0, 0, 1, 0))


class Reuse(unittest.TestCase):
    """A cloid that two orders used must not pair one order with the other."""

    # both files run from 0.5 s to 120 s
    M = [(0.5, order("0xB", "0xb")), (120.0, order("0xC", "0xc"))]
    C = [(0.5, IDLE), (120.0, IDLE)]

    def test_a_cloid_in_two_transactions_is_excluded(self):
        r = join_rows([(1.0, order("0xA", "0xp")), (2.0, order("0xA", "0xq"))],
                      [(0.5, IDLE), (1.25, committed("open", "0xA", "0xp"))])
        self.assertEqual((r["reused_ids"], r["matched"], r["coverage_n"]), (1, 0, 0))

    def test_a_cloid_with_two_oids_is_excluded(self):
        r = join_rows([(1.0, order("0xA", "0xp"))],
                      [(0.5, IDLE), (1.25, committed("open", "0xA", None, oid=1)),
                       (2.0, committed("open", "0xA", None, oid=2))])
        self.assertEqual((r["reused_ids"], r["matched"], r["coverage_n"]), (1, 0, 0))

    def test_the_earliest_stamp_of_a_repeated_record_wins(self):
        r = join_rows([(1.2, order("0xA", "0xp")), (1.0, order("0xA", "0xp")), (1.1, order("0xA", "0xp"))],
                      [(0.5, IDLE), (1.25, committed("open", "0xA", "0xp"))])
        self.assertEqual((r["matched"], r["p50_ms"], r["reused_ids"]), (1, 250, 0))

    def test_the_earliest_committed_stamp_wins_whatever_the_order_of_the_rows(self):
        # hour files given as 10 9 11, and a status repeated on a later line
        for keys in (("0xA", None), (None, "0xp")):
            with self.subTest(keys=keys):
                r = join_rows([(1.0, order(keys[0], "0xp"))],
                              [(0.5, IDLE), *((t, committed("open", *keys)) for t in (1.5, 1.25, 1.75))])
                self.assertEqual((r["matched"], r["p50_ms"]), (1, 250))

    def test_an_order_is_not_joined_to_a_much_older_one(self):
        r = join_rows(self.M + [(100.0, order("0xA", "0xq"))],
                      self.C + [(2.0, committed("open", "0xA", "0xp", oid=1))], skip_first_s=5, grace_s=10)
        self.assertEqual((r["matched"], r["min_ms"], r["committed_first"]), (0, None, 0))
        self.assertEqual((r["stale_match"], r["never_landed"]), (1, 0))

    def test_the_limit_on_older_matches_can_be_set(self):
        rows = [(3.0, order("0xA", "0xp"))], [(0.5, IDLE), (1.0, committed("open", "0xA", None))]
        r = join_rows(*rows)
        self.assertEqual((r["matched"], r["p50_ms"], r["stale_match"]), (1, -2000, 0))
        r = join_rows(*rows, max_behind_s=2)
        self.assertEqual((r["matched"], r["stale_match"]), (1, 0))
        r = join_rows(*rows, max_behind_s=1.9)
        self.assertEqual((r["matched"], r["stale_match"]), (0, 1))

    def test_a_match_by_hash_is_the_same_transaction_however_old(self):
        r = join_rows([(9.0, cancel_by_cloid("0xA", "0xq"))],
                      [(0.5, IDLE), (1.0, committed("canceled", "0xA", "0xq"))])
        self.assertEqual((r["matched_by_hash"], r["p50_ms"], r["stale_match"]), (1, -8000, 0))

    def test_a_stale_cloid_falls_back_to_its_own_hash(self):
        r = join_rows([(100.0, order("0xA", "0xq"))],
                      [(0.5, IDLE), (2.0, committed("open", "0xA", "0xp")),
                       (100.25, committed("canceled", "0xA", "0xq"))])
        self.assertEqual((r["matched_by_hash"], r["p50_ms"], r["stale_match"]), (1, 250, 0))

    def test_the_oid_of_an_unknown_status_shows_the_reuse(self):
        r = join_rows(self.M + [(100.0, order("0xA", "0xq"))],
                      self.C + [(2.0, committed("open", "0xA", "0xp", oid=1)),
                                (100.25, committed("somethingNew", "0xA", "0xq", oid=2))],
                      skip_first_s=5, grace_s=10)
        self.assertEqual((r["reused_ids"], r["matched"], r["stale_match"]), (1, 0, 0))


class CommittedOnly(unittest.TestCase):
    def test_never_in_the_mempool_is_told_apart_from_later_in_the_mempool(self):
        r = join_rows([(0.5, order("0xFIRST", "0x1")), (3.0, order("0xLATER", "0x2")), (9.0, order("0xZ", "0x3"))],
                      [(0.5, IDLE), (1.0, committed("open", "0xFIRST", None, oid=1)),
                       (2.0, committed("open", "0xLATER", None, oid=2)),
                       (3.0, committed("open", "0xNEVER1", None, oid=3)),
                       (4.0, committed("open", "0xNEVER2", None, oid=4))])
        self.assertEqual((r["coverage_n"], r["coverage_share"], r["committed_only"]), (4, 0.25, 2))

    def test_a_much_later_record_with_the_same_cloid_is_another_order(self):
        r = join_rows([(0.5, order("0xB", "0x1")), (100.0, order("0xA", "0x2"))],
                      [(0.5, IDLE), (2.0, committed("open", "0xA", None))])
        self.assertEqual((r["coverage_n"], r["committed_only"]), (1, 1))

    def test_an_order_outside_the_window_is_not_counted(self):
        r = join_rows([(1.0, order("0xB", "0x1")), (2.0, order("0xC", "0x2"))],
                      [(0.5, committed("open", "0xEARLY", None, oid=1)), (5.0, committed("open", "0xLATE", None, oid=2))])
        self.assertEqual((r["coverage_n"], r["committed_only"]), (0, 0))


class Malformed(unittest.TestCase):
    """One odd record is counted; the rest is still joined."""

    GOOD = (1.0, order("0xA", "0xp")), (1.25, committed("open", "0xA", "0xp"))

    def check(self, mempool=(), events=(), bad=1):
        r = join_rows([self.GOOD[0], *((1.1, m) for m in mempool)],
                      [(0.5, IDLE), self.GOOD[1], *((1.3, {"events": [e, IDLE_EVENT]}) for e in events)])
        self.assertEqual((r["matched"], r["p50_ms"], r["bad_rows"]), (1, 250, bad))
        return r

    def test_a_mempool_hash_or_cloid_that_is_not_text(self):
        for v in ({"a": 1}, ["x"], 7):
            with self.subTest(v=v):
                self.check(mempool=[{"hash": v, "action": {"type": "cancel"}}])
                self.check(mempool=[order(v, "0xz")])

    def test_a_committed_event_with_a_key_that_is_not_text(self):
        for v in ({"a": 1}, ["x"]):
            with self.subTest(v=v):
                self.check(events=[committed("open", v, None)["events"][0]])
                self.check(events=[committed("open", "0xB", v)["events"][0]])
                self.check(events=[committed("open", "0xB", None, oid=v)["events"][0]])
        self.check(events=["not an object"])

    def test_the_other_events_of_the_line_are_kept(self):
        r = self.check(events=[committed("open", ["x"], None)["events"][0]])
        self.assertEqual(r["committed_unknown_status"], {"kept": 1})

    def test_an_impossible_event_time_is_not_a_placement(self):
        for t in ("2026-13-19T12:00:00.100", "2026-02-31T12:00:00.100", "\ud800"):
            with self.subTest(t=t):
                self.check(events=[committed("filled", "0xB", None, time=t)["events"][0]], bad=0)

    def test_a_stamp_that_is_no_stamp(self):
        for stamp in (b"9" * 5000, b"-1", b"1.5", b""):
            with self.subTest(stamp=stamp[:5]), tempfile.TemporaryDirectory() as tmp:
                m = stamped(tmp, "m", [self.GOOD[0]])
                with open(m, "ab") as f:
                    f.write(stamp + b"\t0\t{}\n")
                r = join_mempool.join_files([m], [stamped(tmp, "c", [(0.5, IDLE), self.GOOD[1]])], 0, 0)
                self.assertEqual((r["matched"], r["bad_rows"]), (1, 1))

    def test_very_deep_nesting(self):
        deep = b"[" * 200_000
        self.assertIsNone(join_mempool.mempool_keys(deep))
        self.assertIsNone(join_mempool.committed_events(deep))


IDLE_EVENT = {"status": "kept", "order": {}}


class Report(unittest.TestCase):
    def cli(self, committed_rows, *args):
        with tempfile.TemporaryDirectory() as tmp:
            return subprocess.run(
                [sys.executable, os.path.join(os.path.dirname(HERE), "join_mempool.py"),
                 "--mempool", stamped(tmp, "m", [(1.0, order("0xA", "0xp"))]),
                 "--committed", stamped(tmp, "c", committed_rows), "--skip-first-s", "0", *args],
                check=True, capture_output=True, text=True)

    def test_an_unknown_status_is_announced(self):
        rows = [(1.25, committed("somethingNew", "0xA", None)), (1.3, committed("somethingNew", "0xB", None, oid=8)),
                (1.4, committed("other", "0xC", None, oid=9))]
        for args in ((), ("--json",)):
            r = self.cli(rows, *args)
            self.assertIn("3 committed events", r.stderr)
            self.assertIn("somethingNew", r.stderr)
            self.assertIn("somethingNew", r.stdout)

    def test_known_statuses_are_quiet_and_every_number_is_printed(self):
        r = self.cli([(1.25, committed("open", "0xA", None))])
        self.assertEqual(r.stderr, "")
        printed = {ln.split()[0] for ln in r.stdout.splitlines()[1:]}
        self.assertEqual(printed, set(run()))


class NotLost(unittest.TestCase):
    """A record that cannot be joined is not an order that never landed."""

    def test_cancel_without_a_hash_is_unkeyed(self):
        cancel = {"action": {"type": "cancel"}, "signature": {"r": "0x1", "s": "0x2", "v": 27}}
        r = join_rows([(1.0, cancel)], [(0.5, IDLE), (1.25, committed("canceled", None, "0xq"))])
        self.assertEqual((r["unkeyed_records"], r["never_landed"]), (1, 0))

    def test_hash_with_no_committed_event_is_not_never_landed(self):
        leverage = {"hash": "0x9", "action": {"type": "updateLeverage"}}
        r = join_rows([(1.0, leverage), (1.0, order("0xA", "0xp"))], [(0.5, IDLE), (2.0, IDLE)])
        self.assertEqual((r["hash_unmatched"], r["never_landed"], r["never_landed_share"]), (1, 1, 1.0))


class Extract(unittest.TestCase):
    def test_cancel_by_cloid_yields_no_cloid(self):
        self.assertEqual(join_mempool.mempool_keys(json.dumps(cancel_by_cloid("0xA", "0xq")).encode()),
                         ([], "0xq", "0xq"))

    def test_modify_and_batch_modify_orders_carry_cloids(self):
        mod = {"hash": "0x1", "action": {"type": "modify", "oid": 5, "order": {"a": 0, "c": "0xM"}}}
        batch = {"hash": "0x2", "action": {"type": "batchModify",
                                           "modifies": [{"oid": 1, "order": {"c": "0xB1"}},
                                                        {"oid": 2, "order": {"c": "0xB2"}}]}}
        self.assertEqual(join_mempool.mempool_keys(json.dumps(mod).encode()), (["0xM"], "0x1", "0x1"))
        self.assertEqual(join_mempool.mempool_keys(json.dumps(batch).encode()), (["0xB1", "0xB2"], "0x2", "0x2"))

    def test_other_actions_yield_no_cloid(self):
        rec = {"hash": "0x3", "action": {"type": "updateLeverage", "c": "0xZ", "cloid": "0xY"}}
        self.assertEqual(join_mempool.mempool_keys(json.dumps(rec).encode()), ([], "0x3", "0x3"))


class Unrecognised(unittest.TestCase):
    def test_committed_lines_without_events_are_counted_not_never_landed(self):
        with tempfile.TemporaryDirectory() as tmp:
            m = stamped(tmp, "m", [(1.00, order("0xA", "0xp"))])
            c = stamped(tmp, "c", [(0.50, {"no_events": 1}), (1.30, {"other": 2})])
            r = join_mempool.join_files([m], [c], skip_first_s=0, grace_s=0)
        self.assertEqual(r["committed_unrecognised"], 2)
        self.assertEqual(r["matched"], 0)
        self.assertIsNone(r["never_landed"])
        self.assertIsNone(r["never_landed_share"])


class ExtractBasics(unittest.TestCase):
    def test_cloids_and_hash_from_mempool_record(self):
        line = (b'{"hash":"0xaa","action":{"type":"order","orders":[{"c":"0x01"},{"c":"0x02"},{"a":1}]}}')
        self.assertEqual(join_mempool.mempool_keys(line), (["0x01", "0x02"], "0xaa", "0xaa"))

    def test_signature_identifies_a_record_but_is_not_a_hash(self):
        line = b'{"action":{"type":"cancel"},"signature":{"r":"0x1","s":"0x2","v":27}}'
        self.assertEqual(join_mempool.mempool_keys(line), ([], None, "sig:0x1:0x2:27"))

    def test_bad_line_is_none(self):
        self.assertIsNone(join_mempool.mempool_keys(b"{torn"))


if __name__ == "__main__":
    unittest.main()
