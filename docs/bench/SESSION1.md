# Host session 1: runbook

Record the native `hl-node` at the tip on the Tokyo host, once, for at most 6
hours. Method: [METHOD.md](METHOD.md) section B1. Script: `host/session1.sh`
(`--dry-run` prints everything below as commands; the real run needs
`--i-have-ahmeds-yes` and Ahmed's yes for the paid session). The script runs no
AWS command: what only the `aws` agent may do is printed as `MANUAL (aws agent)`
with placeholders (`<INSTANCE>`, `<BUCKET>`, `<PROFILE>`, `<REGION>`, `<SG>`).
Nothing in this repo names an account, instance, address or bucket.

Start it with `host/session1.sh --i-have-ahmeds-yes --detach`: the script then
runs as the systemd unit `session1`, and native in its own unit (`visor-A`, from
step 5 on `visor-B`), so a dropped connection stops neither. Follow it with
`systemctl is-active session1` and `tail -n 50 ~/session1/run.log`. If the
script itself dies, native goes on until the power-off timer; run
`--only N` again for the step it was in.

**Native README facts** (github.com/hyperliquid-dex/node, public text only) are
marked as such. Everything else about native is UNCONFIRMED, with how to check
it in the first minutes. The script prints each UNCONFIRMED line when it runs.

## Order and budgets

| Step | What | Budget | Stop |
|---|---|---|---|
| 1 | start, preflight, disk and memory, host record, tune | 20 min | preflight fails: exit 2, nothing started |
| 2 | start native (flag set A), hash and version, build our tools next to the sync, wait for the tip | 90 min | not at the tip at 120 min, or an early stop (below) |
| 3 | acceptance: tip, files growing, meta, memory | 10 min | |
| 4 | capture A at the tip | 120 min | no new block for 5 min |
| 5 | three tests of `apply_duration`, with native restarted on flag set B | 45 min | |
| 6 | native stopped: census, convert, book-check, one replay | 30 min | |
| 7 | stop native, host record, pack, checksums, copy, stop machine | 20 min | |
| | total of budgets 335 min; hard stop 360 min after boot | | total over 360 min since boot |

## Flag sets

Both are the start line `hl-visor run-non-validator <flags>` (README: the visor
manages the `hl-node` child). Neither uses `--stream-with-block-info`.

- **A (capture A, every write flag):** `--write-order-statuses
  --write-raw-book-diffs --write-fills --write-misc-events --batch-by-block
  --replica-cmds-style actions-and-responses --serve-info`. All are in the
  README.
- **B (only what our input needs, step 5):** `--write-raw-book-diffs
  --write-fills --batch-by-block --replica-cmds-style actions-and-responses
  --serve-info`. Decided here: blocks come from `replica_cmds`, diffs and fills
  from the batch files; statuses and misc events are not needed for the timed
  run. Changing B is one line in the script and a commit before the run.
- Not used: `--disable-output-file-buffering` (it adds IO cost to native and the
  session does not need line-by-line latency), `--write-trades` (README: fills
  override it).

**Does native accept `--batch-by-block` together with `--stream-with-block-info`?
UNCONFIRMED.** The README says only that `--stream-with-block-info` writes
events as processed "using the same schema as `--batch-by-block`"; it does not
say the two can be combined. The runbook does not rely on it. To check, outside
this session: start a node on a throwaway basis with both flags and look in
`~/hl/data/visor_child_stderr/{date}/` for an argument error in the first
minute, then compare one hourly file line with a batch file line. If Ahmed
wants it answered inside the session, it costs one extra restart in step 5.

## Capture list and expected paths

Under `~/hl/data/` (all from the README unless marked). An hourly directory is
`hourly/{date}/{hour}`, hour not zero padded, so sort with `sort -V`.

| Dataset | Path | Flag | Status |
|---|---|---|---|
| blocks with responses | `replica_cmds/{start_time}/{date}/{height}` | `--replica-cmds-style actions-and-responses` | README path. How many blocks one file holds: UNCONFIRMED, check `ls -l` in the first 10 minutes |
| book diffs | `node_raw_book_diffs/hourly/{date}/{hour}` | `--write-raw-book-diffs` | README |
| order statuses | `node_order_statuses/hourly/{date}/{hour}` | `--write-order-statuses` | README |
| fills | `node_fills/hourly/{date}/{hour}` | `--write-fills` | README |
| misc events | `misc_events/hourly/{date}/{hour}` | `--write-misc-events` | README |
| per-block timing | `node_fast_block_times/hourly/{date}/{hour}` | none known | UNCONFIRMED. Not in the README. The node that produced the first 2000 blocks (`REPORT.md`) ran with the `NODE_SETUP.md` flags and wrote it. Check in the first 10 minutes with `ls ~/hl/data`. If absent under set A the session stops: there is no native time to compare with. Next try: add `--stream-with-block-info`, and record that the sets then differ from METHOD.md |
| state snapshots | `periodic_abci_states/{date}/{height}.rmp`, every 10,000 blocks | none | README. Whether old ones are pruned: UNCONFIRMED; the script hard-links each one written since capture A started into `~/session1/abci` as it appears |
| state as JSON | `hl-node --chain Mainnet translate-abci-state <rmp> <out.json>` | | README. Done for the first and last state only (the plan asks for the translation of each; the rest stay `.rmp`) |
| L4 snapshot at first and last height | `hl-node --chain Mainnet compute-l4-snapshots <rmp> <out>` | | README gives the command, not the output format. UNCONFIRMED that `hl-node-convert --seed` reads it; step 6 shows it |
| local info (meta, spotMeta) | `POST http://localhost:3001/info` | `--serve-info` | README: subset of requests. UNCONFIRMED that `meta` and `spotMeta` are in the subset; `docs/dataset-format.md` says so. The script falls back to the public API and records which it used |

`hl-node` path: the child process, found with `pgrep -x hl-node` and
`/proc/<pid>/exe`. The process name and the path are UNCONFIRMED (README only
says the visor spawns the child); check with `ps -e | grep hl-` in the first
minute. The README gives `./hl-node` and `~/hl-node` in different sections.

## Checksum and version record

In `~/session1/binary-hash.txt` (sha256 of the running binary, its path, label,
time) at **start**, after the **restart** in step 5, and at the **end**; and
`binary-version.txt` from `hl-node --version` (UNCONFIRMED that the flag
exists; if the file is empty, write the output of `hl-node --help` by hand).
`flags-A.txt` and `flags-B.txt` hold the exact flags. A different hash at any
check stops the session (METHOD.md "What voids the comparison", 1). The visor
may upgrade the binary on a restart (README: it verifies `hl-node`; it does not
describe upgrades), which is why step 5 re-reads it.

## Memory and disk

- Disk: at least 100 GB free on the data volume, checked every minute.
- Memory: `MemAvailable` at least 4 GiB, checked every minute; native's major
  faults must not rise by over 1,000 per 60 s, three such stretches running. Both
  numbers are set in the script, not taken from data; they are the "memory
  pressure" stop. `memory-start.txt` holds the figures from step 3.
- The machine has 61 GB; the README asks for 128 GB. If step 3 shows pressure,
  the next ask is the same run on a 128 GB machine (the plan).
- `tune.sh` runs with `--hugepages 0` so no memory is taken from native.
  `capture-host.sh` runs before and after, into `host-before` and `host-after`.

## The three `apply_duration` tests (step 5)

1. **(a) flags on against off.** Native is restarted on set B and recorded for
   30 minutes. After the session, compare `apply_duration` per load bin with
   capture A. Files: `node_fast_block_times` since `test-restart.marker`
   against those inside `capture-A.start`..`capture-A.end`.
2. **(b) sum against CPU and wall.** Over 10 minutes of the B record the script
   writes the number of blocks and the sum of `apply_duration`, the process CPU
   seconds (`utime + stime` of the `hl-node` pid) and wall seconds, to
   `test-b.txt`. Reading: a sum near CPU seconds means `apply_duration` is most
   of what the process does; far below means work outside it.
3. **(c) catch-up.** The restart makes native catch up. The script waits up to
   15 minutes for the tip and writes the heights and time to
   `test-c-catchup.txt`; the catch-up `apply_duration` values are the fifth
   row and never go into an at-tip row.

What the tip means in code: the wall clock minus the L1 time that the local
node gives for `exchangeStatus` is between -2 and 10 seconds on 3 polls in a
row. While native catches up (step 2 and the restart in step 5) the newest
block written since the start must also be under 60 seconds old, because
whether the `exchangeStatus` time is L1 time or the server's own clock is
UNCONFIRMED. Check once by hand against the public API's latest block height,
which the plan asks for. Which public request gives it is also UNCONFIRMED; try
the explorer request in `docs/LATENCY_PROBE.md`.

## Stop conditions

Checked by the script at least every minute: sync over 120 minutes; binary hash
changed (start, restart, end); disk under 100 GB free; memory pressure (above);
total time over 6 hours since boot. A stop writes `STOPPED.txt`, stops native,
packs (step 7) and exits 3. Before the tip only the small records are packed.

- **Early sync stop.** From the first block applied after the start, the script
  measures the speed every 10 minutes (seconds of block time per second, from
  `node_fast_block_times`) and projects the minutes left, in `sync-time.txt`. It
  stops at a speed of 1 or less, at a projection over 120 minutes in all, or
  when no block was applied in 15 minutes. UNCONFIRMED: that native writes
  `node_fast_block_times` while it catches up. If it does not, this stop ends
  the session at 15 minutes.
- **Stall in capture A.** Every minute the newest written block must be a new
  one and under 60 seconds old. After 5 minutes without one the capture ends,
  the time goes to `capture-A.txt`, and what was captured is packed. Step 4 run
  again keeps the first start marker, captures what is left of the 120 minutes
  and records that a gap may exist.
- **Power-off timer.** The script sets the machine to power off 400 minutes
  after boot before it does anything else, reads it back at every check, and
  refuses to start without it.

The `$15` cap is the `aws` agent's to watch: the script has no price.

## What to copy back

Step 7 makes two archives and `SHA256SUMS` in `~/session1/out`, all for the
bucket:

- `session1-<utc>.tar.zst` (`.tar.gz` without zstd): the data files changed
  since `synced.marker`, which is set when the tip is first reached, plus
  `abci/` and `l4/`. Catch-up output, `input/`, `replay-out/` and `node.jsonl`
  are left out. An hourly file that was open at that moment is in it whole.
- `records.tgz`: the files at the top of `~/session1`, `host-before` and
  `host-after`. It is the only thing that goes to the Mac. A file over 50 MB is
  named, left out of it and put in the raw archive.

Each archive is read back (`zstd -t`, number of files against the list,
sha256); the results are in `pack.txt`. An error prints `PACK FAILED`, exits 4,
removes the bad archive and leaves the raw files on the disk: fix the cause and
run `--only 7` again. Native gets 5 minutes to stop before the pack; if it does
not, `pack.txt` says so.

Step 6 tool lines, written for `hl-node-convert` as in PR 111: strict about gaps
by default, no flag; `--allow-gaps` relaxes it. On a base without that flag the
script passes `--no-gaps` (same effect). The `p2-node replay` lines
`--seed-snapshot` and `--end-snapshot` **depend on the later seed-and-end-state
PR**; the script adds them only when the built tool lists them, and otherwise
the replay is not like-for-like. The replay also needs a `--grids` file
(`[{asset, coin, pxDecimals, szDecimals}]`) that no tool in the repo makes from
`meta.json`: make it on the Mac first and name it in `SESSION1_GRIDS`, or the
replay is recorded as not run. Step 6 only proves the pipeline on real data;
failures there are recorded in `step6.log`, not fixed on the host.

## Teardown (MANUAL, the `aws` agent)

After step 7 prints `SESSION OVER`: copy `out/` to the bucket in the same
region and compare checksums; copy `records.tgz` to the Mac; close inbound
4001 and 4002; stop the machine and confirm it stopped; write hours and the
bill estimate in the spend record and the ledger. If a run ends with an error,
`host/session1.sh --i-have-ahmeds-yes --only 7` stops native and packs.

## Cost

About $8: the plan's list price of $1.09 per hour (quoted 2026-11-19, not
re-checked) times 6 h is $6.54, plus about $1.5 of address, storage and
transfer. **Hard stop $15.** The `aws` agent re-reads the price before the
start. The 1,000 GB disk is paid whether or not this runs.

## Test

`bash host/session1_test.sh` (no host, no AWS): the dry run prints seven steps
with budgets, exits 0 and creates no file; no flag, both flags, an unknown
argument and a real run off Linux are refused. The preflight, timer, tip, sync
stop, stall, pack and detached start are run with stubs and a clock the test
moves. Nothing in it shows how the real node or systemd behaves.
