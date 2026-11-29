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

```json
{"t":"bbo","coin":"BTC","bid":["100000","0.5"],"ask":["100010","0.1"],"block":1002,"recv_ns":1795089600140000000}
{"t":"trade","coin":"BTC","side":"B","px":"100010","sz":"0.1","time":1795089600100,"tid":77,"block":1002,"recv_ns":1795089600141000000}
```

`side` of a trade is the taker's. Prices and sizes are integers in units of
`10^-8` inside the process (no floats). Flags and the stderr report (counters,
`proc_ns`, `node_lag_ns`, `read_lag_ns`, `total_lag_ns`) are described at the
top of `crates/hl-feed/src/main.rs`.

## Measured (2026-11-29)

All on one Reason cloud box: AWS Ashburn (us-east-1), 4 shared cores, release
build. Nothing here was measured on the Tokyo node host: its disk is full and
it is stopped (see "Not measured").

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

## Not measured

- **Node vs public API on one host.** This is the result that matters and it
  is not in this document. It needs the Tokyo node running. When it is:

  ```bash
  taskset -c 3 hl-feed live --diffs ~/hl/data/node_raw_book_diffs --fills ~/hl/data/node_fills \
      --coins BTC,ETH,SOL,HYPE --quiet --duration-s 600 2> node-report.json &
  scripts/public_api_latency.py --duration-s 600 --out ws.jsonl > ws-report.json
  ```

  `total_lag_ns` in `node-report.json` and `lag_ms` in `ws-report.json` are
  both "arrival minus block time" on one clock, so their difference is the
  node's lead. For a per-block pairing, run `hl-capture node` beside it and
  give its output plus `ws.jsonl` to `hl-latency` (`docs/LATENCY_PROBE.md`).
  The script needs Python's `websockets` on the host.
- Our node's real `node_raw_book_diffs` and stream-mode `node_fills` lines:
  the parsers are tested on the repo's fixtures and the public by-block fills
  file, not on our node's files.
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
