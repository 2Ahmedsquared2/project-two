import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import local_lag  # noqa: E402

SAMPLE = os.path.join(HERE, "fixtures", "node_order_statuses.sample")


class ParseTime(unittest.TestCase):
    def test_millis_and_nanos(self):
        a = local_lag.parse_iso_ns(b"2026-11-19T12:00:00.100")
        b = local_lag.parse_iso_ns(b"2026-11-19T12:00:00.100000000")
        self.assertEqual(a, b)
        self.assertEqual(local_lag.parse_iso_ns(b"2026-11-19T12:00:01.000") - a, 900_000_000)

    def test_no_fraction_and_garbage(self):
        self.assertEqual(
            local_lag.parse_iso_ns(b"2026-11-19T12:00:01") - local_lag.parse_iso_ns(b"2026-11-19T12:00:00"),
            1_000_000_000,
        )
        self.assertIsNone(local_lag.parse_iso_ns(b"yesterday"))

    def test_an_impossible_date_is_none(self):
        for text in (b"2026-13-19T12:00:00", b"2026-02-31T12:00:00", b"2026-11-19T25:00:00", b"0000-01-01T00:00:00"):
            self.assertIsNone(local_lag.parse_iso_ns(text), text)


class Percentile(unittest.TestCase):
    def test_nearest_rank(self):
        v = [10, 10, 29, 50, 60, 100]
        self.assertEqual(local_lag.nearest_rank(v, 50), 29)
        self.assertEqual(local_lag.nearest_rank(v, 90), 100)
        self.assertEqual(local_lag.nearest_rank(v, 10), 10)


class Report(unittest.TestCase):
    def test_sample_numbers(self):
        with open(SAMPLE, "rb") as f:
            r = local_lag.summarize(f)
        # six distinct blocks; block 5 appears twice (first line wins); one bad line
        self.assertEqual(r["blocks"], 6)
        self.assertEqual(r["duplicate_blocks"], 1)
        self.assertEqual(r["bad_lines"], 1)
        ms = lambda k: r[k] / 1e6  # noqa: E731
        self.assertEqual((ms("min_ns"), ms("p50_ns"), ms("p90_ns"), ms("p99_ns"), ms("max_ns")),
                         (10, 29, 100, 100, 100))
        b = {x["bucket_utc"]: x for x in r["buckets"]}
        self.assertEqual(sorted(b), ["2026-11-19T12:00", "2026-11-19T12:10"])
        self.assertEqual((b["2026-11-19T12:00"]["n"], b["2026-11-19T12:00"]["p50_ns"], b["2026-11-19T12:00"]["max_ns"]),
                         (4, 29_000_000, 100_000_000))
        self.assertEqual((b["2026-11-19T12:10"]["n"], b["2026-11-19T12:10"]["p50_ns"], b["2026-11-19T12:10"]["max_ns"]),
                         (2, 10_000_000, 50_000_000))

    def test_a_line_with_an_impossible_date_is_bad_and_the_rest_is_kept(self):
        line = b'{"local_time":"2026-%s-19T12:00:00.129","block_time":"2026-11-19T12:00:00.100","block_number":%d}\n'
        r = local_lag.summarize([line % (b"13", 1), line % (b"11", 2)])
        self.assertEqual((r["bad_lines"], r["blocks"], r["p50_ns"]), (1, 1, 29_000_000))

    def test_a_block_number_that_is_too_long_is_a_bad_line(self):
        line = b'{"local_time":"2026-11-19T12:00:00.129","block_time":"2026-11-19T12:00:00.100","block_number":%s}\n'
        r = local_lag.summarize([line % (b"9" * 5000), line % (b"9" * 25), line % b"1"])
        self.assertEqual((r["bad_lines"], r["blocks"]), (2, 1))

    def test_empty_input(self):
        import io
        r = local_lag.summarize(io.BytesIO(b""))
        self.assertEqual(r["blocks"], 0)
        self.assertIsNone(r["p50_ns"])


if __name__ == "__main__":
    unittest.main()
