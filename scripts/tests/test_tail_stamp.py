import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "tail_stamp.py")
sys.path.insert(0, os.path.dirname(HERE))
import tail_stamp  # noqa: E402


def parse(out_bytes):
    rows = []
    for ln in out_bytes.split(b"\n"):
        if ln:
            mono, wall, line = ln.split(b"\t", 2)
            rows.append((int(mono), int(wall), line))
    return rows


class Splitter(unittest.TestCase):
    def test_whole_lines_get_the_chunk_stamp(self):
        s = tail_stamp.LineStamper(max_line_bytes=100)
        out = s.feed(b'{"a":1}\n{"b":2}\n', 10, 20)
        self.assertEqual(out, b'10\t20\t{"a":1}\n10\t20\t{"b":2}\n')

    def test_split_line_takes_the_stamp_of_the_read_with_its_newline(self):
        s = tail_stamp.LineStamper(max_line_bytes=100)
        self.assertEqual(s.feed(b'{"a":1}\n{"b"', 10, 20), b'10\t20\t{"a":1}\n')
        self.assertEqual(s.feed(b':2}\n', 11, 21), b'11\t21\t{"b":2}\n')

    def test_empty_lines_skipped_and_garbage_passes_through_unparsed(self):
        s = tail_stamp.LineStamper(max_line_bytes=100)
        self.assertEqual(s.feed(b'\n{torn json\n\n', 1, 2), b'1\t2\t{torn json\n')

    def test_oversized_line_dropped_and_counted(self):
        s = tail_stamp.LineStamper(max_line_bytes=8)
        self.assertEqual(s.feed(b'0123456789ABC', 1, 2), b'')
        self.assertEqual(s.feed(b'DEF\nok\n', 3, 4), b'3\t4\tok\n')
        self.assertEqual(s.oversized, 1)

    def test_no_json_module_in_the_hot_path(self):
        with open(SCRIPT) as f:
            self.assertNotIn("import json", f.read())


class Natural(unittest.TestCase):
    def test_hour_10_is_newer_than_9(self):
        names = ["20261219/9", "20261219/10", "20261218/23"]
        self.assertEqual(max(names, key=tail_stamp.natural_key), "20261219/10")


    def make_tree(self, d, files):
        for rel in files:
            full = os.path.join(d, rel)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            open(full, "wb").close()

    def test_a_stray_name_at_the_root_is_not_followed(self):
        with tempfile.TemporaryDirectory() as d:
            self.make_tree(d, ["20261219/9", "20261219/10", "README"])
            self.assertEqual(tail_stamp.newest_file(d), os.path.join(d, "20261219", "10"))

    def test_a_stray_name_beside_the_hour_files_is_not_followed(self):
        with tempfile.TemporaryDirectory() as d:
            self.make_tree(d, ["20261219/9", "20261219/10", "20261219/latest"])
            self.assertEqual(tail_stamp.newest_file(d), os.path.join(d, "20261219", "10"))

    def test_a_stray_directory_is_not_followed_and_is_reported(self):
        with tempfile.TemporaryDirectory() as d:
            self.make_tree(d, ["20261219/10", "old/30", "20261219/copy/40"])
            skipped = set()
            self.assertEqual(tail_stamp.newest_file(d, skipped), os.path.join(d, "20261219", "10"))
            self.assertEqual(skipped, {os.path.join(d, "old"), os.path.join(d, "20261219", "copy")})

    def test_skipped_names_are_collected_for_the_stats(self):
        with tempfile.TemporaryDirectory() as d:
            self.make_tree(d, ["20261219/10", "20261219/latest", "README", ".hidden"])
            skipped = set()
            tail_stamp.newest_file(d, skipped)
            self.assertEqual(skipped, {os.path.join(d, "20261219", "latest"), os.path.join(d, "README")})

    def test_a_dir_with_no_numeric_file_yields_nothing(self):
        with tempfile.TemporaryDirectory() as d:
            self.make_tree(d, ["README"])
            self.assertIsNone(tail_stamp.newest_file(d))

    def test_newest_file_ignores_dotfiles_and_tmp(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "20261219"))
            for name in ("9", "10", "11.tmp", ".DS_Store"):
                open(os.path.join(d, "20261219", name), "wb").close()
            open(os.path.join(d, ".hidden"), "wb").close()
            self.assertEqual(tail_stamp.newest_file(d), os.path.join(d, "20261219", "10"))


class CarryReset(unittest.TestCase):
    def test_reset_drops_the_partial_line(self):
        s = tail_stamp.LineStamper(max_line_bytes=100)
        self.assertEqual(s.feed(b'{"tail-of-old"', 1, 2), b"")
        s.reset()
        self.assertEqual(s.feed(b'{"first-of-new"}\n', 3, 4), b'3\t4\t{"first-of-new"}\n')
        self.assertEqual(s.torn, 1)

    def test_reset_with_nothing_pending_counts_nothing(self):
        s = tail_stamp.LineStamper(max_line_bytes=100)
        s.feed(b'{"a":1}\n', 1, 2)
        s.reset()
        self.assertEqual(s.torn, 0)

    def test_truncation_does_not_glue_lines(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "f")
            out = os.path.join(d, "o")
            with open(src, "wb") as f:
                f.write(b'{"old":1}\n{"partial"')

            def writer():
                time.sleep(0.4)
                with open(src, "wb") as f:
                    f.write(b'{"new":1}\n')

            t = threading.Thread(target=writer)
            t.start()
            tail_stamp.run(file=src, dir=None, out=out, from_start=True, duration_s=1.2,
                           poll_us=500, rescan_ms=100, max_line_bytes=1000, flush_ms=50)
            t.join()
            with open(out, "rb") as f:
                got = [r[2] for r in parse(f.read())]
            self.assertEqual(got, [b'{"old":1}', b'{"new":1}'])


class OutGuard(unittest.TestCase):
    def run_cli(self, *args):
        return subprocess.run([sys.executable, SCRIPT, *args, "--duration-s", "0.2"],
                              capture_output=True, text=True, timeout=30)

    def test_refuses_out_equal_to_file(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "f")
            with open(src, "wb") as f:
                f.write(b'{"x":1}\n')
            r = self.run_cli("--file", src, "--out", src, "--from-start")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("--out", r.stderr)
            with open(src, "rb") as f:
                self.assertEqual(f.read(), b'{"x":1}\n')

    def test_refuses_out_under_dir(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "in", "sub"))
            out = os.path.join(d, "in", "sub", "out.tsv")
            r = self.run_cli("--dir", os.path.join(d, "in"), "--out", out)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("--out", r.stderr)
            self.assertFalse(os.path.exists(out))

    def test_refuses_out_that_is_the_same_file_by_another_name(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "f")
            link = os.path.join(d, "other")
            with open(src, "wb") as f:
                f.write(b'{"x":1}\n')
            os.link(src, link)
            r = self.run_cli("--file", src, "--out", link, "--from-start")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("same file", r.stderr)

    def test_refuses_out_that_is_a_symlink_to_the_input(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "f")
            link = os.path.join(d, "sym")
            with open(src, "wb") as f:
                f.write(b'{"x":1}\n')
            os.symlink(src, link)
            r = self.run_cli("--file", src, "--out", link, "--from-start")
            self.assertNotEqual(r.returncode, 0)

    def test_refuses_out_outside_dir_that_is_a_hard_link_into_it(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "in"))
            inner = os.path.join(d, "in", "10")
            link = os.path.join(d, "elsewhere.tsv")
            with open(inner, "wb") as f:
                f.write(b'{"x":1}\n')
            os.link(inner, link)
            r = self.run_cli("--dir", os.path.join(d, "in"), "--out", link, "--from-start")
            self.assertEqual(r.returncode, 2)
            self.assertIn("same file", r.stderr)
            with open(inner, "rb") as f:
                self.assertEqual(f.read(), b'{"x":1}\n')

    def test_refuses_file_and_out_that_are_the_same_missing_path(self):
        with tempfile.TemporaryDirectory() as d:
            x = os.path.join(d, "not-yet")
            r = self.run_cli("--file", x, "--out", x)
            self.assertEqual(r.returncode, 2)
            self.assertIn("same path", r.stderr)
            self.assertFalse(os.path.exists(x))

    def test_refuses_out_whose_parent_is_the_dir_by_another_spelling(self):
        # case-insensitive filesystems and bind mounts: same directory, other text
        with tempfile.TemporaryDirectory() as d:
            real = os.path.join(d, "in")
            os.makedirs(real)
            other = os.path.join(d, "IN")
            if not os.path.exists(other):
                self.skipTest("case-sensitive filesystem")
            out = os.path.join(other, "o.tsv")
            self.assertIn("--out", tail_stamp.check_out(None, real, out))

    def test_refuses_out_whose_parent_is_samefile_as_the_dir(self):
        with tempfile.TemporaryDirectory() as d:
            real = os.path.join(d, "in")
            alias = os.path.join(d, "alias")
            os.makedirs(real)
            os.makedirs(alias)
            real_samefile = os.path.samefile

            def fake(a, b):
                pair = {os.path.realpath(a), os.path.realpath(b)}
                if pair == {os.path.realpath(alias), os.path.realpath(real)}:
                    return True
                return real_samefile(a, b)

            with mock.patch("os.path.samefile", side_effect=fake):
                self.assertIn("--out", tail_stamp.check_out(None, real, os.path.join(alias, "o.tsv")))

    def test_dangling_symlink_under_dir_does_not_crash_the_check(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "in"))
            os.symlink(os.path.join(d, "nowhere"), os.path.join(d, "in", "dangling"))
            out = os.path.join(d, "o.tsv")
            open(out, "wb").close()
            self.assertIsNone(tail_stamp.check_out(None, os.path.join(d, "in"), out))

    def test_allows_a_separate_out(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "f")
            with open(src, "wb") as f:
                f.write(b'{"x":1}\n')
            out = os.path.join(d, "o")
            r = self.run_cli("--file", src, "--out", out, "--from-start")
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(out, "rb") as f:
                self.assertEqual([x[2] for x in parse(f.read())], [b'{"x":1}'])


class Follow(unittest.TestCase):
    def run_tail(self, args, writer, duration="1.5", poll_us="200"):
        with tempfile.TemporaryDirectory() as d:
            out = os.path.join(d, "out.tsv")
            t = threading.Thread(target=writer, args=(d,))
            p = subprocess.Popen([sys.executable, SCRIPT, *args(d), "--out", out, "--duration-s", duration,
                                  "--poll-us", poll_us], stderr=subprocess.PIPE)
            time.sleep(0.4)
            t.start()
            _, err = p.communicate(timeout=30)
            t.join()
            self.assertEqual(p.returncode, 0, err)
            with open(out, "rb") as f:
                return parse(f.read()), err

    def test_follows_a_single_file_from_its_end(self):
        def writer(d):
            with open(os.path.join(d, "f"), "ab") as f:
                for i in range(3):
                    f.write(b'{"n":%d}\n' % i)
                    f.flush()
                    time.sleep(0.05)

        def args(d):
            with open(os.path.join(d, "f"), "wb") as f:
                f.write(b'{"old":1}\n')
            return ["--file", os.path.join(d, "f")]

        rows, _ = self.run_tail(args, writer)
        self.assertEqual([r[2] for r in rows], [b'{"n":0}', b'{"n":1}', b'{"n":2}'])
        monos = [r[0] for r in rows]
        self.assertEqual(monos, sorted(monos))
        self.assertTrue(all(r[1] > 1_500_000_000_000_000_000 for r in rows))

    def test_from_start_reads_existing_content(self):
        def args(d):
            with open(os.path.join(d, "f"), "wb") as f:
                f.write(b'{"old":1}\n')
            return ["--file", os.path.join(d, "f"), "--from-start"]

        rows, _ = self.run_tail(args, lambda d: None, duration="0.8")
        self.assertEqual([r[2] for r in rows], [b'{"old":1}'])

    def test_directory_switches_to_the_newest_file_and_drains_the_old(self):
        def args(d):
            os.makedirs(os.path.join(d, "in", "20261219"))
            open(os.path.join(d, "in", "20261219", "9"), "wb").close()
            return ["--dir", os.path.join(d, "in"), "--rescan-ms", "50"]

        def writer(d):
            base = os.path.join(d, "in", "20261219")
            with open(os.path.join(base, "9"), "ab") as f:
                f.write(b'{"h":9,"i":0}\n')
            with open(os.path.join(base, "10"), "wb") as f:
                f.write(b'{"h":10,"i":0}\n')
            time.sleep(0.3)
            with open(os.path.join(base, "10"), "ab") as f:
                f.write(b'{"h":10,"i":1}\n')

        # A long poll keeps the main loop from reading file 9 before the
        # switch, so the drain at the switch is the only read that can see it.
        rows, _ = self.run_tail(args, writer, duration="2", poll_us="300000")
        got = [r[2] for r in rows]
        self.assertEqual(got.count(b'{"h":9,"i":0}'), 1)
        self.assertIn(b'{"h":10,"i":0}', got)
        self.assertIn(b'{"h":10,"i":1}', got)
        self.assertEqual(got.count(b'{"h":10,"i":1}'), 1)

    def test_partial_last_line_of_the_old_file_is_not_glued_to_the_new_file(self):
        def args(d):
            os.makedirs(os.path.join(d, "in", "20261219"))
            open(os.path.join(d, "in", "20261219", "9"), "wb").close()
            return ["--dir", os.path.join(d, "in"), "--rescan-ms", "50"]

        def writer(d):
            base = os.path.join(d, "in", "20261219")
            with open(os.path.join(base, "9"), "ab") as f:
                f.write(b'{"h":9,"i":0}\n{"h":9,"par')
            time.sleep(0.2)
            with open(os.path.join(base, "10"), "wb") as f:
                f.write(b'{"h":10,"i":0}\n')

        rows, err = self.run_tail(args, writer, duration="2", poll_us="1000")
        self.assertEqual([r[2] for r in rows], [b'{"h":9,"i":0}', b'{"h":10,"i":0}'])
        self.assertIn(b"'torn_lines': 1", err)

    def test_stray_names_are_counted_in_the_stats(self):
        def args(d):
            os.makedirs(os.path.join(d, "in"))
            with open(os.path.join(d, "in", "README"), "wb") as f:
                f.write(b"notes\n")
            with open(os.path.join(d, "in", "10"), "wb") as f:
                f.write(b'{"h":10}\n')
            return ["--dir", os.path.join(d, "in"), "--from-start"]

        rows, err = self.run_tail(args, lambda d: None, duration="0.8")
        self.assertEqual([r[2] for r in rows], [b'{"h":10}'])
        self.assertIn(b"'skipped_names': 1", err)

    def test_file_created_after_start_is_read_from_byte_zero(self):
        def args(d):
            os.makedirs(os.path.join(d, "in"))
            return ["--dir", os.path.join(d, "in"), "--rescan-ms", "50"]

        def writer(d):
            with open(os.path.join(d, "in", "20261219"), "wb") as f:
                f.write(b'{"first":1}\n')

        rows, _ = self.run_tail(args, writer, duration="1.5")
        self.assertEqual([r[2] for r in rows], [b'{"first":1}'])

    def test_never_calls_fsync(self):
        with mock.patch("os.fsync", side_effect=AssertionError("fsync")), \
             mock.patch("os.fdatasync", side_effect=AssertionError("fdatasync"), create=True):
            with tempfile.TemporaryDirectory() as d:
                src = os.path.join(d, "f")
                with open(src, "wb") as f:
                    f.write(b'{"x":1}\n')
                out = os.path.join(d, "o")
                tail_stamp.run(file=src, dir=None, out=out, from_start=True, duration_s=0.2,
                               poll_us=100, rescan_ms=100, max_line_bytes=1000, flush_ms=50)
                with open(out, "rb") as f:
                    self.assertEqual(len(parse(f.read())), 1)


if __name__ == "__main__":
    unittest.main()
