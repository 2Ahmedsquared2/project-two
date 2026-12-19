import json
import os
import subprocess
import sys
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


class Extract(unittest.TestCase):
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
