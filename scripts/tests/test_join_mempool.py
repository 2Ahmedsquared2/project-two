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
        self.assertEqual(r["never_landed_share"], 0.25)
        self.assertEqual(r["committed_first"], 1)
        self.assertEqual(r["committed_first_share"], 0.1667)
        self.assertEqual([r[k] for k in ("p10_ms", "p50_ms", "p90_ms", "p99_ms")], [-10, 250, 500, 500])
        # of the 6 committed ids with a cloid (c1 c2 c5 c6 c8 c9), 4 were in the mempool first
        self.assertEqual(r["coverage_n"], 6)
        self.assertEqual(r["coverage_share"], 0.6667)

    def test_grace_leaves_late_unmatched_unresolved(self):
        # last committed stamp is 1.99 s; with 0.5 s grace c10 (1.9 s) is too new to call lost
        r = run(skip_first_s=0, grace_s=0.5)
        self.assertEqual(r["unresolved_at_end"], 1)
        self.assertEqual(r["items"], 7)
        self.assertEqual(r["never_landed"], 1)
        self.assertEqual(r["never_landed_share"], 0.1429)

    def test_skip_first_seconds(self):
        # first mempool stamp is 1.0 s; skipping 0.15 s drops c1 (1.0) and c2 (1.1)
        r = run(skip_first_s=0.15, grace_s=0)
        self.assertEqual(r["skipped_start"], 2)
        self.assertEqual(r["matched"], 4)
        self.assertEqual(r["never_landed"], 2)
        self.assertEqual(r["never_landed_share"], 0.3333)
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


def committed(status, cloid, h):
    return {"events": [{"hash": h, "status": status, "order": {"cloid": cloid, "oid": 7}}]}


class CancelByCloid(unittest.TestCase):
    def join(self, mempool_rows, **kw):
        with tempfile.TemporaryDirectory() as tmp:
            m = stamped(tmp, "m", mempool_rows)
            c = stamped(tmp, "c", [(1.25, committed("open", "0xA", "0xp")),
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


class Extract(unittest.TestCase):
    def test_cancel_by_cloid_yields_no_cloid(self):
        self.assertEqual(join_mempool.mempool_keys(json.dumps(cancel_by_cloid("0xA", "0xq")).encode()),
                         ([], "0xq"))

    def test_modify_and_batch_modify_orders_carry_cloids(self):
        mod = {"hash": "0x1", "action": {"type": "modify", "oid": 5, "order": {"a": 0, "c": "0xM"}}}
        batch = {"hash": "0x2", "action": {"type": "batchModify",
                                           "modifies": [{"oid": 1, "order": {"c": "0xB1"}},
                                                        {"oid": 2, "order": {"c": "0xB2"}}]}}
        self.assertEqual(join_mempool.mempool_keys(json.dumps(mod).encode()), (["0xM"], "0x1"))
        self.assertEqual(join_mempool.mempool_keys(json.dumps(batch).encode()), (["0xB1", "0xB2"], "0x2"))

    def test_other_actions_yield_no_cloid(self):
        rec = {"hash": "0x3", "action": {"type": "updateLeverage", "c": "0xZ", "cloid": "0xY"}}
        self.assertEqual(join_mempool.mempool_keys(json.dumps(rec).encode()), ([], "0x3"))


class Unrecognised(unittest.TestCase):
    def test_committed_lines_without_events_are_counted_not_never_landed(self):
        with tempfile.TemporaryDirectory() as tmp:
            m = stamped(tmp, "m", [(1.00, order("0xA", "0xp"))])
            c = stamped(tmp, "c", [(1.25, {"no_events": 1}), (1.30, {"other": 2})])
            r = join_mempool.join_files([m], [c], skip_first_s=0, grace_s=0)
        self.assertEqual(r["committed_unrecognised"], 2)
        self.assertEqual(r["matched"], 0)


class ExtractBasics(unittest.TestCase):
    def test_cloids_and_hash_from_mempool_record(self):
        line = (b'{"hash":"0xaa","action":{"type":"order","orders":[{"c":"0x01"},{"c":"0x02"},{"a":1}]}}')
        self.assertEqual(join_mempool.mempool_keys(line), (["0x01", "0x02"], "0xaa"))

    def test_signature_stands_in_for_a_missing_hash(self):
        line = b'{"action":{"type":"cancel"},"signature":{"r":"0x1","s":"0x2","v":27}}'
        cloids, h = join_mempool.mempool_keys(line)
        self.assertEqual(cloids, [])
        self.assertEqual(h, "sig:0x1:0x2:27")

    def test_bad_line_is_none(self):
        self.assertIsNone(join_mempool.mempool_keys(b"{torn"))


if __name__ == "__main__":
    unittest.main()
