# Project Two

An open-source, non-validator Hyperliquid node in Rust that replays HyperCore
blocks and serves L2/L4 order books, built to be faster than the official
`hl-node`. Before any speed work there has to be something to be correct
against; this repository starts there.

## Phase 1: ground truth and the checker

| crate          | what it is                                                                                     |
|----------------|------------------------------------------------------------------------------------------------|
| `hl-book-ref`  | The simplest correct reference order book: a `BTreeMap` per side keyed by integer price ticks, each level a FIFO queue, plus an order-id index. Insert, insert-before, cancel, resize, L2 top-N aggregation, and replay matching (GTC/IOC/ALO, price-time priority). Integer ticks and lots only; floats are banned by `clippy.toml`. Every faster design is diffed against this. |
| `hl-dataset`   | A versioned JSON Lines format (v2) for a recorded dataset: blocks with raw transactions and per-order effects, plus `l2_book` / `l4_book` states per asset, integer ticks/lots with audit decimal strings. Validating reader and writer, and `hl-convert` from the public-data capture. Spec: [docs/dataset-format.md](docs/dataset-format.md). |
| `hl-latency`   | Joins arrivals of the same block from our node's output and from the public WebSocket (block time key, one host clock) and reports the node's lead: p50/p90/p99/p99.9. Plan: [docs/LATENCY_PROBE.md](docs/LATENCY_PROBE.md). |
| `hl-alloc-gate` | Test-only gate: `assert_no_alloc_after_warmup` fails a test when a hot-path tick touches the heap after warmup (counting allocator, per thread). Dev-dependency only. |
| `hl-order`     | Testnet-only signer and order client: limit order (Alo/Gtc/Ioc), cancel by oid, `scheduleCancel`. Byte-identical to the Python SDK by golden vectors; no transport, nothing sent. Mainnet is not constructible. [docs/ORDER_CLIENT.md](docs/ORDER_CLIENT.md). |
| `hl-replay`    | End-to-end replay harness: node line seen -> parsed -> book -> decision -> signed -> bytes handed to a loopback socket, timed into HDR histograms (p50 to p99.99, max, count) per runtime arm (busy-poll, tokio, compio, file tailing). Loopback only; stages labelled real / stub / prototype. [docs/REPLAY_HARNESS.md](docs/REPLAY_HARNESS.md). |
| `book-check`   | Replays a dataset through one candidate book per asset and reports the first divergence: block, coin, side, price level and the field that differs (size, order count, queue position). Exits non-zero on divergence. `--replay` replays raw signed actions per [docs/ACTION_ORDERING.md](docs/ACTION_ORDERING.md) (the spec of record). |
| `hl-feed`      | Fast market-data reader over the node's output files: follows `node_raw_book_diffs` and `node_fills`, keeps an L2 book per coin and reports best bid/offer changes and trades to an in-process sink or as JSON lines. Reads only, no block re-execution. Measurements and limits: [docs/NODE_FEED.md](docs/NODE_FEED.md). |
| `hl-node-convert` | Converts `hl-node` output (raw book diffs, order statuses, `l4Snapshots` seed and check books) into a v2 dataset of per-order ops that `book-check` verifies. Schemas, sources and open questions: [docs/dataset-format.md](docs/dataset-format.md#converting-hl-node-output-hl-node-convert). |

`golden/` holds hand-built datasets (L4 and L2) with known expected books and
deliberately corrupted copies that the checker must catch
([golden/README.md](golden/README.md)).

Out of scope for this phase, on purpose: latency work, pre-allocation,
array-vs-tree book layouts, networking, replaying raw actions (needs the
unverified oid-assignment rule).

## Build and check

Rust toolchain is pinned in `rust-toolchain.toml`. The whole local gate:

```bash
scripts/check.sh
```

which runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test`, `cargo doc` and the golden vectors. There is no CI on GitHub for
now (no Actions minutes); every PR description carries the output of this
script, with the failing test shown before the code that made it pass.

```bash
cargo run -p book-check -- path/to/dataset.jsonl [--candidate ref]
cargo run -p book-check -- path/to/dataset.jsonl --replay [--no-stp] [--no-compare]
```

Exit codes: 0 clean, 1 divergence or an op the candidate rejected, 2 usage or
unreadable dataset.

## Working rules

- Test-driven: the failing test is written and run before the code.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` clean.
- `#![forbid(unsafe_code)]` workspace-wide for now.
- Read-only against Hyperliquid: no keys, no signing, no orders.
- Facts about the protocol are cited or marked unverified.

## Licence

Dual-licensed under MIT or Apache-2.0, at your option. See
[LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).

## Phase 2 (in progress)

- Running the reference `hl-node`: [docs/NODE_SETUP.md](docs/NODE_SETUP.md) (needs a host; approval pending).
- Node vs public WebSocket latency: [docs/LATENCY_PROBE.md](docs/LATENCY_PROBE.md), crate `hl-latency`.
- HFT path (node output to strategy ring to order, tick-to-order measurement): [docs/HFT_PATH.md](docs/HFT_PATH.md).
- NautilusTrader feed interface: [docs/NAUTILUS_FEED.md](docs/NAUTILUS_FEED.md).
- Testnet order path, step 1 (offline signer, nothing sent): [docs/ORDER_CLIENT.md](docs/ORDER_CLIENT.md), crate `hl-order`.
- Node market-data reader (book and trades from the node's files) and public API latency: [docs/NODE_FEED.md](docs/NODE_FEED.md), crate `hl-feed`.
