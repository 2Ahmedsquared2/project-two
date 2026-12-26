# Benchmark method (lane 3)

Written and committed before any counted run. A number is reported only with
its n, host, setup and the command that produced it; raw data goes under
`bench/results/<run>/`.

## B1. Block execution: our engine vs native hl-node (the headline)

**State of this today.** Nothing has been measured against native at the tip:
the number to beat does not exist yet. The only native times we hold are from
a node that was catching up ([REPORT.md](REPORT.md), "Native timing") and are
not a baseline. Today's engine also does less work than native: it models the
order book only, with no margin, balances or account limits, and can reproduce
at most 106 of 2,000 real blocks. A time from it is not comparable with
native's. This page makes no speed claim.

Host session 1 ([SESSION1.md](SESSION1.md)) does not change that. It records
native and runs nothing of ours. A comparison needs both sides on one machine, so
it is not part of that session, and a replay of the recording on another machine
is void as a comparison (rule 2 below).

The window of session 1 is 20,100 blocks: 100 for the warm-up of a counted run
(`--window-blocks 100`) and 20,000 after it. Fixed on 2026-12-14, before any run
it applies to. 20,000 fill the peak bin only when nearly every block counts, and
may be too few for the burst bin. Such a bin reads "not measured".

The rules below are fixed before anyone measures. A change to one is a commit
to this page with its reason, made before the run it applies to. Changing a
rule after seeing that run's times voids the run.

### The number

Execution time per block in milliseconds: ours against native's own
`apply_duration`, over the same mainnet heights, on the same Tokyo host. It is
not "block arrives to book updated": our input is native's block file, written
by the node we compare with, so this number cannot show that we see a block
sooner. Every table is titled "execution only, input from native's block file".

| | Ours: `parse_exec_ns` | Native: `apply_duration` |
|---|---|---|
| Start | `Instant::now()` just before `decode_block`, with the block's raw `replica_cmds` line already in memory | not documented |
| End | a clock read just after `execute_block` returns its responses and book diffs | not documented |
| Covers | JSON decode, building the engine input, executing every action, building responses and diffs in native's JSON shape | not known. Read per height from `node_fast_block_times`, in seconds |
| Does not cover | reading the file, recovering signatures (the `user` comes from native's record), comparing with native, resync, writing output | not known. Open: signature recovery, output writing, work done before the block is applied |

- `exec_ns` (`execute_block` alone) is printed beside ours and is never the
  headline. Native is believed to receive blocks in binary form, so charging
  ourselves the JSON decode works against us.
- Each side is a duration from its own process. No timestamp of one process is
  subtracted from the other's.
- Native's number is never estimated or taken from the wall time of its file
  output. With no `apply_duration` for a height, that height has no native
  sample and leaves both columns.
- Before any speed row, three tests on the host say what `apply_duration`
  covers, and the table above is updated from them: (a) the same load bins with
  every write flag on and with only the flags the run needs; (b) the sum of
  `apply_duration` over 10 minutes against the process's CPU time and wall
  time; (c) its values during catch-up after a restart. If signature recovery
  is inside it, recovery joins our span. If the tests cannot tell, no "faster"
  claim is made.

### Input and the native run

- **Blocks**: a contiguous range from `replica_cmds` written with
  `--replica-cmds-style actions-and-responses`, starting right after a
  `periodic_abci_states/{date}/{H}.rmp` snapshot, plus `node_raw_book_diffs`
  and `node_fills` written with `--batch-by-block`. Block height = H + line
  index; alignment checked by block time on every block (`ReplayBlock::new`).
  The range is named by first and last height before any time is looked at.
- **At the tip**: native's samples come from a node keeping up with the chain,
  within a few blocks of the public API at the start and end of the window.
  Catch-up blocks go in their own row.
- **Flags**: the timed native run has only the write flags that the input and
  the sameness checks need. The full flag line is stored. What the flags cost
  native, from test (a), is printed under the table, because we write no files.
- **Native version**: the sha256 and version string of the `hl-node` binary,
  read at the start and at the end of the capture. `hl-visor` can upgrade it.
  A result holds for that build only and names it.
- **Host**: both sides on the same Tokyo machine, never at the same time.
  While native is timed, no probe, replay or build of ours runs there.
  `host/capture-host.sh` before and after each run (stored with the run),
  `host/tune.sh` applied and its output stored. Pinning and memory locking on
  our side are printed, since native runs without them. The host has less
  memory than the 128 GB native's README asks for, so memory headroom and
  native's major faults are recorded.

### Which blocks count

A block counts only if all of these hold:

1. Our per-action responses equal native's `resps` exactly (JSON equality).
2. Our book diffs equal native's for that height exactly, in order, with the
   same order ids and `insertBefore`.
3. Our fills equal native's `node_fills` for that height.
4. The engine answered no action with `Unsupported`.
5. It lies in a stretch that began from a confirmed state, with no resync
   since. A resync (book set from native's diffs after a mismatch) ends the
   stretch. The next one starts only at a later native snapshot our whole
   state was seeded from or found equal to.

A height that native recorded twice, as it may after a restart, has no native
sample: which of its two times is the right one cannot be told. It leaves both
columns and is named, and it lowers the coverage.

A missing native record is a mismatch, and a check that compared nothing is a
failure. A block that does not count gets no sample in either column and is
listed under its first cause. State checks on top of the per-block ones: the
L4 book with queue order at the start and end of the window, and account state
against native's translated snapshot every 10,000 blocks.

**Coverage**: at least 99 % of the blocks in the claim's scope must count.
Below that the table is a coverage report and carries the words "NOT a
like-for-like claim". Coverage is printed per load bin as well.

### How complete the engine must be

| Level | Engine models | Scope of a claim | Speed row |
|---|---|---|---|
| 0 (today) | order book only | none | never |
| 1 | book plus the account state that accepts or rejects orders: perp margin, spot balances, open-order limit, reduce-only, minimum value, reference-price band, expiry | "on blocks made only of order flow": order, cancel, cancelByCloid, modify, batchModify, noop | allowed |
| 2 | every action type | every block in the window | allowed |

Open for level 1: blocks with other action types sit between the order-flow
blocks and change balances and positions, which book diffs do not carry. How
those changes enter our state without a resync has to be written here before
a level 1 run. Until it is, there is no level 1 speed row.

### Load bins and sample sizes

Bins are cut once, on every block of the window (counted or not), by actions
per block, ties broken by height:

| Bin | Blocks |
|---|---|
| idle | lowest 10 % |
| expected | 40th to 60th percentile |
| peak | top 1 % |
| burst | blocks inside the busiest 1 % of one-second windows (whole seconds of block time, ranked by total actions) |
| catch-up (extra row) | native's times while catching up against ours fed back to back; not part of the verdict |

Peak and burst can share blocks. All counted blocks together are a separate
row.

- A bin needs at least 200 counted blocks, each with a native time. Under 200,
  or at zero, it reads "not measured". The floor counts different blocks, so
  running the same blocks in more passes does not reach it.
- Bin sizes round down. Peak is 1 % of the window, so the window (the blocks
  after the warm-up) needs at least 20,000 blocks, and more when not all of
  them count. Burst is 1 % of the seconds that hold a block: at 70 ms a second
  holds 14 or 15 blocks, so 200 blocks need 14 or 15 such seconds and the
  window 1,500 seconds to be sure, about 21,500 blocks. Of two seconds with
  equal load the earlier one is taken.
- Each row gives n, median, p90, p99, worst and mean for both columns over the
  same heights. Percentiles are nearest-rank. At n = 200 only two samples lie
  above p99, so n is always printed beside it.

### Our passes

- **Headline: one paced pass** (`--paced spin|sleep`), run before the prewarm
  and the pooled passes. Each counted block runs once, in a process that has
  never executed it, fed at the recorded gaps between block times (about
  70 ms). Native runs each block once, with idle time in between; this is the
  same schedule. Loading does decode every line once, to check that it lines up
  with native's files, so the decoder has seen each block; the engine has not.
  During the pass a line is decoded once, inside the timed span. The pass reads
  one block ahead, between two spans: the next raw line, not decoded, and
  native's diffs for it. The block we compare with is built after the clock
  stops. A pass whose blocks are not the ones loading saw ends with an error.
- **Its warm-up** is the first `--window-blocks` blocks of the same pass, run
  through the same engine on the same schedule, so the state at the first
  counted block is right and no block runs twice. They are in no bin. The run
  is refused with 0 warm-up blocks, or with no block left after them.
- **Its schedule** is fixed from the first block: a late block does not move
  the ones after it. How late each block was released is stored (`lag_ns`), and
  the report gives the number over 1 ms late and the worst. Lateness is printed
  beside the execution time and never added to it.
- **Its wait** (spin or sleep) has no default and is printed in the report.
- **What it counts**: a block that was reproduced, after the warm-up, with no
  resync before it in the run, in an `hl-exec` run seeded from a native
  snapshot with no skipped order. The tool cannot confirm the state again in
  the middle of a run, so the first resync ends the counting, also when it
  falls in the warm-up. Without a seed, or with `null` or `echo`, no block
  counts.
- **Second row: pooled passes**, always labelled as such, never the headline.
  They run the same blocks repeatedly, which warms our caches in a way native
  never gets. They take no sample after a resync either. The next two bullets
  apply to this row; pin, mlock and load come before the paced pass too.
- **Warm-up of the pooled passes**: gate steps pin (hot thread on its own core), mlock
  (`--require-mlock` on the bench host: RLIMIT_MEMLOCK must be unlimited, or
  the gate fails), load, prewarm (`--prewarm-passes`, default 2 full untimed
  passes); then `--window-blocks` blocks at the start of every counted pass
  are warm-up. A step passes only after it ran. A step the run did not ask for
  (no `--core`, no `--require-mlock`, `--prewarm-passes 0`) is not a gate step:
  `warm.txt` lists it as not requested or not required. A failed pin or
  required mlock ends the run with exit 1 before the prewarm.
- **Passes**: at least 5 counted passes (`--passes`, default 10), each with a
  fresh engine; worst case reported as the range of per-pass maxima. Pass
  order is fixed. Native is not alternated with ours: it ran each block once,
  live, before our passes.

### What "faster" means

Ours is lower than native at the median and at p99 in all four load bins
(idle, expected, peak, burst), with the coverage rule met and nothing below
having voided the run. If a bin reads "not measured", the result names the
bins it holds for and is not called "faster" without them. The claim carries
its scope (level 1 or 2), the heights, n per bin and the native build.

### What voids the comparison

No speed row is printed from a run where any of these happened. The run is
kept and listed with the reason.

1. The `hl-node` hash or version changed between start and end, or was not
   recorded.
2. The two sides ran on different machines or at the same time, or other work
   of ours ran while native was timed.
3. The two columns cover different heights.
4. A sameness check compared nothing, or passed with a wrong diff planted.
5. A resync happened inside a counted stretch, or a counted block had an
   `Unsupported` action.
6. Catch-up blocks are in an at-tip row.
7. What `apply_duration` covers was not tested on that build.
8. Native was short of memory: major faults kept rising during the window.
9. The process had run a counted block before its paced pass.
10. The window, bins, floor or coverage rule changed after times were seen.

### Stored per run

`report.txt`, `blocks.csv` (pass, height, phase, reproduced, actions, exec_ns,
parse_exec_ns) for the pooled passes, `paced.csv` (height, block_time_ns,
actions, counted, lag_ns, exec_ns, parse_exec_ns, native_apply_ns; the window
only, native's column empty where it has no time), `warm.txt` (gate report,
pin, mlock outcome), host captures, git SHA, `hl-node` binary sha256 and
version at start and end, native's flag line, input file names and sha256.

### What the tools do not do yet

`p2-node replay` runs the paced pass, the load bins with the 200-block floor,
the join with native's times, the seed and the whole-book end check. Missing:

- **Fills**: ours are not compared with `node_fills`, so rule 3 of "Which
  blocks count" is not checked and the report says so.
- **The catch-up row.**
- **Account state**: not modelled, so not compared either.
- **The cause list**: blocks that do not count are a number per bin, and a 0 in
  `paced.csv`, without the first cause.
- What `apply_duration` covers, native's build and its flags are not read by
  the tool. The report names them as not checked.

The coverage printed under the bins is blocks that count and have a native time,
over all blocks of the window. Under 99 %, without `--native-times`, or when the
end check failed or was not run, the table carries "NOT a like-for-like claim"
with the reason. No report says "faster".

The end check runs the blocks once more, untimed, from the same start and
compares that book. It is not the book of the paced pass itself.

### Other latency pages measure other things

[LATENCY_PROBE.md](../LATENCY_PROBE.md) times native's output file against the
public WebSocket. [HFT_PATH.md](../HFT_PATH.md) times a line read to an order
sent, and calls removing the file hop the "faster than hl-node" path. Neither
number is this one and neither may be quoted for it. Their capture setup uses
`--stream-with-block-info`; B1 needs `--batch-by-block`. Whether native accepts
both flags together is not documented, so a B1 run does not assume it.

## B2. Warm-up effect (cold vs warm first-N blocks)

Shows what each warm-up step buys on our hot path; not a comparison with
anyone.

- `bench/warm-vs-cold.sh OUT TRIALS N CORE SEED`: per round, the 5
  configurations (`cold`, `warm`, `warm-no-pin`, `warm-no-arena`,
  `warm-no-prewarm`) run in a seeded shuffled order, one fresh process per
  trial; `TRIALS` rounds.
- Hot path per block: decode `replica_cmds` line, build engine input, apply
  the block's book diffs to the Phase 1 reference book (`hl-book-ref`),
  scratch writes into the arena. A stand-in for `execute_block` until
  `hl-exec` lands.
- Prewarm uses a different synthetic block set (seed 99) than the measured
  one (seed 11), so the measured blocks are never seen before; the book is
  reset after prewarm.
- A trial prints its samples or none: a measured or prewarm set that is empty,
  has a line that does not decode, a height with no native diffs, a diff that
  cannot be applied (price, size, side, or refused by the book), or a block
  time other than its diffs' ends the trial with exit 1 and no CSV line.
  `--prewarm 0` with a configuration that prewarms is a usage error (exit 2).
- Each file's first block is height H + 1. H is 0, as `gen` writes it, unless
  `--snapshot-height` (measured set) or `--prewarm-snapshot-height` (prewarm
  set) gives another.
- Reported per configuration: event 0, events 1-9, events 0..N-1 (p50, p90,
  p99, max over all trials' samples) plus per-trial `getrusage(RUSAGE_THREAD)`
  minor/major faults and involuntary switches over the measured window.
- `mlockall` is in the matrix only where RLIMIT_MEMLOCK is unlimited.
- Input is synthetic (`p2-node gen`), so B2 numbers say nothing about mainnet.

## Dropped (lead planner re-plan, 2026-11-20)

The output-file pipeline comparison and the `order_book_server` head-to-head
are no longer goals: reading hl-node's output cannot show we execute blocks
faster than hl-node.
