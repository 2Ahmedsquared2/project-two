# ACCOUNT_STATE_DESIGN.md: account state for the engine

A design, not code. The engine (`crates/hl-exec`) models only the order book. Most recorded blocks
need account state. This page says what state to keep, how it changes, where each check sits, what
host session 1's snapshot must hold, and how each rule is tested. Written 2026-12-14.

Tasks, numbered as in the project's block table: **3** positions and reduce-only, **4** perp margin
with `updateLeverage` and `updateIsolatedMargin`, **5** spot balances and holds, **7** limits
(open-order count, abstraction limit, open-interest cap, price band).

Clean room: public docs, the recorded public blocks and files the node writes. Nothing from the
`hl-node` binary or decompiled sources. No orders were placed.

## Labels

- **VERIFIED**: a public doc says it, and the page was read in this run. `D/` is
  `https://hyperliquid.gitbook.io/hyperliquid-docs/`.
- **OBSERVED**: counted in recorded blocks. The count and its command are given, or the rule id of
  `docs/MARGIN_AND_LIMITS.md` (short `M&L`, rules `R1` to `R44`, commands `C1` to `C5`) that holds them.
- **GUESS**: nobody has shown it. Build it behind a setting, never as fact. A doc fact that I know of
  but did not re-read in this run is also a GUESS here, with the page to re-read.
- **DECISION**: a choice of this design, with its reason.

Counts quoted from `M&L`, from `docs/ACTION_TYPES.md` and from the lead's block table were not rerun
for this page. No count of my own was run. Files A and B are those of `M&L`: 10,000 blocks each.

Docs read in this run: `D/trading/margining`, `D/trading/liquidations`, `D/trading/funding`,
`D/trading/account-abstraction-modes`, `D/for-developers/api/rate-limits-and-user-limits`,
`D/for-developers/api/info-endpoint`, `D/for-developers/api/info-endpoint/perpetuals`,
`D/for-developers/api/info-endpoint/spot`.

Reference read: NautilusTrader, `nautilustrader.io/docs/latest/concepts/accounting`. Taken from it:
(1) a balance is three numbers with `total == locked + free` always exact, and only two are stored;
(2) a cash account locks the notional of open buys and the quantity of open sells, which is rule R13
here; (3) a margin account reserves initial margin per open order plus margin for positions, which
is the first candidate for R2 and R9 here; (4) pre-trade checks read the free balance, they do not
recompute it. Not taken: its float-based prices and its event objects. Its positions page was not read.

## 0. What every task shares

### 0.1 Units (all integers)

| Quantity | Type | Unit | Bound, and why it cannot overflow |
|---|---|---|---|
| price | `Px(u64)` (exists) | ticks, `price = ticks / 10^px_decimals` | exists |
| size | `Sz(u64)` (exists) | lots, `size = lots / 10^szDecimals` | exists |
| notional of one fill or order | `u128` (exists in `OrderStatus::Placed`) | ticks x lots | `2^64 x 2^64 = 2^128` is one past `u128::MAX`; both factors are below `2^64`, so the product fits |
| perp notional in USDC | same number | micro-USDC | see below |
| USDC amount | `i64` | micro-USDC (6 decimals) | `2^63` micro = 9.2 x 10^12 USDC. No account holds nine trillion dollars. Every add is `checked_add`; a failure stops the block as an engine error, it never wraps |
| spot token amount | `u64` | the token's wei (`weiDecimals` of `spotMeta`) | checked at load per token, see 5.1 |

**Perp notional is already micro-USDC.** A perp price has at most `6 - szDecimals` decimals
(VERIFIED, `D/for-developers/api/tick-and-lot-size`, quoted in `M&L` R22). If the grid uses
`px_decimals = 6 - szDecimals`, then ticks x lots = USDC x 10^6 with no division. For spot the sum is
8, so ticks x lots = quote x 10^8. That `AssetGrid.px_decimals` is exactly `6 - szDecimals` for every
perp and `8 - szDecimals` for every spot pair is a GUESS: I did not read `p2-node grids`. The loader
must assert it per asset. An asset that fails gets a per-asset factor `10^(6 - px_decimals - szDecimals)`
(a multiply, never a divide, when the sum is under 6).

### 0.2 Ids

DECISION: users and assets get dense ids, so the hot path indexes arrays.

- `UserId(u32)`: given at first sight of an address. One hash map `address -> UserId` (the engine's
  `FxHasher`, preallocated). It is looked up **once per action** in the adapter, never per leg and
  never per fill. Bound: `u32` holds 4.29 x 10^9 users.
- `AssetIx(u16)`: the engine's book index (`by_asset` exists). Bound: 65,535 books; the public lists
  hold a few thousand.
- `TokenIx(u16)`: `index` of `spotMeta.tokens`.
- A resting order stores its owner's `UserId` next to the address it stores today, so a fill finds the
  maker's account with no hash. This changes the book slot (`crates/hl-exec` book code): it needs the
  latency review, because the slot is on the hot path.

### 0.3 Storage

| Table | Key | Storage | Why |
|---|---|---|---|
| `users` | `UserId` | `Vec<UserAcct>`, dense | one cache line per user for the fields every leg reads |
| `positions` | (`UserId`, `AssetIx`) | slab `Vec<Position>` plus one hash map `(u32, u16) -> slot` | users x assets is far too big to be dense (10^6 users x 10^3 assets). This is the one hash per leg |
| a user's positions | `UserId` | linked list through `Position.next_of_user: u32`, head in `UserAcct` | the cross margin check walks a user's positions without allocating |
| `spot` | (`UserId`, `TokenIx`) | slab plus hash map, as positions | same reason |
| per asset | `AssetIx` | `Vec<AssetState>`, dense | mark, oracle, open interest, cap, margin table |
| per token | `TokenIx` | `Vec<TokenInfo>`, dense, read-only after load | decimals |

All maps and slabs are preallocated from `Capacity` (new fields `users`, `positions`, `spot_cells`), as
the oid and cloid indexes are today. Growing still works but allocates, as today. DECISION: no cached
"account value" per user. Marks move for every user at every price update, so a cache would cost a
pass over all users per update. The check walks the user's own positions instead (most users hold a
few). Speed: not measured.

### 0.4 Undo

`Engine::resync` undoes a block. Account state needs the same. DECISION: a per-block journal of
`(cell id, old value)` pairs in a reused buffer, written on the first change of a cell in a block, as
`cloid_journal` does today. After a resync our account state is no longer native's unless the block's
fills are applied too: the adapter must feed `node_fills` of that block to a new
`Engine::resync_accounts`, or mark the accounts of every user in that block as unknown (their later
legs are then Unsupported). The second is the fallback when fills are not in the input.

### 0.5 One source for three hypotheses

Many rules below are guesses with two or three candidates. DECISION: each such rule is one value of an
`AccountRules` struct in `EngineConfig` (for example `ro_oversize: Clip | Refuse`). The replay tool can
then run the same window under each candidate and count wrong answers. A candidate becomes the default
only with zero wrong answers on a window it was not chosen on.

## 1. The order of checks for one order leg, whole engine

One list. Each task section points at its steps here. "Before X" is OBSERVED only where a count
shows a leg that fails both checks and got this step's text. Everything else is a GUESS, and the
count that would decide it is named.

How a pair is decided, in general (`pair count`): take every leg that our model says fails both
check X and check Y, and count which text native gave. All legs with X's text: X is first. This
needs our model to know both failures, so a pair with a state check on either side can only be
counted once the snapshot is loaded. Pairs of stateless checks can be counted today with
`python3 -I scripts/margin_scan.py rules --meta M --fit $A --report $B` (`M&L` C2, its `masked_by` lines).

**A. Whole action (one answer for the action; no oid is taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 1 | `expiresAfter` below the block time: `Action already expired` | R26, R26b, R27 | OBSERVED | exists in the engine. First: GUESS, no leg with a second failure was counted |
| 2 | The user is known and may sign (blocker `shape:user-null`) | none | GUESS | GUESS. Not in tasks 3, 4, 5, 7 |
| 3 | Abstraction limit: `Too many abstraction operations. ...` | R14, R14b, R14c | OBSERVED text, GUESS cause | whole action: OBSERVED (`M&L` section 3 counts these as whole actions). Before or after 4: GUESS; decided by the pair count on (3, 4) |
| 4 | Payload checks: empty batch, TP/SL that is not reduce-only, price too far from the reference (step 4b), "some tick checks" | R37 | VERIFIED | VERIFIED that they come before the per-order checks (`D/for-developers/api/error-responses`, quoted in `M&L` R37) |
| 4b | Price band: `Order price cannot be more than 95% away from the reference price`. Each leg's price is tested; one leg outside refuses the whole order, with one answer | R30, R30b, R31 | OBSERVED text, GUESS bounds and reference (see 5.3) | one answer for the order: OBSERVED (60 of 60 ungrouped orders with more than one leg, blocks 1232430001 to 1232440000). Before minimum value: OBSERVED (R38: A 75, B 77) |

**B. Per leg, from the order alone (no oid is taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 5 | `Invalid TP/SL price.` | R39 | OBSERVED | before 6: OBSERVED (A 109, B 147 off-tick legs got this text) |
| 6 | `Order has invalid price.` (too many decimals, price 0) | R22, R23 | VERIFIED rule, OBSERVED fit | before 7: OBSERVED (R39: A 94, B 92 legs of a bad size got this text). Before every state check (9 to 16): OBSERVED only through the oid: a tick refusal takes no oid (gap 0) and state refusals take one (`engine.rs` header and `place_admitted`, counted on earlier blocks of our own node, not on A or B). GUESS for A and B until the pair count on (6, each of 9 to 16) |
| 7 | **LOT slot.** `Order has invalid size.` | R24 | VERIFIED rule | before 7b: OBSERVED with 3 legs (R39: A 1, B 2 off-tick legs got this text). Before the state checks: GUESS. No count. Same kind of check as 6, so placed with it. Decided by: does a lot refusal take an oid (`margin_scan.py oids`, C4, split by refusal text, which C4 does not do today) |
| 7b | **TICK slot.** `Price must be divisible by tick size.` (over 5 significant figures) | R22, R23 | VERIFIED rule, OBSERVED fit | after 5 and 7: OBSERVED (R39). Before the state checks: as 6 |
| 8 | Zero size: `Order has zero size.` Not for trigger orders (R25). A reduce-only leg of size 0 can be accepted (R25c) | R25, R25b, R25c, R25d | OBSERVED, R25d GUESS | Against 7b: not recorded, a leg that is off the tick and of size 0 has no known answer. The rest: GUESS. If size 0 means "the whole position" (R25d), this check needs the position and belongs after 10. Decided by: the 14 (A) and 19 (B) accepted legs of R25c, replayed with positions |

The engine's adapter answers steps 6, 7, 7b and 8 in this order (`grid_fault` in
`crates/p2-node/src/hl_exec_engine.rs`), on `order` legs; on modify legs only zero size in a
`batchModify` has a recorded answer. A leg that is both off the tick and of size 0 is Unsupported. The
account checks are built after these steps.

**C. The oid is taken here.** OBSERVED that some refusals use an oid (R41); which ones is a GUESS
(R41b). The engine's rule today: every leg past B takes one.

**D. Per leg, with state (an oid was taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 9 | Open-order limit: `Too many open orders asset=<asset>` (task 7) | R28, R29, R29b | VERIFIED limit, GUESS threshold for ordinary orders | GUESS. Decided by the pair count on (9, 10), (9, 12), (9, 13) |
| 10 | Reduce-only: `Reduce only order would increase position. asset=<asset>` (task 3) | R36, R36b, R36c | VERIFIED | before 15: OBSERVED (R38: A 122, B 116). Against 9, 11, 12, 13, 14: GUESS |
| 11 | Open-interest cap: `Cannot increase position when open interest is at cap.` and `Cannot flip position ...` (task 7) | R32, R33, R34 | OBSERVED texts, GUESS rule | GUESS. Needs the position, so after 10 in this design |
| 12 | Spot balance: `Insufficient spot balance asset=<asset>` (task 5) | R12, R13 | OBSERVED text, GUESS hold | before 15: OBSERVED (R38: A 36, B 43). Against 13, 14: GUESS |
| 13 | Perp margin: `Insufficient margin to place order. asset=<asset>` (task 4). Also `Cannot automatically accept new margin tiers ...` (R11) | R1, R2, R9, R10 | VERIFIED R1, GUESS R2 and R9 | GUESS (R40: 3 legs in B hint at before 15). Against 14: decided by legs that our book says would cross and native answered with the margin text, counted by the replay tool once task 4 runs |
| 14 | The book: post-only that would cross (`Post only order would have immediately matched, bbo was ...`), IOC with no match (`Order could not immediately match ...`) | R42 | OBSERVED | exists. Before 15: OBSERVED (R38: A 131 and 57, B 54 and 26) |
| 15 | **MINIMUM VALUE slot.** `Order must have minimum value of $10.` / `... of 10 USDC.` | R15 to R21 | VERIFIED rule, OBSERVED fit with errors | after 4b, 10, 12, 14: OBSERVED (R38). After 13: GUESS (R40). The rule itself mispredicts on 154 / 131 blocks (`mis:minvalue`, lead's count); the lead studies it apart. Its value may use the execution price (R21, GUESS), which is why it sits after 14 |
| 16 | Maximum value: `Order value too large. Max is $<n>.` | R35, R35b | OBSERVED (B 2 legs) | GUESS. Two legs. Not built |
| 17 | Match. For each fill, the **maker's** margin is checked again; a maker that fails is cancelled, not filled | R8 | VERIFIED that the check exists (`D/hypercore/order-book`, quoted in `M&L`). What happens to the maker's order: GUESS | n/a |
| 18 | Rest the remainder; add holds and counters | R9, R13 | GUESS | n/a |

DECISION: steps 9 to 13 are one function, `Engine::admit_state`, called from `place_admitted` after
`take_oid` and before the book. Its order is a table in `AccountRules`, not code, so a pair count can
change it without a rewrite. Reason: seven of the pair orders are guesses.

A modify leg: the old order is cancelled first, then the new one goes through 9 to 18 with the prefix
`Error placing new order during modify:` (R43 OBSERVED; the engine's `modify` comment has the
old-order counts: spot balance 0 alive / 421 gone). So the old order's hold, margin and count are
released **before** the new order is checked. Steps 5 to 8 run before the cancel (zero size: 2 / 0).

## 2. Task 3: positions and reduce-only

Blocks this removes, lead's count (not rerun): with vault, minimum value, builder fee and
`scheduleCancel` done, 597 / 654 blocks of A / B have no blocker; with reduce-only legs and the
reduce-only refusal, 765 / 869. Blockers: `shape:reduce-only-leg`, `ref:reduceonly-refusal`.

### 2.1 State

Per (user, perp asset), one `Position` in the slab (0.3):

| Field | Type | Unit | Bound |
|---|---|---|---|
| `szi` | `i64` | lots, signed (long above 0) | a position of 2^63 lots at the smallest price of 1 tick is 9.2 x 10^12 USDC (0.1). Checked add |
| `entry_ntl` | `i128` | ticks x lots, signed like `szi` | `\|szi\| < 2^63` and a price is below `2^64`, so the sum of `px x sz` over the open lots is below `2^127` |
| `ro_bid`, `ro_ask` | `u64` each | lots of this user's resting reduce-only orders per side | each is at most the book's level total, which the book keeps in `u64` |
| `next_of_user` | `u32` | slab index | 0.3 |

Per resting order, in the book slot: `reduce_only: bool` (one bit; the engine's `modify` comment names
this gap: a modify that changes the flag is refused and the old order stays, 37 / 1). `RestingOrder`
and `SnapshotOrder` already carry the flag from the L4 snapshot; `from_snapshot` drops such orders
today and must load them.

A position with `szi == 0` and no resting order of the user on that asset is freed (slot back to the
free list), so the slab does not grow with users who once traded.

### 2.2 Events

`s` = +1 for a buy, -1 for a sell. `q` = fill size in lots, `P` = fill price in ticks. Both sides of
a fill are updated, taker first (order: GUESS, it only matters for the journal).

| Event | Update | Rounding |
|---|---|---|
| Fill that opens or adds (`szi == 0` or same sign as `s`) | `szi += s*q`; `entry_ntl += s*P*q` | exact |
| Fill that reduces (`sign(szi) != s`), `c = min(q, \|szi\|)` | `removed = entry_ntl * c / \|szi\|`; `pnl = sign(szi) * (P*c - \|removed\|)`, to the user's margin (task 4); `entry_ntl -= removed`; `szi += s*c`. When `c == \|szi\|`: `removed = entry_ntl` exactly | the division: GUESS, truncate toward zero (DECISION, the plain integer division). Decided by `closedPnl` of `node_fills` |
| Fill that flips (`q > \|szi\|`) | reduce with `c = \|szi\|`, then open with `q - c` at `P` | exact after the reduce |
| A resting reduce-only order is placed, cancelled, filled or modified | `ro_bid` / `ro_ask` plus or minus its size | exact |
| Position shrinks below the user's resting reduce-only size | GUESS, three candidates in `AccountRules.ro_resting`: `Keep` (do nothing until it would fill), `CancelOnClose` (cancel all when `szi` reaches 0), `ClipAtFill` (a reduce-only maker fills at most `\|szi\|`, the rest is cancelled). The docs' order-status list is said to hold `reduceOnlyCanceled` (`D/for-developers/api/info-endpoint`, order status; not re-read) | decided by `node_order_statuses`: count that status and what preceded it |
| Liquidation | fills like any other, sent by native with no action in the block (VERIFIED, `D/trading/liquidations`: "market orders to the book") | not built here; a block whose `node_fills` hold a liquidation is counted apart, see 3.5 |
| Funding | does not change `szi` or `entry_ntl` | task 4 |

### 2.3 Checks

Step 10 of section 1. With `p = szi` of (user, asset) and a leg of side `s`, size `q`, `reduce_only`:

1. `p == 0` or `sign(p) == s`: refuse, `Reduce only order would increase position. asset=<asset>`
   (VERIFIED R36; that `p == 0` gives the same text is a GUESS).
2. `q > |p|`: GUESS (R36c). `AccountRules.ro_oversize`: `Clip` (place `|p|`, DECISION for the first
   run: it is what the docs' "reduce only" wording suggests and what R19 needs) or `Refuse`.
3. Resting reduce-only size already covers the position (`q + ro_side > |p|`): GUESS. Candidates:
   count only the position (`Ignore`), or clip against `|p| - ro_side`.
4. Zero size on a reduce-only leg (R25c, R25d): GUESS that it means `|p|`. Behind `ro_zero_is_all`.

A reduce-only leg that passes takes no margin and no hold (GUESS, R9) and is exempt from step 13.
It is **not** exempt from the minimum value (R18 OBSERVED), with the guess R19 for a whole position
under $10: that guess needs `|p| * mark` and is step 15's business, fed from this state.

At the fill (step 17): a reduce-only maker never fills more than `|p|` at that moment (GUESS, `ro_resting`).

### 2.4 What the snapshot must hold

| Field | In the node's state file | In a public info answer | If nowhere |
|---|---|---|---|
| `szi` per (user, perp asset), every dex | GUESS yes: a node restarts from `periodic_abci_states`, so the file must hold positions. Its layout is not in the docs | `clearinghouseState` `assetPositions[].position.szi` (VERIFIED field; **per user and per dex only**, no request for all users) | `node_fills` `startPosition` (named in `M&L` section 4) gives the position before each fill: every user is known from their first fill in the window on. Legs before that first fill are Unsupported |
| `entry_ntl` | GUESS yes | `entryPx` (a rounded decimal string: not exact) | start at 0 and take `closedPnl` from `node_fills` on trust until the position has been flat once |
| resting reduce-only orders with size | L4 snapshot, field `reduceOnly` (exists in `snapshot.rs`) | `frontendOpenOrders` (per user) | n/a, the L4 file has it |
| trigger orders | L4 snapshot **only when asked with `includeTriggerOrders: true`**; session 1 takes one, `triggers`, right after the first snapshot (SESSION1.md). Its other snapshots leave them out | `frontendOpenOrders` (per user) | task 3 can start without; task 7's count cannot be exact |

Missing `szi`: task 3 still starts, on the `startPosition` fallback, and the pass line of 2.5 is then
counted only over legs after the user's first fill. Missing L4 `reduceOnly`: nothing to fall back on,
but it is there today.

### 2.5 Tests from recorded data

- Reproduce: every `Reduce only order would increase position` refusal (A 536, B 517 order legs, `M&L`
  C1) and every accepted reduce-only leg, in a window that starts at a snapshot. Count:
  `python3 -I scripts/margin_scan.py detail $A` gives the recorded side; the replay tool
  (`p2-node replay`) gives ours. A and B have no snapshot, so on A and B only the `startPosition`
  fallback can be scored, and only with `node_fills` for those heights, which we do not have. So the
  first real score is on the session-1 window.
- Pass line: in the window, every recorded reduce-only refusal is refused with the same text, and no
  accepted reduce-only leg is refused. Then: for every fill in `node_fills`, our `szi` before the fill
  equals `startPosition` and our `pnl` equals `closedPnl` (to the last printed digit).
- `block_count.py count` on A and B before and after, with `shape:reduce-only-leg` and
  `ref:reduceonly-refusal` in `--handled`: expected 765 / 869, lead's number.
- Unit tests, asset 0, lots and ticks as plain integers:

| Position | Leg | Expected |
|---|---|---|
| +5 | sell 3, reduce-only, GTC, rests | `resting`; `ro_ask == 3` |
| +5 | buy 1, reduce-only | error `Reduce only order would increase position. asset=0` |
| 0 | sell 1, reduce-only | same error (GUESS) |
| +5 | sell 8, reduce-only, IOC, book has 10 at the price | `Clip`: filled 5, position 0. `Refuse`: the error |
| +5, entry 500 (5 lots at 100) | sell 2 at 130 (fill) | `szi 3`, `entry_ntl 300`, `pnl +60` |
| +3, entry 1000 (uneven) | sell 1 at 400 | `removed = 1000*1/3 = 333`, `pnl +67`, `entry_ntl 667` (truncation, GUESS) |
| +5 | sell 8 at 100 (not reduce-only, fill) | `szi -3`, `entry_ntl -300` |
| -4 | modify a resting reduce-only buy 2 into a plain buy 2 | refused, old order stays (37 / 1 in the engine's comment; text to take from the recorded legs) |

### 2.6 Guesses of this task

| Guess | Turns into OBSERVED by |
|---|---|
| G3.1 Oversize reduce-only is clipped (R36c) | replay the session window under `Clip` and `Refuse`; one has zero wrong answers |
| G3.2 What happens to resting reduce-only orders when the position shrinks | `node_order_statuses`: the status and time of every reduce-only order that ends without a cancel action |
| G3.3 Size 0 means the whole position (R25d) | the R25c legs replayed with positions: does the fill size equal `\|p\|` |
| G3.4 `entry_ntl` reduce rounds toward zero | `closedPnl` in `node_fills` over every reducing fill of the window |
| G3.5 Position 0 gives the reduce-only text | count refused reduce-only legs of users whose `szi` is 0 in the state |
| G3.6 The state file holds positions per user | open the file (section 7, first read) |
| G3.7 A reduce-only leg takes no margin and no open-order slot different from others | pair counts (10, 13) and (9, 10) |

## 3. Task 4: perp margin, `updateLeverage`, `updateIsolatedMargin`

Blocks this removes, lead's count (not rerun): from 765 / 869 to 1,264 / 1,453. Blockers:
`ref:margin`, `act:updateLeverage`, `act:updateIsolatedMargin`. Needs task 3.

The formula for the margin an order needs is **not known** (R2, R9 GUESS). So this task has a step
before any Rust: fit the candidates of 3.3 on the session window in Python, then build the winner.

### 3.1 State

Per user (`UserAcct`, dense):

| Field | Type | Unit | Bound |
|---|---|---|---|
| `perp_usdc` | `i64` | micro-USDC; the cross balance before the profit of open positions. It moves by `pnl`, fees and funding only, never by the notional of a position (3.2). The docs field `crossMarginSummary.totalRawUsd` (6 decimals in the example, VERIFIED) may be another number, see the note in 3.3 | 0.1 |
| `mode` | `u8` | `Standard`, `Unified`, `PortfolioMargin`, `DexAbstraction`, `Unknown` | n/a |
| `positions_head` | `u32` | slab index | 0.3 |
| `fee_taker_ppm`, `fee_maker_ppm` | `i32` each | parts per million of notional; a maker rate can be negative | a rate is far below 100 % = 10^6 |

Per (user, perp asset), added to `Position`:

| Field | Type | Unit | Bound |
|---|---|---|---|
| `leverage` | `u8` | 1 to the asset's maximum (an integer, VERIFIED `D/trading/margining`) | the docs' example maximum is 50; `u8` holds 255, asserted at load |
| `is_cross` | `bool` | | |
| `iso_usdc` | `i64` | micro-USDC of isolated margin (docs field `leverage.rawUsd`, VERIFIED field, meaning GUESS: it may have the entry notional taken off already, see the note in 3.3) | 0.1 |
| `open_bid`, `open_ask` | `u64` each | lots of resting orders that are not reduce-only, per side | the book's level totals are `u64` |
| `open_bid_ntl`, `open_ask_ntl` | `u128` each | ticks x lots of the same orders | a sum of at most 2^20 orders (`Capacity.orders`) of below `2^127`... see note |

Note on `open_*_ntl`: one order is below `2^128` in theory, which leaves no room for a sum. DECISION:
refuse at admission any order whose `px x sz` is at or above `2^100` (10^30 ticks x lots, 10^24
USDC): then 2^20 of them sum below `2^120`. Such an order cannot pass the margin check anyway.

A user's leverage for an asset exists **without a position** (it is set by `updateLeverage` before the
first order). So a `Position` slot is also created by `updateLeverage`, and freed only when `szi == 0`,
no resting order, and leverage and mode are the asset's defaults. The default is a GUESS (cross at the
asset's maximum leverage, or 20); `activeAssetData` gives it per user and coin (VERIFIED request).

Per perp asset (`AssetState`, dense):

| Field | Type | Unit |
|---|---|---|
| `mark_px`, `oracle_px` | `u64` | ticks. A mark off the tick grid: GUESS whether it happens; if it does, these two get their own finer scale of 10^-8 and a `u128` product |
| `max_leverage` | `u8` | |
| `tiers` | fixed array of 8 `(lower_bound: u64 micro-USDC, max_lev: u8, maint_deduction: u64 micro-USDC)` | from `meta.marginTables` (VERIFIED R5); the deduction is computed at load so that margin is continuous (VERIFIED R4). More than 8 tiers: the loader fails loudly |
| `only_isolated`, `strict_isolated` | `bool` | from `meta.universe` (`onlyIsolated`, `marginMode`, VERIFIED fields) |
| `collateral` | `TokenIx` | `collateralToken` of the dex's `meta` (VERIFIED field). A builder dex may not use USDC |

### 3.2 Events

| Event | Update | Rounding |
|---|---|---|
| Fill | task 3's `pnl` goes to `perp_usdc` (cross) or `iso_usdc` (isolated). Fee: `fee = px*q * rate_ppm / 10^6`, taken from the same cell | fee rounding: GUESS (candidates: toward zero, half-up, up). Decided by `fee` in `node_fills` (field not re-read in the docs) |
| Fill that opens on an isolated asset | `iso_usdc += initial margin of the added size`, `perp_usdc -=` the same | GUESS. `D/trading/margining` says only that isolated margin is the position's own |
| Fill that reduces an isolated position | margin leaves `iso_usdc` in proportion to the closed part ("Margin is proportionally removed as the position is closed", VERIFIED for strict isolated; GUESS for plain isolated) | GUESS, toward zero |
| Order rests / is cancelled / fills (not reduce-only) | `open_bid` or `open_ask` and its `_ntl` plus or minus | exact |
| `updateLeverage {asset, isCross, leverage}` | set `leverage`, `is_cross`. Raising leverage with an open position is allowed (VERIFIED: "can be increased without closing the position"). Lowering it, and changing cross to isolated with a position or resting orders: GUESS (refused, or allowed when margin suffices). Also the answer to R11 (`Cannot automatically accept new margin tiers`): GUESS that a successful `updateLeverage` clears it | n/a. Error texts: `python3 -I scripts/block_count.py types $A` lists them ("errors differ", A 2,355 actions) |
| `updateIsolatedMargin {asset, isBuy, ntli}` | `iso_usdc += ntli`, `perp_usdc -= ntli`. `ntli` is said to be micro-USDC as an integer (`D/for-developers/api/exchange-endpoint`, not re-read: GUESS). Removing needs `iso margin after >= max(initial_margin_required, 0.1 * position value)` (VERIFIED formula, `D/trading/margining`); refused on a strict-isolated asset (VERIFIED) | compare in integers, no division: `iso_after * 10 >= ntl` and `iso_after * leverage >= ntl` (rounding of the initial margin itself: GUESS) |
| Funding, hourly | `pay = szi * oracle_px * rate` (VERIFIED, oracle not mark, `D/trading/funding`), from `perp_usdc` or `iso_usdc` | GUESS. Rate scale and rounding unknown. Files A and B hold no full hour (16:09:58 to 16:33:56), so no funding is in them (GUESS that it is paid on the hour). Decided by `misc_events` of session 1, which spans two hours |
| Price update (`SetGlobalAction`, `validatorL1UpdateReferenceOracle`, `perpDeploy` `setOracle`) | `mark_px`, `oracle_px` | which key is the mark: GUESS (`ACTION_TYPES.md`: keys `pxs`, `oraclePxs`, `externalPerpPxs`). Without this the margin check cannot be exact after the first price update in the window |
| Liquidation | VERIFIED: account value below maintenance margin, at the mark price; market orders to the book; over 100k USDC only 20 % and a 30 s cooldown; below 2/3 of maintenance the backstop takes it (`D/trading/liquidations`) | DECISION: not built in task 4. The replay tool counts blocks whose `node_fills` carry a liquidation and reports them apart. Reason: it is a block-boundary process of its own, with an unknown order against the block's actions |
| Transfers (`usdSend`, `usdClassTransfer`, `sendAsset`, `withdraw3`, deposits, `vaultTransfer`, `subAccountTransfer`) | change `perp_usdc` | not in this task. Until built, a user who sends or receives one is marked `Unknown` and their later legs are Unsupported. Counts: `ACTION_TYPES.md` (each under 400 actions per file) |

### 3.3 The check

Step 13 of section 1, for a leg that is not reduce-only. Candidates for R2 and R9, all computable
from 3.1, as `AccountRules.margin_model`:

- **M1** (DECISION for the first fit; it is NautilusTrader's margin account): worst case per asset.
  `need(asset) = max(|szi + open_bid + q_buy|, |szi - open_ask - q_sell|) * mark / leverage`.
  `value = perp_usdc + sum over cross positions of (szi * mark - entry_ntl)`. Refuse when
  `value < sum over cross assets of need`.
- **M2**: as M1 but resting and new orders are valued at their limit price, not the mark.
- **M3**: resting orders reserve nothing; only the position after this order counts (R8 says margin
  is checked again at each match, which would make a reservation unnecessary).
- **M4**: as M1 plus the taker fee of the order.

UNVERIFIED, possible double subtraction: `value` takes `entry_ntl` off, which is right only when
`perp_usdc` does not have it taken off already. If `totalRawUsd` (or `leverage.rawUsd`) is a balance
from which the notional of open positions was paid, a cell seeded from it already lacks `entry_ntl`,
and M1 would subtract it twice. No document in this repository settles it. Test before the fit: for a user with an
open position, is `accountValue` equal to `totalRawUsd + sum(szi * mark)` (then it was taken off: seed
`perp_usdc = totalRawUsd + sum(entry_ntl)`), or to `totalRawUsd + sum(szi * mark - entry_ntl)`? The
same test decides what the state file's balance is.

Isolated: the same comparison with `perp_usdc` alone on the left (the new margin must be moved out of
the cross balance) and only this asset on the right. Unrealised profit of cross positions counts as
margin (VERIFIED: "automatically be available as initial margin for new positions").
All comparisons are done multiplied out (`value * leverage >= ntl`), so no division and no rounding
in the check itself; with several assets and different leverage the sum needs one division per
asset, rounding GUESS (candidates: up, toward zero).

Unified users (`mode == Unified`): the left side is the spot USDC cell of task 5 minus its hold
(VERIFIED: "single balance for each asset"). Portfolio margin: DECISION, not modelled; the user's
legs are Unsupported. How many users that is: first read of the snapshot.

At the fill (step 17, R8): the maker is checked with the same model for the filled size. A maker that
fails: GUESS that its order is cancelled (the docs' status list is said to hold `marginCanceled`, not
re-read) and the taker goes on to the next order.

### 3.4 What the snapshot must hold

| Field | In the node's state file | In a public info answer | If nowhere |
|---|---|---|---|
| `perp_usdc` per user, per dex | GUESS yes | `clearinghouseState` `crossMarginSummary.totalRawUsd` (per user, per dex; UNVERIFIED that it is this number, see the note in 3.3) | **nothing replaces it. Task 4 cannot start.** A ledger roll-forward needs a start |
| `leverage`, `is_cross`, `iso_usdc` per (user, asset), also for assets with no position | GUESS yes | with a position: `clearinghouseState` `position.leverage{type,value,rawUsd}`. Without: `activeAssetData` (per user **and per coin**) | the asset default (GUESS), then learned from each `updateLeverage` in the window. Users with an order before their first `updateLeverage` and no position are wrong by an unknown amount |
| `mode` per user | GUESS yes | `userAbstraction` (per user) | `Unknown`; learned at the user's `userSetAbstraction`. Until then the user's legs are Unsupported |
| fee rates per user | GUESS yes | `userFees` (per user) | derive from the first fill of each user in `node_fills` (`fee / notional`), GUESS that the rate is constant in the window |
| `mark_px`, `oracle_px` per asset at the snapshot height | GUESS yes | `metaAndAssetCtxs` per dex (all assets in one answer, no user; not tied to a height) | the first price action in the window; legs before it are Unsupported for margin |
| `marginTables`, `maxLeverage`, `onlyIsolated`, `marginMode`, `collateralToken` | maybe | `meta` per dex (no user). Session 1 keeps the `meta` answers (step 3) | n/a |
| resting orders with user, side, size, price | L4 snapshot (exists) | | n/a |

A public answer is per user and is taken at the moment of the request, not at the snapshot height.
For a window of 500 blocks that means one request per user, per dex, per request type, against a
moving state: usable to check a state file we have decoded, not to replace it.

### 3.5 Tests from recorded data

- Step 0, before Rust: `scripts/margin_fit.py` (to write, Python, stdlib): loads the decoded state,
  rolls it forward over the window with `node_fills` and the blocks, and for each candidate M1 to M4
  prints, per file: recorded margin refusals, predicted correctly, missed, accepted legs wrongly
  refused. Same table shape as `M&L` section 3.
- Pass line: every `Insufficient margin to place order` refusal in the session window is predicted
  (order legs; A had 53,845 and B 41,555 in 10,000 blocks, so a 500-block window should hold a few
  thousand) and **no accepted leg is refused**. Fit on the first half of the window, report on the
  second half and on the 10,000-block window between snapshots 1 and 3.
- Cross-check with no rule in it: our `perp_usdc` after every fill against a `clearinghouseState` of
  the same user is not possible offline; instead compare our end state with the second state file
  (`periodic_abci_states` at the next height), cell by cell. Pass: equal for every user with no
  transfer, funding or liquidation in between.
- Blocks with a liquidation fill, a funding event or a transfer by a user who also trades: counted and
  excluded, and the count is printed next to the pass line.
- Unit tests (asset 0, `szDecimals` 0, so 1 lot = 1 coin and 1 tick = 10^-6 USDC; mark 100 USDC =
  100,000,000 ticks; leverage 10, cross, model M1):

| State | Leg | Expected |
|---|---|---|
| `perp_usdc` 100 USDC, no position | buy 10 at 100 (ntl 1,000, needs 100) | accepted |
| same | buy 11 at 100 (needs 110) | error `Insufficient margin to place order. asset=0` |
| 100 USDC, resting buy 10 | buy 1 | M1: the error. M3: accepted |
| 100 USDC, long 10 | sell 10, not reduce-only | accepted (exposure falls) |
| 100 USDC, long 10 | sell 25 (flip to -15, needs 150) | the error |
| 100 USDC, long 10 at entry 100, mark 110 | buy 1 more (value 200, needs 121) | accepted: unrealised profit counts (VERIFIED) |
| isolated, 5 USDC margin on a 100 USDC position, leverage 20 | `updateIsolatedMargin` -1 | refused: 4 < max(5, 10). Text: take from the recorded errors (`block_count.py types`) |
| any | `updateLeverage` to 51 on a 50x asset | refused. Text from the recorded errors |

### 3.6 Guesses of this task

| Guess | Turns into OBSERVED by |
|---|---|
| G4.1 The margin model (M1 to M4), the price it uses and its rounding (R2, R9) | `margin_fit.py`: one candidate with zero wrong answers on the report half |
| G4.2 The state file holds balances, leverage, mode and marks | open it (section 7) |
| G4.3 Which price action carries the mark | compare each key's values with `metaAndAssetCtxs.markPx` saved in session 1, and with the state file's marks at its height |
| G4.4 Fee rate and fee rounding | `fee` in `node_fills` against `px*q*rate` |
| G4.5 Isolated margin moves at open and close | `leverage.rawUsd` in a `clearinghouseState` before and after, or the two state files |
| G4.6 `updateLeverage` with an open position or resting orders | its recorded error texts by case, with the state: `block_count.py types`, then a join with positions |
| G4.7 A maker that fails margin at the match is cancelled | `node_order_statuses`: orders ending `marginCanceled` |
| G4.8 Funding time, rate scale and rounding | `misc_events` funding entries against `szi * oracle * rate` |
| G4.9 Default leverage and mode of a (user, asset) never set | `activeAssetData` for a handful of fresh (user, coin) pairs; or the state file's layout |
| G4.10 Where the margin check sits (R40) | pair counts (13, 14) and (13, 15) |
| G4.11 `ntli` is micro-USDC | re-read `D/for-developers/api/exchange-endpoint`; then the two state files |

## 4. Task 5: spot balances and holds

Blocks this removes, lead's count (not rerun): from 1,264 / 1,453 to 1,876 / 2,152. Blocker:
`ref:spotbal`. Independent of tasks 3 and 4 except for unified users (3.3).

### 4.1 State

Per (user, token), one `SpotCell` in its slab (0.3):

| Field | Type | Unit | Bound |
|---|---|---|---|
| `total` | `u64` | wei of the token (`10^-weiDecimals`) | DECISION: `u64`, with a check at load: for every token, `max supply x 10^weiDecimals < 2^64`. USDC in the docs' example has `weiDecimals` 8: `2^64` wei is 1.8 x 10^11 USDC. A token that fails the check is listed, its pairs get no grid, and legs on them stay Unsupported. Max supply is in `tokenDetails` (request exists, VERIFIED; the field name is a GUESS). Reason for `u64` over `u128`: two cells per leg stay in one cache line; changed to `u128` if the first read of the snapshot shows a failing token that trades |
| `hold` | `u64` | wei, `hold <= total` always | same |

Free balance is `total - hold`, never stored (the NautilusTrader rule: two of three numbers).

Per resting spot order, in the book slot: nothing new. Its hold is recomputed from its remaining size
and price (4.2), so the hold released at a cancel or fill is exactly the hold taken. DECISION, reason:
a stored per-order hold is 8 more bytes on every slot of every book, perp books included.

Per token (`TokenInfo`): `wei_decimals: u8`, `sz_decimals: u8`. Per spot pair: `base: TokenIx`,
`quote: TokenIx` (`spotMeta.universe[].tokens`, VERIFIED fields), and two factors computed at load:

- `base_wei_per_lot = 10^(weiDecimals_base - szDecimals_pair)`. Needs `weiDecimals >= szDecimals`:
  asserted at load (GUESS that it always holds).
- `quote_wei = (ticks x lots) x 10^(weiDecimals_quote - 8)` when `weiDecimals_quote >= 8` (exact; USDC
  is 8 in the docs' example, VERIFIED). A quote token under 8: a division, rounding GUESS; such pairs
  get no grid until a count shows the rounding. `M&L` leaves non-USDC quotes untested too (A 1,557 legs).

### 4.2 Events

| Event | Update | Rounding |
|---|---|---|
| Buy rests (`q` lots at `P`) | quote cell: `hold += quote_wei(P*q)` | exact (R13 GUESS that the hold is the full amount) |
| Sell rests | base cell: `hold += q * base_wei_per_lot` | exact |
| Cancel, or the cancel half of a modify | the same amount back out of `hold` | exact |
| Fill, buyer | quote: `total -= quote_wei(P_fill*q)`; if the buyer was the maker, `hold -= quote_wei(P_fill*q)` (its own price). Base: `total += q * base_wei_per_lot - fee` | fee: GUESS, in which token it is taken (candidates: the token received; always the quote), its rate (`userSpotCrossRate` / `userSpotAddRate` of `userFees`, VERIFIED fields) and its rounding. Decided by `fee` and `feeToken` in `node_fills` (fields not re-read) |
| Fill, seller | base: `total -= q * base_wei_per_lot`, maker `hold -=` the same. Quote: `total += quote_wei(P*q) - fee` | same |
| Taker buy that fills below its limit | it never held anything; only `total` moves | exact |
| `spotSend`, `sendAsset`, `usdClassTransfer`, `cDeposit`, `cWithdraw`, `borrowLend`, EVM transfers, deposits, `userOutcome` | change `total` | not in this task; the user is marked `Unknown` (as in 3.2). `ACTION_TYPES.md` has the counts |

### 4.3 The check

Step 12 of section 1. A buy of `q` at `P` needs `quote_wei(P*q)` of the quote token; a sell needs
`q * base_wei_per_lot` of the base token. Refuse when `total - hold < need`:
`Insufficient spot balance asset=<asset>`; on a modify leg `Error placing new order during modify:
Insufficient spot balance` (OBSERVED texts, R12, R43).

Guesses inside it, each a value in `AccountRules`:

- `spot_need_price`: the limit price (DECISION for the first run) or, for an IOC or a crossing GTC,
  the price it would execute at.
- `spot_need_fee`: whether the need includes the fee.
- Unified users: the USDC cell is shared with perp margin (VERIFIED). Whether perp margin in use
  lowers the free spot USDC: GUESS, yes in the first run. The text `Too many abstraction operations`
  (task 7) fires on these users.
- A modify releases the old order's hold first (OBSERVED: old order gone in 421 of 421 modify legs
  refused for spot balance, the engine's `modify` comment). So a modify that only lowers the size never fails here.

### 4.4 What the snapshot must hold

| Field | In the node's state file | In a public info answer | If nowhere |
|---|---|---|---|
| `total` per (user, token) | GUESS yes | `spotClearinghouseState` `balances[].total` (per user; a decimal string, so exact only if printed with all `weiDecimals` digits: GUESS) | **nothing replaces it. Task 5 cannot start.** |
| `hold` per (user, token) | GUESS yes | same answer, `hold` | recomputed from the L4 snapshot's resting spot orders with 4.2. The comparison of that sum with the file's `hold` is the first test of R13 and costs no replay |
| resting spot orders with user | L4 snapshot (exists) | | n/a |
| `spotMeta` (tokens, pairs, decimals) at the window start | maybe | `spotMeta` (no user) | n/a; session 1 must save it next to `meta` (SESSION1.md names both) |
| spot fee rates per user | GUESS yes | `userFees` | from the first fill, as 3.4 |

### 4.5 Tests from recorded data

- First, with no replay: for every (user, token) in the state file, the sum of 4.2's holds over the
  L4 snapshot's resting orders equals the file's `hold`. Pass: equal for every cell. This tests R13
  on every resting spot order at once.
- Reproduce: every `Insufficient spot balance` refusal in the session window (order legs A 8,231, B
  8,126 per 10,000 blocks; batchModify A 407, B 258; `margin_scan.py census`, C1), and no accepted
  spot leg refused.
- End state: our cells against the second state file, for users with no transfer in between.
- `block_count.py count` with `ref:spotbal` handled: expected 1,876 / 2,152 after tasks 3 and 4 (lead's number).
- Unit tests (pair asset 10000, base token `szDecimals` 2 and `weiDecimals` 8, quote USDC
  `weiDecimals` 8, so a price has 6 decimals; amounts written as decimals for reading):

| State | Leg | Expected |
|---|---|---|
| USDC total 100, hold 0 | buy 10.00 at 10 (needs 100), GTC, rests | `resting`; USDC hold 100 |
| USDC total 100, hold 100 | buy 0.01 at 10 | error `Insufficient spot balance asset=10000` |
| same | cancel the first order | `success`; hold 0 |
| base total 5, hold 0 | sell 5.01 at 10 | the error |
| base total 5, hold 5 (resting sell 5 at 10) | batchModify it to sell 5 at 11 | `resting` (hold released first) |
| USDC total 100, hold 100 (resting buy 10 at 10) | batchModify to buy 10.01 at 10 | error `Error placing new order during modify: Insufficient spot balance`; the old order is gone; hold 0 |
| resting buy 10 at 10 by user 1; user 2 sells 4 at 10 | fill | user 1: USDC total 60, hold 60, base +4 minus fee; user 2: base -4, USDC +40 minus fee (fee per GUESS G5.2) |

### 4.6 Guesses of this task

| Guess | Turns into OBSERVED by |
|---|---|
| G5.1 A resting order holds its full amount (R13) | the hold sum of 4.5, first test |
| G5.2 Spot fee: token, rate, rounding | `fee`, `feeToken` of `node_fills` |
| G5.3 The need uses the limit price and no fee | replay under each `spot_need_*` value; zero wrong answers on one |
| G5.4 The state file holds spot balances and holds | open it (section 7) |
| G5.5 `u64` wei fits every traded token | the load-time check over `spotMeta` and `tokenDetails` |
| G5.6 Unified users: one USDC cell for spot and perp, margin in use lowers it | users with `mode == Unified` in the window: their refusals under both readings |
| G5.7 Where the check sits against margin and the book | pair counts (12, 13), (12, 14) |

## 5. Task 7: limits

Blocks this removes, lead's count (not rerun): from 2,225 / 2,548 (after triggers) to 3,296 / 3,487.
Blockers: `ref:openorders`, `ref:abstraction`, `ref:oicap`, `ref:band`, `act:userSetAbstraction`,
`act:agentSetAbstraction`. Four limits; each can be built and tested alone.

### 5.1 State

Per user (`UserAcct`):

| Field | Type | Unit | Bound |
|---|---|---|---|
| `open_orders` | `u32` | resting orders of the user, all assets | the docs' cap is 5,000 (VERIFIED); the book holds at most 2^20 |
| `open_triggers` | `u32` | resting trigger orders, kept apart because whether they count is a GUESS | same |
| `cum_vlm` | `u64` | micro-USDC traded since the address began | `2^64` micro = 1.8 x 10^13 USDC; the limit only needs `cum_vlm / 5 x 10^12`, so the field saturates at 4,000 x 5 M USDC = 2 x 10^16 micro with no loss |
| `abs_ops` | `u32` | abstraction operations today | the limit is 50,000 (VERIFIED R14) |
| `abs_day` | `u32` | the day number `abs_ops` belongs to | days since 1970 |
| `mode` | `u8` | shared with 3.1 | |

Per perp asset (`AssetState`):

| Field | Type | Unit | Bound |
|---|---|---|---|
| `open_interest` | `u64` | lots; the sum of all long `szi` | each long is below `2^63`; checked add |
| `oi_cap_ntl` | `u64` | micro-USDC, 0 = none. Builder dexes: `perpDexs` `assetToStreamingOiCap` (VERIFIED field, R33; unit GUESS: USD notional). Main dex: the cap value is in no doc I read | 0.1 |
| `at_cap` | `bool` | seeded from `perpsAtOpenInterestCap` (VERIFIED request, a list of coins, no user) | |
| `ref_px` | `u64` | ticks; the band's reference price (R31 GUESS: oracle or mark). One of 3.1's two prices, chosen by `AccountRules.band_ref` | |

### 5.2 Events

| Event | Update | Rounding |
|---|---|---|
| Order rests / leaves the book (cancel, full fill, modify, `scheduleCancel` firing, liquidation) | `open_orders` plus or minus 1 (or `open_triggers`) | exact |
| Fill | `cum_vlm += px*q` for both sides (GUESS that maker volume counts; the docs say "volume"). `open_interest`: recomputed from the two `szi` changes: `+= max(new_long,0) - max(old_long,0)` per side | exact |
| An action of a unified or portfolio-margin user | `abs_ops += n`. What `n` is: GUESS. Candidates in `AccountRules.abs_count`: 1 per action; 1 per leg; 1 only when the leg moves collateral between spot and perp (the text says "abstraction operations" and "manually manage collateral") | n/a |
| Day change (block time crosses 00:00 UTC, GUESS) | `abs_ops = 0` | n/a. A and B are 24 minutes of one afternoon: no reset is in them |
| `userSetAbstraction`, `agentSetAbstraction` | set `mode`. Answer: constant for the first (A 831), mostly refused for the second (`ACTION_TYPES.md`); refusal text and its rule: GUESS, read the texts with `block_count.py types` | n/a |
| Price update | `ref_px`; `at_cap` if the cap is in notional (`open_interest * mark >= oi_cap_ntl`) | compare multiplied out, no division |

### 5.3 The checks

**Open-order limit (step 9).** `limit = min(1000 + cum_vlm / (5 x 10^12 micro), 5000)` (VERIFIED,
integer division is the docs' "one additional order for every 5M USDC").
- `open_orders >= 1000` and the leg is reduce-only or a trigger: refuse (VERIFIED R28).
- `open_orders >= limit`: refuse any order (GUESS R29b; OBSERVED that ordinary orders get the text,
  R29: A 4,166 ALO). Text `Too many open orders asset=<asset>`.
- Whether triggers count in `open_orders`, whether "at least 1000 other" is `>=` or `>`, and whether a
  leg that would fill at once and never rest is refused too: GUESS, three settings.

**Abstraction limit (step 3, whole action).** `mode` is unified or portfolio margin and
`abs_ops >= 50,000`: refuse the action with `Too many abstraction operations. Automated users should
manually manage collateral.` (R14 VERIFIED, R14b OBSERVED, R14c GUESS). DECISION: build the fallback
first, because it needs no snapshot: **once a user has been refused with this text, refuse every
later action of that user that would count, until the day ends.** Whether that holds is a count on A
and B today (5.5); if it holds, the counter itself is only needed for users who cross the limit
inside the window.

**Open-interest cap (step 11).** With `p` the position and the leg's signed size `d`:
- the asset is at cap and `|p + d| > |p|` with the same sign, or the position is flat (`p == 0`, so
  any order opens; GUESS): `Cannot increase position when open interest is at cap. asset=<asset>`;
- at cap, `p != 0` and the sign changes: `Cannot flip position when open interest is at cap. asset=<asset>`;
- a reduction is allowed (R34 GUESS). Whether "at cap" is tested before the leg or with the leg's
  size added, and whether resting orders count: GUESS.
The docs' two other texts (price too aggressive at the cap; open interest rising too quickly) are
in neither file (`M&L` R34): no slot.

**Price band (step 4b).** Only the text is OBSERVED (R30: 95 in all 333 + 339 legs), not the bounds. The
formula the text suggests, `|px - ref_px| * 100 > 95 * ref_px`, does not fit the recorded blocks: it
refuses everything above 195 % of the reference, and there legs at up to 16.4 times the market were
accepted. OBSERVED in blocks 1232430001 to 1232440000, against the best bid and ask as the block
begins: every leg from 0.053 to 16.4 times the market was accepted, and all 169 legs below 0.023 or
above 23.5 times were refused. Between those there is no leg to tell from. A band of 20 times either
way fits (GUESS); the reference is not known (R31). The adapter must leave a leg in the gap
Unsupported. The price of each leg is tested, and one leg outside refuses the whole order.
Text has no `asset=`.

### 5.4 What the snapshot must hold

| Field | In the node's state file | In a public info answer | If nowhere |
|---|---|---|---|
| `open_orders` per user | not needed: counted from the L4 snapshot | | n/a |
| `open_triggers` per user | L4 snapshot with `includeTriggerOrders: true` (session 1 takes one, `triggers`) | `frontendOpenOrders` (`isTrigger`, per user) | the limit is exact only if triggers do not count |
| `cum_vlm` per user | GUESS yes | `userRateLimit` `cumVlm` (per user; GUESS that it is the same volume the order limit uses) | assume `limit = 1000` for every user, and list users whose `open_orders` in L4 exceeds 1000: for them the limit is at least that count |
| `abs_ops`, `abs_day` per user | GUESS yes | none found | the fallback of 5.3 |
| `mode` per user | GUESS yes | `userAbstraction` (per user) | 3.4 |
| `open_interest` per asset | GUESS yes; also the sum of longs once positions are loaded | `metaAndAssetCtxs` `openInterest` (all assets, no user, not at a height) | sum of long `szi`. If positions are missing too, the OI cap cannot start |
| `oi_cap_ntl`, `at_cap` | maybe | `perpDexs` (builder dexes), `perpsAtOpenInterestCap` per dex (no user). `perpDexLimits` exists too (not read) | learn `at_cap` from the first refusal per asset; a fallback of the same kind as 5.3 |
| `ref_px` | with the marks, 3.4 | `metaAndAssetCtxs` `oraclePx`, `markPx` | 3.4 |

### 5.5 Tests from recorded data

- **Today, no snapshot** (the four counts are in `scripts/margin_scan.py`: `counts`, or `sticky`, `band`,
  `oicap`, `openorders` alone, with tests on made-up blocks. They were not run for this page):
  1. Abstraction stickiness: per user, after the first `Too many abstraction operations`, how many
     later order and batchModify actions got another answer. Pass line for the fallback: none in A and none in B.
  2. Band direction: of the 333 + 339 band legs, how many are buys and how many sells; and for each
     coin, the ratio of the leg's price to the same block's accepted prices. This bounds `ref_px`.
  3. OI cap set: the coins that get the cap texts in A and B, against `perpsAtOpenInterestCap`
     fetched now. And: per such coin, is any order that opens accepted between two refusals (if yes,
     "at cap" moves inside the window).
  4. Open orders from below: count each user's accepted resting orders minus cancels and fills seen
     in the window. A user refused with `Too many open orders` at a counted value under 1,000 shows
     nothing (orders from before the window); a user accepted at a counted value over 5,000 breaks R28.
- **With the snapshot:** every refusal of each text in the window, and no accepted leg refused, per
  limit. Recorded per 10,000 blocks (C1): open orders A 4,764, B 3,310; abstraction A 4,217 + 23,
  B 4,732 + 18; OI cap A 178 + 86, B 360 + 3; band A 333, B 339.
- `block_count.py count` with the six keys handled: expected 3,296 / 3,487 (lead's number, after triggers).
- Unit tests:

| State | Leg or action | Expected |
|---|---|---|
| `open_orders` 999, `cum_vlm` 0 | ALO that rests | `resting`; count 1,000 |
| `open_orders` 1,000, `cum_vlm` 0 | ALO, not reduce-only | error `Too many open orders asset=0` (GUESS threshold) |
| `open_orders` 1,000, `cum_vlm` 5,000,000 USDC (limit 1,001) | ALO, not reduce-only | `resting` |
| same | reduce-only GTC | the error (VERIFIED) |
| `cum_vlm` 10^11 USDC | limit | 5,000 (cap) |
| unified user, `abs_ops` 50,000 | any order action | action error `Too many abstraction operations. Automated users should manually manage collateral.` |
| standard user, any count | order | not refused for this |
| asset at cap, position +2 | buy 1 | `Cannot increase position when open interest is at cap. asset=0` |
| asset at cap, position +2 | sell 3 | `Cannot flip position when open interest is at cap. asset=0` |
| asset at cap, position +2 | sell 2 | passes this check |
| market 100 | buy at 2.2, or sell at 2,360 | action error `Order price cannot be more than 95% away from the reference price` |
| market 100 | buy at 5.4, sell at 1,630 | pass |
| market 100 | buy at 3, sell at 2,000 | Unsupported: no recorded answer |

### 5.6 Guesses of this task

| Guess | Turns into OBSERVED by |
|---|---|
| G7.1 An ordinary order is refused at `open_orders >= limit` (R29b), and what counts as open | replay with the L4 count: every refusal at `count >= limit`, none below |
| G7.2 The abstraction text is the 50,000 daily limit (R14c), what counts, when it resets | test 1 of 5.5 today; then `abs_ops` in the state file |
| G7.3 `userRateLimit.cumVlm` is the volume of the order limit | users with over 1,000 resting orders in L4: is `1000 + cumVlm / 5M` at least their count |
| G7.4 The band's reference price (R31) | test 2 of 5.5, then the marks and oracles of 3.4: one of them, with one pair of bounds, puts all 672 legs outside and no accepted leg outside |
| G7.5 OI cap: unit of the cap, when "at cap" is true, reductions allowed (R33b, R34) | test 3 of 5.5; then open interest and caps from the state file |
| G7.6 Where each limit sits in the order of checks | pair counts on (3, 4), (9, 10), (9, 13), (11, 13) |
| G7.7 Maker volume counts in `cum_vlm` | `cumVlm` of a user before and after a known maker fill |

## 6. Build order

Models follow the lead's rule: thinking and review on Fable, building on Opus, simple jobs on Sonnet.
Every step is one PR, test first, through the gate and
the latency review (steps that touch `engine.rs` or the book slot are hot path: before and after
numbers on a quiet machine, not on the Mac). Session 1 is AWS and needs Ahmed's yes; no step here
runs AWS.

| Step | What | Needs | Files | Who | Done when |
|---|---|---|---|---|---|
| B0 | Today's counts of 5.5 (four functions and their tests) | nothing | `scripts/margin_scan.py`, its test | python, Sonnet | the four counts are in `M&L` with commands; the abstraction fallback is kept or dropped |
| B1 | Ids and tables: `UserId`, `AccountRules`, `UserAcct`, `Position`, `SpotCell`, `AssetState`, slabs, journal and undo. No rule yet | nothing | new `crates/hl-exec/src/account.rs`; `types.rs` (`Capacity`); `engine.rs` only to own the struct and call undo | rust, Opus | unit tests of alloc, free, undo; zero allocation after warm-up shown by the existing allocation test |
| B2 | The hook: `admit_state` called from `place_admitted` and `modify`, the maker hook at a fill, `reduce_only` and `UserId` in the book slot; all checks answer "pass" | B1 | `engine.rs`, book code | rust, Opus | every existing test passes unchanged; replay output identical on the test window |
| B3 | Abstraction fallback and the price band with a reference price fed from outside | B0, B2 | new `limits.rs`, adapter texts | rust, Opus | unit tests of 5.5; `block_count.py count` before and after |
| B4 | State-file reader: the day the snapshot arrives (section 7). Python first, to a flat file of cells | the snapshot | new `scripts/state_dump.py` | python, Opus; Fable reads the layout | the three reads of section 7 answered in a note; cells per table counted |
| B5 | Task 3: positions from fills, reduce-only check, seed from B4 or from `startPosition` | B2; B4 or `node_fills` | new `position.rs`, adapter (`leg` no longer drops `r: true`), `from_snapshot` | rust, Opus | pass line of 2.5 |
| B6 | `margin_fit.py`: candidates M1 to M4 scored | B4, `node_fills`, the mark key (G4.3) | new script | python, Opus; Fable reviews the fit for honesty (fit half, report half) | one candidate with zero wrong answers on the report half, or a written "none fits" with the residue |
| B7 | Task 4 in Rust: the winner of B6, `updateLeverage`, `updateIsolatedMargin`, fees | B5, B6 | new `margin.rs`, adapter (two action types) | rust, Opus | pass line of 3.5 |
| B8 | Task 5: spot cells, holds, the check | B2, B4 | new `spot.rs`, adapter texts | rust, Opus | hold-sum test of 4.5, then its pass line |
| B9 | Task 7, rest: open-order limit, OI cap | B2; B5 for the OI cap; B4 for `cum_vlm` | `limits.rs` | rust, Opus | pass line of 5.5 |

Parallel, with no shared file: **B0, B1** now. After B2: **B3**, and after the snapshot **B4, then B5,
B8** side by side (`position.rs` and `spot.rs`; each adds its own arm to the adapter's text table,
so the second to merge rebases one small conflict). **B6** runs beside B5 and B8 (Python only). B7
waits for B5 and B6. B9 shares `limits.rs` with B3, so it follows it.

B1, B2 and B3 need no snapshot. They can merge before session 1 runs, so that on the day only B4 is
between the data and the first rule.

Risks:
- The state file's layout is undocumented. If it cannot be read from the data alone in a day, tasks 4
  and 5 have no start (3.4, 4.4). Fallback: public per-user answers for the users of one 500-block
  window, taken near the snapshot height; inexact, good for a fit, not for a pass line.
- Clean room: the state file is an output the node writes, like the blocks. Reading its keys is
  reading data. If the lead rules that it is not allowed, the fallback above is the only source.
- Mark prices: if no price action matches the saved `markPx`, margin and the band stay inexact.
- Unmodelled events (transfers, funding, liquidation) spoil the accounts of the users they touch.
  The design marks such users `Unknown` and reports how many legs that costs; it never guesses.
- The book slot grows (B2). If the latency review shows a loss, `UserId` replaces the 20-byte address
  in the slot and the address moves to the `users` table.

## 7. The day the snapshot arrives: read these three things first

1. **Does the state file hold accounts?** List its top-level keys and sizes
   (`python3 -I` with a MessagePack reader, on a copy, in an empty folder). Find one known public
   figure in it: the open interest of the biggest perp from the saved `metaAndAssetCtxs`. Then find
   per-user perp balance, positions and spot balances. If they are not there, stop and write the
   risk note: tasks 4 and 5 fall back to public answers.
2. **Leverage, mode and the counters.** Per (user, asset) leverage and cross or isolated, also for
   pairs with no position; per user the abstraction mode, the abstraction counter and the cumulative
   volume; per asset mark, oracle, open interest and cap. Each one found or not found decides a row
   of 3.4 and 5.4.
3. **Does it agree with what we already have?** (a) Each user's resting-order count and spot hold
   from the L4 snapshot at the same height against the file (tests R13 at once, 4.5). (b) For the
   first fills after that height in `node_fills`, `startPosition` against the file's position. (c)
   Whether the L4 file was taken with trigger orders. If (a) or (b) disagree, the two files are not
   at the same height, and nothing else is worth fitting until that is explained.

## 8. What session 1 must bring, in one list

Must have (a missing one stops a task): the state file at or before the window start and the next
one (tasks 4, 5; checks for 3 and 7); `node_fills` for the window (`startPosition`, `closedPnl`, fee:
tasks 3, 4, 5); the L4 snapshot with users at the window start (all tasks); `meta` per dex with
`marginTables`, `spotMeta` and `perpDexs` at the window start (tasks 4, 5, 7).

Should have (a missing one leaves a guess open): `node_order_statuses` (G3.2, G4.7), `misc_events`
(funding, transfers, liquidations), one L4 snapshot with `includeTriggerOrders: true` (G7.1),
`metaAndAssetCtxs` per dex and `perpsAtOpenInterestCap` saved at the snapshot time (G4.3, G7.4, G7.5),
and for about 20 users of the window `clearinghouseState`, `spotClearinghouseState`,
`userAbstraction`, `userRateLimit` and `userFees` from the node's local info server right after the
snapshot (to check the decoded file; whether the local server answers these is a GUESS).
No address from any of these goes into the repo.
