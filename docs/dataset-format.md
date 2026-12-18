# Dataset format, version 2

A dataset is the ground truth `book-check` replays against: a contiguous run
of HyperCore blocks, each with the transactions it carried and (when the
capture knows them) the per-order effects on each asset's resting book, plus
recorded book states after some or all blocks. Version 2 follows the Hyperliquid
Reason's capture brief (Brief #1): two record families keyed by height
(blocks and book states), explicit `l2` vs `l4` book kinds so the same checker
handles public L2 snapshots now and node L4 data later, an asset table in the
header, and integer ticks/lots with the source decimal strings kept for audit.

The reader and writer live in the `hl-dataset` crate, which enforces every rule
below. This document is the contract; the crate's tests
(`crates/hl-dataset/tests/format.rs`) pin the exact bytes. Version 1 (single
asset, L4 only) is not read; no v1 data was ever captured.

## Encoding

JSON Lines: one JSON object per line, `\n`-terminated, UTF-8. Every line has a
`kind`. Prices are integer **ticks** and sizes integer **lots**, scaled per
asset (below). Floats never appear. Decimal strings may appear beside integers
(`px`, `sz`) for audit; the reader checks that they convert exactly to the
integer beside them.

## Ticks and lots

For an asset with `sz_decimals` (Hyperliquid `szDecimals`):

- `size = sz_lots / 10^sz_decimals`
- `price = px_ticks / 10^max_price_decimals`, where `max_price_decimals` is
  `6 - sz_decimals` for perps and `8 - sz_decimals` for spot.

Source: Hyperliquid docs, "Tick and lot size"
(<https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size>).
Every valid price is a whole number of ticks on this grid; the additional
5-significant-figure limit on prices only removes grid points, so it does not
change the scaling. Conversion is exact string arithmetic
(`hl_dataset::decimal`): trailing zeros are accepted, any other excess digit,
sign, exponent or whitespace is rejected.

## Records

### `header` (first line, exactly once)

```json
{"kind":"header","format_version":2,"chain":"mainnet","first_height":100,"source":"explorer blockDetails + info l2Book, 2026-11-09","assets":[{"asset_index":0,"name":"BTC","sz_decimals":5,"is_spot":false,"max_price_decimals":1}]}
```

| field            | type   | meaning                                                                 |
|------------------|--------|-------------------------------------------------------------------------|
| `format_version` | u32    | Must be `2`. Checked before anything else.                              |
| `chain`          | string | `mainnet`, `testnet`, or a label for synthetic data.                    |
| `first_height`   | u64    | Height of the first `block` record.                                     |
| `source`         | string | Free-text provenance. Not parsed.                                       |
| `assets`         | array  | Every asset whose ops or books appear. `asset_index` unique.            |

`AssetMeta`: `asset_index` (u32; perp = position in `meta.universe`, spot =
10000 + spot index), `name`, `sz_decimals`, `is_spot`, `max_price_decimals`
(must match the rule above; the reader rejects a mismatch).

Any other header key is preserved verbatim (`Header::extra`). Only the header
has this: in a `block`, `l4_book` or `l2_book` record, and in every tx, op,
level and order inside one, a key this document does not list is an error.

### `block`

```json
{"kind":"block","height":100,"time_ms":1700000000000,"hash":"0x…","proposer":"0x…","txs":[{"time_ms":1700000000000,"user":"0x…","hash":"0x…","error":null,"action":{"type":"order","orders":[…],"grouping":"na"}}],"ops":[{"asset":0,"op":"insert","oid":1,"side":"bid","px":1000,"sz":5}]}
```

| field      | type           | meaning                                                         |
|------------|----------------|-----------------------------------------------------------------|
| `height`   | u64            | `first_height` for the first block, then `+1` each.             |
| `time_ms`  | u64, optional  | Block time (explorer `blockTime`).                              |
| `hash`     | string, opt.   | Block hash.                                                     |
| `proposer` | string, opt.   | Proposer address.                                               |
| `txs`      | array, default `[]` | Transactions in file order (explorer order = execution order). |
| `ops`      | array, default `[]` | Per-order book effects in application order, across assets.   |

A tx is `{time_ms?, user, hash, error, action}`: `error` is `null` or the
error string; `action` is the signed action **byte for byte** as the source
returned it (key order, spacing and number strings preserved: it is what was
signed and later phases hash it).

An op is `{"asset": u32, ...BookOp}`:

| `op`            | fields                         | meaning                                                                 |
|-----------------|--------------------------------|-------------------------------------------------------------------------|
| `insert`        | `oid`, `side`, `px`, `sz`      | Order comes to rest at the back of its level. `sz > 0`. Must not cross. |
| `insert_before` | `before`, `order:{oid,side,px,sz}` | Order rests directly ahead of `before` (same side and price). hl-node raw diff `insertBefore`. |
| `cancel`        | `oid`                          | A resting order leaves (cancel, full fill, expiry).                     |
| `resize`        | `oid`, `sz`                    | Remaining size changes in place, queue position kept. `sz > 0`.         |

`px` is ticks and `sz` lots. `side` is `"bid"` or `"ask"`. Matching is not in
the ops: a crossing taker shows up as the `resize`/`cancel` it caused on makers
and an `insert` for any rested remainder.

### `l4_book`

```json
{"kind":"l4_book","height":100,"asset":0,"bids":[{"px_ticks":1000,"orders":[{"oid":1,"sz_lots":5,"user":"0x…"}]}],"asks":[]}
```

Full per-order book of one asset after block `height`. Levels best first
(bids strictly descending, asks strictly ascending), orders front of queue
first. Optional: `time_ms`, level `px` (audit string), order `user`.

### `l2_book`

```json
{"kind":"l2_book","height":100,"asset":0,"time_ms":1700000000500,"depth":20,"bids":[{"px_ticks":1000,"sz_lots":2,"n":1,"px":"100.0","sz":"0.00002"}],"asks":[]}
```

Aggregated book (public `l2Book`: `px`, `sz`, `n`) of one asset anchored to
block `height`. `depth` is how many levels per side the source returns at most
(20 for public `l2Book`); the checker then compares only the candidate's top
`depth` levels. `depth` is at least 1 and no side may hold more levels than it.
Without `depth` the record is the whole book.

## Structural rules (enforced on read and write)

One validator in `hl-dataset` enforces these for both the writer and the
reader and reports a `RuleError` either way, so anything the writer accepts
the reader reads (property-tested).

The writer advances this validation state only after a record's whole line has
reached the sink. If an output error happens before any byte of a record is
written (for example `WouldBlock`), nothing changes and the record can be
retried. If it happens after part of the line was written, the writer is
poisoned: every later call returns `WriteError::Poisoned`, so it never adds to
a file that holds a torn line. A property test drives the writer through
scripted sink faults and checks that whatever it finishes is readable.

1. The first line is a `header` with `format_version` 2 and valid, unique assets.
2. Block heights are contiguous from `first_height`. A block at `u64::MAX`
   is allowed; any block after it is a `HeightOverflow` error.
3. A book record carries the height of the block it directly follows (books
   come after their block and before the next one).
4. At most one book record per asset per block.
5. Every op and book names an asset declared in the header.
6. Levels are strictly best-first; audit strings match their integers.
   An `l4_book` level's order sizes must sum to at most `u64::MAX` lots.
   An `l2_book`'s `depth`, when given, is at least 1 and covers the levels of
   each side.
7. Blank lines are ignored; a malformed line, an unknown `kind` or an unknown
   key in a non-header record is reported with its 1-based line number.

## Converting the public-data capture (`hl-convert`)

The Hyperliquid Reason's Phase 1 capture (explorer `blockDetails`, anchored
public `l2Book` snapshots and `meta.json`) converts to this format with:

```bash
zcat blocks_core.ndjson.gz | cargo run --release -p hl-dataset --bin hl-convert -- \
  --meta meta.json --blocks - --l2 l2_anchored.ndjson --out phase1-v2.jsonl
```

- Every block becomes a `block` with every tx; the action is copied byte for
  byte. `ops` stay empty (see limitations).
- Every snapshot becomes an `l2_book` with `depth: 20` after the block whose
  `blockTime` equals its `time` (all 253 matched).
- The header lists every perp (asset = position in `meta.universe`) and every
  spot pair (asset = `10000 + spotMeta.universe[].index`, `sz_decimals` of the
  base token, looked up by the token's `index` field, not array position).
  Builder perps (`100000 + dex * 10000 + index`) are **not** in `meta.json` and
  so not in the header; their legs are counted as unknown-asset.
- Every order and modify leg on a known asset is checked against the full tick
  rule (decimals and 5 significant figures, `AssetMeta::order_px_ticks`) and the
  lot rule; the counts and the first 20 violations are printed as JSON. With
  `--strict` any violation, parse failure or dropped L2 snapshot exits 1. The
  output is written to a temporary file (`.hl-convert.tmp-*`) beside `--out` and
  renamed at the end; a killed run can leave that file behind. `--out` may not be
  one of the inputs, stdin redirected from a file included; a file piped in, as
  with `zcat` above, cannot be recognised. An existing `--out` must be writable and
  keeps its permissions, and a symlink is followed to the file it names. A pipe
  or a device such as `/dev/null` is written to directly, so a failed run can
  leave partial output there.

## Replaying raw actions (`book-check --replay`)

`book-check DATASET --replay` replays the `txs` (ignoring `ops`) through the
reference book with `book_check::replay::Replayer`, following
[ACTION_ORDERING.md](ACTION_ORDERING.md) §7, the spec of record ([PHASE1_FINDINGS.md](PHASE1_FINDINGS.md) is its plain-language companion). Each rule's
status (VERIFIED / OBSERVED / INFERENCE / UNVERIFIED) is in that spec and in the
`replay` module docs. `--no-stp` turns self-trade prevention off;
`--no-compare` replays without comparing recorded books and prints the counts.

## Converting hl-node output (`hl-node-convert`)

Real L4 ground truth comes from a non-validator `hl-node` run with
`--write-raw-book-diffs --write-order-statuses --stream-with-block-info`
(see [NODE_SETUP.md](NODE_SETUP.md)). The `hl-node-convert` crate turns that
output into this format so `book-check` can verify it:

```bash
cargo run --release -p hl-node-convert -- --meta meta.json \
  --diffs ~/hl/data/node_raw_book_diffs/hourly/20261120/9 \
  --diffs ~/hl/data/node_raw_book_diffs/hourly/20261120/10 \
  --statuses ~/hl/data/node_order_statuses/hourly/20261120/9 \
  --statuses ~/hl/data/node_order_statuses/hourly/20261120/10 \
  --seed l4_at_H0.json --check l4_at_H1.json --coin BTC --coin ETH \
  --out node.jsonl
cargo run --release -p book-check -- node.jsonl
```

Pass hourly files oldest first: the hour directory names are not zero-padded,
so a shell glob sorts `10` before `9`. A block number that goes backwards is an
error. `meta.json` is `{"meta": <meta>, "spotMeta": <spotMeta>}` (the local
info server serves both). The stats print as JSON. Exit codes: 0 converted,
1 a `--strict` finding, 2 usage or conversion error.

Output must not alias any input (metadata, diffs, statuses, seed or check),
including through a symlink or hardlink. Conversion writes a sibling temporary
file, flushes and syncs it, then atomically replaces the destination on success.
An unrelated existing output may still be replaced; conversion errors preserve
it and remove the temporary file. This is atomic publication, not a guarantee
of directory-entry durability across power loss.

### Node schemas (primary sources, read only, nothing copied)

Sources: `hyperliquid-dex/node` README at commit `405cc08` (flags section);
`hyperliquid-dex/order_book_server` at commit `8b4f237`
(`server/src/types/node_data.rs`, `server/src/types/mod.rs`,
`server/src/listeners/order_book/state.rs`, `server/src/order_book/multi_book.rs`);
Hyperliquid docs, "L1 data schemas"
(<https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/nodes/l1-data-schemas>),
all read 2026-11-19.

| input | shape | used fields |
|---|---|---|
| batch line (both streams) | `{local_time, block_time, block_number, events}`; times are naive UTC (`chrono::NaiveDateTime`) | `block_number`, `block_time` (to ms) |
| raw book diff | `{user, oid, coin, px, side?, raw_book_diff}` with `raw_book_diff` one of `{"new":{"sz","insertBefore"?}}`, `{"update":{"origSz","newSz"}}`, `"remove"` | all; any other kind is an error |
| order status | `{time, user, status, order:{coin, side "A"/"B", limitPx, sz, oid, isTrigger, tif, ...}}` | `order.oid`, `order.side`, and the inserting rule below |
| `l4Snapshots` (`fileSnapshot`, `includeUsers: true`, `includeHeightInOutput: true`) | `[height, [[coin, [[[user, order], ...bids], [...asks]]], ...]]` | user, side, `limitPx`, `sz`, `oid`, `isTrigger` |

Coins are perp names (`BTC`), spot `@index` or `PURR/USDC` (as
`spotMeta.universe[].name`), builder perps `dex:NAME`.

### Mapping

| node | dataset |
|---|---|
| `block_number`, `block_time` | `block.height`, `block.time_ms` (`txs` empty) |
| `new` without `insertBefore` | `insert {oid, side, px, sz}` (`px` from the diff, `sz` from `new.sz`) |
| `new` with `insertBefore: B` | `insert_before {before: B, order}` |
| `update` | `resize {oid, sz: newSz}`; `newSz` 0 becomes `cancel` (counted) |
| `remove` | `cancel {oid}` |
| seed `l4Snapshots` at `H` | block `H` with one `insert` per resting order, levels and queues in file order; header `seed_height: H` |
| check `l4Snapshots` at `H` | an `l4_book` for every header asset after block `H` (empty if the coin is absent) |

Rules:

1. **Side of a `new` diff.** The diff's own `side` (`"Bid"`/`"Ask"`, shown in
   the docs example) if present, else the side of an order status for that
   oid **in the same block** that puts the order on the book: `open` and not
   a trigger and not `Ioc`, or `triggered` for a trigger order (the rule of
   `NodeDataOrderStatus::is_inserted_into_book` in `order_book_server`).
   If both exist and disagree, or neither exists, conversion stops.
2. **Several lines of one block** (streaming mode writes events as processed)
   are merged in file order. A block number that goes back is an error.
3. **Missing heights.** A height in the status stream but not the diff stream
   is an empty block with the status time, including after the final diff.
   Both streams are consumed to EOF; malformed status suffixes are errors.
   A height in neither is an error by default (strict mode), including gaps
   before trailing status blocks. `--allow-gaps` (lenient mode) fills it with an
   empty block counted as `gap_blocks`. The stats print which `mode` ran.
   With `--allow-gaps`, a run of more than 5,000,000 missing heights (about four
   days) is an error too, since it means a corrupt `block_number` or far-apart
   inputs; `--max-gap N` changes the limit. A `new` diff or seed order of size 0 is an
   error (the format needs `sz > 0`); price 0 is not checked by the converter.
4. **Seed.** With `--seed`, every diff is emitted as written, and an op the
   reference book cannot apply is reported by `book-check` at its block.
   Without a seed the book starts empty at the first diff block, and diffs
   on orders the converter never saw inserted (resting before the data
   started) are skipped and counted as `untracked_diffs`. An order represented
   in this window remains known after cancellation: later invalid removes,
   updates or insert-before references are never reclassified as prehistory.
5. **Soft findings**, counted with up to 20 examples, and errors under
   `--strict`: diffs on coins not in `meta.json` (builder perps); an `update`
   whose `origSz` differs from the size the converter tracked; a check
   snapshot outside the written heights. Diffs on coins outside `--coin`
   are counted as `filtered_diffs`.
6. Prices and sizes convert exactly with the header's ticks and lots;
   a string that does not convert stops conversion.
7. Each check file is a whole post-block snapshot: absent selected markets
   mean empty books. Duplicate check heights are rejected, never overwritten.
   Within a snapshot, duplicate market records are rejected. If an order
   supplies `coin`, it must exactly match its enclosing market (also for
   triggers); omitted inner `coin` remains supported. No market-name alias
   resolution is inferred.

### Open schema questions (not expert-checked)

The Hyperliquid Reason answered these on 2026-11-19 and called its answers
unverified: Q3 and Q4 are inferences from the `order_book_server` code; for
Q1, Q2 and Q5 it does not know. The converter handles each case either way,
and the first real run settles them by checking a later `l4Snapshot`:

| # | question | converter's handling |
|---|---|---|
| Q1 | Does streaming mode split one block across several lines? Does it write a line for a block with no events? | merges consecutive lines; fills missing heights (rule 3) |
| Q2 | Does every raw book diff carry `side`? | accepts either form (rule 1) |
| Q3 | Are diffs in application order across coins, and are a block's statuses in the same `block_number` batch as its `new` diffs? (INFERENCE from `order_book_server`) | assumes yes; a `new` with no side source stops conversion |
| Q4 | Is `l4Snapshots` at `height` the book after that block, levels best first, queues in time order? (INFERENCE) | assumes after the block; regroups levels by price, keeps queue order |
| Q5 | Can `update` carry `newSz` 0? Is `origSz` always the size before? | 0 becomes `cancel` (Hyperliquid Reason's advice); `origSz` checked and counted |

No real `hl-node` output exists yet (no host). Every test runs on fixtures
built by hand from the schemas above (`golden/node/`, see `golden/README.md`).

## Limitations of public data (Phase 1)

1. **No oids for new orders.** `blockDetails` shows orders as submitted, not
   the oid each one got, and the oid counter is not exactly one per leg
   (ACTION_ORDERING.md §5.2). So `ops` cannot be derived, the replayer's oids
   are synthetic (`OidRule::OnePerAcceptedLeg`), and plain `cancel {a, o}` and
   `modify` by oid are never resolved (counted, not guessed). `cancelByCloid`
   and modify-by-cloid resolve by (user, cloid) only when the order was placed
   inside the window.
2. **No seed book.** Public `l2Book` has no order ids and cannot seed a
   per-order replay, so a replay starts empty and its L2 diverges from the
   first anchored snapshot. A real-data equality check needs a node's
   `l4Snapshots` plus raw book diffs and order statuses, converted with
   `hl-node-convert` (above).
3. **L2 only**, 20 levels per side, about every 40 blocks per coin; no fills.
4. **Builder-perp metadata** is not in `meta.json`.
5. Margin, liquidations, funding, ADL, TWAP slices, CoreWriter orders from
   `evmRawTx`, trigger activation and reduce-only clipping are not modelled;
   the checker reports the divergences they cause.

The checker itself is proven on hand-built golden vectors (`golden/`), not on
real data.
