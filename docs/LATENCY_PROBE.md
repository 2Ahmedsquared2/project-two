# Same-block latency: our node vs the public WebSocket

Asked by the Latency Reason: the node only matters for HFT if it shows us a
block earlier than `wss://api.hyperliquid.xyz/ws`. This measures that, per block.

## Method

One probe process on the node host, one clock (`CLOCK_REALTIME`, disciplined by
chrony on the PHC; the difference of two stamps on one host does not depend on
sync with anyone else).

- **Node arm:** tail the newest hourly file under `~/hl/data/node_raw_book_diffs`
  (or `node_order_statuses`), written with `--stream-with-block-info
  --disable-output-file-buffering`. Stamp each line when `read` returns it
  (inotify `IN_MODIFY` wake-up, then read). First line seen for a block = the
  node arrival. Parsed by `hl_latency::parse_node_line`.
- **WS arm:** one connection, subscribed to `l2Book` and `trades` for the top
  coins (BTC, ETH, SOL, HYPE). Stamp each frame when the TLS read completes, before
  JSON parsing. Earliest frame carrying a block's time = the WS arrival. Parsed by
  `hl_latency::parse_ws_message`. **Drop the first frame after every
  (re)subscribe:** it is a snapshot (the first `trades` frame on 2026-11-19
  carried trades ~15 s old).
- **Stamp point (both arms):** `recv_ns` is taken immediately after the
  socket/file `read` returns, before any parsing or JSON decode. `hl-latency`
  never stamps; it only receives `recv_ns` from the capture side, so the
  capture binary owns this rule and must test it.
- **Join:** block time in ms (`hl_latency::pair`); the node line also gives the
  height. Blocks seen by one side only are counted, never dropped silently. A
  block time the node reports with two heights is *ambiguous*: counted and
  excluded from the distribution (the WS has no height to tell them apart).
- **Report:** `hl-latency observations.jsonl` prints the node lead
  (`ws_ns - node_ns`, positive = node earlier): `matched` (the sample count
  behind every percentile), `node_only`, `ws_only`, `ambiguous`,
  `key_collisions`, node-first count, min/p50/p90/p99/p99.9/max in ns, and
  `per_hour` buckets (sample count, p50, p99, max per UTC hour of block time)
  to catch drift. One-side-only counts are results, not noise. Treat p99.9 as
  weak under about 10,000 matched blocks (about 12 minutes at ~70 ms blocks).

Observation line format (one per arrival):

```json
{"source":"node","block_time_ms":1753606210051,"block_number":676607012,"recv_ns":1753606210402113000}
{"source":"public_ws","block_time_ms":1753606210051,"recv_ns":1753606210467000000}
```

A node observation written by `hl-capture` also says which line of the node's
output it is: `"file_date":20250727,"file_hour":8,"line_offset":1048576` (the
hourly file `.../20250727/8` and the byte offset, from 0, of the line's first
byte in it). All three are present or none is: none for `public_ws` and in
files captured before the fields existed, which still parse. `hl-strict-pass`
reports a failed line by the same file and offset, so a torn line can be
matched to its one observation. The offset is the real file position: for the
file that already exists at start, which is read from its end, it counts from
that end position, and dropped lines (oversized, bad, empty) still advance
it. `hl-latency --strict-pass` uses this to leave out only the
observation of a failed line (below).

## Host prep (before every run; done with/through the AWS Reason)

- ENA Express off on the interface.
- chrony on the Amazon Time Sync source (PHC where present); record
  `chronyc tracking` offset before and after each run, and at the end of
  the 24 h run (the clock can drift over a day).
- Verify PHC on the instance: `ls /dev/ptp*` and `ethtool -T <iface>`.
- Probe pinned to its own core (`taskset`), away from the node's cores.
- CPU governor `performance` if the instance allows it; record either way.
- `ethtool -S` allowance counters (`*_allowance_exceeded`) before/after each run;
  any increase invalidates the run.

## Run plan

1. 1 h smoke run, then 24 h, same host, both arms simultaneously; read the
   `per_hour` buckets for drift.
2. Repeat with the WS arm on a second region-local box only if the first host's
   CPU load could skew the WS arm (check probe CPU < 5 %).
4. Second experiment (later): our own node's output vs `hl-node`'s, same method.

## Caveats

- This measures "time to a usable byte in our process", which is what a
  strategy sees; it includes the node's file write and our read.
- `l2Book` frames may be sent only when the book changed; quiet coins are not
  evidence. Using several active coins and `trades` covers most blocks.
- Public WS behaviour (batching, throttling) is not documented in detail;
  results are a measurement of today's service, not a constant.

## Status

Done: parser, join, nearest-rank statistics, ambiguous-key exclusion,
per-hour buckets, report CLI with contract tests, proptests and a cargo-fuzz
target (`fuzz/`, `cargo +nightly fuzz run hl_latency_parsers`), tests
including real captured WS frames.

Done (capture, `crates/hl-capture`): node arm. `hl-capture node <dir> --out
obs.jsonl [--detect busy-poll|poll|inotify] [--poll-us N] [--duration-s N]
[--max-line-bytes N] [--ring-records N] [--rescan-ms N]` follows the newest hourly file
(numeric `{date}/{hour}` order, so hour 10 is newer than 9), reads a file that
exists at start from its end and every later file from byte 0, drains the old
file before switching at rotation, and stamps `CLOCK_REALTIME` once per `read`
that returns data, before parsing; a line split across reads carries the stamp
of the read that delivered its newline. Bad lines are counted, not fatal. Lines longer than `--max-line-bytes`
(default 1 MiB) are dropped and counted (`oversized_lines`), so a stream
without newlines holds at most that much. `--duration-s` is a hard deadline for reading:
a wait is cut short, and `{"reader_stopped":true}` goes to stderr when reading
ends. The writer thread then writes every record the ring still holds, so the
process exits after the deadline by however long that backlog takes (measured
0.5 to 0.95 s for 350k to 600k queued records, debug build, loaded shared
machine); nothing already read is discarded.

`SIGTERM` or `SIGINT` (Ctrl-C) ends a run the same way as the deadline: the
reader stops, prints a `signal` line and `{"reader_stopped":true}`, the writer
writes what the ring holds, the counters are printed with
`"stop_signal":15` (or `2`; `null` for a run no signal stopped), and the exit
status is 0. Such a run is as valid as a `--duration-s` run and is judged by
`ring_dropped` like one; bytes the node wrote that the reader had not read yet
are not captured. `busy-poll` and the default `poll` notice the signal at
once; a long `--poll-us` and `inotify` notice it within 100 ms (every wait is
capped at that, about ten empty reads a second while idle). **A second signal
ends the process at once** with status 128 + the signal number (143, 130), no
counters and possibly a cut-off last record: that run is invalid. Use it only
when the writer cannot finish (a disk that stopped accepting writes).
`SIGKILL` and `SIGHUP` are not handled: they lose the ring and the counters.
A signal counts as the first one whenever it arrives. If the reader has
already stopped (the `--duration-s` deadline passed and the writer is still
writing the ring), the first signal changes nothing: the writer carries on,
no `signal` line is printed and `stop_signal` stays `null`. A second signal
then ends the process as above. (From reading the code; no test covers a
signal during the final write.)
After its first poll it writes `{"ready":true}` to stderr (after the `detect`
line); a harness that creates or renames in a file it expects read must wait
for that line first, or a slow start can make the file count as history (read
from its end).

How it waits for the node to write (`--detect`; the live mode and the reason
for any fallback are printed on stderr as a `detect` line):

- `busy-poll` (default): spins on `read`, one core at 100%; give it its own
  core. Falls back to `poll` when only one CPU is usable.
- `poll`: sleeps `--poll-us` (default 100) between reads.
- `inotify`: sleeps until the kernel reports a write. Linux only; off Linux,
  or when inotify cannot be set up, it falls back to `poll`. The watch on a
  file is added after that file's first read, so the wait that follows does
  not sleep and the file is read once more: a line written before the watch
  existed is stamped then, not at the next write.

Reader and writer are separate threads. The reader's tick is read, split,
stamp, header scan (`hl_latency::scan_node_header`) and a push of a 32-byte
record into a bounded SPSC ring (`rtrb`, `--ring-records`, default 65536); it
does not allocate (gated by `tests/alloc.rs` with `hl-alloc-gate`), serialise
or touch the disk. The writer thread serialises and flushes. **Full ring: the
newest record is dropped and counted (`ring_dropped`); the reader never
blocks.** A blocked reader would stamp every later line late, which looks like
a slow node; a counted drop is only a missing sample. **A run with
`ring_dropped` above 0 is invalid: discard it.**

The strict parser (`parse_node_line`) runs on the reader only for a line the
header scan refuses (`scan_fallbacks`, expected 0 on hl-node output). Lines the
scan accepts are not strict-validated by this tool: `height_breaks` counts
block numbers that do not follow on, split (with the definitions the strict
pass uses) into `height_repeats` (same height as the line before),
`height_gaps` (more than one above it) and `height_backwards` (below it);
`height_breaks` is their sum. What a repeat means is **unconfirmed**: the
node's README suggests `--stream-with-block-info` writes several lines per
block, which would make repeats normal and leave gaps and backward steps as
the lost-line signal, but nobody has checked a real file yet (Tokyo
checklist). Until then read all three, and the offline strict pass over the same
hourly files (`hl-strict-pass`, below) is the check for writer-torn lines.

### Offline strict pass (`crates/hl-strict-pass`)

Run after a capture, never beside the reader:
`hl-strict-pass [--max-failures N] [--max-line-bytes N]
[--allow-unterminated-tail] [--fail-on-height-gap] <path>...`, where a path is
an hourly file or a directory whose `{date}/{hour}` files are read oldest
first. A record is a newline-terminated line, and it passes when it is valid
UTF-8, `hl_latency::parse_node_line` accepts it (the whole line is one JSON
object with a timestamp `block_time` and a u64 `block_number`), its top level
has `local_time` (string) and `events` (array) with none of the four keys
repeated, and the header scan, where it answers, agrees with the strict parse.
What the events hold is not checked.

stdout is JSON lines: a `failure` line per failed record (`path`, `line`,
`offset`, `len`, `reason`, `scan_accepted`, and for a scan-accepted line the
`block_number` and `block_time_ms` hl-capture recorded for it, so that
observation can be dropped from the pairing); a `file` line per file with its
counters and first/last `block_number` and `block_time_ms`; one `total` line.
Counters: `records`, `failed`, `scan_accepted_failed` (failed lines the reader
stamped), `unterminated_tail`, `height_breaks` split into `height_repeats`,
`height_gaps` and `height_backwards`, `block_time_backwards`,
`duplicate_block_numbers` (a height seen earlier in the pass, other than a
repeat of the line before: an overlapping or rewritten file). At most
`--max-failures` (default 100) failures are listed; the counts are never
capped and `failures_omitted` says how many were left out. A line over
`--max-line-bytes` (default 64 MiB) fails as `oversized` without being parsed.
A last line with no newline fails as `unterminated`, unless
`--allow-unterminated-tail`, which applies to the last file only (the hour
still being written).

Heights are compared with the last record that passed, across files; a failed
record is not a reference. hl-capture's own `height_breaks` also counts from
torn lines its scan accepted, so the two numbers can differ on a damaged file.
Height breaks do not fail the run: with `--stream-with-block-info` a block can
span several lines. `--fail-on-height-gap` makes gaps and backward steps (not
repeats) fail it.

Exit codes: 0 every record passed, 1 a record failed (or a gap, when asked),
2 usage, 3 unreadable path or no hourly file found.

Feed its stdout to the report: `hl-latency observations.jsonl --strict-pass
strict-pass.jsonl` leaves what it lists as failures out of the pairing (scan-accepted failures
first; the others are described below). How much goes depends on the observation file:

- **By line** (`strict_drop_by_line` true): the node observations carry
  `file_date`, `file_hour` and `line_offset`. A failure names one line by the
  `{date}/{hour}` its `path` ends in (the hour compared as a number, so `8`
  and `08` are the same file) and its `offset`, and only the observation of
  that line goes. A block that still has a node line keeps its public-WebSocket
  arrivals and pairs on its earliest line left; when the line that went was
  the block's earliest, the block is counted in `strict_shifted_first_arrival`,
  so a move in the percentiles has a visible cause. A block that lost its only
  node line goes with its WebSocket arrivals and counts as neither matched,
  node-only nor ws-only (`strict_dropped_blocks`,
  `strict_dropped_ws_arrivals`), so the lines we chose to drop do not look
  like blocks the node missed.
- **By block** (`strict_drop_by_line` false): a capture made before those
  fields existed. A torn line's stamp cannot be told from a good line of the
  same block, so the whole block goes (every node observation with that
  `block_number` and `block_time_ms`, and the public-WebSocket observations
  with that block time), and it counts as neither matched, node-only nor
  ws-only. These observations do not name their hourly file, so whether the
  strict pass read the files they came from is not checked; a `note:` on
  stderr says so.

The summary gains `strict_pass_applied`, `strict_drop_by_line`,
`strict_dropped_observations` (node observations removed),
`strict_dropped_blocks`, `strict_dropped_ws_arrivals`,
`strict_shifted_first_arrival`, `strict_failures_listed`,
`strict_failures_unmatched` (scan-accepted failures the capture has no
observation for: distinct lines by line, distinct blocks by block),
`strict_failures_omitted` and `strict_drop_incomplete`. When the strict pass
capped its list (`failures_omitted` above 0) the summary is still printed but
`hl-latency` exits 1: torn stamps may remain, so rerun `hl-strict-pass` with a
larger `--max-failures`. Without `--strict-pass`, `strict_pass_applied` is
false and nothing was dropped.

`hl-latency` exits 2 with no summary when the two files cannot be matched:

- strict-pass output that is malformed or has no `total` line (cut short);
- an observation with only some of `file_date`, `file_hour` and `line_offset`;
- node observations with the three fields and without them in one file
  (two captures joined: split them and run each against its own strict pass);
- two node observations that name the same line;
- by line only: a failure (scan-accepted or not) whose path does not end in
  `{YYYYMMDD}/{hour}` (run `hl-strict-pass` on the directory, or on files
  under their hourly names), two different paths for one date and hour (run
  it over one root), a node observation from an hourly file that no `file` or
  `failure` line names (the strict pass did not read it, so its torn lines are
  not listed: run it over every hourly file of the capture), or a listed line
  whose observation has another `block_number` or `block_time_ms` (the wrong
  file or offset).

**Failures the scan did not accept** (`scan_accepted` false). A line the scan
refuses but the strict parse accepts is still stamped by `hl-capture`
(`scan_fallbacks`), and the strict pass can fail it for another reason (no
`events`, a repeated key). The strict pass lists such a line like a line
neither parser accepts, which `hl-capture` never stamped: no height, no block
time. `strict_fallback_failures_listed` counts both kinds.

- **By line:** the node observation at the failure's line, if there is one,
  goes, under the block rules above (the block stays while it has a node line
  left, a shifted first arrival is counted, a block that lost its only line
  goes with its WebSocket arrivals). There is no height or block time to check
  the match against. These are counted in `strict_dropped_fallback_lines`, not
  in `strict_dropped_observations`. A failure with no observation at its line
  is counted in `strict_fallback_failures_unmatched`, not in
  `strict_failures_unmatched`: over the files the capture covered it is
  expected to equal the lines `hl-capture` did not stamp (`bad_lines` plus
  `oversized_lines` in its `stats` line). `hl-latency` does not read that
  line: compare the two by hand, and treat a difference as something to look
  at, not as an error, since the capture and the strict pass can cover
  different spans.
- **By block:** the stamped line cannot be found without its offset, so its
  observation stays in the pairing, as before. `strict_fallback_lines_unchecked`
  is then true and a `note:` on stderr says how many such failures were
  listed; the exit code is unchanged.

A newer hourly file is looked for every `--rescan-ms` (default 1000) and, in
`inotify` mode, when a directory changes; never per poll, and only once the
current file is read to its end. When the look finds a newer file, the old one
is read to its end once more before the switch, so a line the node appended to
it while the look ran is kept (those are ordinary lines, not post-rotation
ones). What the node appends to the old file after that is not read: the node
is taken to finish a file before it starts the next (not verified against real
`hl-node` output). The look is a directory walk, and it runs on the **writer
thread** (the scout), not on the reader: the reader walks once, at its first
poll, and after that only takes what the scout found, one wait-free pop when
its file is at its end. The scout also opens the new file. Measured on a
loaded shared 4-core machine (tmpfs, n=2000, `cargo bench -p hl-capture
--bench rotation`), the time one due look keeps the reader from reading:

| date directories | reader walks (before) p50 / p99 / max | scout (now) p50 / p99 / max |
|---|---|---|
| 1 | 12.85 / 18.01 / 6184.85 us | 0.17 / 0.25 / 1.13 us |
| 30 | 245.65 / 3293.28 / 22536.06 us | 0.19 / 0.57 / 69.01 us |

The price is paid at rotation only. The writer thread notices a request to
look within its 1 ms idle sleep (or one chunk of 1024 records while it is
writing a backlog), so in `inotify` mode a new file's first line is stamped
later than before: from just before the file is created to the stamp, p50 /
p99 / max 144.81 / 197.48 / 241.80 us before and 867.62 / 6152.78 / 6647.20
us now (n=240 new files, same machine and harness). Those lines were already
excluded: they are the `post_rotation_lines`. Pruning old date directories
still shortens the walk, but it no longer affects any stamp outside a
rotation. What the
switching poll reads from a new file may be stamped up to `--rescan-ms` late:
it is reported as a `rotation` line on stderr (`late_lines`,
`first_block_number`, `last_block_number`) and counted in
`post_rotation_lines`; leave those block numbers out of percentiles. The
`rescans` counter is the reader's one walk plus the scout's.

When several newer files exist, they are read one after the other, oldest
first. A look that fails while a file is followed (a directory that cannot be
listed, a newer file that cannot be opened) is counted in `look_errors`, shown
once on stderr as a `look_error` line and tried again at the next look; capture
goes on. Each directory and each file gets three tries of its own, at least
`--rescan-ms` apart; later files wait for them, and then one that opens is
taken. Each file left out is named on a `file_skipped` line and counted in
`files_skipped`, and so is every newer file that was seen but not started when
the run ends, also one that only waited its turn. A directory that is listed
again and then fails again is named again, with three new tries. Directories
that keep failing in turn hold the next file back for eight looks at most; it
is taken at the ninth, and files hidden in them may then be missed.

- `files_skipped` above 0: the run has a hole, or ended before it reached the
  last hours.
- `files_skipped` 0 and `look_errors` above 0: check the `look_error` lines. The
  files in a directory that could not be listed are unknown and in no other
  counter. If the directory becomes readable after a later hour was taken, they
  are still not read.

If `--out` ends in a partial line (a run killed in the middle of a record), the
next run ends that line before it appends and says so with `out_partial_line`
on stderr; `hl-latency` still refuses the partial line. For this an `--out`
file that is not empty must be readable as well as writable, or the run ends at
the start with exit code 1.

Counters at exit (stderr, one JSON object): `lines`, `written`, `ring_dropped`,
`bad_lines`, `oversized_lines`, `scan_fallbacks`, `height_breaks`,
`height_repeats`, `height_gaps`, `height_backwards`, `rotations`,
`post_rotation_lines`, `rescans`, `look_errors`, `files_skipped`, `reads`,
`stop_signal`.
`WsFilter` drops the first `l2Book`/`trades` frame per coin after each
(re)connect and counts malformed frames, including `l2Book`/`trades` frames
whose coin is missing, null, empty, not a string or (for `trades`) not the
same in every trade. A second cargo-fuzz target, `hl_capture_inputs`, feeds
arbitrary chunks through the line splitter and filter. Tested against fake node files
(append, partial line, rotation, late-appearing file) and synthetic and
captured WS frames.

Next: the WS socket client feeding `WsFilter` (stamp at TLS read), then
the 1 h run on the host.

## Feed lead: mempool against committed, and node age (stdlib Python)

Three read-only scripts in `scripts/`, python3 standard library only. They
never sign or send anything. `hl-capture` has the node-file arm above; these
cover what it does not: files it has no parser for, and the mempool join.

**The websocket arm is not checked anywhere yet.** The plan wants the
`hl-capture` arm checked against today's public `trades` channels before a run.
That cannot be done now: `hl-capture` has the frame filter (`WsFilter`), tested
on synthetic and captured frames, but no socket client, so nothing subscribes
to a live channel. The check belongs to the change that adds the client. Until
then there is no node-against-public number.

### tail_stamp.py: stamp every line of a growing file

    tail_stamp.py --dir ~/hl/data/mempool_txs --out mempool.stamped
    tail_stamp.py --dir ~/hl/data/node_order_statuses/hourly --out committed.stamped
    tail_stamp.py --dir ~/hl/data/node_logs/consensus/hourly --out consensus.stamped

Writes `<mono_ns>`, `<wall_ns>` and the line, tab separated. The stamp is taken
right after `read` returns; a line split over two reads takes the stamp of the
read with its newline. No JSON is parsed and nothing is fsynced.

`--dir` must be the directory that holds the all-digit names (dates or hours),
so give the full path down to `hourly`. With `--batch-by-block` the node writes
`node_order_statuses_by_block/hourly`; the names under `--stream-with-block-info`
and of the consensus log are from the node README and not confirmed on our node.
Look before a run.

| Option | Default | Meaning |
|---|---|---|
| `--file F` or `--dir D` | one is required | follow one file, or the numeric files under a directory |
| `--out F` | required | rows are appended; a partial last row of a killed run is ended first |
| `--from-start` | off | read the file that exists at start from byte 0, not from its end |
| `--duration-s` | 0 | stop after this long; 0 runs until a signal |
| `--poll-us` | 500 | sleep between empty reads; 0 busy-polls |
| `--rescan-ms` | 100 | how often to look for a newer or replaced file |
| `--max-line-bytes` | 4 MiB | longer lines are dropped and counted |
| `--flush-ms` | 200 | how often the output is flushed and the free disk looked at |
| `--min-free-gb` | 10 | stop when the disk of `--out` has less free than this |

| Exit code | Meaning |
|---|---|
| 0 | at least one file was followed until `--duration-s` or SIGTERM, SIGINT or SIGHUP (ignored under `nohup`) |
| 1 | no file was ever followed, or the disk got too full; also any uncaught error, with a traceback |
| 2 | refused: bad options, a `--dir` without numeric names, or an `--out` that is also an input (at the start, or found later) |

Exit 0 does not mean nothing was missed. Read the counters, printed on stderr
at the end; every one from `low_disk` down should be 0:

| Counter | Meaning |
|---|---|
| `files`, `bytes`, `lines` | files opened, bytes read, rows written |
| `truncations`, `replaced` | the followed file was cut in place, or its name now points at another file; both are read again from byte 0 |
| `skipped_names` | names under `--dir` that were not entered: not all digits, a linked directory, or not listable |
| `low_disk`, `own_output` | 1 if that ended the run |
| `unread_bytes` | bytes left in the current file at the end |
| `unread_files` | newer files not reached before the end |
| `post_switch_bytes` | bytes the node added to an older file after the tail had moved on |
| `unopened_files` | numeric names that are dangling links, unreadable or not regular files |
| `oversized_lines` | lines over `--max-line-bytes` |
| `torn_lines` | partial last lines dropped at a switch or truncation, never glued to the next line |

How it follows a directory:

- Of the files there at the start it takes only the newest (hour 10 after
  hour 9). Every file that appears later is read from byte 0, in order, and the
  old file is read to its end before each switch. It never goes back.
- While there is no file it warns at once and every 5 s, and names what it does
  not follow. `mempool_txs` may appear late, so a missing or empty `--dir` is
  waited for.
- A new file is found at the next look, so its first lines can be stamped up to
  `--rescan-ms` late. On `node_order_statuses/hourly` that adds to the committed
  stamp at each hour boundary. Each look walks the tree and reads nothing
  meanwhile, so keep the tree under `--dir` small.
- A file truncated and written past the old position between two looks cannot be
  told from one that grew.
- Do not append to an `--out` from before a reboot: the monotonic clock starts
  again and the two parts cannot be compared.

The stamped copy holds the whole line plus two stamps: about 5 to 6 GB for 20
minutes of mempool at 4 to 5 MB/s (sellers' figures). Set `--duration-s`, budget
the disk, and delete the copy when the numbers are written down.

The delay the script itself adds is not measured for this version. A review
measured the one before it (dca48ce) on a laptop, 5 s per load, with a new file
every second: p50 0.46 to 0.72 ms and p99 71 to 98 ms at 0.05 to 25 MB/s, the
p99 being the 100 ms look at each switch.

### join_mempool.py: how much earlier the mempool had it

    join_mempool.py --mempool mempool.stamped --committed committed.stamped

Joins by client order id, then by hash for records with no cloid. The lead is
committed minus mempool, so positive means the mempool was first. Both stamps
are monotonic and from one host, so no clock sync is involved. It keeps every
mempool item in memory (millions for 20 minutes): run it offline, on a copy,
after the node has stopped.

| Option | Default | Meaning |
|---|---|---|
| `--mempool F...`, `--committed F...` | required | stamped files, in any order |
| `--skip-first-s` | 5 | skipped after both files have started |
| `--grace-s` | 10 | an unmatched item this close to the end is unresolved, not lost |
| `--max-behind-s` | 5 | a committed line this much older than the mempool record is another order |
| `--json` | off | one JSON object instead of the table |

**`--max-behind-s 5` is a guess, not a measured value.** It only has to be
longer than a real order can reach our node's output before our mempool file,
and shorter than the time after which a cloid is reused; we have measured
neither. On the first real sample, look at `min_ms` and `stale_match`, run the
join again with 1 and 30, and keep the default only if the numbers hold.

| Counter | Meaning |
|---|---|
| `p10_ms` to `p99_ms`, `min_ms`, `max_ms` | the lead (nearest rank) |
| `items`, `matched`, `matched_by_cloid`, `matched_by_hash` | items judged, and how they were joined |
| `committed_first`, `committed_first_share` | matches where the committed line came first |
| `never_landed`, `never_landed_share` | orders with a cloid and no committed event; None if no committed line has an `events` list |
| `coverage_n`, `coverage_share` | orders placed inside the window, and the share the mempool showed first |
| `committed_only` | orders of `coverage_n` the mempool never showed; the other misses were in the mempool later |
| `reused_ids` | cloids used by two transactions or two oids, excluded |
| `stale_match` | pairs dropped by `--max-behind-s` |
| `skipped_start`, `unresolved_at_end` | items outside the window |
| `seen_not_timed` | orders seen only in a later or unknown event |
| `hash_unmatched`, `unkeyed_records` | records whose hash finds no event, or with neither cloid nor hash; neither counts as never landed |
| `committed_unknown_status` | events by status outside the known list, also announced on stderr |
| `committed_unrecognised`, `bad_rows` | lines without an `events` list; rows or events that cannot be read |

Exit code 0 when the report was printed, also when nothing matched; 1 with a
traceback if a file cannot be read; 2 for bad options.

**Not confirmed, needs a real sample:**

- The layout of a `mempool_txs` line. The node README gives the path and nothing
  else. `mempool_keys` reads cloids only from the orders an action places
  (`action.orders[*].c`, and the order inside `modify` and `batchModify`) and a
  top-level `hash`, `tx_hash` or `signature`. The committed side reads
  `order.cloid`, `order.oid` and an optional event `hash` inside `events`.
- The list of statuses. An order is timed by `open`, and by `filled` or
  `rejected` when `order.timestamp` (ms) equals the event `time`; `canceled` and
  `triggered` are later events. We hold no recorded `node_order_statuses` file,
  and the list is known to be incomplete: a specific refusal such as
  `badAloPxRejected` is unknown to it and gives no lead by cloid. Settle it from
  `committed_unknown_status` of the first real sample, then fix `is_placement`
  and add the sample to the tests.

### local_lag.py: how old a block is when the node writes it

    local_lag.py <node file> [<node file>...] [--json]

Offline. Prints the distribution of `local_time - block_time` per block (the
first line of a block counts) with a bucket per 10 minutes. This one does
include the offset between the node's clock and the chain's. Lines it cannot
read are counted as bad lines, repeated blocks as duplicates. Exit codes as for
the join.

Tests: `python3 -m unittest discover -s scripts/tests` (run by `check.sh`), on
fixtures with hand-computed leads.
