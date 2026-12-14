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
| 4b | Price band: `Order price cannot be more than 95% away from the reference price` | R30, R31 | OBSERVED text and percent, GUESS reference | part of 4 by R37. OBSERVED before minimum value (R38: A 75, B 77) |

**B. Per leg, from the order alone (no oid is taken)**

| # | Check | Rule | Label of the rule | Label of the position |
|---|---|---|---|---|
| 5 | `Invalid TP/SL price.` | R39 | OBSERVED | before 6: OBSERVED (A 109, B 147 off-tick legs got this text) |
| 6 | **TICK slot.** `Price must be divisible by tick size.` (over 5 significant figures) and `Order has invalid price.` (too many decimals, price 0) | R22, R23 | VERIFIED rule, OBSERVED fit | before 7: OBSERVED with 3 legs against (R39: A 94, B 92 for; A 1, B 2 against). Before every state check (9 to 16): OBSERVED only through the oid: a tick refusal takes no oid (gap 0) and state refusals take one (`engine.rs` header and `place_admitted`, counted on earlier blocks of our own node, not on A or B). GUESS for A and B until the pair count on (6, each of 9 to 16) |
| 7 | **LOT slot.** `Order has invalid size.` | R24 | VERIFIED rule | before the state checks: GUESS. No count. Same kind of check as 6, so placed with it. Decided by: does a lot refusal take an oid (`margin_scan.py oids`, C4, split by refusal text, which C4 does not do today) |
| 8 | Zero size: `Order has zero size.` Not for trigger orders (R25). A reduce-only leg of size 0 can be accepted (R25c) | R25, R25b, R25c, R25d | OBSERVED, R25d GUESS | GUESS. If size 0 means "the whole position" (R25d), this check needs the position and belongs after 10. Decided by: the 14 (A) and 19 (B) accepted legs of R25c, replayed with positions |

The engine's adapter does not produce steps 6 and 7 today: a leg off the grid is Unsupported
(blockers `ref:tick` on 2,740 / 3,344 blocks and `ref:lot` on 46 / 49 blocks of A / B, lead's count
with `scripts/block_count.py count`, not rerun). They are not part of tasks 3, 4, 5, 7. Their slots
are fixed here so that the account checks are built after them.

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
| trigger orders | L4 snapshot **only when asked with `includeTriggerOrders: true`**; session 1 asks with `false` (`snapshot.rs` header) | `frontendOpenOrders` (per user) | task 3 can start without; task 7's count cannot be exact |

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
