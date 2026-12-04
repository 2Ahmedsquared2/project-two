# Node feed: book and trades from the non-validator node, as fast as it can be read

Goal (Ahmed, 2026-11-29): the non-validator node path as fast as possible for
**reading market data**. Speed only; no block re-execution. Crate `hl-feed`.

## What it is

The node (`docs/NODE_SETUP.md`) appends one JSON line per batch of events to
hourly files. `hl-feed` follows those files in the reader's own process and
turns them into a best bid/offer per coin and a trade stream:

```
hl-node --write-raw-book-diffs --write-fills --stream-with-block-info --disable-output-file-buffering
   |  ~/hl/data/node_raw_book_diffs/hourly/{date}/{hour}     ~/hl/data/node_fills/hourly/{date}/{hour}
   v
Follower   busy-poll `read`, stamp CLOCK_REALTIME right after each read, split lines (no allocation)
   v
parse_line decode one line, hand each event over as it is decoded (no list of events built)
   v
Books      order-id index + price levels per coin  ->  FeedSink::bbo   (once per coin per line)
fills      the crossing side of each trade id      ->  FeedSink::trade
```

A strategy in the same process implements `hl_feed::FeedSink` and is called on
the reader's thread: no socket, queue or serialisation between the node's file
and the strategy. The `hl-feed` binary is the same engine writing JSON lines:

```bash
taskset -c 3 hl-feed live --diffs ~/hl/data/node_raw_book_diffs --fills ~/hl/data/node_fills \
    --coins BTC,ETH,SOL,HYPE > feed.jsonl 2> report.json
```

The directory names follow the node's mode: `--batch-by-block` (the Tokyo
box's unit) writes `node_raw_book_diffs_by_block` and `node_fills_by_block`,
`--stream-with-block-info` writes `node_raw_book_diffs_streaming` and
`node_fills_streaming`. Give the ones the node writes; the line schema is
the same.

```json
{"t":"bbo","coin":"BTC","bid":["100000","0.5"],"ask":["100010","0.1"],"block":1002,"recv_ns":1795089600140000000}
{"t":"trade","coin":"BTC","side":"B","px":"100010","sz":"0.1","time":1795089600100,"tid":77,"block":1002,"recv_ns":1795089600141000000}
```

`side` of a trade is the taker's. Prices and sizes are integers in units of
`10^-8` inside the process (no floats). Flags and the stderr report (counters,
`proc_ns`, `node_lag_ns`, `read_lag_ns`, `total_lag_ns`) are described at the
top of `crates/hl-feed/src/main.rs`.

## Measured off the node host (2026-11-29)

All on one Reason cloud box: AWS Ashburn (us-east-1), 4 shared cores, release
build, before the Tokyo node host was usable. The Tokyo numbers are in the
next section.

**Reader cost per line** (`hl-feed bench`, parse + book update + best
bid/offer check):

| input | n | p50 | p90 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| book diffs: repo fixture `bench/results/b2-warm-vs-cold-cloud-869b282/diffs.jsonl` (synthetic, 200 lines x 8 `new` events, 1,281 B/line), 200 rounds | 40,000 lines | 3.56 us | 3.83 us | 7.28 us | 11.6 us | 67 us |
| fills: `golden/race/node_fills_by_block_head.jsonl` (real, Hyperliquid's public bucket, 30 lines, 1,580 fills), 200 rounds | 6,000 lines | 13.1 us | 127 us | 173 us | 225 us | 275 us |

Book diffs: 267,000 lines/s, 342 MB/s on one core. The book-diff input is
synthetic and has no removes or updates; real lines are larger (the public
fills file: p50 1.9 KB, p99 31 KB per line).

**File pickup** (`hl-feed live --quiet`; a Python writer on the same box
appends 14 lines/s for 20 s and puts its clock in `local_time` just before
its `write`; `read_lag_ns` = our read stamp minus that):

| `--detect` | n | p50 | p90 | p99 | max |
|---|---|---|---|---|---|
| `busy-poll` | 280 | 43 us | 97 us | 138 us | 193 us |
| `poll` (100 us sleep) | 280 | 110 us | 173 us | 230 us | 271 us |

This includes the writer's own time between its stamp and its `write`
returning, on a shared box; it is a ceiling for the reader, not a node number.

**Public API, how old data is on arrival** (`scripts/public_api_latency.py`,
150 s, one WebSocket; lag = arrival on this box minus the frame's block time):

| | channel | n | min | p50 | p90 | p99 | max |
|---|---|---|---|---|---|---|---|
| mainnet, BTC ETH SOL HYPE | `bbo` | 2,799 | 212 ms | 264 ms | 320 ms | 478 ms | 556 ms |
| | `trades` | 429 | 220 ms | 276 ms | 335 ms | 478 ms | 557 ms |
| | `l2Book` | 48 | 311 ms | 328 ms | 358 ms | 416 ms | 416 ms |
| | REST `l2Book`, age of the book in the answer | 40 | 272 ms | 518 ms | 744 ms | 781 ms | 781 ms |
| testnet, BTC ETH SOL | `bbo` | 401 | 292 ms | 333 ms | 390 ms | 866 ms | 943 ms |
| | `trades` | 196 | 296 ms | 337 ms | 393 ms | 909 ms | 965 ms |
| | `l2Book` | 84 | 348 ms | 370 ms | 432 ms | 463 ms | 463 ms |
| | REST `l2Book`, age | 40 | 335 ms | 602 ms | 852 ms | 960 ms | 960 ms |

REST round trip: p50 228 ms mainnet, 226 ms testnet. Caveats: the box is in
Virginia, so the network path from the API to here is in every number (a
Tokyo host will see less); the box's clock sync could not be checked (no
`chronyc`), and lag is this clock minus block time.

**One real node's write delay** (not ours): in the 30 public-bucket lines,
`local_time - block_time` is min 173 ms, p50 230 ms, max 604 ms. That node
writes by block, is Hyperliquid's own and is not tuned for latency, so this
is a hint about the scale, not our node's number.

## Measured on the Tokyo node host (2026-11-30)

Host: `m8i.4xlarge` in `apne1-az1`, hl-node binary index 121, no host tuning,
no isolated cores, the node's order statuses and `replica_cmds` output left
on. chrony on Amazon Time Sync, offset under 5 us before and after every
run. Mainnet, read only. Release binaries built from this branch. Raw
reports: `bench/results/node-feed-tokyo-20261130/`.

**Node vs public WebSocket, per block.** Three 10-minute runs. `hl-capture
node` on the node's raw book diffs and `scripts/public_api_latency.py --out`
(BTC, ETH, SOL, HYPE; `l2Book`, `trades`, `bbo`) on one clock, joined on
block time by `hl-latency`. Lead = public arrival minus node arrival;
positive = node first.

| run (UTC) | peer feeding the node | node flags | matched blocks | node first | lead p50 | p90 | p99 | min | max |
|---|---|---|---|---|---|---|---|---|---|
| 1, 02:25 to 02:35 | `63.254.163.216` (the node's own pick) | `--batch-by-block` | 6,924 | 445 (6.4%) | **-95 ms** | -26 ms | +128 ms | -733 ms | +311 ms |
| 2, 02:58 to 03:08 | `172.111.180.250` (pinned) | `--batch-by-block` | 6,822 | 6,616 (97.0%) | **+27 ms** | +76 ms | +242 ms | -2,494 ms | +471 ms |
| 3, 03:13 to 03:23 | `172.111.180.250` (pinned) | `--stream-with-block-info --disable-output-file-buffering` | 6,933 | 6,882 (99.3%) | **+44 ms** | +92 ms | +235 ms | -868 ms | +408 ms |

Read it as: left to choose its own peer the node was behind the public
WebSocket; pinned to a peer that had been fast on 26 Nov it was ahead in 97%
of blocks; streaming mode added about 17 ms more at the median. One run of
each, 10 minutes each, one day: the size of the lead is not established, the
direction of each step is. The percentiles are of the lead as defined
(p90 +76 ms means one block in ten had the node 76 ms or more ahead); the
worst block of run 2 was 2.5 s behind. Blocks seen by the node only
(1,577 / 1,682 / 1,104) had no frame for the four coins; blocks seen by the
WebSocket only: 2 / 2 / 32. In runs 1 and 2 `hl-capture` ran in `poll` mode
(100 us sleep, it had one CPU); in run 3 `busy-poll`.

**Age of data on arrival** (arrival minus block time, p50 / p90 / p99 in ms):

| source | run 1 | run 2 | run 3 |
|---|---|---|---|
| node line read by `hl-feed` (`total_lag_ns`) | 346 / 420 / 509 (n 8,501) | 179 / 245 / 468 (n 8,504) | 182 / 223 / 349 (n 4,000,000 kept of 8,432,005 lines) |
| node write stamp only (`local_time - block_time`) | 340 / 384 / 491 | 176 / 201 / 466 | 182 / 223 / 349 |
| public WebSocket `bbo` | 253 / 335 / 490 (n 19,446) | 213 / 277 / 447 (n 17,589) | 220 / 276 / 411 (n 18,534) |
| public WebSocket `trades` | 271 / 362 / 521 (n 2,191) | 226 / 289 / 461 (n 1,899) | 229 / 286 / 439 (n 2,971) |
| public WebSocket `l2Book` | 316 / 366 / 495 (n 192) | 253 / 338 / 406 (n 196) | 268 / 303 / 455 (n 196) |
| public REST `l2Book`, age of the answer | 490 / 717 / 787 (n 30) | 479 / 689 / 774 (n 30) | 493 / 701 / 757 (n 30) |

REST round trip from the box: p50 12 ms in all three runs. In batch mode a
line is one block; in streaming mode a line is one event, so run 3's node
rows are weighted by events, not blocks. The delay is in the node receiving
the block, not in our reader: the node's own write stamp carries almost all
of it.

**The peer decides the node's delay.** `local_time - block_time` in
`node_fills_by_block`, in 10-minute buckets, by the peer the node's log
shows it streaming from (the 26 Nov files were still on the disk):

| when (UTC) | peer | blocks per bucket | p50 across buckets |
|---|---|---|---|
| 26 Nov 00:50 to 01:09 | `172.111.180.250` (its own pick that day) | 7,256 to 8,491 | 169 to 176 ms |
| 26 Nov 01:30 to 02:53 | `206.223.226.137` (its own pick) | 8,366 to 8,526 | 219 to 226 ms |
| 30 Nov 02:30 to 02:39 | `63.254.163.216` (its own pick, 2.3 ms ping) | 5,913 | 341 ms |
| 30 Nov 02:58 to 03:08 | `172.111.180.250` (pinned) | 8,504 (one bucket, book diff lines, run 2) | 176 ms |

The same peer gave the same delay four days apart and across the binary
change from 120 to 121, and a peer 2 ms away was the slowest: what matters
is how far the peer is from the validators, not how near it is to us. The
node takes whichever peer is not full when it starts. Pinning was done with
`override_gossip_config.json`: `root_node_ips` limited to the two fast
peers and `try_new_peers` false. With that file the node has nowhere else
to go if both refuse it, and nothing here measures how long a pinned peer
stays fast. The box was left on its original settings; the pinned file and
the streaming unit are saved on it in `/var/p2/feed/` with a `README.txt`.

**Reader cost on our node's real lines.** A real book-diff line carries every
coin: 20,000 lines of `node_raw_book_diffs_by_block/hourly/20261126/2` are
2.85 GB (143 KB and 966 events per line on average).

| | n | p50 | p90 | p99 | p99.9 |
|---|---|---|---|---|---|
| `hl-feed bench`, book-diff line, 4 coins kept (3 rounds) | 60,000 | 209 us | 523 us | 1.11 ms | 1.87 ms |
| `hl-feed bench`, fills line | 60,000 | 2.7 us | 13.8 us | 37.5 us | 98 us |
| `hl-feed live`, batch mode, book-diff line of one block (`proc_ns`, run 1) | 8,501 | 298 us | 814 us | 1.86 ms | 3.14 ms |
| `hl-feed live`, streaming mode, line of one event (`proc_ns`, run 3) | 4,000,000 | 0.50 us | 0.70 us | 1.0 us | 2.3 us |
| node write stamp to our read (`read_lag_ns`), batch mode, run 1 | 8,501 | 0.59 ms | 75 ms | 115 ms | 200 ms |
| node write stamp to our read (`read_lag_ns`), streaming mode, run 3 | 4,000,000 | 2.3 us | 3.1 us | 6.1 us | 21 us |

548 MB/s on one core; 89% of the events on a line are for coins we do not
keep and are parsed only to be skipped. No bad line, bad event or oversized
line in 28,501 real lines. The 3.6 us figure in the section above is for a
1.3 KB synthetic line and does not describe real lines. In batch mode
`read_lag_ns` has a long tail (one line in ten is read 75 ms or more after
its `local_time`) that is not explained: a torn line was completed within
0.5 ms in all 45 cases watched, so the node stamps `local_time` well before
it writes some lines. In streaming mode with file buffering off the tail is
gone and our read follows the node's stamp by 2 us at the median.

**How the node writes its files** (file size polled every 0.2 ms for 20 s):
`node_raw_book_diffs_by_block` grew 296 times (chunk p50 128 KB) and
`node_fills_by_block` 97 times; `node_trades_by_block` grew only twice, by
16,380 bytes each time. The trades file is buffered and flushed about every
16 KB, so it must not be used for timing: read trades from the fills file,
as `hl-feed` does.

## Not measured

- Node vs public API on one host: measured on 2026-11-30, see "Measured on
  the Tokyo node host" above. Still open there: runs of an hour or more and
  on more than one day, how long a pinned peer stays fast, other peers,
  trades paired by trade id, and a host with isolated cores.
- Allocation on the hot path: book levels and the order index allocate as
  they grow. Not gated with `hl-alloc-gate`.

## Limits

- **The book starts empty.** An order already resting when the reader starts
  is unknown until it is updated; removing it is a counted no-op
  (`unknown_removes`). The book is therefore a subset of the real one, never
  more, and the best bid/offer can sit behind the real one until the old
  orders at the top have gone. Seeding from an `l4Snapshots` file (parser
  exists in `hl-node-convert`) is the fix; not built.
- A line the node's writer tore is counted (`bad_lines`); events before the
  tear were already applied.
- Hourly rotation: a newer file is looked for every `--rescan-ms` (default
  20) while the current file is quiet, so the first lines of an hour can be
  late by that much.
- One thread reads both directories in turn.
