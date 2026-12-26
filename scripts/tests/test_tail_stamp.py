import ast
import contextlib
import io
import os
import signal
import subprocess
import sys
import tempfile
import time
import types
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


def read(path):
    with open(path, "rb") as f:
        return f.read()


def append(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "ab") as f:
        f.write(data)


def drive(args, steps=(), free=1 << 60):
    """Run main() in this process with no real waiting.

    Every idle sleep of the tail runs the next step instead, so all that a step
    wrote has been handled before the one after it; when they are used up the tail gets a
    SIGTERM. Returns (exit code, stats or None, stderr)."""
    left = list(steps)

    def sleep(_seconds):
        if left:
            left.pop(0)()
        else:
            signal.raise_signal(signal.SIGTERM)

    err = io.StringIO()
    old = [(s, signal.getsignal(s)) for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)]

    def disk(where):
        os.fstat(where) if isinstance(where, int) else os.stat(where)  # raises as the real one does
        return types.SimpleNamespace(free=free() if callable(free) else free)

    try:
        with mock.patch("time.sleep", sleep), mock.patch("shutil.disk_usage", disk), \
             contextlib.redirect_stderr(err):
            code = tail_stamp.main([*args, "--rescan-ms", "0", "--poll-us", "1"])
    finally:
        for s, handler in old:
            signal.signal(s, handler)
    if left:
        raise AssertionError("the tail stopped with %d steps left: %s" % (len(left), err.getvalue()))
    err = err.getvalue()
    return code, ast.literal_eval(err[err.rindex("{"):]) if "{" in err else None, err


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
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b'{"old":1}\n{"partial"')

            def truncate():
                with open(src, "wb") as f:
                    f.write(b'{"new":1}\n')

            _, stats, _ = drive(["--file", src, "--out", out, "--from-start"], [truncate])
            self.assertEqual([r[2] for r in parse(read(out))], [b'{"old":1}', b'{"new":1}'])
            self.assertEqual((stats["truncations"], stats["torn_lines"]), (1, 1))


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
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b'{"x":1}\n')
            code, _, err = drive(["--file", src, "--out", out, "--from-start"])
            self.assertEqual(code, 0, err)
            self.assertEqual([x[2] for x in parse(read(out))], [b'{"x":1}'])

    def test_stops_when_the_file_to_follow_turns_out_to_be_its_own_output(self):
        # the link is there before --out is, so the check at start cannot see it
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "in"), os.path.join(d, "o")
            append(os.path.join(src, "10"), b"node\n")
            os.symlink(out, os.path.join(src, "11"))
            code, stats, err = drive(["--dir", src, "--out", out, "--from-start"])
            self.assertEqual(code, 2)
            self.assertIn(os.path.join(src, "11"), err)
            self.assertEqual(stats["files"], 0)

    def test_a_link_to_the_output_made_during_the_run_stops_it_and_loses_nothing(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "in"), os.path.join(d, "o")
            append(os.path.join(src, "10"), b"node\n")

            def link():
                append(os.path.join(src, "10"), b"last\n")
                os.link(out, os.path.join(src, "11"))

            code, stats, _ = drive(["--dir", src, "--out", out, "--from-start"], [link])
            self.assertEqual((code, stats["files"]), (2, 1))
            self.assertEqual([r[2] for r in parse(read(out))], [b"node", b"last"])


class DirGuard(unittest.TestCase):
    """A --dir that cannot give a file is refused, or waited for out loud."""

    def refused(self, dir, *names):
        with tempfile.TemporaryDirectory() as o:
            out = os.path.join(o, "o")
            code, stats, err = drive(["--dir", dir, "--out", out, "--from-start"])
            self.assertEqual((code, stats), (2, None), err)
            for name in names:
                self.assertIn(name, err)
            self.assertFalse(os.path.exists(out))

    def test_refuses_a_dir_one_level_above_hourly_and_names_it(self):
        with tempfile.TemporaryDirectory() as d:
            append(os.path.join(d, "hourly", "20261219", "10"), b"x\n")
            self.refused(d, os.path.join(d, "hourly"))

    def test_refuses_a_dir_that_holds_only_a_stray_file(self):
        with tempfile.TemporaryDirectory() as d:
            append(os.path.join(d, "README"), b"x\n")
            self.refused(d, os.path.join(d, "README"))

    def test_refuses_a_dir_that_is_a_file(self):
        with tempfile.TemporaryDirectory() as d:
            append(os.path.join(d, "20261219"), b"x\n")
            self.refused(os.path.join(d, "20261219"), "20261219")

    def test_a_stray_name_beside_a_date_that_is_still_empty_is_waited_for(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "in"), os.path.join(d, "o")
            append(os.path.join(src, "README"), b"notes\n")
            os.makedirs(os.path.join(src, "20261219"))
            code, _, err = drive(["--dir", src, "--out", out],
                                 [lambda: append(os.path.join(src, "20261219", "10"), b"x\n")])
            self.assertEqual(code, 0, err)
            self.assertIn(os.path.join(src, "README"), err)
            self.assertEqual([r[2] for r in parse(read(out))], [b"x"])

    def test_a_dir_that_never_appears_exits_non_zero(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "missing")
            code, stats, err = drive(["--dir", src, "--out", os.path.join(d, "o")])
            self.assertEqual((code, stats["files"]), (1, 0))
            self.assertIn("waiting", err)
            self.assertIn(src, err)

    def test_an_empty_dir_and_a_missing_file_exit_non_zero(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "in"))
            for args in (["--dir", os.path.join(d, "in")], ["--file", os.path.join(d, "f")]):
                code, stats, err = drive([*args, "--out", os.path.join(d, "o")])
                self.assertEqual((code, stats["files"]), (1, 0))
                self.assertIn("waiting", err)

    def test_the_warning_is_repeated_until_a_file_is_open(self):
        def nothing():
            pass

        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            args = ["--dir", src, "--out", os.path.join(d, "o")]
            with mock.patch.object(tail_stamp, "WARN_S", 0, create=True):
                _, _, err = drive(args, [nothing, nothing, lambda: append(os.path.join(src, "10"), b"x\n"),
                                         nothing, nothing])
            # looks 1 to 3 find nothing; from the fourth on a file is open
            self.assertEqual(err.count("waiting"), 3)
            with mock.patch.object(tail_stamp, "WARN_S", 1e9, create=True):
                _, _, err = drive(["--dir", src + "2", "--out", os.path.join(d, "o2")], [nothing, nothing])
            self.assertEqual(err.count("waiting"), 1)

    def test_a_dir_that_appears_late_is_followed_from_byte_zero(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "mempool_txs"), os.path.join(d, "o")
            name = os.path.join(src, "20261219")
            code, _, err = drive(["--dir", src, "--out", out], [lambda: append(name, b"first\n")])
            self.assertEqual(code, 0, err)
            self.assertIn("following " + name, err)
            self.assertEqual([r[2] for r in parse(read(out))], [b"first"])

    def test_a_dead_stderr_does_not_stop_the_recording(self):
        class Dead(io.StringIO):
            def write(self, _text):
                raise BrokenPipeError

        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b"x\n")
            with mock.patch("io.StringIO", Dead):
                code, _, _ = drive(["--file", src, "--out", out, "--from-start"])
            self.assertEqual((code, len(parse(read(out)))), (0, 1))


class Limits(unittest.TestCase):
    """The tail stops when told to, also in the middle of a backlog."""

    LINES = 100

    def backlog(self, d):
        src = os.path.join(d, "f")
        append(src, b"1234567\n" * self.LINES)
        return src, ["--file", src, "--out", os.path.join(d, "o"), "--from-start"]

    def check_stopped_early(self, stats, max_lines):
        self.assertLessEqual(stats["lines"], max_lines)
        self.assertEqual(stats["bytes"] + stats["unread_bytes"], 8 * self.LINES)

    def test_the_deadline_is_checked_inside_a_backlog(self):
        clock = iter(range(10 ** 6))
        with tempfile.TemporaryDirectory() as d:
            _, args = self.backlog(d)
            with mock.patch.object(tail_stamp, "READ_SIZE", 8), \
                 mock.patch("time.monotonic", lambda: float(next(clock))):
                _, stats, _ = drive([*args, "--duration-s", "20"])
        self.assertGreater(stats["lines"], 0)
        self.check_stopped_early(stats, 25)

    def test_the_stop_signal_is_checked_inside_a_backlog(self):
        real, reads = os.read, []

        def read_then_stop(fd, n):
            reads.append(n)
            if len(reads) == 3:
                signal.raise_signal(signal.SIGTERM)
            return real(fd, n)

        with tempfile.TemporaryDirectory() as d:
            _, args = self.backlog(d)
            with mock.patch.object(tail_stamp, "READ_SIZE", 8), mock.patch("os.read", read_then_stop):
                _, stats, _ = drive(args)
        # the third read is written, and one more is allowed on the way out
        self.check_stopped_early(stats, 4)

    def test_what_was_written_just_before_the_stop_is_still_read(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b"")

            def write_and_stop():
                append(src, b"last\n")
                signal.raise_signal(signal.SIGTERM)

            _, stats, _ = drive(["--file", src, "--out", out], [write_and_stop])
            self.assertEqual([r[2] for r in parse(read(out))], [b"last"])
            self.assertEqual(stats["unread_bytes"], 0)

    def test_too_little_free_disk_stops_before_anything_is_copied(self):
        with tempfile.TemporaryDirectory() as d:
            _, args = self.backlog(d)
            with mock.patch.object(tail_stamp, "READ_SIZE", 8):
                code, stats, err = drive([*args, "--min-free-gb", "2"], free=2 * 10 ** 9 - 1)
            self.assertEqual((code, stats["lines"], stats["low_disk"]), (1, 0, 1))
            self.assertIn("--min-free-gb", err)
            code, stats, _ = drive([*args, "--min-free-gb", "2"], free=2 * 10 ** 9)
            self.assertEqual((code, stats["lines"], stats["low_disk"]), (0, self.LINES, 0))

    def test_free_disk_is_checked_inside_a_backlog(self):
        looks = []

        def shrinking():
            looks.append(1)
            return 0 if len(looks) > 5 else 1 << 60

        with tempfile.TemporaryDirectory() as d:
            _, args = self.backlog(d)
            with mock.patch.object(tail_stamp, "READ_SIZE", 8):
                code, stats, _ = drive([*args, "--flush-ms", "0"], free=shrinking)
        self.assertEqual((code, stats["low_disk"]), (1, 1))
        self.check_stopped_early(stats, 7)


    def test_moving_the_output_away_does_not_stop_the_recording(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b"")
            code, _, err = drive(["--file", src, "--out", out, "--flush-ms", "0"],
                                 [lambda: os.rename(out, out + "2"), lambda: append(src, b"x\n")])
            self.assertEqual(code, 0, err)
            self.assertEqual([r[2] for r in parse(read(out + "2"))], [b"x"])


class Switch(unittest.TestCase):
    """Moving from one file under --dir to the next."""

    def tail(self, d, steps, *args):
        out = os.path.join(d, "o")
        code, stats, err = drive(["--dir", os.path.join(d, "in"), "--out", out, *args], steps)
        self.assertEqual(code, 0, err)
        return [r[2] for r in parse(read(out))], stats

    def test_never_goes_back_to_an_older_file(self):
        with tempfile.TemporaryDirectory() as d:
            base = os.path.join(d, "in", "20261219")
            append(os.path.join(base, "9"), b"old\n")
            append(os.path.join(base, "10"), b"")
            rows, stats = self.tail(d, [lambda: append(os.path.join(base, "10"), b"ten\n"),
                                        lambda: os.remove(os.path.join(base, "10")),
                                        lambda: append(os.path.join(base, "11"), b"eleven\n")])
            self.assertEqual(rows, [b"ten", b"eleven"])
            self.assertEqual(stats["files"], 2)

    def test_bytes_added_to_an_old_file_after_the_switch_are_counted(self):
        with tempfile.TemporaryDirectory() as d:
            base = os.path.join(d, "in", "20261219")
            append(os.path.join(base, "9"), b"old\n")
            rows, stats = self.tail(d, [lambda: append(os.path.join(base, "10"), b"ten\n"),
                                        lambda: append(os.path.join(base, "9"), b"late\n"),
                                        lambda: append(os.path.join(base, "11"), b"eleven\n"),
                                        lambda: append(os.path.join(base, "10"), b"later\n")])
            self.assertEqual(rows, [b"ten", b"eleven"])
            self.assertEqual(stats["post_switch_bytes"], len(b"late\n") + len(b"later\n"))

    def test_a_clean_switch_counts_no_late_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            append(os.path.join(d, "in", "9"), b"old\n")
            _, stats = self.tail(d, [lambda: append(os.path.join(d, "in", "10"), b"ten\n")])
            self.assertEqual((stats["files"], stats["post_switch_bytes"]), (2, 0))

    def test_directory_switches_to_the_newest_file_and_drains_the_old(self):
        # One step writes both files, so the drain at the switch is the only
        # read that can see the line in file 9.
        with tempfile.TemporaryDirectory() as d:
            base = os.path.join(d, "in", "20261219")
            append(os.path.join(base, "9"), b"")

            def both():
                append(os.path.join(base, "9"), b'{"h":9,"i":0}\n')
                append(os.path.join(base, "10"), b'{"h":10,"i":0}\n')

            rows, _ = self.tail(d, [both, lambda: append(os.path.join(base, "10"), b'{"h":10,"i":1}\n')])
            self.assertEqual(rows, [b'{"h":9,"i":0}', b'{"h":10,"i":0}', b'{"h":10,"i":1}'])

    def test_partial_last_line_of_the_old_file_is_not_glued_to_the_new_file(self):
        with tempfile.TemporaryDirectory() as d:
            base = os.path.join(d, "in", "20261219")
            append(os.path.join(base, "9"), b"")
            rows, stats = self.tail(d, [lambda: append(os.path.join(base, "9"), b'{"h":9,"i":0}\n{"h":9,"par'),
                                        lambda: append(os.path.join(base, "10"), b'{"h":10,"i":0}\n')])
            self.assertEqual(rows, [b'{"h":9,"i":0}', b'{"h":10,"i":0}'])
            self.assertEqual(stats["torn_lines"], 1)

    def test_stray_names_are_counted_in_the_stats(self):
        with tempfile.TemporaryDirectory() as d:
            append(os.path.join(d, "in", "README"), b"notes\n")
            append(os.path.join(d, "in", "10"), b'{"h":10}\n')
            rows, stats = self.tail(d, [], "--from-start")
            self.assertEqual(rows, [b'{"h":10}'])
            self.assertEqual(stats["skipped_names"], 1)


class OddFiles(unittest.TestCase):
    """What can turn up under --dir, or happen to a file while it is followed."""

    def tail(self, d, steps, *args):
        out = os.path.join(d, "o")
        code, stats, err = drive(["--dir", os.path.join(d, "in"), "--out", out, *args], steps)
        self.assertEqual(code, 0, err)
        return [r[2] for r in parse(read(out))], stats, err

    def test_two_files_that_appear_between_two_looks_are_both_read_in_order(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"old\n")

            def three():
                for n in (12, 10, 11):
                    append(os.path.join(src, str(n)), b"%d\n" % n)

            rows, stats, _ = self.tail(d, [three])
            self.assertEqual(rows, [b"10", b"11", b"12"])
            self.assertEqual((stats["files"], stats["unread_files"]), (4, 0))

    def test_files_that_appear_together_in_an_empty_dir_are_all_read(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            rows, _, _ = self.tail(d, [lambda: [append(os.path.join(src, n), n.encode() + b"\n") for n in ("9", "10")]])
            self.assertEqual(rows, [b"9", b"10"])

    def test_only_the_newest_file_is_read_from_the_start(self):
        with tempfile.TemporaryDirectory() as d:
            for n in ("9", "10"):
                append(os.path.join(d, "in", n), n.encode() + b"\n")
            rows, _, _ = self.tail(d, [], "--from-start")
            self.assertEqual(rows, [b"10"])

    def test_a_newer_file_not_reached_before_the_end_is_counted(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"old\n")

            def write_and_stop():
                append(os.path.join(src, "10"), b"ten\n")
                signal.raise_signal(signal.SIGTERM)

            rows, stats, _ = self.tail(d, [write_and_stop])
            self.assertEqual((rows, stats["unread_files"]), ([], 1))

    def test_a_backlog_cut_short_by_the_end_belongs_to_the_file_it_is_in(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"")

            def backlog_and_stop():
                append(os.path.join(src, "9"), b"1234567\n" * 10)
                append(os.path.join(src, "10"), b"ten\n")

            real = os.read

            def read_then_stop(fd, n):
                chunk = real(fd, n)
                if chunk:
                    signal.raise_signal(signal.SIGTERM)
                return chunk

            with mock.patch.object(tail_stamp, "READ_SIZE", 8), mock.patch("os.read", read_then_stop):
                rows, stats, _ = self.tail(d, [backlog_and_stop])
            self.assertEqual(set(rows), {b"1234567"})
            self.assertEqual((stats["files"], stats["post_switch_bytes"], stats["unread_files"]), (1, 0, 1))
            self.assertEqual(stats["bytes"] + stats["unread_bytes"], 80)

    def unopened(self, make):
        """An odd file 10 is passed over: 9 goes on, 11 is taken, 10 is named and counted."""
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"old\n")
            rows, stats, err = self.tail(d, [lambda: make(os.path.join(src, "10")),
                                             lambda: append(os.path.join(src, "9"), b"nine\n"),
                                             lambda: append(os.path.join(src, "11"), b"eleven\n")])
            self.assertEqual(rows, [b"nine", b"eleven"])
            self.assertEqual((stats["files"], stats["unopened_files"], stats["unread_files"]), (2, 1, 0))
            self.assertEqual(err.count("cannot follow " + os.path.join(src, "10")), 1)

    def test_a_dangling_link_does_not_end_the_recording(self):
        self.unopened(lambda p: os.symlink(p + "-nowhere", p))

    @unittest.skipIf(os.geteuid() == 0, "root can read everything")
    def test_an_unreadable_file_does_not_end_the_recording(self):
        def make(p):
            append(p, b"secret\n")
            os.chmod(p, 0)

        self.unopened(make)

    def test_something_that_is_not_a_regular_file_is_not_followed(self):
        # a FIFO would block the read for ever; /dev/null shows the same check without that
        self.unopened(lambda p: os.symlink(os.devnull, p))

    def test_an_odd_newest_file_at_the_start_does_not_hide_the_one_before(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"old\n")
            os.symlink("nowhere", os.path.join(src, "10"))
            rows, _, _ = self.tail(d, [lambda: append(os.path.join(src, "9"), b"nine\n")])
            self.assertEqual(rows, [b"nine"])

    def test_a_file_that_becomes_readable_is_read_and_no_longer_counted(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(src, "9"), b"old\n")
            os.makedirs(src, exist_ok=True)
            rows, stats, _ = self.tail(d, [lambda: os.symlink(os.path.join(d, "later"), os.path.join(src, "10")),
                                           lambda: append(os.path.join(d, "later"), b"ten\n")])
            self.assertEqual((rows, stats["unopened_files"]), ([b"ten"], 0))

    def test_a_date_that_is_a_link_to_a_directory_is_named(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in")
            append(os.path.join(d, "real", "10"), b"x\n")
            os.makedirs(src)
            os.symlink(os.path.join(d, "real"), os.path.join(src, "20261219"))
            code, stats, err = drive(["--dir", src, "--out", os.path.join(d, "o")])
            self.assertEqual((code, stats["skipped_names"]), (1, 1))
            self.assertIn("not followed: " + os.path.join(src, "20261219"), err)

    @unittest.skipIf(os.geteuid() == 0, "root can list everything")
    def test_a_directory_that_cannot_be_listed_is_counted(self):
        with tempfile.TemporaryDirectory() as d:
            closed = os.path.join(d, "in", "20261220")
            append(os.path.join(d, "in", "20261219", "9"), b"x\n")
            os.makedirs(closed)
            os.chmod(closed, 0)
            try:
                _, stats, _ = self.tail(d, [])
            finally:
                os.chmod(closed, 0o755)
            self.assertEqual(stats["skipped_names"], 1)

    def test_a_digit_that_is_not_ascii_is_a_stray_name(self):
        with tempfile.TemporaryDirectory() as d:
            for n in ("9", "\u00b2", "\u0663"):
                append(os.path.join(d, "in", n), b"x\n")
            rows, stats, _ = self.tail(d, [], "--from-start")
            self.assertEqual((rows, stats["skipped_names"]), ([b"x"], 2))

    def test_a_file_replaced_under_the_same_name_is_read_from_byte_zero(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "in", "9"), os.path.join(d, "o")
            for args in (["--dir", os.path.dirname(src)], ["--file", src]):
                with self.subTest(args=args):
                    append(src, b"old, and longer than the new one\n")

                    def replace():
                        append(src, b"last\n")
                        os.rename(src, os.path.join(d, "moved"))
                        append(src, b"new\n")

                    code, stats, err = drive([*args, "--out", out], [replace])
                    self.assertEqual(code, 0, err)
                    self.assertEqual([r[2] for r in parse(read(out))], [b"last", b"new"])
                    self.assertEqual((stats["files"], stats["replaced"], stats["post_switch_bytes"]), (2, 1, 0))
                    os.remove(out)

    def test_a_removed_file_is_read_to_its_end(self):
        with tempfile.TemporaryDirectory() as d:
            src = os.path.join(d, "in", "9")
            append(src, b"")

            def write_and_remove():
                append(src, b"last\n")
                os.remove(src)

            rows, stats, _ = self.tail(d, [write_and_remove])
            self.assertEqual((rows, stats["replaced"]), ([b"last"], 0))

    def test_a_partial_row_left_in_the_output_is_not_glued_to_the_first_new_one(self):
        with tempfile.TemporaryDirectory() as d:
            src, out = os.path.join(d, "f"), os.path.join(d, "o")
            append(src, b"new\n")
            for before, want in ((b"1\t2\t{cut", b"1\t2\t{cut\n"), (b"1\t2\twhole\n", b"1\t2\twhole\n"), (b"", b"")):
                with self.subTest(before=before):
                    with open(out, "wb") as f:
                        f.write(before)
                    code, _, err = drive(["--file", src, "--out", out, "--from-start"])
                    self.assertEqual(code, 0, err)
                    got = read(out)
                    self.assertTrue(got.startswith(want))
                    self.assertEqual([r[2] for r in parse(got[len(want):])], [b"new"])
                    self.assertEqual("partial row" in err, before.endswith(b"cut"))


class Follow(unittest.TestCase):
    """The script as its own process, with a real writer and a real SIGTERM."""

    def wait_for(self, p, done):
        limit = time.monotonic() + 60
        while not done():
            self.assertIsNone(p.poll(), "the tail ended early")
            self.assertLess(time.monotonic(), limit, "the tail did not get there")
            time.sleep(0.005)

    def run_tail(self, args, writer, want, stop=signal.SIGTERM, **popen):
        """Start the tail, write once it says it is ready, stop it at `want` lines."""
        with tempfile.TemporaryDirectory() as d:
            out, log = os.path.join(d, "out.tsv"), os.path.join(d, "log")
            with open(log, "wb") as err:
                p = subprocess.Popen([sys.executable, SCRIPT, *args(d), "--out", out, "--min-free-gb", "0"],
                                     stderr=err, **popen)
            try:
                self.wait_for(p, lambda: read(log).endswith(b"\n"))
                writer(d)
                self.wait_for(p, lambda: read(out).count(b"\n") >= want)
                p.send_signal(stop)
                code = p.wait(timeout=60)
            finally:
                if p.poll() is None:
                    p.kill()
                    p.wait()
            self.assertEqual(code, 0, read(log))
            return parse(read(out)), read(log)

    def test_follows_a_single_file_from_its_end(self):
        def writer(d):
            for i in range(3):
                append(os.path.join(d, "f"), b'{"n":%d}\n' % i)

        def args(d):
            append(os.path.join(d, "f"), b'{"old":1}\n')
            return ["--file", os.path.join(d, "f")]

        rows, log = self.run_tail(args, writer, want=3)
        self.assertEqual([r[2] for r in rows], [b'{"n":0}', b'{"n":1}', b'{"n":2}'])
        monos = [r[0] for r in rows]
        self.assertEqual(monos, sorted(monos))
        self.assertTrue(all(r[1] > 1_500_000_000_000_000_000 for r in rows))
        self.assertIn(b"following ", log)

    def test_a_lost_terminal_is_a_clean_stop(self):
        def args(d):
            append(os.path.join(d, "f"), b"")
            return ["--file", os.path.join(d, "f")]

        rows, log = self.run_tail(args, lambda d: append(os.path.join(d, "f"), b"x\n"), want=1, stop=signal.SIGHUP)
        self.assertEqual([r[2] for r in rows], [b"x"])
        self.assertIn(b"'lines': 1", log)

    def test_nohup_still_works(self):
        def args(d):
            append(os.path.join(d, "f"), b"")
            return ["--file", os.path.join(d, "f")]

        def writer(d):
            hangup()
            time.sleep(0.1)
            append(os.path.join(d, "f"), b"x\n")

        real, started = subprocess.Popen, []

        def popen(*a, **kw):
            started.append(real(*a, **kw))
            return started[-1]

        def hangup():
            started[-1].send_signal(signal.SIGHUP)

        with mock.patch("subprocess.Popen", popen):
            rows, _ = self.run_tail(args, writer, want=1,
                                    preexec_fn=lambda: signal.signal(signal.SIGHUP, signal.SIG_IGN))
        self.assertEqual([r[2] for r in rows], [b"x"])

    def test_from_start_reads_existing_content(self):
        def args(d):
            append(os.path.join(d, "f"), b'{"old":1}\n')
            return ["--file", os.path.join(d, "f"), "--from-start"]

        rows, _ = self.run_tail(args, lambda d: None, want=1)
        self.assertEqual([r[2] for r in rows], [b'{"old":1}'])

    def test_file_created_after_start_is_read_from_byte_zero(self):
        rows, log = self.run_tail(lambda d: ["--dir", os.path.join(d, "in")],
                                  lambda d: append(os.path.join(d, "in", "20261219"), b'{"first":1}\n'), want=1)
        self.assertEqual([r[2] for r in rows], [b'{"first":1}'])
        self.assertIn(b"waiting", log)

    def test_never_calls_fsync(self):
        with mock.patch("os.fsync", side_effect=AssertionError("fsync")), \
             mock.patch("os.fdatasync", side_effect=AssertionError("fdatasync"), create=True):
            with tempfile.TemporaryDirectory() as d:
                src, out = os.path.join(d, "f"), os.path.join(d, "o")
                append(src, b'{"x":1}\n')
                drive(["--file", src, "--out", out, "--from-start"])
                self.assertEqual(len(parse(read(out))), 1)


if __name__ == "__main__":
    unittest.main()
